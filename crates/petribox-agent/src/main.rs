//! The Petribox guest agent. It runs as the desktop user, talks to the
//! host over the virtio serial port, receives copies onto the Desktop and
//! reports CPU and memory use. It never reads or sends a guest file to
//! the host, and the host has no message that could ask for one.
#![forbid(unsafe_code)]

#[cfg(target_os = "linux")]
fn main() {
    if let Err(error) = linux::run() {
        eprintln!("petribox-agent: {error}");
        std::process::exit(1);
    }
}

#[cfg(not(target_os = "linux"))]
fn main() {}

#[cfg(target_os = "linux")]
mod linux {
    use petribox_agent::run::{self, Event, Running};
    use petribox_agent::{facts, receive::Receiver, stats};
    use petribox_proto::{
        ErrorCode, Frame, FrameReader, GuestMsg, GuestStats, HostMsg, MAGIC_LINE, ProcSample,
        VERSION, check_relative, decode, encode, write_frame,
    };
    use std::fs::{self, OpenOptions};
    use std::io::{self, Write};
    use std::path::{Path, PathBuf};
    use std::sync::atomic::Ordering;
    use std::sync::mpsc::{Sender, channel};
    use std::time::{Duration, Instant};

    /// The longest a program may run, whatever the host asks.
    const MAX_RUN: Duration = Duration::from_secs(24 * 60 * 60);

    /// What the loop waits for: a frame from the host, or something the
    /// running program did.
    enum Incoming {
        Frame(Result<Option<Frame>, String>),
        Run(Event),
    }

    fn home() -> PathBuf {
        std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/home/tester"))
    }

    fn error(code: ErrorCode, detail: impl Into<String>) -> GuestMsg {
        GuestMsg::Error {
            code,
            detail: detail.into(),
        }
    }

