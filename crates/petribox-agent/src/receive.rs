//! Receives a copy from the host into the Desktop folder. Every path is
//! checked, every file is written under a temporary name and renamed only
//! after its checksum matches. Nothing that exists is ever overwritten.
use petribox_proto::{ErrorCode, Frame, GuestMsg, HostMsg, check_relative, decode, unique_name};
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

/// A file being written.
struct Incoming {
    temp: PathBuf,
    target: PathBuf,
    file: File,
    expected: u64,
    written: u64,
    hasher: Sha256,
}

pub struct Receiver {
    desktop: PathBuf,
    /// The top-level name of the copy in progress, as the agent picked it.
    copy: Option<String>,
    file: Option<Incoming>,
    /// Set when a file's data failed: its remaining chunks are dropped
    /// without answers until the host's next message.
    failed: bool,
}

fn error(code: ErrorCode, detail: impl Into<String>) -> Option<GuestMsg> {
    Some(GuestMsg::Error {
        code,
        detail: detail.into(),
    })
}

fn io_code(e: &std::io::Error) -> ErrorCode {
    // ENOSPC is 28 on Linux; Windows reports a full disk as 112.
    match e.raw_os_error() {
        Some(28) | Some(112) => ErrorCode::NoSpace,
        _ => ErrorCode::Io,
    }
}

impl Receiver {
    pub fn new(desktop: PathBuf) -> Receiver {
        Receiver {
            desktop,
            copy: None,
            file: None,
            failed: false,
        }
    }

    /// Handles one frame and returns the answer. Every message gets exactly
    /// one answer; a chunk gets one only when it fails, and the chunks after
    /// a failure get none.
    pub fn handle(&mut self, frame: Frame) -> Option<GuestMsg> {
        match frame {
            Frame::Chunk(_) if self.failed => None,
            Frame::Chunk(data) => {
                let answer = self.chunk(&data);
                self.failed = answer.is_some();
                answer
            }
            Frame::Msg(bytes) => match decode::<HostMsg>(&bytes) {
                Ok(msg) => {
                    self.failed = false;
                    self.message(msg)
                }
                Err(e) => {
                    self.drop_file();
                    error(ErrorCode::Protocol, e.to_string())
                }
            },
        }
    }

