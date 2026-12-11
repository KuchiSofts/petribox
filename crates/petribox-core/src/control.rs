//! How other `petri` processes talk to the supervisor of a running sandbox.
//!
//! The supervisor listens on the Unix socket `ctl.sock` in its run folder,
//! which only the current user can open. Each connection carries one request
//! and one answer, each a single line of JSON. The answer is a `Status`, or
//! `{"error": {"code": ..., "message": ...}}`.

use crate::dropplan::CopyReport;
use crate::engine::{CopyOutRequest, GuestFacts, Landed, RunEvent, RunReport, RunRequest};
use crate::os::{UnixListener, UnixStream};
use crate::paths::{DataPaths, scrub};
use crate::rundir::{LOCKLESS_GRACE, list_ids, sweep};
use crate::spec::{GuestOs, NetworkMode};
use crate::{Error, Result};
use petribox_proto::{GuestStats, ProcSample};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// The name to ask `RunDir::socket` for.
pub(crate) const SOCKET_NAME: &str = "ctl";
const SOCKET_FILE: &str = "ctl.sock";
/// No request or answer comes near this size.
const MAX_LINE: u64 = 64 * 1024;
/// How often the listener looks for a new connection and for its own end.
const ACCEPT_INTERVAL: Duration = Duration::from_millis(25);
/// How long the supervisor waits on one caller, so that a caller that says
/// nothing cannot hold up the others for long.
const SERVER_IO_TIMEOUT: Duration = Duration::from_secs(1);

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Debug)]
#[serde(rename_all = "lowercase")]
pub enum State {
    /// The engine runs and the guest has not reported yet.
    Starting,
    /// The guest reported that it is up.
    Ready,
    /// The guest did not report in time. The sandbox keeps running.
    Unresponsive,
    /// The sandbox is shutting down.
    Closing,
}

impl State {
    pub fn as_str(self) -> &'static str {
        match self {
            State::Starting => "starting",
            State::Ready => "ready",
            State::Unresponsive => "unresponsive",
            State::Closing => "closing",
        }
    }
}

#[derive(Serialize, Deserialize, Debug)]
#[serde(tag = "cmd", rename_all = "lowercase")]
pub enum Request {
    Status,
    /// Close the sandbox. `force` ends a sandbox that keeps its data without
    /// waiting for the guest to shut down.
    Stop {
        force: bool,
    },
    /// Save what the guest's screen shows as a PNG file at `path`.
    Screenshot {
        path: PathBuf,
    },
    /// CPU, memory and disk numbers from the guest agent.
    Stats,
    /// Copy these host files and folders onto the guest's Desktop. The
    /// answer is a stream of progress lines, then a `CopyReport`.
    CopyIn {
        paths: Vec<PathBuf>,
    },
    /// Run a program in the guest. The answer is a stream of `started`,
    /// `out` and `tick` lines, then a `RunReport`.
    Run(RunRequest),
    /// CPU and memory of one guest process.
    ProcStats {
        pid: u32,
    },
    /// Copy a file or folder out of the guest into a new host folder. The
    /// answer is a stream of progress lines, then a `Landed`.
    CopyOut(CopyOutRequest),
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Status {
    pub id: String,
    pub os: GuestOs,
    pub state: State,
    /// The name of the sandbox when it keeps its data.
    pub persist: Option<String>,
    /// The process id of the engine.
    pub pid: u32,
    pub supervisor_pid: u32,
    pub headless: bool,
    /// What the guest's network can reach.
    #[serde(default = "default_network")]
    pub network: NetworkMode,
    /// The VNC socket that shows the guest's screen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display: Option<PathBuf>,
    /// Milliseconds from the start of `petri run` to the guest's report.
    pub start_ms: Option<u64>,
    pub facts: Option<GuestFacts>,
    /// The guest agent's protocol version, once it has said hello.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<u32>,
    pub uptime_s: u64,
}

fn timed_out(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
    )
}

/// The next line of an answer. One reader serves the whole connection, so
/// bytes it read past one line are there for the next.
fn read_line(stream: &mut BufReader<UnixStream>) -> io::Result<String> {
    let mut line = String::new();
    Read::by_ref(stream).take(MAX_LINE).read_line(&mut line)?;
    Ok(line)
}

