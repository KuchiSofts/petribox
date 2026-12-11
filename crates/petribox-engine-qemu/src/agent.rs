//! The host's side of the guest agent: stats and copies over the virtio
//! serial port, after the agent's hello. Everything the guest answers is
//! untrusted and checked before use.
use petribox_core::dropplan::{CopyReport, DropPlan, ItemKind};
use petribox_core::engine::{AgentHandle, CopyOutRequest, Landed, RunEvent, RunReport, RunRequest};
use petribox_core::landing::Landing;
use petribox_core::{Error, Result};
use petribox_proto::{
    ErrorCode, Frame, GuestMsg, GuestStats, HostMsg, ProcSample, decode, encode, take_frame,
    write_frame,
};
use sha2::{Digest, Sha256};
use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::sync::Mutex;
use std::sync::mpsc::{Sender, channel};
use std::time::{Duration, Instant};

/// File data goes in frames of this size.
pub const CHUNK: usize = 256 * 1024;
/// How long the agent may take to answer one message. Writing a file to
/// the guest's disk can take a moment, so this is generous.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(30);
/// How often a run's callback hears a tick when nothing else happens.
const RUN_TICK: Duration = Duration::from_millis(250);
/// How long past its own time limit a program may take to be reported
/// ended before the host stops waiting.
const RUN_GRACE: Duration = Duration::from_secs(30);
/// How long a stats or process reading waits for a running program's loop
/// to pass it on.
const SIDE_WAIT: Duration = Duration::from_secs(5);

/// A stats or process reading asked for while a program runs. The run's
/// loop holds the port, so it sends the request and hands back the answer.
struct Side {
    msg: HostMsg,
    answer: Sender<GuestMsg>,
}

/// Whether a program runs, and the readings waiting to be sent. One lock
/// for both, so a reading is never queued after the run has stopped
/// taking them.
#[derive(Default)]
struct Sides {
    running: bool,
    queue: VecDeque<Side>,
}

struct Link<S> {
    stream: S,
    /// Bytes read from the port that are not a whole frame yet.
    buffer: Vec<u8>,
    /// Set when a copy out could not be ended cleanly: what the agent sends
    /// next may belong to it, so no answer can be trusted any more.
    lost: bool,
}

/// The agent of one running sandbox. Calls take turns; while a copy holds
/// the port, `stats` returns the last reading, or "busy" before the first
/// one, instead of waiting for the copy.
pub struct AgentLink<S> {
    link: Mutex<Link<S>>,
    last_stats: Mutex<Option<GuestStats>>,
    sides: Mutex<Sides>,
}

impl<S: Read + Write + Send> AgentLink<S> {
    /// `stream` must have a short read timeout. `buffer` holds bytes the
    /// hello reader had already taken off the port.
    pub fn new(stream: S, buffer: Vec<u8>) -> Self {
        AgentLink {
            link: Mutex::new(Link {
                stream,
                buffer,
                lost: false,
            }),
            last_stats: Mutex::new(None),
            sides: Mutex::new(Sides::default()),
        }
    }

    fn sides(&self) -> std::sync::MutexGuard<'_, Sides> {
        self.sides.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Hands `msg` to the running program's loop and waits for the answer.
    /// `None` when no program runs.
    fn ask_beside_run(&self, msg: HostMsg) -> Option<Result<GuestMsg>> {
        let (answer, wait) = channel();
        {
            let mut sides = self.sides();
            if !sides.running {
                return None;
            }
            sides.queue.push_back(Side { msg, answer });
        }
        Some(
            wait.recv_timeout(SIDE_WAIT)
                .map_err(|_| Error::Timeout("waiting for the guest agent".into())),
        )
    }

    /// Sends `msg` and returns the answer, also while a program runs.
    /// While a copy holds the port this is `Busy`.
    fn ask(&self, msg: HostMsg) -> Result<GuestMsg> {
        let mut link = match self.link.try_lock() {
            Ok(guard) => guard,
            Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => {
                return self
                    .ask_beside_run(msg)
                    .unwrap_or_else(|| Err(Error::Busy("the sandbox's agent".into())));
            }
        };
        link.send(&msg)?;
        link.recv(ANSWER_TIMEOUT)
    }