    fn message(&mut self, msg: HostMsg) -> Option<GuestMsg> {
        match msg {
            HostMsg::StatsRequest
            | HostMsg::Run { .. }
            | HostMsg::RunCancel
            | HostMsg::ProcStats { .. }
            | HostMsg::FetchBegin { .. }
            | HostMsg::FetchCancel => {
                error(ErrorCode::Protocol, "this is answered by the agent loop")
            }
            HostMsg::CopyBegin { name } => {
                self.drop_file();
                if check_relative(&name).map(|p| p.len()) != Ok(1) {
                    self.copy = None;
                    return error(ErrorCode::BadPath, "the copy's name is not a plain name");
                }
                let desktop = self.desktop.clone();
                let taken = |n: &str| {
                    desktop.join(n).symlink_metadata().is_ok()
                        || desktop.join(temp_name(n)).symlink_metadata().is_ok()
                };
                let picked = unique_name(&name, taken, false);
                self.copy = Some(picked.clone());
                Some(GuestMsg::Started { name: picked })
            }
            HostMsg::MakeDir { path } => {
                let dir = match self.target(&path) {
                    Ok(dir) => dir,
                    Err(answer) => return answer,
                };
                match fs::create_dir(&dir) {
                    Ok(()) => Some(GuestMsg::Ok),
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                        error(ErrorCode::BadPath, "that folder exists already")
                    }
                    Err(e) => error(io_code(&e), e.to_string()),
                }
            }
            HostMsg::FileBegin { path, size } => {
                self.drop_file();
                let target = match self.target(&path) {
                    Ok(target) => target,
                    Err(answer) => return answer,
                };
                let name = target
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or_default();
                let temp = target.with_file_name(temp_name(name));
                if target.symlink_metadata().is_ok() {
                    return error(ErrorCode::BadPath, "that file exists already");
                }
                match OpenOptions::new().write(true).create_new(true).open(&temp) {
                    Ok(file) => {
                        self.file = Some(Incoming {
                            temp,
                            target,
                            file,
                            expected: size,
                            written: 0,
                            hasher: Sha256::new(),
                        });
                        Some(GuestMsg::Ok)
                    }
                    Err(e) => error(io_code(&e), e.to_string()),
                }
            }
            HostMsg::FileEnd { sha256 } => self.finish_file(&sha256),
            HostMsg::CopyEnd => {
                if self.file.is_some() {
                    self.drop_file();
                    return error(ErrorCode::Protocol, "the copy ended inside a file");
                }
                self.copy = None;
                Some(GuestMsg::Ok)
            }
            HostMsg::CopyCancel => {
                self.drop_file();
                self.copy = None;
                Some(GuestMsg::Ok)
            }
        }
    }

    /// The full path for `path`, which must lie inside the copy in progress.
    fn target(&self, path: &str) -> Result<PathBuf, Option<GuestMsg>> {
        let Some(copy) = &self.copy else {
            return Err(error(ErrorCode::Protocol, "no copy has started"));
        };
        let parts = check_relative(path).map_err(|e| error(ErrorCode::BadPath, e.to_string()))?;
        if parts[0] != copy {
            return Err(error(ErrorCode::BadPath, "the path is outside the copy"));
        }
        let mut full = self.desktop.clone();
        for (i, part) in parts.iter().enumerate() {
            full.push(part);
            // Parent folders must be real folders made by this copy, never links.
            if i + 1 < parts.len() && !is_plain_dir(&full) {
                return Err(error(ErrorCode::BadPath, "a parent folder is missing"));
            }
        }
        Ok(full)
    }

    fn chunk(&mut self, data: &[u8]) -> Option<GuestMsg> {
        let Some(file) = self.file.as_mut() else {
            return error(ErrorCode::Protocol, "file data without a file");
        };
        if file.written + data.len() as u64 > file.expected {
            self.drop_file();
            return error(ErrorCode::Io, "more data than the file's size");
        }
        if let Err(e) = file.file.write_all(data) {
            let code = io_code(&e);
            self.drop_file();
            return error(code, e.to_string());
        }
        file.written += data.len() as u64;
        file.hasher.update(data);
        None
    }

    fn finish_file(&mut self, sha256: &str) -> Option<GuestMsg> {
        let Some(file) = self.file.take() else {
            return error(ErrorCode::Protocol, "no file is being written");
        };
        let Incoming {
            temp,
            target,
            file,
            expected,
            written,
            hasher,
        } = file;
        let synced = file.sync_all();
        drop(file);
        let digest: String = hasher
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let failure = if written != expected {
            Some((ErrorCode::Io, "less data than the file's size".to_string()))
        } else if let Err(e) = synced {
            Some((io_code(&e), e.to_string()))
        } else if !digest.eq_ignore_ascii_case(sha256) {
            Some((
                ErrorCode::Checksum,
                "the checksum does not match".to_string(),
            ))
        } else if target.symlink_metadata().is_ok() {
            Some((ErrorCode::BadPath, "that file exists already".to_string()))
        } else {
            fs::rename(&temp, &target)
                .err()
                .map(|e| (io_code(&e), e.to_string()))
        };
        match failure {
            None => Some(GuestMsg::Ok),
            Some((code, detail)) => {
                let _ = fs::remove_file(&temp);
                error(code, detail)
            }
        }
    }

    fn drop_file(&mut self) {
        if let Some(file) = self.file.take() {
            drop(file.file);
            let _ = fs::remove_file(&file.temp);
        }
    }
}

impl Drop for Receiver {
    fn drop(&mut self) {
        self.drop_file();
    }
}

