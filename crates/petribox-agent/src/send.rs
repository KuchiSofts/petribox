//! Sends a file or folder from the desktop user's home to the host, for
//! `petri copy-out`. Links are never followed and special files (pipes,
//! devices, sockets) are skipped, so only what is really in the folder
//! leaves the guest.

use petribox_proto::{ErrorCode, GuestMsg, check_relative};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

/// The most file data in one `Chunk` frame.
pub const CHUNK: usize = 64 * 1024;

/// What the sender hands the serve loop to write to the host.
#[derive(Debug, PartialEq)]
pub enum Sent {
    Msg(GuestMsg),
    Chunk(Vec<u8>),
}

/// Why a send ended early.
enum Stop {
    /// The host is gone; nothing more can be sent.
    Gone,
    Failed(ErrorCode, String),
}

/// An I/O error, with the name of the entry it happened on.
fn io_failed(name: &str) -> impl Fn(io::Error) -> Stop + '_ {
    move |e| Stop::Failed(ErrorCode::Io, format!("{name}: {e}"))
}

/// Opens a file for reading without following a link, and without
/// waiting on a pipe that took its place since it was listed.
fn open_plain(at: &Path) -> io::Result<File> {
    let mut options = File::options();
    options.read(true);
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let flags = rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK;
        options.custom_flags(flags.bits() as i32);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_FLAG_OPEN_REPARSE_POINT: a link or junction is opened as
        // itself, which is then not a plain file and is skipped.
        options.custom_flags(0x0020_0000);
    }
    options.open(at)
}

struct Sender<'a> {
    cancel: &'a AtomicBool,
    out: &'a mut dyn FnMut(Sent) -> bool,
}

impl Sender<'_> {
    fn put(&mut self, sent: Sent) -> Result<(), Stop> {
        if (self.out)(sent) {
            Ok(())
        } else {
            Err(Stop::Gone)
        }
    }

    fn check_cancel(&self) -> Result<(), Stop> {
        if self.cancel.load(Ordering::SeqCst) {
            return Err(Stop::Failed(ErrorCode::Io, "the copy was cancelled".into()));
        }
        Ok(())
    }

    /// Sends the entry at `at`, named `name` for the host. Links and
    /// special files are skipped.
    fn entry(&mut self, at: &Path, name: &str) -> Result<(), Stop> {
        self.check_cancel()?;
        let kind = fs::symlink_metadata(at)
            .map_err(io_failed(name))?
            .file_type();
        if kind.is_dir() {
            self.put(Sent::Msg(GuestMsg::FetchItem {
                path: name.into(),
                dir: true,
                size: 0,
            }))?;
            let mut names = Vec::new();
            for entry in fs::read_dir(at).map_err(io_failed(name))? {
                let raw = entry.map_err(io_failed(name))?.file_name();
                // A name that is not UTF-8 cannot be sent, and leaving it
                // out would give a copy that looks whole but is not.
                let child = raw.into_string().map_err(|raw| {
                    Stop::Failed(
                        ErrorCode::BadPath,
                        format!(
                            "{name} holds a name that is not UTF-8: {}",
                            raw.to_string_lossy()
                        ),
                    )
                })?;
                names.push(child);
            }
            names.sort();
            for child in names {
                self.entry(&at.join(&child), &format!("{name}/{child}"))?;
            }
            Ok(())
        } else if kind.is_file() {
            self.file(at, name)
        } else {
            Ok(())
        }
    }

    fn file(&mut self, at: &Path, name: &str) -> Result<(), Stop> {
        let mut file = open_plain(at).map_err(io_failed(name))?;
        let meta = file.metadata().map_err(io_failed(name))?;
        if !meta.is_file() {
            // It was swapped for something else since it was listed.
            return Ok(());
        }
        let size = meta.len();
        self.put(Sent::Msg(GuestMsg::FetchItem {
            path: name.into(),
            dir: false,
            size,
        }))?;
        let mut hash = Sha256::new();
        let mut left = size;
        while left > 0 {
            self.check_cancel()?;
            let mut chunk = vec![0u8; left.min(CHUNK as u64) as usize];
            file.read_exact(&mut chunk).map_err(|_| {
                Stop::Failed(ErrorCode::Io, format!("{name} changed while it was copied"))
            })?;
            hash.update(&chunk);
            left -= chunk.len() as u64;
            self.put(Sent::Chunk(chunk))?;
        }
        if file.read(&mut [0u8; 1]).map_err(io_failed(name))? != 0 {
            return Err(Stop::Failed(
                ErrorCode::Io,
                format!("{name} changed while it was copied"),
            ));
        }
        let sha256 = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
        self.put(Sent::Msg(GuestMsg::FileEnd { sha256 }))
    }
}