    /// Follows a started program until it ends. Readings asked for meanwhile
    /// are sent and answered here.
    fn follow(
        &self,
        link: &mut Link<S>,
        pid: u32,
        request: &RunRequest,
        on: &mut dyn FnMut(RunEvent<'_>) -> bool,
    ) -> Result<RunReport> {
        let deadline = Instant::now() + Duration::from_secs(request.timeout_s.into()) + RUN_GRACE;
        let mut waiting: VecDeque<Side> = VecDeque::new();
        let (mut cancelled, mut cut, mut seen) = (false, false, 0u64);
        let end = |link: &mut Link<S>, cancelled: &mut bool| -> Result<()> {
            if !*cancelled {
                *cancelled = true;
                link.send(&HostMsg::RunCancel)?;
            }
            Ok(())
        };
        if !on(RunEvent::Started { pid }) {
            end(link, &mut cancelled)?;
        }
        loop {
            let queued: Vec<Side> = self.sides().queue.drain(..).collect();
            for side in queued {
                link.send(&side.msg)?;
                waiting.push_back(side);
            }
            let msg = match link.recv(RUN_TICK) {
                Ok(msg) => msg,
                Err(Error::Timeout(_)) => {
                    if !on(RunEvent::Tick) {
                        end(link, &mut cancelled)?;
                    }
                    if Instant::now() >= deadline {
                        end(link, &mut cancelled)?;
                        if Instant::now() >= deadline + Duration::from_secs(10) {
                            return Err(Error::Timeout("the program in the sandbox to end".into()));
                        }
                    }
                    continue;
                }
                Err(error) => return Err(error),
            };
            match msg {
                GuestMsg::Output { err, text } => {
                    if cut {
                        continue;
                    }
                    let left = request.max_output.saturating_sub(seen);
                    let mut text = text.as_str();
                    if text.len() as u64 > left {
                        let mut at = usize::try_from(left).unwrap_or(usize::MAX).min(text.len());
                        while !text.is_char_boundary(at) {
                            at -= 1;
                        }
                        text = &text[..at];
                        cut = true;
                    }
                    seen += text.len() as u64;
                    let wanted = text.is_empty() || on(RunEvent::Output { err, text });
                    if cut || !wanted {
                        end(link, &mut cancelled)?;
                    }
                }
                GuestMsg::Exited {
                    code,
                    signal,
                    timed_out,
                } => {
                    // Readings sent before the end still get their answers.
                    let late = Instant::now() + SIDE_WAIT;
                    while !waiting.is_empty() && Instant::now() < late {
                        match link.recv(late.saturating_duration_since(Instant::now())) {
                            Ok(answer) => hand_back(&mut waiting, answer),
                            Err(_) => break,
                        }
                    }
                    return Ok(RunReport {
                        pid,
                        code,
                        signal,
                        timed_out,
                        output_cut: cut,
                    });
                }
                answer @ (GuestMsg::Stats(_) | GuestMsg::Proc(_)) => {
                    hand_back(&mut waiting, answer)
                }
                _ => return Err(bad_answer("an answer out of turn during a run")),
            }
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Link<S>> {
        // A panic in another call leaves the link usable: each call starts
        // by clearing out what is left.
        self.link
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }
}

impl<S: Read + Write> Link<S> {
    fn send(&mut self, msg: &HostMsg) -> Result<()> {
        if self.lost {
            return Err(Error::Engine(
                "the guest agent stopped answering in order; restart the sandbox".into(),
            ));
        }
        write_frame(&mut self.stream, &Frame::Msg(encode(msg))).map_err(port_error)
    }

    fn send_chunk(&mut self, data: &[u8]) -> Result<()> {
        write_frame(&mut self.stream, &Frame::Chunk(data.to_vec())).map_err(port_error)
    }

    /// The agent's next message. File data, which only a copy out
    /// expects, is dropped.
    fn recv(&mut self, timeout: Duration) -> Result<GuestMsg> {
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if let Received::Msg(msg) = self.recv_any(left)? {
                return Ok(msg);
            }
        }
    }

    /// The agent's next message or piece of file data.
    fn recv_any(&mut self, timeout: Duration) -> Result<Received> {
        let deadline = Instant::now() + timeout;
        let mut chunk = [0u8; 64 * 1024];
        loop {
            match take_frame(&mut self.buffer).map_err(|e| bad_answer(&e.to_string()))? {
                Some(Frame::Msg(bytes)) => {
                    return decode::<GuestMsg>(&bytes)
                        .map(Received::Msg)
                        .map_err(|e| bad_answer(&e.to_string()));
                }
                Some(Frame::Chunk(data)) => return Ok(Received::Chunk(data)),
                None => {}
            }
            if Instant::now() >= deadline {
                return Err(Error::Timeout("waiting for the guest agent".into()));
            }
            match self.stream.read(&mut chunk) {
                Ok(0) => std::thread::sleep(Duration::from_millis(20)),
                Ok(n) => self.buffer.extend_from_slice(&chunk[..n]),
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock
                            | io::ErrorKind::TimedOut
                            | io::ErrorKind::Interrupted
                    ) => {}
                Err(e) => return Err(port_error(e)),
            }
        }
    }

    /// Takes what the agent sends for a `FetchBegin` into `landing`, until
    /// its last message. `Err` means this side stopped first, so the agent
    /// may still be sending; `Ok(Err)` means the agent stopped by itself.
    fn fetch_into(
        &mut self,
        path: &str,
        landing: &mut Landing,
        progress: &mut dyn FnMut(u64) -> bool,
    ) -> Result<Result<()>> {
        loop {
            match self.recv_any(ANSWER_TIMEOUT)? {
                Received::Chunk(data) => landing.data(&data)?,
                Received::Msg(GuestMsg::FetchItem { path, dir, size }) => {
                    landing.item(&path, dir, size)?;
                }
                Received::Msg(GuestMsg::FileEnd { sha256 }) => landing.file_end(&sha256)?,
                Received::Msg(GuestMsg::Ok) => return Ok(Ok(())),
                Received::Msg(GuestMsg::Error { code, detail }) => {
                    let path = plain(path);
                    return Ok(Err(Error::CopyOut(match code {
                        ErrorCode::NotFound => {
                            format!("The sandbox has no file or folder {path} in the user's home.")
                        }
                        ErrorCode::BadPath => {
                            format!("{path} cannot be copied out: {}.", plain(&detail))
                        }
                        _ => format!(
                            "Copying {path} out of the sandbox failed: {}.",
                            plain(&detail)
                        ),
                    })));
                }
                Received::Msg(_) => {
                    return Err(bad_answer("an answer out of turn during a copy out"));
                }
            }
            // After every piece, so a copy of many small files can be
            // cancelled and its caller hears that it still goes.
            if !progress(landing.bytes()) {
                return Err(Error::Cancelled);
            }
        }
    }

    /// Ends a copy out that went wrong on this side: tells the agent to stop
    /// and drops what it still sends, up to its last message.
    fn end_fetch(&mut self) {
        if self.send(&HostMsg::FetchCancel).is_err() {
            return;
        }
        let deadline = Instant::now() + ANSWER_TIMEOUT;
        while let Some(left) = deadline.checked_duration_since(Instant::now()) {
            match self.recv_any(left) {
                Ok(Received::Msg(GuestMsg::Ok | GuestMsg::Error { .. })) => return,
                Ok(_) => {}
                Err(_) => break,
            }
        }
        self.lost = true;
    }

    /// Sends `msg` and expects `Ok`.
    fn call(&mut self, msg: &HostMsg) -> Result<()> {
        self.send(msg)?;
        expect_ok(self.recv(ANSWER_TIMEOUT)?)
    }

    /// Ends a copy that went wrong: the agent deletes the file it was
    /// writing. Answers left over from the failure are read and dropped.
    fn cancel(&mut self) {
        if self.send(&HostMsg::CopyCancel).is_err() {
            return;
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            match self.recv(deadline.saturating_duration_since(Instant::now())) {
                Ok(GuestMsg::Ok) | Err(_) => return,
                Ok(_) => {}
            }
        }
    }

    fn copy(
        &mut self,
        plan: &DropPlan,
        progress: &mut dyn FnMut(u64) -> bool,
    ) -> Result<CopyReport> {
        let mut report = CopyReport {
            skipped: plan.skipped.clone(),
            ..CopyReport::default()
        };
        let mut sent = 0u64;
        let mut index = 0;
        while index < plan.items.len() {
            // One dropped path and everything under it.
            let top = top_name(&plan.items[index].guest).to_string();
            let end = plan.items[index + 1..]
                .iter()
                .position(|item| top_name(&item.guest) != top || !item.guest.contains('/'))
                .map_or(plan.items.len(), |n| index + 1 + n);
            self.send(&HostMsg::CopyBegin { name: top.clone() })?;
            let picked = match self.recv(ANSWER_TIMEOUT)? {
                GuestMsg::Started { name } if is_plain_name(&name) => name,
                GuestMsg::Started { .. } => {
                    self.cancel();
                    return Err(Error::Engine(
                        "the sandbox picked a name that is not plain text".into(),
                    ));
                }
                other => return Err(refusal(other)),
            };
            for item in &plan.items[index..end] {
                let guest = format!("{picked}{}", &item.guest[top.len()..]);
                match item.kind {
                    ItemKind::Dir => self.call(&HostMsg::MakeDir { path: guest })?,
                    ItemKind::File(size) => {
                        self.call(&HostMsg::FileBegin { path: guest, size })?;
                        let mut file = std::fs::File::open(&item.host)
                            .map_err(|e| Error::io("reading a dropped file", e))?;
                        let mut hasher = Sha256::new();
                        let mut left = size;
                        let mut buf = vec![0u8; CHUNK];
                        while left > 0 {
                            let want = buf.len().min(left as usize);
                            let n = file
                                .read(&mut buf[..want])
                                .map_err(|e| Error::io("reading a dropped file", e))?;
                            if n == 0 {
                                // The file's name only: the folder would show
                                // the user's account name.
                                let name = item
                                    .host
                                    .file_name()
                                    .map_or_else(|| "a file".into(), |n| n.to_string_lossy());
                                return Err(Error::Engine(format!(
                                    "{name} got shorter while it was copied"
                                )));
                            }
                            hasher.update(&buf[..n]);
                            self.send_chunk(&buf[..n])?;
                            left -= n as u64;
                            sent += n as u64;
                            if !progress(sent) {
                                return Err(Error::Cancelled);
                            }
                        }
                        let sha256 = hasher
                            .finalize()
                            .iter()
                            .map(|b| format!("{b:02x}"))
                            .collect();
                        self.call(&HostMsg::FileEnd { sha256 })?;
                    }
                }
            }
            self.call(&HostMsg::CopyEnd)?;
            report.names.push(picked);
            index = end;
        }
        report.bytes = sent;
        if !progress(sent) {
            return Err(Error::Cancelled);
        }
        Ok(report)
    }
}

/// Gives `answer` to the first waiting reading it belongs to.
fn hand_back(waiting: &mut VecDeque<Side>, answer: GuestMsg) {
    let belongs = |side: &Side| match (&side.msg, &answer) {
        (HostMsg::StatsRequest, GuestMsg::Stats(_)) => true,
        (HostMsg::ProcStats { pid }, GuestMsg::Proc(p)) => *pid == p.pid,
        _ => false,
    };
    if let Some(at) = waiting.iter().position(belongs)
        && let Some(side) = waiting.remove(at)
    {
        let _ = side.answer.send(answer);
    }
}

/// A name the guest picked is shown on the host, so it must be one plain
/// file name with no control or text-direction characters.
fn is_plain_name(name: &str) -> bool {
    let direction = |c: char| matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
    petribox_proto::path::check_relative(name).is_ok_and(|parts| parts.len() == 1)
        && !name.chars().any(|c| c.is_control() || direction(c))
}

impl<S: Read + Write + Send> AgentHandle for AgentLink<S> {
    fn stats(&self) -> Result<GuestStats> {
        match self.ask(HostMsg::StatsRequest) {
            Ok(GuestMsg::Stats(stats)) => {
                *self.last_stats.lock().unwrap_or_else(|e| e.into_inner()) = Some(stats);
                Ok(stats)
            }
            // A copy holds the port. Never wait for it: that is how waiting
            // threads would pile up.
            Err(Error::Busy(what)) => {
                let last = *self.last_stats.lock().unwrap_or_else(|e| e.into_inner());
                last.ok_or(Error::Busy(what))
            }
            Ok(other) => Err(refusal(other)),
            Err(error) => Err(error),
        }
    }

