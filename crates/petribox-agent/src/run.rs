//! Runs one program for the host: its output comes back as events while it
//! runs, then how it ended. Nothing here talks to the port; the agent loop
//! forwards the events.

use std::io::{self, Read};
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// How often the waiter looks at the program.
const POLL: Duration = Duration::from_millis(20);
/// How long output may keep coming after the program ended, from something
/// it started that still holds its output open.
const DRAIN: Duration = Duration::from_secs(1);

/// What a running program did.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// Some of its output; `err` for its error output.
    Out { err: bool, text: String },
    /// It ended. Always the last event of a run.
    Exited {
        code: Option<i32>,
        signal: Option<i32>,
        timed_out: bool,
    },
}

/// The largest piece of output one event carries.
pub const OUT_CHUNK: usize = 16 * 1024;

/// A program that is running. Dropping it does not end the program; set
/// `cancel` for that.
pub struct Running {
    pub pid: u32,
    pub cancel: Arc<AtomicBool>,
}

/// Starts `argv` in `cwd` with no input. Events go to `events`, ending with
/// one `Exited`. The program and everything it starts is ended once
/// `timeout` has passed or `cancel` is set.
pub fn start(
    argv: &[String],
    cwd: &Path,
    timeout: Duration,
    events: Sender<Event>,
) -> io::Result<Running> {
    let (program, args) = argv
        .split_first()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no program to run"))?;
    let mut command = Command::new(program);
    command
        .args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    own_group(&mut command);
    let mut child = command.spawn()?;
    let group = Group::around(&child);
    let pid = child.id();
    let readers = [
        child
            .stdout
            .take()
            .map(|o| reader(o, false, events.clone())),
        child.stderr.take().map(|e| reader(e, true, events.clone())),
    ];
    let cancel = Arc::new(AtomicBool::new(false));
    let flag = cancel.clone();
    thread::spawn(move || {
        let end = wait(&mut child, &group, timeout, &flag);
        // Output the program wrote before it ended comes first.
        let deadline = Instant::now() + DRAIN;
        for handle in readers.iter().flatten() {
            while !handle.is_finished() && Instant::now() < deadline {
                thread::sleep(POLL);
            }
        }
        if readers.iter().flatten().any(|h| !h.is_finished()) {
            // Something it started still holds the output: end it too.
            end_group(&mut child, &group);
        }
        for handle in readers.into_iter().flatten() {
            if handle.is_finished() {
                let _ = handle.join();
            }
        }
        let _ = events.send(end);
    });
    Ok(Running { pid, cancel })
}

/// Sends what `from` gives as `Out` events until it closes.
fn reader(
    mut from: impl Read + Send + 'static,
    err: bool,
    events: Sender<Event>,
) -> JoinHandle<()> {
    thread::spawn(move || {
        let mut buf = vec![0u8; OUT_CHUNK];
        let mut pending = Vec::new();
        loop {
            match from.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let text = take_text(&mut pending, &buf[..n]);
                    if !text.is_empty() && events.send(Event::Out { err, text }).is_err() {
                        return;
                    }
                }
            }
        }
        if !pending.is_empty() {
            let text = String::from_utf8_lossy(&pending).into_owned();
            let _ = events.send(Event::Out { err, text });
        }
    })
}

/// Waits for the program to end, ending it at `timeout` or on `cancel`.
fn wait(child: &mut Child, group: &Group, timeout: Duration, cancel: &AtomicBool) -> Event {
    let deadline = Instant::now() + timeout;
    let mut timed_out = false;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return ended(status, timed_out),
            Ok(None) => {}
            Err(_) => break,
        }
        let late = Instant::now() >= deadline;
        if (late || cancel.load(Ordering::SeqCst)) && !timed_out {
            timed_out = late;
            end_group(child, group);
            if !late {
                // Cancelled: the status below says how it ended.
                let status = child.wait();
                return status.map_or(gone(), |s| ended(s, false));
            }
        }
        thread::sleep(POLL);
    }
    gone()
}

