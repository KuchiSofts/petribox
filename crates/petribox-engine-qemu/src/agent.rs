//! The host's side of the guest agent: stats and copies over the virtio
//! serial port, after the agent's hello. Everything the guest answers is
//! untrusted and checked before use.
use petribox_core::dropplan::{CopyReport, DropPlan, ItemKind};
use petribox_core::engine::AgentHandle;
use petribox_core::{Error, Result};
use petribox_proto::{
    ErrorCode, Frame, GuestMsg, GuestStats, HostMsg, decode, encode, take_frame, write_frame,
};
use sha2::{Digest, Sha256};
use std::io::{self, Read, Write};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// File data goes in frames of this size.
pub const CHUNK: usize = 256 * 1024;
/// How long the agent may take to answer one message. Writing a file to
/// the guest's disk can take a moment, so this is generous.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(30);

struct Link<S> {
    stream: S,
    /// Bytes read from the port that are not a whole frame yet.
    buffer: Vec<u8>,
}

/// The agent of one running sandbox. Calls take turns; while a copy holds
/// the port, `stats` returns the last reading, or "busy" before the first
/// one, instead of waiting for the copy.
pub struct AgentLink<S> {
    link: Mutex<Link<S>>,
    last_stats: Mutex<Option<GuestStats>>,
}

impl<S: Read + Write + Send> AgentLink<S> {
    /// `stream` must have a short read timeout. `buffer` holds bytes the
    /// hello reader had already taken off the port.
    pub fn new(stream: S, buffer: Vec<u8>) -> Self {
        AgentLink {
            link: Mutex::new(Link { stream, buffer }),
            last_stats: Mutex::new(None),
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
        write_frame(&mut self.stream, &Frame::Msg(encode(msg))).map_err(port_error)
    }

    fn send_chunk(&mut self, data: &[u8]) -> Result<()> {
        write_frame(&mut self.stream, &Frame::Chunk(data.to_vec())).map_err(port_error)
    }

    /// The agent's next message. File data from the guest is never
    /// expected and is dropped.
    fn recv(&mut self, timeout: Duration) -> Result<GuestMsg> {
        let deadline = Instant::now() + timeout;
        let mut chunk = [0u8; 64 * 1024];
        loop {
            match take_frame(&mut self.buffer).map_err(|e| bad_answer(&e.to_string()))? {
                Some(Frame::Msg(bytes)) => {
                    return decode::<GuestMsg>(&bytes).map_err(|e| bad_answer(&e.to_string()));
                }
                Some(Frame::Chunk(_)) => continue,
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

/// A name the guest picked is shown on the host, so it must be one plain
/// file name with no control or text-direction characters.
fn is_plain_name(name: &str) -> bool {
    let direction = |c: char| matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
    petribox_proto::path::check_relative(name).is_ok_and(|parts| parts.len() == 1)
        && !name.chars().any(|c| c.is_control() || direction(c))
}

impl<S: Read + Write + Send> AgentHandle for AgentLink<S> {
    fn stats(&self) -> Result<GuestStats> {
        let mut link = match self.link.try_lock() {
            Ok(guard) => guard,
            Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => {
                // A copy holds the port. Never wait for it: that is how
                // waiting threads would pile up.
                let last = *self.last_stats.lock().unwrap_or_else(|e| e.into_inner());
                return last.ok_or_else(|| Error::Busy("the sandbox's agent".into()));
            }
        };
        link.send(&HostMsg::StatsRequest)?;
        match link.recv(ANSWER_TIMEOUT)? {
            GuestMsg::Stats(stats) => {
                *self.last_stats.lock().unwrap_or_else(|e| e.into_inner()) = Some(stats);
                Ok(stats)
            }
            other => Err(refusal(other)),
        }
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
    use petribox_core::os::{UnixListener, UnixStream};
    use petribox_proto::FrameReader;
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