    fn proc_stats(&self, pid: u32) -> Result<ProcSample> {
        match self.ask(HostMsg::ProcStats { pid })? {
            GuestMsg::Proc(sample) if sample.pid == pid => Ok(sample),
            GuestMsg::Proc(_) => Err(bad_answer("a reading of another process")),
            other => Err(refusal(other)),
        }
    }

    fn run(
        &self,
        request: &RunRequest,
        on: &mut dyn FnMut(RunEvent<'_>) -> bool,
    ) -> Result<RunReport> {
        let mut link = match self.link.try_lock() {
            Ok(guard) => guard,
            Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => {
                return Err(Error::Busy("the sandbox's agent".into()));
            }
        };
        link.send(&HostMsg::Run {
            argv: request.argv.clone(),
            cwd: request.cwd.clone(),
            timeout_s: request.timeout_s,
        })?;
        let pid = match link.recv(ANSWER_TIMEOUT)? {
            GuestMsg::RunStarted { pid } => pid,
            GuestMsg::Error { code, detail } => {
                let program = request.argv.first().map(|p| plain(p)).unwrap_or_default();
                return Err(Error::CannotStart(match code {
                    ErrorCode::NotFound => format!(
                        "The sandbox has no program named {program}. Check the name, or give its full path."
                    ),
                    ErrorCode::BadPath => format!(
                        "--cwd must name a folder inside the guest user's home, such as Desktop ({}).",
                        plain(&detail)
                    ),
                    _ => format!("The sandbox could not start {program}: {}.", plain(&detail)),
                }));
            }
            _ => return Err(bad_answer("an answer out of turn")),
        };
        self.sides().running = true;
        let result = self.follow(&mut link, pid, request, on);
        // No reading is queued after this; any still queued is answered here.
        let left: Vec<Side> = {
            let mut sides = self.sides();
            sides.running = false;
            sides.queue.drain(..).collect()
        };
        for side in left {
            if link.send(&side.msg).is_ok()
                && let Ok(answer) = link.recv(ANSWER_TIMEOUT)
            {
                let _ = side.answer.send(answer);
            }
        }
        result
    }

    fn copy_in(
        &self,
        plan: &DropPlan,
        progress: &mut dyn FnMut(u64) -> bool,
    ) -> Result<CopyReport> {
        let mut link = self.lock();
        let result = link.copy(plan, progress);
        if result.is_err() {
            link.cancel();
        }
        result
    }

    fn copy_out(
        &self,
        request: &CopyOutRequest,
        progress: &mut dyn FnMut(u64) -> bool,
    ) -> Result<Landed> {
        // Made before the port is taken, so a destination that exists is
        // refused without asking the guest anything.
        let top = request.path.rsplit('/').next().unwrap_or_default();
        let mut landing = Landing::new(&request.dest, request.max_bytes)?.expect_top(top);
        let mut link = self.lock();
        link.send(&HostMsg::FetchBegin {
            path: request.path.clone(),
        })?;
        match link.fetch_into(&request.path, &mut landing, progress) {
            Ok(Ok(())) => landing.finish(),
            Ok(Err(error)) => Err(error),
            Err(error) => {
                link.end_fetch();
                Err(error)
            }
        }
    }
}

/// What the agent sent: a message, or a piece of file data.
enum Received {
    Msg(GuestMsg),
    Chunk(Vec<u8>),
}

fn top_name(guest: &str) -> &str {
    guest.split('/').next().unwrap_or(guest)
}

fn expect_ok(msg: GuestMsg) -> Result<()> {
    match msg {
        GuestMsg::Ok => Ok(()),
        other => Err(refusal(other)),
    }
}

/// The error for an answer that is not the one wanted. The guest's own
/// words are cut down to plain text before they reach the user.
fn refusal(msg: GuestMsg) -> Error {
    match msg {
        GuestMsg::Error {
            code: ErrorCode::NoSpace,
            detail,
        } => Error::NoSpace(plain(&detail)),
        GuestMsg::Error { code, detail } => Error::Engine(format!(
            "the sandbox refused the copy ({code:?}): {}",
            plain(&detail)
        )),
        _ => bad_answer("an answer out of turn"),
    }
}

fn plain(text: &str) -> String {
    text.chars()
        .filter(|c| (' '..='~').contains(c))
        .take(200)
        .collect()
}

fn bad_answer(why: &str) -> Error {
    Error::Engine(format!(
        "the guest agent sent something that makes no sense: {}",
        plain(why)
    ))
}

fn port_error(e: io::Error) -> Error {
    Error::io("talking to the guest agent", e)
}

#[cfg(test)]
mod tests {
    use super::*;
    use petribox_agent::receive::Receiver;
    use petribox_core::dropplan::plan;
    use petribox_core::engine::{RunEvent, RunRequest};
    use petribox_core::os::{UnixListener, UnixStream};
    use petribox_proto::FrameReader;
    use petribox_proto::ProcSample;
    use std::fs;
    use std::path::Path;
    use std::thread;