fn temp_name(name: &str) -> String {
    // A short fixed-length name, so a file at Linux's 255-byte limit can still
    // be written under a temporary name in the same folder.
    let hash = Sha256::digest(name.as_bytes());
    let mut out = String::from(".petribox-part-");
    for byte in &hash[..8] {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn is_plain_dir(path: &Path) -> bool {
    path.symlink_metadata().map(|m| m.is_dir()).unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use petribox_proto::{HostMsg, encode};
    use sha2::{Digest, Sha256};
    use std::fs;

    fn msg(m: HostMsg) -> Frame {
        Frame::Msg(encode(&m))
    }

    fn sum(bytes: &[u8]) -> String {
        Sha256::digest(bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    fn setup() -> (tempfile::TempDir, Receiver) {
        let dir = tempfile::tempdir().unwrap();
        let r = Receiver::new(dir.path().to_path_buf());
        (dir, r)
    }

    fn send_file(r: &mut Receiver, path: &str, data: &[u8]) -> Option<GuestMsg> {
        assert_eq!(
            r.handle(msg(HostMsg::FileBegin {
                path: path.into(),
                size: data.len() as u64
            })),
            Some(GuestMsg::Ok)
        );
        for chunk in data.chunks(1000) {
            assert_eq!(r.handle(Frame::Chunk(chunk.to_vec())), None);
        }
        r.handle(msg(HostMsg::FileEnd { sha256: sum(data) }))
    }

    fn entries(dir: &std::path::Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn a_folder_and_files_arrive_with_matching_checksums() {
        let (dir, mut r) = setup();
        assert_eq!(
            r.handle(msg(HostMsg::CopyBegin { name: "app".into() })),
            Some(GuestMsg::Started { name: "app".into() })
        );
        assert_eq!(
            r.handle(msg(HostMsg::MakeDir { path: "app".into() })),
            Some(GuestMsg::Ok)
        );
        assert_eq!(
            r.handle(msg(HostMsg::MakeDir {
                path: "app/bin".into()
            })),
            Some(GuestMsg::Ok)
        );
        let big: Vec<u8> = (0..5000u32).map(|i| i as u8).collect();
        assert_eq!(
            send_file(&mut r, "app/bin/run.sh", b"echo hi\n"),
            Some(GuestMsg::Ok)
        );
        assert_eq!(send_file(&mut r, "app/data.bin", &big), Some(GuestMsg::Ok));
        assert_eq!(send_file(&mut r, "app/empty", b""), Some(GuestMsg::Ok));
        assert_eq!(r.handle(msg(HostMsg::CopyEnd)), Some(GuestMsg::Ok));
        assert_eq!(
            fs::read(dir.path().join("app/bin/run.sh")).unwrap(),
            b"echo hi\n"
        );
        assert_eq!(fs::read(dir.path().join("app/data.bin")).unwrap(), big);
        assert_eq!(fs::read(dir.path().join("app/empty")).unwrap(), b"");
        assert_eq!(
            entries(&dir.path().join("app")),
            ["bin", "data.bin", "empty"]
        );
    }

    #[test]
    fn a_taken_name_gets_a_number() {
        let (dir, mut r) = setup();
        fs::write(dir.path().join("notes.txt"), "old").unwrap();
        assert_eq!(
            r.handle(msg(HostMsg::CopyBegin {
                name: "notes.txt".into()
            })),
            Some(GuestMsg::Started {
                name: "notes (2).txt".into()
            })
        );
        assert_eq!(
            send_file(&mut r, "notes (2).txt", b"new"),
            Some(GuestMsg::Ok)
        );
        assert_eq!(
            fs::read_to_string(dir.path().join("notes.txt")).unwrap(),
            "old"
        );
        assert_eq!(
            fs::read_to_string(dir.path().join("notes (2).txt")).unwrap(),
            "new"
        );
    }

    #[test]
    fn a_path_outside_the_started_copy_is_refused() {
        let (dir, mut r) = setup();
        r.handle(msg(HostMsg::CopyBegin { name: "a".into() }));
        for path in ["b/x", "../x", "/etc/x", "a/../b"] {
            let answer = r.handle(msg(HostMsg::FileBegin {
                path: path.into(),
                size: 1,
            }));
            assert!(
                matches!(
                    answer,
                    Some(GuestMsg::Error {
                        code: ErrorCode::BadPath,
                        ..
                    })
                ),
                "{path}: {answer:?}"
            );
        }
        assert!(matches!(
            r.handle(msg(HostMsg::MakeDir { path: "b".into() })),
            Some(GuestMsg::Error {
                code: ErrorCode::BadPath,
                ..
            })
        ));
        assert!(entries(dir.path()).is_empty());
    }

    #[test]
    fn nothing_is_written_before_copy_begin() {
        let (dir, mut r) = setup();
        let answer = r.handle(msg(HostMsg::FileBegin {
            path: "x".into(),
            size: 1,
        }));
        assert!(
            matches!(
                answer,
                Some(GuestMsg::Error {
                    code: ErrorCode::Protocol,
                    ..
                })
            ),
            "{answer:?}"
        );
        assert!(entries(dir.path()).is_empty());
    }

    #[test]
    fn a_bad_checksum_removes_the_file() {
        let (dir, mut r) = setup();
        r.handle(msg(HostMsg::CopyBegin { name: "f".into() }));
        r.handle(msg(HostMsg::FileBegin {
            path: "f".into(),
            size: 3,
        }));
        r.handle(Frame::Chunk(b"abc".to_vec()));
        let answer = r.handle(msg(HostMsg::FileEnd {
            sha256: sum(b"abd"),
        }));
        assert!(
            matches!(
                answer,
                Some(GuestMsg::Error {
                    code: ErrorCode::Checksum,
                    ..
                })
            ),
            "{answer:?}"
        );
        assert!(entries(dir.path()).is_empty());
    }

    #[test]
    fn a_failed_write_removes_the_partial_file() {
        let (dir, mut r) = setup();
        r.handle(msg(HostMsg::CopyBegin { name: "f".into() }));
        r.handle(msg(HostMsg::FileBegin {
            path: "f".into(),
            size: 2,
        }));
        // More data than announced is refused at once.
        let answer = r.handle(Frame::Chunk(b"abc".to_vec()));
        assert!(
            matches!(
                answer,
                Some(GuestMsg::Error {
                    code: ErrorCode::Io,
                    ..
                })
            ),
            "{answer:?}"
        );
        assert!(entries(dir.path()).is_empty());
        // The rest of that file's data is dropped without more answers, so
        // the host sees one error, not one per chunk.
        assert_eq!(r.handle(Frame::Chunk(b"d".to_vec())), None);
        assert_eq!(r.handle(Frame::Chunk(b"e".to_vec())), None);
        assert!(matches!(
            r.handle(msg(HostMsg::FileEnd { sha256: sum(b"") })),
            Some(GuestMsg::Error { .. })
        ));
        // Less data than announced fails at FileEnd.
        r.handle(msg(HostMsg::FileBegin {
            path: "f".into(),
            size: 5,
        }));
        r.handle(Frame::Chunk(b"ab".to_vec()));
        let answer = r.handle(msg(HostMsg::FileEnd { sha256: sum(b"ab") }));
        assert!(
            matches!(
                answer,
                Some(GuestMsg::Error {
                    code: ErrorCode::Io,
                    ..
                })
            ),
            "{answer:?}"
        );
        assert!(entries(dir.path()).is_empty());
    }

    #[test]
    fn cancel_removes_the_file_being_written() {
        let (dir, mut r) = setup();
        r.handle(msg(HostMsg::CopyBegin { name: "f".into() }));
        r.handle(msg(HostMsg::FileBegin {
            path: "f".into(),
            size: 10,
        }));
        r.handle(Frame::Chunk(b"abc".to_vec()));
        assert_eq!(r.handle(msg(HostMsg::CopyCancel)), Some(GuestMsg::Ok));
        assert!(entries(dir.path()).is_empty());
    }

    #[test]
    fn a_chunk_without_file_begin_is_a_protocol_error() {
        let (_dir, mut r) = setup();
        let answer = r.handle(Frame::Chunk(b"x".to_vec()));
        assert!(
            matches!(
                answer,
                Some(GuestMsg::Error {
                    code: ErrorCode::Protocol,
                    ..
                })
            ),
            "{answer:?}"
        );
        let answer = r.handle(Frame::Msg(b"not json".to_vec()));
        assert!(
            matches!(
                answer,
                Some(GuestMsg::Error {
                    code: ErrorCode::Protocol,
                    ..
                })
            ),
            "{answer:?}"
        );
    }

    #[test]
    fn files_are_written_under_a_temporary_name_first() {
        let (dir, mut r) = setup();
        r.handle(msg(HostMsg::CopyBegin {
            name: "f.txt".into(),
        }));
        r.handle(msg(HostMsg::FileBegin {
            path: "f.txt".into(),
            size: 3,
        }));
        r.handle(Frame::Chunk(b"abc".to_vec()));
        let during = entries(dir.path());
        assert!(
            during.len() == 1 && during[0].starts_with(".petribox-part-"),
            "{during:?}"
        );
        assert_eq!(
            r.handle(msg(HostMsg::FileEnd {
                sha256: sum(b"abc")
            })),
            Some(GuestMsg::Ok)
        );
        assert_eq!(entries(dir.path()), ["f.txt"]);
    }

    #[test]
    fn a_name_of_the_longest_allowed_length_is_written() {
        let (dir, mut r) = setup();
        let name = "a".repeat(250);
        r.handle(msg(HostMsg::CopyBegin { name: name.clone() }));
        assert_eq!(
            r.handle(msg(HostMsg::FileBegin {
                path: name.clone(),
                size: 3,
            })),
            Some(GuestMsg::Ok)
        );
        r.handle(Frame::Chunk(b"abc".to_vec()));
        assert_eq!(
            r.handle(msg(HostMsg::FileEnd {
                sha256: sum(b"abc")
            })),
            Some(GuestMsg::Ok)
        );
        assert_eq!(entries(dir.path()), [name]);
    }

    #[test]
    fn an_existing_file_is_never_overwritten() {
        let (dir, mut r) = setup();
        r.handle(msg(HostMsg::CopyBegin { name: "d".into() }));
        r.handle(msg(HostMsg::MakeDir { path: "d".into() }));
        assert_eq!(send_file(&mut r, "d/x", b"1"), Some(GuestMsg::Ok));
        let answer = r.handle(msg(HostMsg::FileBegin {
            path: "d/x".into(),
            size: 1,
        }));
        assert!(
            matches!(
                answer,
                Some(GuestMsg::Error {
                    code: ErrorCode::BadPath,
                    ..
                })
            ),
            "{answer:?}"
        );
        assert_eq!(fs::read(dir.path().join("d/x")).unwrap(), b"1");
    }
}
