//! The agent's loop after its hello: it answers the host's requests and
//! forwards what a running program prints. It holds no Linux code, so
//! the host's tests run the real loop.

use crate::receive::Receiver;
use crate::run::{self, Event, Running};
use petribox_proto::{
    ErrorCode, Frame, FrameReader, GuestMsg, GuestStats, HostMsg, ProcSample, check_relative,
    decode, encode, write_frame,
};
use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{Sender, channel};
use std::time::Duration;

/// The longest a program may run, whatever the host asks.
pub const MAX_RUN: Duration = Duration::from_secs(24 * 60 * 60);

/// What the loop needs from the machine it runs on.
pub struct Guest {
    /// The desktop user's home: programs run inside it.
    pub home: PathBuf,
    /// Where copies land.
    pub desktop: PathBuf,
    pub stats: Box<dyn FnMut() -> GuestStats>,
    pub proc_sample: Box<dyn FnMut(u32) -> ProcSample>,
}

/// What the loop waits for: a frame from the host, or something the
/// running program did.
enum Incoming {
    Frame(Result<Option<Frame>, String>),
    Run(Event),
}

fn error(code: ErrorCode, detail: impl Into<String>) -> GuestMsg {
    GuestMsg::Error {
        code,
        detail: detail.into(),
    }
}

/// Serves the host until it closes the port. Frames come from `from_host`;
/// answers go to `to_host`.
pub fn serve(
    from_host: impl Read + Send + 'static,
    mut to_host: impl Write,
    mut guest: Guest,
) -> io::Result<()> {
    let (incoming, events) = channel();
    let frames = incoming.clone();
    std::thread::spawn(move || {
        let mut reader = FrameReader::new(from_host);
        loop {
            let frame = reader.read_frame().map_err(|e| e.to_string());
            let last = !matches!(frame, Ok(Some(_)));
            if frames.send(Incoming::Frame(frame)).is_err() || last {
                return;
            }
        }
    });
    let mut receiver = Receiver::new(guest.desktop.clone());
    let mut running: Option<Running> = None;
    let stop = |running: &Option<Running>| {
        if let Some(run) = running {
            run.cancel.store(true, Ordering::SeqCst);
        }
    };
    for next in events {
        let answer = match next {
            Incoming::Run(Event::Out { err, text }) => Some(GuestMsg::Output { err, text }),
            Incoming::Run(Event::Exited {
                code,
                signal,
                timed_out,
            }) => {
                running = None;
                Some(GuestMsg::Exited {
                    code,
                    signal,
                    timed_out,
                })
            }
            // The host closed the port; the sandbox is going away.
            Incoming::Frame(Ok(None)) => break,
            Incoming::Frame(Err(error)) => {
                stop(&running);
                return Err(io::Error::other(error));
            }
            Incoming::Frame(Ok(Some(frame))) => {
                let msg = match &frame {
                    Frame::Msg(bytes) => decode::<HostMsg>(bytes).ok(),
                    Frame::Chunk(_) => None,
                };
                match msg {
                    Some(HostMsg::StatsRequest) => Some(GuestMsg::Stats((guest.stats)())),
                    Some(HostMsg::ProcStats { pid }) => {
                        Some(GuestMsg::Proc((guest.proc_sample)(pid)))
                    }
                    Some(HostMsg::RunCancel) => {
                        stop(&running);
                        None
                    }
                    Some(HostMsg::Run { .. }) if running.is_some() => {
                        Some(error(ErrorCode::Protocol, "a program is already running"))
                    }
                    Some(HostMsg::Run {
                        argv,
                        cwd,
                        timeout_s,
                    }) => match start(&guest.home, &argv, cwd.as_deref(), timeout_s, &incoming) {
                        Ok(run) => {
                            let pid = run.pid;
                            running = Some(run);
                            Some(GuestMsg::RunStarted { pid })
                        }
                        Err(answer) => Some(answer),
                    },
                    _ => receiver.handle(frame),
                }
            }
        };
        if let Some(answer) = answer
            && let Err(e) = write_frame(&mut to_host, &Frame::Msg(encode(&answer)))
        {
            stop(&running);
            return Err(e);
        }
    }
    stop(&running);
    Ok(())
}

/// Starts a program for the host. `cwd` must stay inside `home`.
fn start(
    home: &std::path::Path,
    argv: &[String],
    cwd: Option<&str>,
    timeout_s: u32,
    incoming: &Sender<Incoming>,
) -> Result<Running, GuestMsg> {
    let dir = match cwd {
        None => home.to_path_buf(),
        Some(rel) => match check_relative(rel) {
            Ok(parts) => parts.iter().fold(home.to_path_buf(), |d, p| d.join(p)),
            Err(e) => return Err(error(ErrorCode::BadPath, e.to_string())),
        },
    };
    let timeout = Duration::from_secs(timeout_s.into()).min(MAX_RUN);
    let (tx, rx) = channel();
    let forward = incoming.clone();
    std::thread::spawn(move || {
        for event in rx {
            if forward.send(Incoming::Run(event)).is_err() {
                return;
            }
        }
    });
    run::start(argv, &dir, timeout, tx).map_err(|e| {
        let code = match e.kind() {
            std::io::ErrorKind::NotFound => ErrorCode::NotFound,
            _ => ErrorCode::Io,
        };
        error(code, e.to_string())
    })
}