fn gone() -> Event {
    Event::Exited {
        code: None,
        signal: None,
        timed_out: false,
    }
}

fn ended(status: ExitStatus, timed_out: bool) -> Event {
    #[cfg(unix)]
    let signal = std::os::unix::process::ExitStatusExt::signal(&status);
    #[cfg(not(unix))]
    let signal = None;
    Event::Exited {
        code: status.code(),
        signal,
        timed_out,
    }
}

/// The program leads its own process group, so ending it ends everything
/// it started.
fn own_group(command: &mut Command) {
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(command, 0);
    // The agent has no console of its own on Windows. A console program
    // it runs gets a hidden one instead of a new window on the desktop.
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(any(unix, windows)))]
    let _ = command;
}

/// What it takes to end everything a program started: on Linux its process
/// group (its pid), on Windows a job object.
struct Group {
    #[cfg(windows)]
    job: Option<crate::win::Job>,
}

impl Group {
    fn around(child: &Child) -> Group {
        #[cfg(not(windows))]
        let _ = child;
        Group {
            #[cfg(windows)]
            job: crate::win::Job::around(child),
        }
    }
}

fn end_group(child: &mut Child, group: &Group) {
    #[cfg(target_os = "linux")]
    if let Some(pid) = rustix::process::Pid::from_raw(child.id() as i32) {
        let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::KILL);
    }
    #[cfg(windows)]
    if let Some(job) = &group.job {
        job.end();
    }
    #[cfg(not(windows))]
    let _ = group;
    let _ = child.kill();
}

