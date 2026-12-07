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
    use petribox_agent::{facts, receive::Receiver, stats};
    use petribox_proto::{
        Frame, FrameReader, GuestMsg, GuestStats, HostMsg, MAGIC_LINE, VERSION, decode, encode,
        write_frame,
    };
    use std::fs::{self, OpenOptions};
    use std::io::{self, Write};
    use std::path::PathBuf;
    use std::time::Duration;

    const PORT: &str = "/dev/virtio-ports/petribox.agent";

    fn read(path: &str) -> String {
        fs::read_to_string(path).unwrap_or_default()
    }

    fn desktop() -> PathBuf {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/home/tester"));
        let desktop = home.join("Desktop");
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
        let mut receiver = Receiver::new(desktop.clone());
        loop {
            let frame = match reader.read_frame() {
                Ok(Some(frame)) => frame,
                // The host closed the port; the sandbox is going away.
                Ok(None) => return Ok(()),
                Err(error) => return Err(io::Error::other(error.to_string())),
            };
            let answer = match &frame {
                Frame::Msg(bytes)
                    if matches!(decode::<HostMsg>(bytes), Ok(HostMsg::StatsRequest)) =>
                {
                    Some(GuestMsg::Stats(sample(&desktop)))
                }
                _ => receiver.handle(frame),
            };
            if let Some(answer) = answer {
                send(&mut port, &answer)?;
            }
        }
    }
}
