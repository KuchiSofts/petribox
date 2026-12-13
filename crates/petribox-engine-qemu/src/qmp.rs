//! A client for QMP, the JSON protocol QEMU is controlled through.
//!
//! Each side sends one JSON object per line. QEMU opens with a greeting,
//! answers every command with a `return` or an `error` object, and may send
//! `event` objects at any time in between.

use petribox_core::{Error, Result};
use serde_json::{Value, json};
use std::io::{self, BufRead, BufReader, Read, Write};

const CLOSED: &str = "QMP connection closed";

pub struct QmpClient<S: Read + Write> {
    stream: BufReader<S>,
    /// What has arrived of a line that a read timeout cut off.
    partial: Vec<u8>,
    /// The `reason` of the last `SHUTDOWN` event seen.
    shutdown: Option<String>,
}

impl<S: Read + Write> QmpClient<S> {
    /// Reads QEMU's greeting and switches the connection to command mode.
    /// Give a real socket a read timeout first, so a silent peer cannot
    /// block the caller for ever.
    pub fn handshake(stream: S) -> Result<Self> {
        Self::handshake_waiting(stream, &mut || false)
    }

    /// Like `handshake`, but a greeting that takes longer than the read
    /// timeout is waited for as long as `keep_waiting` says yes. It is
    /// asked after each read that timed out.
    pub fn handshake_waiting(stream: S, keep_waiting: &mut dyn FnMut() -> bool) -> Result<Self> {
        let mut client = QmpClient {
            stream: BufReader::new(stream),
            partial: Vec::new(),
            shutdown: None,
        };
        let greeting = loop {
            match client.read_message() {
                Err(Error::Timeout(_)) if keep_waiting() => continue,
                other => break other?,
            }
        };
        if greeting.get("QMP").is_none() {
            return Err(Error::Engine(
                "the control socket did not answer as QMP".into(),
            ));
        }
        client.execute("qmp_capabilities", None)?;
        Ok(client)
    }

    /// Sends one command and returns the value of its `return` reply.
    /// An `error` reply becomes `Error::Engine` with QEMU's description.
    pub fn execute(&mut self, command: &str, arguments: Option<Value>) -> Result<Value> {
        let mut request = json!({ "execute": command });
        if let Some(arguments) = arguments {
            request["arguments"] = arguments;
        }
        let line = format!("{request}\n");
        let stream = self.stream.get_mut();
        stream
            .write_all(line.as_bytes())
            .and_then(|()| stream.flush())
            .map_err(|_| Error::Engine(CLOSED.into()))?;
        loop {
            let mut message = self.read_message()?;
            if let Some(value) = message.get_mut("return") {
                return Ok(value.take());
            }
            if let Some(error) = message.get("error") {
                let description = error["desc"]
                    .as_str()
                    .unwrap_or("QMP error without a description");
                return Err(Error::Engine(description.to_string()));
            }
            // Events, and anything else that is not a reply, are passed
            // over; only why the machine shut down is kept.
            self.note(&message);
        }
    }

    /// Why the machine shut down, once QEMU has ended: `guest-reset` for a
    /// restart under `-no-reboot`, `guest-shutdown` for a power-off. Reads
    /// what QEMU sent before it closed the socket.
    pub fn shutdown_reason(&mut self) -> Option<String> {
        while let Ok(message) = self.read_message() {
            self.note(&message);
        }
        self.shutdown.clone()
    }

    fn note(&mut self, message: &Value) {
        // Only the guest's own shutdowns count: ending QEMU from here sends
        // one too, after the guest's.
        if message["event"] == "SHUTDOWN" && message["data"]["guest"] == true {
            self.shutdown = message["data"]["reason"].as_str().map(str::to_string);
        }
    }

    /// Gives the stream back, for example to change its timeout.
    pub fn into_inner(self) -> S {
        self.stream.into_inner()
    }