/// Sends one request to the sandbox whose run folder is `run_dir` and waits
/// up to `timeout` for the answer. A folder with nobody listening gives
/// `NoSuchSandbox` at once.
pub fn request(run_dir: &Path, req: &Request, timeout: Duration) -> Result<Status> {
    let id = run_dir.file_name().unwrap_or_default().to_string_lossy();
    let gone = || Error::NoSuchSandbox(id.to_string());
    let failed = |error: io::Error| {
        if timed_out(&error) {
            Error::Timeout(format!("waiting for sandbox {id} to answer"))
        } else {
            gone()
        }
    };
    let timeout = Some(timeout.max(Duration::from_millis(1)));
    let mut stream = UnixStream::connect(run_dir.join(SOCKET_FILE)).map_err(|_| gone())?;
    stream.set_read_timeout(timeout).map_err(failed)?;
    stream.set_write_timeout(timeout).map_err(failed)?;
    let mut line = serde_json::to_string(req).expect("a request holds plain data");
    line.push('\n');
    stream.write_all(line.as_bytes()).map_err(failed)?;
    let answer = read_line(&mut BufReader::new(stream)).map_err(failed)?;
    if answer.is_empty() {
        return Err(gone());
    }
    decode_reply(&answer)
}

fn encode_reply<T: Serialize>(answer: &Result<T>) -> String {
    match answer {
        Ok(value) => serde_json::to_string(value).expect("answers hold plain data"),
        Err(error) => {
            let message = scrub(&error.to_string());
            json!({"error": {"code": error.code(), "message": message}}).to_string()
        }
    }
}

fn decode_reply<T: serde::de::DeserializeOwned>(line: &str) -> Result<T> {
    let strange = || Error::Engine("the sandbox sent an answer that makes no sense".into());
    let value: Value = serde_json::from_str(line).map_err(|_| strange())?;
    if let Some(error) = value.get("error") {
        return match (error["code"].as_str(), error["message"].as_str()) {
            (Some(code), Some(message)) => Err(Error::remote(code, message.to_string())),
            _ => Err(strange()),
        };
    }
    serde_json::from_value(value).map_err(|_| strange())
}

/// Someone who sent a request and waits for the answer.
pub(crate) struct Caller(UnixStream);

impl Caller {
    /// Sends the answer. A caller that has gone away is not an error.
    pub(crate) fn reply<T: Serialize>(mut self, answer: &Result<T>) {
        let mut line = encode_reply(answer);
        line.push('\n');
        let _ = self.0.write_all(line.as_bytes());
    }

    /// Sends a progress line of a copy. `false` means the caller has gone.
    pub(crate) fn progress(&mut self, done: u64, total: u64) -> bool {
        self.line(&json!({"progress": {"done": done, "total": total}}))
    }

    /// Sends one line of a stream. `false` means the caller has gone.
    pub(crate) fn line(&mut self, value: &Value) -> bool {
        let mut line = value.to_string();
        line.push('\n');
        self.0.write_all(line.as_bytes()).is_ok()
    }
}

/// Asks the guest agent for CPU, memory and disk numbers.
pub fn stats(run_dir: &Path, timeout: Duration) -> Result<GuestStats> {
    let (mut stream, failed) = connect(run_dir, &Request::Stats, timeout)?;
    let answer = read_line(&mut stream).map_err(&failed)?;
    if answer.is_empty() {
        return Err(gone(run_dir));
    }
    decode_reply(&answer)
}

/// How long a copy may go without a progress line before it counts as stuck.
const COPY_SILENCE: Duration = Duration::from_secs(60);

/// Copies host files and folders onto the guest's Desktop. `on_progress`
/// gets the bytes sent and the total, and returns `false` to cancel: the
/// connection is closed and the supervisor stops the copy.
pub fn copy_in(
    run_dir: &Path,
    paths: &[PathBuf],
    on_progress: &mut dyn FnMut(u64, u64) -> bool,
) -> Result<CopyReport> {
    let req = Request::CopyIn {
        paths: paths.to_vec(),
    };
    let (mut stream, failed) = connect(run_dir, &req, COPY_SILENCE)?;
    loop {
        let line = read_line(&mut stream).map_err(&failed)?;
        if line.is_empty() {
            return Err(gone(run_dir));
        }
        let value: Value = serde_json::from_str(&line)
            .map_err(|_| Error::Engine("the sandbox sent an answer that makes no sense".into()))?;
        if let Some(progress) = value.get("progress") {
            let done = progress["done"].as_u64().unwrap_or(0);
            let total = progress["total"].as_u64().unwrap_or(0);
            if !on_progress(done, total) {
                return Err(Error::Cancelled);
            }
            continue;
        }
        return decode_reply(&line);
    }
}