    /// Starts a program for the host. `cwd` must stay inside the home folder.
    fn start_run(
        argv: &[String],
        cwd: Option<&str>,
        timeout_s: u32,
        incoming: &Sender<Incoming>,
    ) -> Result<Running, GuestMsg> {
        let home = home();
        let dir = match cwd {
            None => home,
            Some(rel) => match check_relative(rel) {
                Ok(parts) => parts.iter().fold(home, |d, p| d.join(p)),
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
        run::start(argv, &dir, timeout, tx).map_err(|e| error(ErrorCode::Io, e.to_string()))
    }

    /// One reading of process `pid`, over 200 ms.
    fn proc_sample(pid: u32) -> ProcSample {
        let dir = Path::new("/proc").join(pid.to_string());
        let ticks = || stats::proc_cpu_ticks(&read_path(&dir.join("stat")));
        let began = Instant::now();
        let before = ticks();
        std::thread::sleep(Duration::from_millis(200));
        let after = ticks();
        let rss = stats::proc_rss_kb(&read_path(&dir.join("status")));
        match (before, after, rss) {
            (Some(b), Some(a), Some(rss_kb)) => ProcSample {
                pid,
                alive: true,
                cpu_percent: stats::proc_cpu_percent(b, a, began.elapsed().as_secs_f32()),
                rss_kb,
            },
            _ => ProcSample {
                pid,
                alive: false,
                cpu_percent: 0.0,
                rss_kb: 0,
            },
        }
    }

    fn read_path(path: &Path) -> String {
        fs::read_to_string(path).unwrap_or_default()
    }

    const PORT: &str = "/dev/virtio-ports/petribox.agent";

    fn read(path: &str) -> String {
        fs::read_to_string(path).unwrap_or_default()
    }

    fn desktop() -> PathBuf {
        let desktop = home().join("Desktop");
        let _ = fs::create_dir_all(&desktop);
        desktop
    }

    fn nics() -> u32 {
        fs::read_dir("/sys/class/net")
            .map(|d| {
                d.filter_map(Result::ok)
                    .filter(|e| e.file_name() != "lo")
                    .count() as u32
            })
            .unwrap_or(0)
    }

    fn sample(desktop: &PathBuf) -> GuestStats {
        let before = read("/proc/stat");
        std::thread::sleep(Duration::from_millis(200));
        let cpu_percent = stats::parse_cpu(&before, &read("/proc/stat"));
        let (mem_used_kb, mem_total_kb) = stats::parse_meminfo(&read("/proc/meminfo"));
        let disk_free_kb = rustix::fs::statvfs(desktop)
            .map(|s| s.f_bavail.saturating_mul(s.f_frsize) / 1024)
            .unwrap_or(0);
        GuestStats {
            cpu_percent,
            mem_used_kb,
            mem_total_kb,
            disk_free_kb,
        }
    }

    fn send(port: &mut fs::File, msg: &GuestMsg) -> io::Result<()> {
        write_frame(port, &Frame::Msg(encode(msg)))
    }

    /// The port can come up as a terminal, which turns a line end into a
    /// carriage return and line end, and reads bytes such as 0x03 and 0x04
    /// as control keys. The protocol is binary, so a terminal is switched to
    /// raw mode.
    fn raw_mode(port: &fs::File) -> io::Result<()> {
        use rustix::termios::{OptionalActions, tcgetattr, tcsetattr};
        let Ok(mut settings) = tcgetattr(port) else {
            return Ok(()); // not a terminal: nothing to change
        };
        settings.make_raw();
        tcsetattr(port, OptionalActions::Now, &settings).map_err(io::Error::from)
    }

    pub fn run() -> io::Result<()> {
        let mut port = OpenOptions::new().read(true).write(true).open(PORT)?;
        raw_mode(&port)?;
        let desktop = desktop();
        port.write_all(format!("{MAGIC_LINE}\n").as_bytes())?;
        let facts = facts::from_proc(&read("/proc/cpuinfo"), &read("/proc/meminfo"), nics());
        send(
            &mut port,
            &GuestMsg::Hello {
                version: VERSION,
                facts,
            },
        )?;
        let mut reader = FrameReader::new(port.try_clone()?);
        let (incoming, events) = channel();
        let from_host = incoming.clone();
        std::thread::spawn(move || {
            loop {
                let frame = reader.read_frame().map_err(|e| e.to_string());
                let last = !matches!(frame, Ok(Some(_)));
                if from_host.send(Incoming::Frame(frame)).is_err() || last {
                    return;
                }
            }
        });
        let mut receiver = Receiver::new(desktop.clone());
        let mut running: Option<Running> = None;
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
                    if let Some(run) = &running {
                        run.cancel.store(true, Ordering::SeqCst);
                    }
                    return Err(io::Error::other(error));
                }
                Incoming::Frame(Ok(Some(frame))) => match &frame {
                    Frame::Msg(bytes) => match decode::<HostMsg>(bytes) {
                        Ok(HostMsg::StatsRequest) => Some(GuestMsg::Stats(sample(&desktop))),
                        Ok(HostMsg::ProcStats { pid }) => Some(GuestMsg::Proc(proc_sample(pid))),
                        Ok(HostMsg::RunCancel) => {
                            if let Some(run) = &running {
                                run.cancel.store(true, Ordering::SeqCst);
                            }
                            None
                        }
                        Ok(HostMsg::Run { .. }) if running.is_some() => {
                            Some(error(ErrorCode::Protocol, "a program is already running"))
                        }
                        Ok(HostMsg::Run {
                            argv,
                            cwd,
                            timeout_s,
                        }) => match start_run(&argv, cwd.as_deref(), timeout_s, &incoming) {
                            Ok(run) => {
                                let pid = run.pid;
                                running = Some(run);
                                Some(GuestMsg::RunStarted { pid })
                            }
                            Err(answer) => Some(answer),
                        },
                        _ => receiver.handle(frame),
                    },
                    _ => receiver.handle(frame),
                },
            };
            if let Some(answer) = answer {
                send(&mut port, &answer)?;
            }
        }
        if let Some(run) = &running {
            run.cancel.store(true, Ordering::SeqCst);
        }
        Ok(())
    }
}
