//! The Petribox guest agent. It runs as the desktop user, talks to the
//! host over the virtio serial port, receives copies onto the Desktop,
//! runs programs the host asks for, sends files the host asks for and
//! reports CPU and memory use. It only answers; it never asks the host for
//! anything.
#![forbid(unsafe_code)]
// On Windows the sign-in task starts the agent directly, so it must not
// open a console window on the desktop.
#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(target_os = "linux")]
fn main() {
    if let Err(error) = linux::run() {
        eprintln!("petribox-agent: {error}");
        std::process::exit(1);
    }
}

/// Runs for as long as Windows does. The agent stops when its port is not
/// there yet early in the sign-in, or when the link breaks, and then starts
/// again. Each stop is noted on the first serial port, which the host keeps
/// in the sandbox's serial.log.
#[cfg(windows)]
fn main() {
    // There is no console to print a panic to.
    std::panic::set_hook(Box::new(|info| {
        windows::note(&format!("PETRI-AGENT panic: {info}"));
    }));
    let mut stops: u32 = 0;
    loop {
        let began = std::time::Instant::now();
        // A panic ends only this round, not the loop.
        let why = match std::panic::catch_unwind(windows::run) {
            Ok(Ok(())) => "the link ended".to_string(),
            Ok(Err(error)) => error.to_string(),
            Err(_) => "it panicked".to_string(),
        };
        windows::note(&format!("PETRI-AGENT stopped: {why}"));
        // A round that ran for a while was not a fault that repeats.
        stops = if began.elapsed() > std::time::Duration::from_secs(60) {
            0
        } else {
            stops.saturating_add(1)
        };
        std::thread::sleep(petribox_agent::restart_pause(stops));
    }
}

#[cfg(not(any(target_os = "linux", windows)))]
fn main() {}

#[cfg(windows)]
mod windows {
    use petribox_agent::serve::{Guest, serve};
    use petribox_agent::{stats, win};
    use petribox_proto::{
        AgentFacts, Frame, GuestMsg, GuestStats, MAGIC_LINE, ProcSample, VERSION, encode,
        write_frame,
    };
    use std::io::{self, Write};
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};

    /// The virtio serial port named `petribox.agent`, as the vioserial
    /// driver shows it.
    const PORT: &str = r"\\.\Global\petribox.agent";

    struct CancelOnEnd(win::Port);

    impl Drop for CancelOnEnd {
        fn drop(&mut self) {
            self.0.cancel_io();
        }
    }

    /// Writes one line to the first serial port, if it can.
    pub fn note(line: &str) {
        if let Ok(mut port) = std::fs::OpenOptions::new().write(true).open(r"\\.\COM1") {
            let _ = writeln!(port, "{line}\r");
        }
    }

    fn home() -> PathBuf {
        std::env::var_os("USERPROFILE")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Users\tester"))
    }

    fn desktop() -> PathBuf {
        let desktop = home().join("Desktop");
        let _ = std::fs::create_dir_all(&desktop);
        desktop
    }

    fn sample(desktop: &Path) -> GuestStats {
        let before = win::system_times();
        std::thread::sleep(Duration::from_millis(200));
        let cpu_percent = match (before, win::system_times()) {
            (Some(a), Some(b)) => stats::windows_cpu_percent(a, b),
            _ => 0.0,
        };
        let (mem_used_kb, mem_total_kb) = win::memory_kb();
        GuestStats {
            cpu_percent,
            mem_used_kb,
            mem_total_kb,
            disk_free_kb: win::disk_free_kb(desktop),
        }
    }

    /// One reading of process `pid`, over 200 ms.
    fn proc_sample(pid: u32) -> ProcSample {
        let began = Instant::now();
        let before = win::process_use(pid);
        std::thread::sleep(Duration::from_millis(200));
        match (before, win::process_use(pid)) {
            (Some((b, _)), Some((a, rss_kb))) => ProcSample {
                pid,
                alive: true,
                cpu_percent: stats::windows_proc_cpu_percent(b, a, began.elapsed().as_secs_f32()),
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

    pub fn run() -> io::Result<()> {
        // The port opens once; reading and writing share it (see win::Port).
        let mut port = win::Port::open(PORT)?;
        // However this round ends, even by a panic, no read is left
        // waiting: it would keep the port open and the next round could
        // not open it.
        let _cancel = CancelOnEnd(port.try_clone());
        let reader = port.try_clone();
        let desktop = desktop();
        port.write_all(format!("{MAGIC_LINE}\n").as_bytes())?;
        let (used_kb, mem_kb) = win::memory_kb();
        let facts = AgentFacts {
            cpus: std::thread::available_parallelism().map_or(1, |n| n.get() as u32),
            mem_kb,
            used_kb,
            // Petribox gives a Windows guest one network card.
            nics: 1,
            cpu_name: win::cpu_name(),
        };
        let hello = GuestMsg::Hello {
            version: VERSION,
            facts,
        };
        write_frame(&mut port, &Frame::Msg(encode(&hello)))?;
        let for_stats = desktop.clone();
        let guest = Guest {
            home: home(),
            desktop,
            stats: Box::new(move || sample(&for_stats)),
            proc_sample: Box::new(proc_sample),
        };
        serve(reader, port, guest)
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use petribox_agent::serve::{Guest, serve};
    use petribox_agent::{facts, stats};
    use petribox_proto::{
        Frame, GuestMsg, GuestStats, MAGIC_LINE, ProcSample, VERSION, encode, write_frame,
    };
    use std::fs::{self, OpenOptions};
    use std::io::{self, Write};
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};

    const PORT: &str = "/dev/virtio-ports/petribox.agent";

    fn read(path: impl AsRef<Path>) -> String {
        fs::read_to_string(path).unwrap_or_default()
    }

    fn home() -> PathBuf {
        std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/home/tester"))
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

    fn sample(desktop: &Path) -> GuestStats {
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

    /// One reading of process `pid`, over 200 ms.
    fn proc_sample(pid: u32) -> ProcSample {
        let dir = Path::new("/proc").join(pid.to_string());
        let ticks = || stats::proc_cpu_ticks(&read(dir.join("stat")));
        let began = Instant::now();
        let before = ticks();
        std::thread::sleep(Duration::from_millis(200));
        let after = ticks();
        let rss = stats::proc_rss_kb(&read(dir.join("status")));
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
        let hello = GuestMsg::Hello {
            version: VERSION,
            facts,
        };
        write_frame(&mut port, &Frame::Msg(encode(&hello)))?;
        let for_stats = desktop.clone();
        let guest = Guest {
            home: home(),
            desktop,
            stats: Box::new(move || sample(&for_stats)),
            proc_sample: Box::new(proc_sample),
        };
        serve(port.try_clone()?, port, guest)
    }
}