    fn read_message(&mut self) -> Result<Value> {
        loop {
            // Bytes read before a timeout stay in `partial` for the next call.
            match self.stream.read_until(b'\n', &mut self.partial) {
                Ok(0) => return Err(Error::Engine(CLOSED.into())),
                Ok(_) if !self.partial.ends_with(b"\n") => {
                    return Err(Error::Engine(CLOSED.into()));
                }
                Ok(_) => {
                    let line = std::mem::take(&mut self.partial);
                    if line.trim_ascii().is_empty() {
                        continue;
                    }
                    return serde_json::from_slice(&line)
                        .map_err(|_| Error::Engine("QMP sent a line that is not JSON".into()));
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                    ) =>
                {
                    return Err(Error::Timeout("waiting for QEMU to answer".into()));
                }
                Err(_) => return Err(Error::Engine(CLOSED.into())),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use petribox_core::os::{UnixListener, connect_retry};
    use serde_json::json;
    use std::io::{BufRead, BufReader, Cursor};
    use std::path::PathBuf;
    use std::thread::{self, JoinHandle};
    use std::time::Duration;

    const GREETING: &str = r#"{"QMP": {"version": {}, "capabilities": []}}"#;

    /// Accepts one client, sends the greeting, then answers each line it
    /// receives with the next entry of `script`. When the script runs out it
    /// closes the connection. Returns the lines it received.
    fn server(script: Vec<&'static str>) -> (PathBuf, JoinHandle<Vec<String>>) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("qmp.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let handle = thread::spawn(move || {
            let _dir = dir; // deleted when the conversation is over
            let (stream, _) = listener.accept().unwrap();
            let mut writer = stream.try_clone().unwrap();
            writeln!(writer, "{GREETING}").unwrap();
            let mut got = Vec::new();
            let mut replies = script.into_iter();
            for line in BufReader::new(stream).lines() {
                let Ok(line) = line else { break };
                got.push(line);
                match replies.next() {
                    Some(reply) => writeln!(writer, "{reply}").unwrap(),
                    None => break,
                }
            }
            got
        });
        (path, handle)
    }

    fn connect(path: &std::path::Path) -> QmpClient<petribox_core::os::UnixStream> {
        QmpClient::handshake(connect_retry(path, Duration::from_secs(2)).unwrap()).unwrap()
    }

    /// A stream that plays back `input` and records what is written.
    struct Canned {
        input: Cursor<Vec<u8>>,
        written: Vec<u8>,
        /// The error to give once `input` is used up, in place of end of file.
        then: Option<std::io::ErrorKind>,
    }

    fn canned(input: &str, then: Option<std::io::ErrorKind>) -> Canned {
        Canned {
            input: Cursor::new(input.as_bytes().to_vec()),
            written: Vec::new(),
            then,
        }
    }

    impl Read for Canned {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            match (self.input.read(buf)?, self.then) {
                (0, Some(kind)) => Err(kind.into()),
                (n, _) => Ok(n),
            }
        }
    }

    impl Write for Canned {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.written.write(buf)
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn handshake_then_command() {
        let (path, h) = server(vec![
            r#"{"return": {}}"#,
            r#"{"return": {"status": "running", "running": true}}"#,
        ]);
        let mut c = connect(&path);
        assert_eq!(
            c.execute("query-status", None).unwrap()["status"],
            "running"
        );
        drop(c);
        let got = h.join().unwrap();
        assert!(got[0].contains("qmp_capabilities") && got[1].contains("query-status"));
    }