/// Sends `rel` (relative to `home`) through `out`, which returns false
/// once the host is gone. Ends with `Ok`, or `Error` when `cancel` is set
/// or something fails.
pub fn send(home: &Path, rel: &str, cancel: &AtomicBool, out: &mut dyn FnMut(Sent) -> bool) {
    let mut sender = Sender { cancel, out };
    let result = match check_relative(rel) {
        Err(e) => Err(Stop::Failed(ErrorCode::BadPath, e.to_string())),
        Ok(parts) => {
            let at = parts
                .iter()
                .fold(home.to_path_buf(), |p, part| p.join(part));
            // Every folder on the way must be a real folder, not a link
            // that leads out of the home folder.
            let through_link = (1..=parts.len()).any(|n| {
                let step = parts[..n]
                    .iter()
                    .fold(home.to_path_buf(), |p, part| p.join(part));
                fs::symlink_metadata(step).is_ok_and(|m| m.file_type().is_symlink())
            });
            match fs::symlink_metadata(&at) {
                _ if through_link => Err(Stop::Failed(
                    ErrorCode::BadPath,
                    format!("{rel} is or goes through a link, which is never followed"),
                )),
                Err(e) if e.kind() == io::ErrorKind::NotFound => Err(Stop::Failed(
                    ErrorCode::NotFound,
                    format!("{rel} does not exist"),
                )),
                Err(e) => Err(io_failed(rel)(e)),
                Ok(_) => sender.entry(&at, parts[parts.len() - 1]),
            }
        }
    };
    let last = match result {
        Ok(()) => GuestMsg::Ok,
        Err(Stop::Gone) => return,
        Err(Stop::Failed(code, detail)) => GuestMsg::Error { code, detail },
    };
    let _ = sender.put(Sent::Msg(last));
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};
    use std::sync::atomic::Ordering;

    fn collect(home: &Path, rel: &str) -> Vec<Sent> {
        let mut got = Vec::new();
        send(home, rel, &AtomicBool::new(false), &mut |s| {
            got.push(s);
            true
        });
        got
    }

    fn hex(bytes: &[u8]) -> String {
        Sha256::digest(bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    fn item(path: &str, dir: bool, size: u64) -> Sent {
        Sent::Msg(GuestMsg::FetchItem {
            path: path.into(),
            dir,
            size,
        })
    }

    #[test]
    fn a_folder_goes_in_name_order_with_folders_first_in_line() {
        let home = tempfile::tempdir().unwrap();
        let top = home.path().join("Desktop/report");
        std::fs::create_dir_all(top.join("sub")).unwrap();
        std::fs::write(top.join("b.txt"), b"bee").unwrap();
        std::fs::write(top.join("sub/a.txt"), b"").unwrap();
        let got = collect(home.path(), "Desktop/report");
        assert_eq!(
            got,
            vec![
                item("report", true, 0),
                item("report/b.txt", false, 3),
                Sent::Chunk(b"bee".to_vec()),
                Sent::Msg(GuestMsg::FileEnd {
                    sha256: hex(b"bee")
                }),
                item("report/sub", true, 0),
                item("report/sub/a.txt", false, 0),
                Sent::Msg(GuestMsg::FileEnd { sha256: hex(b"") }),
                Sent::Msg(GuestMsg::Ok),
            ]
        );
    }

    #[test]
    fn a_big_file_goes_in_chunks() {
        let home = tempfile::tempdir().unwrap();
        let data: Vec<u8> = (0..CHUNK * 2 + 5).map(|i| i as u8).collect();
        std::fs::write(home.path().join("big.bin"), &data).unwrap();
        let got = collect(home.path(), "big.bin");
        let sizes: Vec<usize> = got
            .iter()
            .filter_map(|s| match s {
                Sent::Chunk(c) => Some(c.len()),
                _ => None,
            })
            .collect();
        assert_eq!(sizes, [CHUNK, CHUNK, 5]);
        assert_eq!(
            got.first(),
            Some(&item("big.bin", false, data.len() as u64))
        );
        assert_eq!(
            got[got.len() - 2],
            Sent::Msg(GuestMsg::FileEnd { sha256: hex(&data) })
        );
    }

    #[cfg(unix)]
    #[test]
    fn links_are_never_followed() {
        let home = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("secret"), b"s").unwrap();
        let top = home.path().join("d");
        std::fs::create_dir(&top).unwrap();
        std::os::unix::fs::symlink(outside.path().join("secret"), top.join("link")).unwrap();
        std::os::unix::fs::symlink(outside.path(), top.join("dirlink")).unwrap();
        std::os::unix::fs::symlink(outside.path(), home.path().join("toplink")).unwrap();
        let got = collect(home.path(), "d");
        assert_eq!(got, vec![item("d", true, 0), Sent::Msg(GuestMsg::Ok)]);
        let got = collect(home.path(), "toplink");
        assert!(
            matches!(
                got.as_slice(),
                [Sent::Msg(GuestMsg::Error {
                    code: ErrorCode::BadPath,
                    ..
                })]
            ),
            "{got:?}"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_name_that_is_not_utf8_fails_the_copy() {
        use std::os::unix::ffi::OsStrExt;
        let home = tempfile::tempdir().unwrap();
        let top = home.path().join("d");
        std::fs::create_dir(&top).unwrap();
        std::fs::write(top.join(std::ffi::OsStr::from_bytes(b"bad\xff")), b"x").unwrap();
        let got = collect(home.path(), "d");
        assert!(
            matches!(
                got.last(),
                Some(Sent::Msg(GuestMsg::Error {
                    code: ErrorCode::BadPath,
                    ..
                }))
            ),
            "{got:?}"
        );
    }

    #[cfg(windows)]
    #[test]
    fn junctions_are_never_followed() {
        let home = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("secret"), b"s").unwrap();
        let top = home.path().join("d");
        std::fs::create_dir(&top).unwrap();
        let made = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(top.join("j"))
            .arg(outside.path())
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
        assert!(top.join("j").join("secret").is_file());
        let got = collect(home.path(), "d");
        assert_eq!(got, vec![item("d", true, 0), Sent::Msg(GuestMsg::Ok)]);
        let got = collect(home.path(), "d/j/secret");
        assert!(
            matches!(
                got.as_slice(),
                [Sent::Msg(GuestMsg::Error {
                    code: ErrorCode::BadPath,
                    ..
                })]
            ),
            "{got:?}"
        );
    }

    #[test]
    fn bad_and_missing_paths_are_errors() {
        let home = tempfile::tempdir().unwrap();
        for rel in ["../x", "/etc", "missing"] {
            let got = collect(home.path(), rel);
            assert!(
                matches!(got.as_slice(), [Sent::Msg(GuestMsg::Error { .. })]),
                "{rel}: {got:?}"
            );
        }
    }

    #[test]
    fn a_cancel_ends_with_an_error() {
        let home = tempfile::tempdir().unwrap();
        let data = vec![7u8; CHUNK * 4];
        std::fs::write(home.path().join("f"), &data).unwrap();
        let cancel = AtomicBool::new(false);
        let mut got = Vec::new();
        send(home.path(), "f", &cancel, &mut |s| {
            if matches!(s, Sent::Chunk(_)) {
                cancel.store(true, Ordering::SeqCst);
            }
            got.push(s);
            true
        });
        let chunks = got.iter().filter(|s| matches!(s, Sent::Chunk(_))).count();
        assert_eq!(chunks, 1);
        assert!(matches!(
            got.last(),
            Some(Sent::Msg(GuestMsg::Error { .. }))
        ));
    }

    #[test]
    fn a_host_that_is_gone_stops_the_send() {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(home.path().join("f"), vec![1u8; CHUNK * 4]).unwrap();
        let mut calls = 0;
        send(home.path(), "f", &AtomicBool::new(false), &mut |_| {
            calls += 1;
            false
        });
        assert_eq!(calls, 1);
    }
}