/// Splits `bytes` into text that is whole UTF-8 and the start of a
/// character that is cut off at the end, kept for the next read. Invalid
/// bytes are replaced.
pub fn take_text(pending: &mut Vec<u8>, bytes: &[u8]) -> String {
    pending.extend_from_slice(bytes);
    let mut text = String::new();
    let mut rest: &[u8] = pending;
    loop {
        match std::str::from_utf8(rest) {
            Ok(whole) => {
                text.push_str(whole);
                rest = &[];
                break;
            }
            Err(e) => {
                let (good, after) = rest.split_at(e.valid_up_to());
                text.push_str(std::str::from_utf8(good).unwrap_or_default());
                match e.error_len() {
                    Some(bad) => {
                        text.push('\u{fffd}');
                        rest = &after[bad..];
                    }
                    // Cut off at the end: keep it for the next read.
                    None => {
                        rest = after;
                        break;
                    }
                }
            }
        }
    }
    *pending = rest.to_vec();
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::Ordering;
    use std::sync::mpsc::{Receiver, channel};
    use std::thread;
    use std::time::Instant;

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

    /// Everything a run sent, output joined per stream, and how it ended.
    fn collect(rx: Receiver<Event>) -> (String, String, Event) {
        let (mut out, mut err) = (String::new(), String::new());
        for event in rx.iter() {
            match event {
                Event::Out { err: false, text } => out.push_str(&text),
                Event::Out { err: true, text } => err.push_str(&text),
                end @ Event::Exited { .. } => return (out, err, end),
            }
        }
        panic!("the run ended without an Exited event");
    }

    #[test]
    fn output_and_exit_code_come_back() {
        let (tx, rx) = channel();
        let dir = tempfile::tempdir().unwrap();
        let script = if cfg!(windows) {
            "echo hello& echo oops 1>&2& exit 3"
        } else {
            "echo hello; echo oops 1>&2; exit 3"
        };
        let running = start(&shell(script), dir.path(), Duration::from_secs(20), tx).unwrap();
        assert!(running.pid > 0);
        let (out, err, end) = collect(rx);
        assert_eq!(out.trim(), "hello");
        assert_eq!(err.trim(), "oops");
        assert_eq!(
            end,
            Event::Exited {
                code: Some(3),
                signal: None,
                timed_out: false
            }
        );
    }

    #[test]
    fn it_runs_in_the_given_folder() {
        let (tx, rx) = channel();
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("marker.txt"), "here").unwrap();
        let list = if cfg!(windows) { "dir /b" } else { "ls" };
        start(&shell(list), dir.path(), Duration::from_secs(20), tx).unwrap();
        let (out, _, _) = collect(rx);
        assert!(out.contains("marker.txt"), "{out}");
    }

    #[test]
    fn a_program_past_its_time_limit_is_ended() {
        let (tx, rx) = channel();
        let dir = tempfile::tempdir().unwrap();
        let began = Instant::now();
        start(&sleeper(), dir.path(), Duration::from_millis(500), tx).unwrap();
        let (_, _, end) = collect(rx);
        assert!(
            matches!(
                end,
                Event::Exited {
                    timed_out: true,
                    ..
                }
            ),
            "{end:?}"
        );
        assert!(
            began.elapsed() < Duration::from_secs(5),
            "{:?}",
            began.elapsed()
        );
    }

    /// A program that started another one which outlives it: when the time
    /// limit ends the run, the one it started ends too. That one holds
    /// `held.txt` open, so the file can be deleted only once it is gone.
    #[test]
    fn what_a_program_started_ends_with_it() {
        let (tx, rx) = channel();
        let dir = tempfile::tempdir().unwrap();
        let script = if cfg!(windows) {
            "start /b ping -n 60 127.0.0.1 > held.txt & ping -n 60 127.0.0.1 > nul"
        } else {
            "sh -c 'sleep 60 > held.txt' & sleep 60"
        };
        start(&shell(script), dir.path(), Duration::from_secs(3), tx).unwrap();
        let held = dir.path().join("held.txt");
        let began = (0..50).any(|_| {
            thread::sleep(Duration::from_millis(50));
            held.exists()
        });
        assert!(began, "the started program never ran");
        let (_, _, end) = collect(rx);
        assert!(
            matches!(
                end,
                Event::Exited {
                    timed_out: true,
                    ..
                }
            ),
            "{end:?}"
        );
        let gone = (0..50).any(|_| {
            if std::fs::remove_file(&held).is_ok() {
                return true;
            }
            thread::sleep(Duration::from_millis(100));
            false
        });
        assert!(gone, "the program it started still runs");
        if cfg!(not(windows)) {
            // On Linux the file can be deleted while open; check no sleeper
            // is left in its folder instead.
            let out = std::process::Command::new("pgrep")
                .args(["-f", "sleep 60"])
                .output();
            if let Ok(out) = out {
                assert!(out.stdout.is_empty(), "a sleeper is left");
            }
        }
    }

    #[test]
    fn a_cancelled_program_is_ended() {
        let (tx, rx) = channel();
        let dir = tempfile::tempdir().unwrap();
        let running = start(&sleeper(), dir.path(), Duration::from_secs(60), tx).unwrap();
        std::thread::sleep(Duration::from_millis(300));
        running.cancel.store(true, Ordering::SeqCst);
        let began = Instant::now();
        let (_, _, end) = collect(rx);
        assert!(
            matches!(
                end,
                Event::Exited {
                    timed_out: false,
                    ..
                }
            ),
            "{end:?}"
        );
        assert!(began.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn a_program_that_does_not_exist_fails_to_start() {
        let (tx, _rx) = channel();
        let dir = tempfile::tempdir().unwrap();
        let argv = vec!["petribox-no-such-program-xyz".to_string()];
        assert!(start(&argv, dir.path(), Duration::from_secs(5), tx).is_err());
        let (tx, _rx) = channel();
        assert!(start(&[], dir.path(), Duration::from_secs(5), tx).is_err());
    }

    #[test]
    fn text_split_inside_a_character_is_kept_whole() {
        let mut pending = Vec::new();
        let word = "שלום".as_bytes();
        let first = take_text(&mut pending, &word[..3]);
        let rest = take_text(&mut pending, &word[3..]);
        assert_eq!(format!("{first}{rest}"), "שלום");
        assert!(pending.is_empty());
        assert_eq!(take_text(&mut pending, b"a\xffb"), "a\u{fffd}b");
    }
}