    #[test]
    fn events_are_skipped() {
        let reply = "{\"event\": \"RESUME\", \"timestamp\": {}}\n{\"return\": {\"ok\": 1}}";
        let (path, _h) = server(vec![r#"{"return": {}}"#, reply]);
        let mut c = connect(&path);
        assert_eq!(c.execute("cont", None).unwrap()["ok"], 1);
    }

    #[test]
    fn error_reply_becomes_engine_error() {
        let (path, _h) = server(vec![
            r#"{"return": {}}"#,
            r#"{"error": {"class": "GenericError", "desc": "nope"}}"#,
        ]);
        let mut c = connect(&path);
        assert!(matches!(c.execute("x", None), Err(Error::Engine(d)) if d == "nope"));
    }

    #[test]
    fn closed_stream_is_an_error_not_a_hang() {
        let (path, _h) = server(vec![r#"{"return": {}}"#]); // then the server closes
        let mut c = connect(&path);
        let result = c.execute("query-status", None);
        assert!(
            matches!(&result, Err(Error::Engine(d)) if d == "QMP connection closed"),
            "{result:?}"
        );
    }

    const RESET: &str = r#"{"event": "SHUTDOWN", "data": {"guest": true, "reason": "guest-reset"}, "timestamp": {}}"#;
    const POWER_OFF: &str = r#"{"event": "SHUTDOWN", "data": {"guest": true, "reason": "guest-shutdown"}, "timestamp": {}}"#;

    #[test]
    fn the_shutdown_reason_is_read_after_qemu_ends() {
        let input = format!("{GREETING}\n{}\n{RESET}\n", r#"{"return": {}}"#);
        let mut c = QmpClient::handshake(canned(&input, None)).unwrap();
        assert_eq!(c.shutdown_reason().as_deref(), Some("guest-reset"));
        let input = format!("{GREETING}\n{}\n", r#"{"return": {}}"#);
        let mut c = QmpClient::handshake(canned(&input, None)).unwrap();
        assert_eq!(c.shutdown_reason(), None, "QEMU ended without saying why");
    }

    #[test]
    fn a_shutdown_event_passed_over_by_a_command_is_kept() {
        let input = format!(
            "{GREETING}\n{}\n{POWER_OFF}\n{}\n",
            r#"{"return": {}}"#, r#"{"return": {"ok": 1}}"#
        );
        let mut c = QmpClient::handshake(canned(&input, None)).unwrap();
        assert_eq!(c.execute("query-status", None).unwrap(), json!({"ok": 1}));
        assert_eq!(c.shutdown_reason().as_deref(), Some("guest-shutdown"));
    }

    #[test]
    fn ending_qemu_from_here_keeps_the_guest_reason() {
        let quit = r#"{"event": "SHUTDOWN", "data": {"guest": false, "reason": "host-qmp-quit"}}"#;
        let input = format!(
            "{GREETING}\n{}\n{POWER_OFF}\n{}\n{quit}\n",
            r#"{"return": {}}"#, r#"{"return": {}}"#
        );
        let mut c = QmpClient::handshake(canned(&input, None)).unwrap();
        c.execute("quit", None).unwrap();
        assert_eq!(c.shutdown_reason().as_deref(), Some("guest-shutdown"));
        let input = format!("{GREETING}\n{}\n{quit}\n", r#"{"return": {}}"#);
        let mut c = QmpClient::handshake(canned(&input, None)).unwrap();
        assert_eq!(c.shutdown_reason(), None, "the guest did not end itself");
    }

    #[test]
    fn requests_are_one_json_object_per_line() {
        let input = format!(
            "{GREETING}\n{}\n{}\n",
            r#"{"return": {}}"#, r#"{"return": {}}"#
        );
        let mut c = QmpClient::handshake(canned(&input, None)).unwrap();
        c.execute("screendump", Some(json!({"filename": "a.ppm"})))
            .unwrap();
        let written = String::from_utf8(c.into_inner().written).unwrap();
        let lines: Vec<serde_json::Value> = written
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(
            lines,
            [
                json!({"execute": "qmp_capabilities"}),
                json!({"execute": "screendump", "arguments": {"filename": "a.ppm"}}),
            ]
        );
    }

    #[test]
    fn a_stream_that_is_not_qmp_is_refused() {
        for input in ["{\"hello\": 1}\n", "SSH-2.0-something\n", ""] {
            assert!(
                matches!(
                    QmpClient::handshake(canned(input, None)),
                    Err(Error::Engine(_))
                ),
                "{input:?}"
            );
        }
    }

    /// A stream that gives one piece per read. `None` is a read that times
    /// out, the way a socket with a read timeout does.
    struct Stutter {
        pieces: std::collections::VecDeque<Option<&'static str>>,
        written: Vec<u8>,
    }

    fn stutter(pieces: &[Option<&'static str>]) -> Stutter {
        Stutter {
            pieces: pieces.iter().copied().collect(),
            written: Vec::new(),
        }
    }

    impl Read for Stutter {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            match self.pieces.pop_front() {
                Some(Some(text)) => {
                    buf[..text.len()].copy_from_slice(text.as_bytes());
                    Ok(text.len())
                }
                Some(None) => Err(std::io::ErrorKind::TimedOut.into()),
                None => Ok(0),
            }
        }
    }

    impl Write for Stutter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.written.write(buf)
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// QEMU greets once its machine is set up. On a busy PC that took longer
    /// than one read timeout, and an image build failed 20 s in.
    #[test]
    fn a_late_greeting_is_waited_for_and_read_whole() {
        let stream = stutter(&[
            None,
            Some(r#"{"QMP": {"vers"#),
            None,
            None,
            Some("ion\": {}, \"capabilities\": []}}\n"),
            Some("{\"return\": {}}\n"),
        ]);
        let mut asked = 0;
        let handshake = QmpClient::handshake_waiting(stream, &mut || {
            asked += 1;
            true
        });
        assert!(handshake.is_ok(), "{:?}", handshake.err());
        assert_eq!(asked, 3);
    }

    #[test]
    fn the_wait_for_a_greeting_ends_when_told() {
        let stream = stutter(&[None, None, None, None, Some(GREETING)]);
        let mut asked = 0;
        let handshake = QmpClient::handshake_waiting(stream, &mut || {
            asked += 1;
            asked < 3
        });
        assert!(matches!(handshake, Err(Error::Timeout(_))));
        assert_eq!(asked, 3);
    }

    #[test]
    fn no_answer_in_time_is_a_timeout() {
        let input = format!("{GREETING}\n{}\n", r#"{"return": {}}"#);
        for kind in [std::io::ErrorKind::TimedOut, std::io::ErrorKind::WouldBlock] {
            let mut c = QmpClient::handshake(canned(&input, Some(kind))).unwrap();
            assert!(matches!(
                c.execute("query-status", None),
                Err(Error::Timeout(_))
            ));
        }
    }

    /// Pause and resume against the real program. `PETRIBOX_TEST_ACCEL=tcg` runs
    /// it on a PC where the Windows hypervisor is not turned on.
    #[test]
    #[ignore = "needs QEMU"]
    fn real_qemu_pause_and_resume() {
        use crate::locate;
        use petribox_core::paths::DataPaths;
        use std::time::Instant;

        let accel = std::env::var("PETRIBOX_TEST_ACCEL").unwrap_or_else(|_| "whpx".into());
        let qemu = locate::find(&DataPaths::resolve(&|k| std::env::var(k).ok()).unwrap()).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("qmp.sock");
        let qmp = format!("unix:{},server=on,wait=off", socket.display());
        let mut child = petribox_core::os::quiet_command(&qemu.system())
            .args([
                "-nodefaults",
                "-machine",
                "q35",
                "-accel",
                &accel,
                "-display",
                "none",
                "-qmp",
                &qmp,
            ])
            .spawn()
            .unwrap();
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let stream = connect_retry(&socket, Duration::from_secs(15)).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut c = QmpClient::handshake(stream).unwrap();
            let status =
                |c: &mut QmpClient<_>| c.execute("query-status", None).unwrap()["status"].clone();
            assert_eq!(status(&mut c), "running");
            c.execute("stop", None).unwrap();
            assert_eq!(status(&mut c), "paused");
            c.execute("cont", None).unwrap();
            assert_eq!(status(&mut c), "running");
            c.execute("quit", None).unwrap();
        }));
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline && child.try_wait().unwrap().is_none() {
            thread::sleep(Duration::from_millis(50));
        }
        let exited = child.try_wait().unwrap().is_some();
        let _ = child.kill();
        let _ = child.wait();
        outcome.unwrap();
        assert!(exited, "QEMU did not exit within 5 s of `quit`");
    }
}