    /// A guest agent on a local socket: the real receiver, plus stats.
    fn fake_guest(
        dir: &Path,
        desktop: &Path,
        free_kb: u64,
    ) -> (AgentLink<UnixStream>, thread::JoinHandle<()>) {
        let sock = dir.join("agent.sock");
        let listener = UnixListener::bind(&sock).unwrap();
        let desktop = desktop.to_path_buf();
        let guest = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut out = stream.try_clone().unwrap();
            let mut reader = FrameReader::new(stream);
            let mut receiver = Receiver::new(desktop);
            while let Ok(Some(frame)) = reader.read_frame() {
                let answer = match &frame {
                    Frame::Msg(b) if matches!(decode::<HostMsg>(b), Ok(HostMsg::StatsRequest)) => {
                        Some(GuestMsg::Stats(GuestStats {
                            cpu_percent: 3.0,
                            mem_used_kb: 1,
                            mem_total_kb: 2,
                            disk_free_kb: free_kb,
                        }))
                    }
                    _ => receiver.handle(frame),
                };
                if let Some(answer) = answer {
                    write_frame(&mut out, &Frame::Msg(encode(&answer))).unwrap();
                }
            }
        });
        let stream = UnixStream::connect(&sock).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_millis(100)))
            .unwrap();
        // The VM hands the link a clone and keeps the first handle, so the
        // test does too.
        let clone = stream.try_clone().unwrap();
        std::mem::forget(stream);
        (AgentLink::new(clone, Vec::new()), guest)
    }

    /// The real agent loop on a local socket, with fixed readings.
    fn serving_guest(dir: &Path) -> AgentLink<UnixStream> {
        use petribox_agent::serve::{Guest, serve};
        let sock = dir.join("serve.sock");
        let listener = UnixListener::bind(&sock).unwrap();
        let home = dir.to_path_buf();
        thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let out = stream.try_clone().unwrap();
            let guest = Guest {
                desktop: home.join("Desktop"),
                home,
                stats: Box::new(|| GuestStats {
                    cpu_percent: 5.0,
                    mem_used_kb: 1,
                    mem_total_kb: 2,
                    disk_free_kb: 3,
                }),
                proc_sample: Box::new(|pid| ProcSample {
                    pid,
                    alive: true,
                    cpu_percent: 50.0,
                    rss_kb: 777,
                }),
            };
            let _ = serve(stream, out, guest);
        });
        let stream = UnixStream::connect(&sock).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_millis(100)))
            .unwrap();
        let clone = stream.try_clone().unwrap();
        std::mem::forget(stream);
        AgentLink::new(clone, Vec::new())
    }

    fn shell(script: &str) -> Vec<String> {
        if cfg!(windows) {
            vec!["cmd".into(), "/c".into(), script.into()]
        } else {
            vec!["sh".into(), "-c".into(), script.into()]
        }
    }

    fn sleeper() -> Vec<String> {
        if cfg!(windows) {
            vec!["ping".into(), "-n".into(), "30".into(), "127.0.0.1".into()]
        } else {
            vec!["sleep".into(), "30".into()]
        }
    }

    fn request(argv: Vec<String>) -> RunRequest {
        RunRequest {
            argv,
            cwd: None,
            timeout_s: 60,
            max_output: 1024 * 1024,
        }
    }

    #[test]
    fn a_run_returns_its_output_and_exit_code() {
        let dir = tempfile::tempdir().unwrap();
        let link = serving_guest(dir.path());
        let script = if cfg!(windows) {
            "echo hi& echo bad 1>&2& exit 4"
        } else {
            "echo hi; echo bad 1>&2; exit 4"
        };
        let (mut out, mut err, mut started) = (String::new(), String::new(), None);
        let report = link
            .run(&request(shell(script)), &mut |event| {
                match event {
                    RunEvent::Started { pid } => started = Some(pid),
                    RunEvent::Output { err: false, text } => out.push_str(text),
                    RunEvent::Output { err: true, text } => err.push_str(text),
                    RunEvent::Tick => {}
                }
                true
            })
            .unwrap();
        assert_eq!((out.trim(), err.trim()), ("hi", "bad"));
        assert_eq!(report.code, Some(4));
        assert_eq!(started, Some(report.pid));
        assert!(!report.timed_out && !report.output_cut);
    }

    #[test]
    fn a_program_that_cannot_start_is_named_plainly() {
        let dir = tempfile::tempdir().unwrap();
        let link = serving_guest(dir.path());
        let missing = link.run(&request(vec!["no-such-program-x".into()]), &mut |_| true);
        match missing {
            Err(Error::CannotStart(text)) => assert!(
                text.starts_with("The sandbox has no program named no-such-program-x"),
                "{text}"
            ),
            other => panic!("{other:?}"),
        }
        let mut outside = request(shell("echo hi"));
        outside.cwd = Some("../../etc".into());
        match link.run(&outside, &mut |_| true) {
            Err(Error::CannotStart(text)) => assert!(
                text.starts_with("--cwd must name a folder inside the guest user's home"),
                "{text}"
            ),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_run_the_caller_gives_up_on_is_ended() {
        let dir = tempfile::tempdir().unwrap();
        let link = serving_guest(dir.path());
        let began = Instant::now();
        let report = link
            .run(&request(sleeper()), &mut |_| {
                began.elapsed() < Duration::from_millis(500)
            })
            .unwrap();
        assert!(
            began.elapsed() < Duration::from_secs(5),
            "{:?}",
            began.elapsed()
        );
        assert!(!report.timed_out);
    }

    #[test]
    fn too_much_output_ends_the_program() {
        let dir = tempfile::tempdir().unwrap();
        let link = serving_guest(dir.path());
        let flood = if cfg!(windows) {
            "for /L %i in (1,1,200000) do @echo line %i"
        } else {
            "yes line"
        };
        let mut seen = 0u64;
        let report = link
            .run(
                &RunRequest {
                    max_output: 2000,
                    ..request(shell(flood))
                },
                &mut |event| {
                    if let RunEvent::Output { text, .. } = event {
                        seen += text.len() as u64;
                    }
                    true
                },
            )
            .unwrap();
        assert!(report.output_cut);
        assert!(seen <= 2000, "{seen}");
    }

    #[test]
    fn stats_and_process_readings_answer_during_a_run() {
        let dir = tempfile::tempdir().unwrap();
        let link = std::sync::Arc::new(serving_guest(dir.path()));
        let (tx, rx) = std::sync::mpsc::channel();
        let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let runner = {
            let (link, done) = (link.clone(), done.clone());
            thread::spawn(move || {
                link.run(&request(sleeper()), &mut |event| {
                    if let RunEvent::Started { pid } = event {
                        tx.send(pid).unwrap();
                    }
                    !done.load(std::sync::atomic::Ordering::SeqCst)
                })
            })
        };
        let pid = rx.recv_timeout(Duration::from_secs(10)).unwrap();
        let began = Instant::now();
        assert_eq!(link.stats().unwrap().cpu_percent, 5.0);
        let sample = link.proc_stats(pid).unwrap();
        assert_eq!((sample.pid, sample.rss_kb), (pid, 777));
        assert!(
            began.elapsed() < Duration::from_secs(3),
            "{:?}",
            began.elapsed()
        );
        // A second program while one runs is refused.
        let second = link.run(&request(sleeper()), &mut |_| true);
        assert!(second.is_err());
        done.store(true, std::sync::atomic::Ordering::SeqCst);
        assert!(runner.join().unwrap().is_ok());
    }

    fn tree(root: &Path) {
        fs::create_dir_all(root.join("app/bin")).unwrap();
        fs::write(root.join("app/bin/run.sh"), "echo hi\n").unwrap();
        let big: Vec<u8> = (0..(CHUNK * 3 + 17) as u32)
            .map(|n| (n % 251) as u8)
            .collect();
        fs::write(root.join("app/big.bin"), big).unwrap();
        fs::write(root.join("notes.txt"), "notes").unwrap();
    }

    #[test]
    fn a_copy_arrives_whole_with_progress() {
        let host = tempfile::tempdir().unwrap();
        let guest = tempfile::tempdir().unwrap();
        tree(host.path());
        fs::write(guest.path().join("notes.txt"), "the guest's own").unwrap();
        let (link, _g) = fake_guest(host.path(), guest.path(), 1 << 30);
        let p = plan(&[host.path().join("app"), host.path().join("notes.txt")]).unwrap();
        let mut seen = vec![];
        let report = link
            .copy_in(&p, &mut |done| {
                seen.push(done);
                true
            })
            .unwrap();
        assert_eq!(report.names, ["app", "notes (2).txt"]);
        assert_eq!(report.bytes, p.total_bytes);
        assert_eq!(seen.last(), Some(&p.total_bytes));
        assert!(seen.windows(2).all(|w| w[0] <= w[1]));
        for rel in ["app/bin/run.sh", "app/big.bin"] {
            assert_eq!(
                fs::read(guest.path().join(rel)).unwrap(),
                fs::read(host.path().join(rel)).unwrap(),
                "{rel}"
            );
        }
        assert_eq!(
            fs::read_to_string(guest.path().join("notes (2).txt")).unwrap(),
            "notes"
        );
        assert_eq!(
            fs::read_to_string(guest.path().join("notes.txt")).unwrap(),
            "the guest's own"
        );
        // The link still works after a copy.
        assert_eq!(link.stats().unwrap().disk_free_kb, 1 << 30);
    }

    #[test]
    fn a_file_that_shrinks_is_named_without_its_host_folder() {
        let host = tempfile::tempdir().unwrap();
        let guest = tempfile::tempdir().unwrap();
        let file = host.path().join("report.txt");
        fs::write(&file, "a longer text").unwrap();
        let (link, _g) = fake_guest(host.path(), guest.path(), 1 << 30);
        let p = plan(std::slice::from_ref(&file)).unwrap();
        fs::write(&file, "x").unwrap();
        let error = link.copy_in(&p, &mut |_| true).unwrap_err().to_string();
        assert!(error.contains("report.txt"), "{error}");
        let folder = host.path().display().to_string();
        assert!(!error.contains(&folder), "the host folder leaked: {error}");
    }

    #[test]
    fn a_cancelled_copy_leaves_no_partial_file() {
        let host = tempfile::tempdir().unwrap();
        let guest = tempfile::tempdir().unwrap();
        tree(host.path());
        let (link, _g) = fake_guest(host.path(), guest.path(), 1 << 30);
        let p = plan(&[host.path().join("app")]).unwrap();
        let mut calls = 0;
        let answer = link.copy_in(&p, &mut |_| {
            calls += 1;
            calls < 2
        });
        assert_eq!(answer.unwrap_err().code(), "cancelled");
        let leftovers: Vec<_> = walk(guest.path())
            .into_iter()
            .filter(|p| p.contains("petribox-part"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
        assert!(link.stats().is_ok(), "the link is usable after a cancel");
    }

    #[test]
    fn an_error_from_the_guest_is_cleaned_and_reported() {
        let host = tempfile::tempdir().unwrap();
        let guest = tempfile::tempdir().unwrap();
        fs::write(host.path().join("f"), "x").unwrap();
        let (link, _g) = fake_guest(host.path(), guest.path(), 1 << 30);
        // A plan whose top name is not plain: the guest refuses it.
        let mut p = plan(&[host.path().join("f")]).unwrap();
        p.items[0].guest = "bad\u{1b}[31m/name".into();
        let error = link.copy_in(&p, &mut |_| true).unwrap_err().to_string();
        assert!(!error.contains('\u{1b}'), "{error:?}");
        assert!(link.stats().is_ok());
    }

    /// A guest that answers CopyBegin with `name` and agrees to the rest.
    fn lying_guest(dir: &Path, name: &'static str) -> AgentLink<UnixStream> {
        let sock = dir.join("liar.sock");
        let listener = UnixListener::bind(&sock).unwrap();
        thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut out = stream.try_clone().unwrap();
            let mut reader = FrameReader::new(stream);
            while let Ok(Some(frame)) = reader.read_frame() {
                let answer = match &frame {
                    Frame::Chunk(_) => continue,
                    Frame::Msg(b) => match decode::<HostMsg>(b) {
                        Ok(HostMsg::CopyBegin { .. }) => GuestMsg::Started { name: name.into() },
                        _ => GuestMsg::Ok,
                    },
                };
                write_frame(&mut out, &Frame::Msg(encode(&answer))).unwrap();
            }
        });
        let stream = UnixStream::connect(&sock).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_millis(100)))
            .unwrap();
        AgentLink::new(stream, Vec::new())
    }

    #[test]
    fn a_name_the_guest_picks_must_be_plain_text() {
        let host = tempfile::tempdir().unwrap();
        fs::write(host.path().join("f"), "x").unwrap();
        let p = plan(&[host.path().join("f")]).unwrap();
        for (i, bad) in [
            "\u{1b}]52;c;aGk=\u{7}f",
            "f\u{9b}31m",
            "../f",
            "a/f",
            "",
            "f\u{202e}txt",
        ]
        .into_iter()
        .enumerate()
        {
            let dir = host.path().join(format!("liar{i}"));
            fs::create_dir(&dir).unwrap();
            let link = lying_guest(&dir, bad);
            let result = link.copy_in(&p, &mut |_| true);
            let Err(error) = result else {
                panic!("{bad:?} was accepted: {result:?}");
            };
            let error = error.to_string();
            assert!(
                !error.chars().any(char::is_control),
                "{bad:?} leaked: {error:?}"
            );
        }
    }

    fn walk(dir: &Path) -> Vec<String> {
        let mut out = vec![];
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            out.push(path.display().to_string());
            if path.is_dir() {
                out.extend(walk(&path));
            }
        }
        out
    }

    fn copy_out_request(path: &str, dest: &Path, max_bytes: u64) -> CopyOutRequest {
        CopyOutRequest {
            path: path.into(),
            dest: dest.to_path_buf(),
            max_bytes,
        }
    }

    /// A guest home with Desktop/report holding two files and a folder.
    fn guest_with_report() -> tempfile::TempDir {
        let home = tempfile::tempdir().unwrap();
        let report = home.path().join("Desktop/report");
        fs::create_dir_all(report.join("logs")).unwrap();
        fs::write(report.join("summary.txt"), b"all good\n").unwrap();
        let big: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
        fs::write(report.join("logs/run.bin"), &big).unwrap();
        home
    }

    #[test]
    fn a_folder_copied_out_arrives_whole() {
        let home = guest_with_report();
        let link = serving_guest(home.path());
        let host = tempfile::tempdir().unwrap();
        let dest = host.path().join("from-sandbox");
        let mut last = 0;
        let landed = link
            .copy_out(
                &copy_out_request("Desktop/report", &dest, 1 << 30),
                &mut |n| {
                    last = n;
                    true
                },
            )
            .unwrap();
        assert_eq!((landed.files, landed.dirs, landed.bytes), (2, 2, 200_009));
        assert_eq!(last, 200_009);
        assert_eq!(
            fs::read(dest.join("report/logs/run.bin")).unwrap(),
            fs::read(home.path().join("Desktop/report/logs/run.bin")).unwrap()
        );
        assert_eq!(
            fs::read(dest.join("report/summary.txt")).unwrap(),
            b"all good\n"
        );
        // The link works for the next call.
        assert_eq!(link.stats().unwrap().disk_free_kb, 3);
    }

    #[test]
    fn a_missing_guest_path_leaves_nothing() {
        let home = tempfile::tempdir().unwrap();
        let link = serving_guest(home.path());
        let host = tempfile::tempdir().unwrap();
        let dest = host.path().join("out");
        let failed = link.copy_out(
            &copy_out_request("Desktop/nope", &dest, 1 << 30),
            &mut |_| true,
        );
        match failed {
            Err(Error::CopyOut(text)) => assert!(text.contains("Desktop/nope"), "{text}"),
            other => panic!("{other:?}"),
        }
        assert!(!dest.exists());
    }

    #[test]
    fn a_copy_over_its_limit_or_cancelled_leaves_nothing_and_the_link_works() {
        let home = guest_with_report();
        let link = serving_guest(home.path());
        let host = tempfile::tempdir().unwrap();
        let dest = host.path().join("out");
        let over = link.copy_out(
            &copy_out_request("Desktop/report", &dest, 1000),
            &mut |_| true,
        );
        assert!(matches!(over, Err(Error::CopyOut(_))), "{over:?}");
        assert!(!dest.exists());
        let cancelled = link.copy_out(
            &copy_out_request("Desktop/report", &dest, 1 << 30),
            &mut |n| n < 70_000,
        );
        assert!(matches!(cancelled, Err(Error::Cancelled)), "{cancelled:?}");
        assert!(!dest.exists());
        assert_eq!(link.stats().unwrap().disk_free_kb, 3);
        link.copy_out(
            &copy_out_request("Desktop/report", &dest, 1 << 30),
            &mut |_| true,
        )
        .unwrap();
        assert!(dest.join("report/summary.txt").is_file());
    }

    #[test]
    fn a_copy_of_empty_files_can_still_be_cancelled() {
        let home = tempfile::tempdir().unwrap();
        let many = home.path().join("many");
        fs::create_dir(&many).unwrap();
        for n in 0..50 {
            fs::write(many.join(format!("{n}.txt")), b"").unwrap();
        }
        let link = serving_guest(home.path());
        let host = tempfile::tempdir().unwrap();
        let dest = host.path().join("out");
        let mut calls = 0;
        let cancelled = link.copy_out(&copy_out_request("many", &dest, 1 << 30), &mut |_| {
            calls += 1;
            calls < 5
        });
        assert!(matches!(cancelled, Err(Error::Cancelled)), "{cancelled:?}");
        assert_eq!(fs::read_dir(host.path()).unwrap().count(), 0);
        assert_eq!(link.stats().unwrap().disk_free_kb, 3);
    }

    #[test]
    fn stats_come_back() {
        let host = tempfile::tempdir().unwrap();
        let (link, _g) = fake_guest(host.path(), host.path(), 77);
        assert_eq!(link.stats().unwrap().disk_free_kb, 77);
    }

    #[test]
    fn stats_during_a_copy_with_no_sample_yet_are_busy_at_once() {
        let host = tempfile::tempdir().unwrap();
        let guest = tempfile::tempdir().unwrap();
        let (link, _g) = fake_guest(host.path(), guest.path(), 88);
        let held = link.link.lock().unwrap();
        let began = Instant::now();
        let during = link.stats();
        drop(held);
        assert_eq!(during.unwrap_err().code(), "busy");
        assert!(began.elapsed() < Duration::from_millis(200));
        assert_eq!(
            link.stats().unwrap().disk_free_kb,
            88,
            "free again afterwards"
        );
    }

    #[test]
    fn stats_during_a_copy_return_the_last_sample() {
        let host = tempfile::tempdir().unwrap();
        let guest = tempfile::tempdir().unwrap();
        let (link, _g) = fake_guest(host.path(), guest.path(), 88);
        assert_eq!(link.stats().unwrap().disk_free_kb, 88);
        // While the link lock is held (as during a long copy), stats returns
        // the cached sample right away instead of blocking.
        let held = link.link.lock().unwrap();
        let began = Instant::now();
        let during = link.stats().unwrap();
        drop(held);
        assert_eq!(during.disk_free_kb, 88);
        assert!(began.elapsed() < Duration::from_millis(200));
    }
}
