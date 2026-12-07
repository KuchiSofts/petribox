//! The small part of the core that differs per host operating system.

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::*;

#[cfg(not(windows))]
mod other;
#[cfg(not(windows))]
pub use other::*;

use crate::{Error, Result};
use std::path::Path;
use std::thread::sleep;
use std::time::{Duration, Instant};

const CONNECT_RETRY_INTERVAL: Duration = Duration::from_millis(50);

/// The number of logical CPUs this process may use, at least 1.
pub fn host_cpus() -> u32 {
    std::thread::available_parallelism().map_or(1, |n| n.get() as u32)
}

/// A page the app may hand to the browser: https only, and nothing a shell
/// could read as more than one address.
pub fn is_web_page(url: &str) -> bool {
    const MAX: usize = 2048;
    let Some(rest) = url.strip_prefix("https://") else {
        return false;
    };
    !rest.is_empty()
        && url.len() <= MAX
        && url
            .chars()
            .all(|c| c.is_ascii_graphic() && !matches!(c, '"' | '\\' | '<' | '>' | '`' | '^' | '|'))
}

/// Connects to a Unix socket that another process is about to open, trying
/// again until it accepts or `timeout` has passed.
pub fn connect_retry(path: &Path, timeout: Duration) -> Result<UnixStream> {
    let deadline = Instant::now() + timeout;
    loop {
        match UnixStream::connect(path) {
            Ok(stream) => return Ok(stream),
            Err(_) if Instant::now() < deadline => sleep(CONNECT_RETRY_INTERVAL),
            Err(_) => return Err(Error::Timeout("connecting to a control socket".into())),
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_plain_https_pages_open() {
        use super::is_web_page;
        assert!(is_web_page(
            "https://github.com/KuchiSofts/petribox/issues/4"
        ));
        for bad in [
            "http://github.com/x",
            "file:///C:/Windows/System32/calc.exe",
            r"C:\Windows\notepad.exe",
            "https://github.com/x y",
            "https://github.com/x\"y",
            r"https://github.com/\x",
            "https://github.com/x\n",
            "https://",
            "",
        ] {
            assert!(!is_web_page(bad), "{bad:?}");
        }
        assert!(!is_web_page(&format!(
            "https://github.com/{}",
            "a".repeat(3000)
        )));
    }

    use super::*;
    use crate::Error;
    use std::thread::{self, sleep};
    use std::time::{Duration, Instant};

    #[test]
    fn connect_retry_waits_for_a_late_listener() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.sock");
        let late = path.clone();
        let server = thread::spawn(move || {
            sleep(Duration::from_millis(200));
            let listener = UnixListener::bind(&late).unwrap();
            listener.accept().unwrap();
        });
        assert!(connect_retry(&path, Duration::from_secs(2)).is_ok());
        server.join().unwrap();
    }

    #[test]
    fn connect_retry_gives_up() {
        let dir = tempfile::tempdir().unwrap();
        let started = Instant::now();
        let result = connect_retry(&dir.path().join("none.sock"), Duration::from_millis(300));
        assert!(matches!(result, Err(Error::Timeout(_))));
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn host_has_at_least_one_cpu() {
        assert!(host_cpus() >= 1);
    }
}