/// Copies a file or folder out of the guest into `req.dest`, a folder that
/// must not exist yet. `on_progress` gets the bytes so far and returns
/// `false` to cancel; the supervisor then deletes what arrived.
pub fn copy_out(
    run_dir: &Path,
    req: &CopyOutRequest,
    on_progress: &mut dyn FnMut(u64) -> bool,
) -> Result<Landed> {
    let request = Request::CopyOut(req.clone());
    let (mut stream, failed) = connect(run_dir, &request, COPY_SILENCE)?;
    loop {
        let line = read_line(&mut stream).map_err(&failed)?;
        if line.is_empty() {
            return Err(gone(run_dir));
        }
        let value: Value = serde_json::from_str(&line)
            .map_err(|_| Error::Engine("the sandbox sent an answer that makes no sense".into()))?;
        if let Some(progress) = value.get("progress") {
            if !on_progress(progress["done"].as_u64().unwrap_or(0)) {
                return Err(Error::Cancelled);
            }
            continue;
        }
        return decode_reply(&line);
    }
}

/// How long a program run may go without a line from the supervisor; it
/// sends a tick every few seconds.
const RUN_SILENCE: Duration = Duration::from_secs(30);

/// Runs a program in the guest. `on` hears it start, its output as it comes
/// (unfiltered: run it through `text::for_terminal` before printing) and
/// ticks; it returns `false` to end the program, which gives `Cancelled`.
pub fn run_program(
    run_dir: &Path,
    req: &RunRequest,
    on: &mut dyn FnMut(RunEvent<'_>) -> bool,
) -> Result<RunReport> {
    let request = Request::Run(req.clone());
    let (mut stream, failed) = connect(run_dir, &request, RUN_SILENCE)?;
    let strange = || Error::Engine("the sandbox sent an answer that makes no sense".into());
    loop {
        let line = read_line(&mut stream).map_err(&failed)?;
        if line.is_empty() {
            return Err(gone(run_dir));
        }
        let value: Value = serde_json::from_str(&line).map_err(|_| strange())?;
        let event = if let Some(started) = value.get("started") {
            let pid = started["pid"].as_u64().and_then(|p| u32::try_from(p).ok());
            RunEvent::Started {
                pid: pid.ok_or_else(strange)?,
            }
        } else if let Some(out) = value.get("out") {
            let text = out["text"].as_str().ok_or_else(strange)?;
            let err = out["err"].as_bool().unwrap_or(false);
            if !on(RunEvent::Output { err, text }) {
                return Err(Error::Cancelled);
            }
            continue;
        } else if value.get("tick").is_some() {
            RunEvent::Tick
        } else {
            return decode_reply(&line);
        };
        if !on(event) {
            return Err(Error::Cancelled);
        }
    }
}

/// CPU and memory of guest process `pid`.
pub fn proc_stats(run_dir: &Path, pid: u32) -> Result<ProcSample> {
    let request = Request::ProcStats { pid };
    let (mut stream, failed) = connect(run_dir, &request, RUN_SILENCE)?;
    let answer = read_line(&mut stream).map_err(&failed)?;
    if answer.is_empty() {
        return Err(gone(run_dir));
    }
    decode_reply(&answer)
}

fn gone(run_dir: &Path) -> Error {
    let id = run_dir.file_name().unwrap_or_default().to_string_lossy();
    Error::NoSuchSandbox(id.to_string())
}

/// Connects and sends `req`. Gives the stream and how to explain its errors.
fn connect(
    run_dir: &Path,
    req: &Request,
    timeout: Duration,
) -> Result<(BufReader<UnixStream>, impl Fn(io::Error) -> Error)> {
    let id = run_dir
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_string();
    let failed = move |error: io::Error| {
        if timed_out(&error) {
            Error::Timeout(format!("waiting for sandbox {id} to answer"))
        } else {
            Error::io(format!("talking to sandbox {id}"), error)
        }
    };
    let timeout = Some(timeout.max(Duration::from_millis(1)));
    let mut stream = UnixStream::connect(run_dir.join(SOCKET_FILE)).map_err(|_| gone(run_dir))?;
    stream.set_read_timeout(timeout).map_err(&failed)?;
    stream.set_write_timeout(timeout).map_err(&failed)?;
    let mut line = serde_json::to_string(req).expect("a request holds plain data");
    line.push('\n');
    stream.write_all(line.as_bytes()).map_err(&failed)?;
    Ok((BufReader::new(stream), failed))
}

/// One line, which must arrive whole by `deadline`: a client that sends a
/// byte now and then cannot hold the listener.
fn read_line_by(stream: &mut UnixStream, deadline: Instant) -> Option<String> {
    let mut line = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        let left = deadline.checked_duration_since(Instant::now())?;
        if left.is_zero() || line.len() as u64 >= MAX_LINE {
            return None;
        }
        stream.set_read_timeout(Some(left)).ok()?;
        match stream.read(&mut byte) {
            Ok(0) => break,
            Ok(_) => {
                line.push(byte[0]);
                if byte[0] == b'\n' {
                    break;
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => return None,
        }
    }
    String::from_utf8(line).ok()
}

/// Reads the one request a connection carries. Something that is not a
/// request is answered here and gives `None`.
fn read_request(mut stream: UnixStream) -> Option<(Request, Caller)> {
    // An accepted socket can take over the listener's non-blocking mode.
    stream.set_nonblocking(false).ok()?;
    stream.set_read_timeout(Some(SERVER_IO_TIMEOUT)).ok()?;
    stream.set_write_timeout(Some(SERVER_IO_TIMEOUT)).ok()?;
    let line = read_line_by(&mut stream, Instant::now() + SERVER_IO_TIMEOUT)?;
    if line.is_empty() {
        return None;
    }
    match serde_json::from_str(&line) {
        Ok(request) => Some((request, Caller(stream))),
        Err(_) => {
            Caller(stream).reply::<Status>(&Err(Error::Unsupported("this request".into())));
            None
        }
    }
}

/// The supervisor's end of the control channel. A thread takes connections
/// and hands each request to the supervisor's loop, which answers it.
pub(crate) struct Listener {
    requests: Receiver<(Request, Caller)>,
    closing: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Listener {
    pub(crate) fn start(socket: &Path) -> Result<Listener> {
        const CONTEXT: &str = "opening the control socket";
        let listener = UnixListener::bind(socket).map_err(|e| Error::io(CONTEXT, e))?;
        listener
            .set_nonblocking(true)
            .map_err(|e| Error::io(CONTEXT, e))?;
        let closing = Arc::new(AtomicBool::new(false));
        let (sender, requests) = mpsc::channel();
        let stop = closing.clone();
        let serve = move || {
            while !stop.load(Ordering::SeqCst) {
                let Ok((stream, _)) = listener.accept() else {
                    thread::sleep(ACCEPT_INTERVAL);
                    continue;
                };
                let Some(incoming) = read_request(stream) else {
                    continue;
                };
                if sender.send(incoming).is_err() {
                    break;
                }
            }
        };
        let thread = thread::Builder::new().name("control".into()).spawn(serve);
        let thread = thread.map_err(|e| Error::io(CONTEXT, e))?;
        Ok(Listener {
            requests,
            closing,
            thread: Some(thread),
        })
    }

    /// The next request, waiting up to `wait` for one. Always takes about
    /// `wait` when there is none, so a caller's loop never spins.
    pub(crate) fn next(&self, wait: Duration) -> Option<(Request, Caller)> {
        match self.requests.recv_timeout(wait) {
            Ok(incoming) => Some(incoming),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => {
                thread::sleep(wait);
                None
            }
        }
    }
}

impl Drop for Listener {
    /// Ends the thread and with it the socket, so the run folder can be deleted.
    fn drop(&mut self) {
        self.closing.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// The status of every running sandbox. A sandbox that does not answer
/// within `timeout` is on its way out, or it died a moment ago and the next
/// sweep takes its folder, so it is left out.
pub fn running(paths: &DataPaths, timeout: Duration) -> Result<Vec<Status>> {
    sweep(paths, LOCKLESS_GRACE)?;
    let mut all = Vec::new();
    for id in list_ids(paths)? {
        if let Ok(status) = request(&paths.run().join(&id), &Request::Status, timeout) {
            all.push(status);
        }
    }
    Ok(all)
}

/// A status from a step-1 supervisor, which had only the internet mode.
fn default_network() -> NetworkMode {
    NetworkMode::Internet
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::GuestFacts;
    use crate::spec::GuestOs;

    #[test]
    fn a_request_sent_one_byte_at_a_time_is_cut_off() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("c.sock");
        let listener = UnixListener::bind(&sock).unwrap();
        let client = thread::spawn(move || {
            let mut stream = UnixStream::connect(&sock).unwrap();
            // Each byte comes well within the per-read limit.
            for byte in b"{\"Status\"" {
                if stream.write_all(&[*byte]).is_err() {
                    return;
                }
                thread::sleep(Duration::from_millis(400));
            }
        });
        let (stream, _) = listener.accept().unwrap();
        let began = Instant::now();
        assert!(read_request(stream).is_none());
        let took = began.elapsed();
        assert!(
            took < SERVER_IO_TIMEOUT + Duration::from_millis(600),
            "{took:?}"
        );
        client.join().unwrap();
    }

    fn status() -> Status {
        Status {
            id: "3fa9c2d1".into(),
            os: GuestOs::Ubuntu,
            state: State::Ready,
            persist: None,
            pid: 7,
            supervisor_pid: 8,
            headless: false,
            display: None,
            network: NetworkMode::Internet,
            start_ms: Some(8400),
            facts: Some(GuestFacts {
                cpus: 4,
                mem_total_kb: 4_005_432,
                mem_used_kb: 612_344,
                nics: 1,
                cpu_name: "x".into(),
            }),
            agent: None,
            uptime_s: 12,
        }
    }

    #[test]
    fn requests_on_the_wire() {
        let text = |request: &Request| serde_json::to_string(request).unwrap();
        assert_eq!(text(&Request::Status), r#"{"cmd":"status"}"#);
        assert_eq!(
            text(&Request::Stop { force: true }),
            r#"{"cmd":"stop","force":true}"#
        );
        let shot = Request::Screenshot {
            path: "a.png".into(),
        };
        assert_eq!(text(&shot), r#"{"cmd":"screenshot","path":"a.png"}"#);
    }

    #[test]
    fn status_on_the_wire() {
        let line = encode_reply(&Ok(status()));
        assert!(!line.contains('\n'));
        let v: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(
            (&v["state"], &v["os"], &v["id"]),
            (&"ready".into(), &"ubuntu".into(), &"3fa9c2d1".into())
        );
        assert_eq!(v["facts"]["cpus"], 4);
        assert!(v["persist"].is_null());
    }

    #[test]
    fn a_status_reply_comes_back_whole() {
        let back = decode_reply::<Status>(&encode_reply(&Ok(status()))).unwrap();
        assert_eq!(back.facts, status().facts);
        assert_eq!(
            (back.state, back.start_ms, back.pid, back.uptime_s),
            (State::Ready, Some(8400), 7, 12)
        );
    }

    #[test]
    fn an_error_reply_comes_back_as_the_same_error() {
        for error in [
            Error::Busy("box-1".into()),
            Error::Engine("no screen".into()),
            Error::Timeout("waiting".into()),
        ] {
            let (code, text) = (error.code(), error.to_string());
            let back = decode_reply::<Status>(&encode_reply::<Status>(&Err(error))).unwrap_err();
            assert_eq!((back.code(), back.to_string()), (code, text));
        }
    }

    #[test]
    fn a_reply_that_makes_no_sense_is_an_error() {
        for line in ["", "hello", "{}", r#"{"error":7}"#, r#"{"state":"ready"}"#] {
            assert!(decode_reply::<Status>(line).is_err(), "{line}");
        }
    }
}
