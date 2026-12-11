//! Where files copied out of a sandbox land on this PC. The guest is
//! untrusted, so every rule about what may be written lives here: the
//! destination is a folder that did not exist, every name passes
//! `check_relative`, nothing is overwritten, sizes and checksums must
//! match, and each file gets the Windows "from the internet" mark as soon
//! as it is created. Files land in `<dest>.petri-partial` and the folder
//! gets its real name only when everything arrived; anything wrong deletes
//! it. Files Explorer reads on its own get `.txt` added to their names.

use crate::{Error, Result};
use petribox_proto::check_relative;
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::ffi::OsString;
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};

/// The most entries one copy may hold.
pub const MAX_ITEMS: usize = 100_000;

/// What `Landing::finish` reports.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Landed {
    pub files: usize,
    pub dirs: usize,
    pub bytes: u64,
    /// Files that got `.txt` added to their names.
    pub renamed: usize,
}

/// File types Explorer opens by itself to draw a folder (icons, library
/// locations, shell commands). One pointing at a server makes Windows
/// connect to it and offer the user's login, so these never land as is.
const READ_BY_EXPLORER: [&str; 5] = [".url", ".lnk", ".scf", ".library-ms", ".searchconnector-ms"];

fn read_by_explorer(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower == "desktop.ini" || READ_BY_EXPLORER.iter().any(|ext| lower.ends_with(ext))
}

struct Receiving {
    file: File,
    left: u64,
    hash: Sha256,
}

pub struct Landing {
    /// Where files arrive: `<dest>.petri-partial`.
    root: PathBuf,
    dest: PathBuf,
    /// The name the first entry must have, when known.
    want_top: Option<String>,
    max_bytes: u64,
    /// File data announced so far, which the limit counts.
    announced: u64,
    received: u64,
    /// The first entry's name; every later one is inside it.
    top: Option<String>,
    top_is_dir: bool,
    /// The SHA-256 of every path so far in lower case, so two names that
    /// differ only in case cannot both land. Hashes keep it small.
    seen: HashSet<[u8; 32]>,
    renamed: usize,
    files: usize,
    dirs: usize,
    open: Option<Receiving>,
    kept: bool,
}

fn refused(what: &str) -> Error {
    Error::CopyOut(format!(
        "the sandbox sent {what}, so the copy was stopped and nothing was kept"
    ))
}

fn write_error(e: std::io::Error) -> Error {
    Error::io("writing a file copied out of the sandbox", e)
}

/// A create that failed: a name that is taken or a parent that is missing
/// means the sandbox sent things out of order; anything else is this PC.
fn create_error(what: &str, e: std::io::Error) -> Error {
    match e.kind() {
        std::io::ErrorKind::AlreadyExists | std::io::ErrorKind::NotFound => {
            refused(&format!("a {what} out of order"))
        }
        _ => write_error(e),
    }
}

fn exists_error(path: &Path) -> Error {
    Error::Config {
        field: "destination".into(),
        reason: format!(
            "{} already exists; name a folder that does not exist yet",
            crate::paths::scrub(&path.display().to_string())
        ),
    }
}

impl Landing {
    /// Creates `dest`, which must not exist yet, and takes at most
    /// `max_bytes` of file data into it.
    pub fn new(dest: &Path, max_bytes: u64) -> Result<Landing> {
        if dest.symlink_metadata().is_ok() {
            return Err(exists_error(dest));
        }
        let mut partial = OsString::from(dest.as_os_str());
        partial.push(".petri-partial");
        let root = PathBuf::from(partial);
        std::fs::create_dir(&root).map_err(|e| match e.kind() {
            std::io::ErrorKind::AlreadyExists => exists_error(&root),
            _ => Error::io("creating the folder to copy into", e),
        })?;
        Ok(Landing {
            root,
            dest: dest.to_path_buf(),
            want_top: None,
            max_bytes,
            announced: 0,
            received: 0,
            top: None,
            top_is_dir: false,
            seen: HashSet::new(),
            renamed: 0,
            files: 0,
            dirs: 0,
            open: None,
            kept: false,
        })
    }

    /// The first entry must be named `name`: the last part of the path
    /// that was asked for.
    pub fn expect_top(mut self, name: &str) -> Landing {
        self.want_top = Some(name.to_string());
        self
    }

    /// The next entry the guest announced.
    pub fn item(&mut self, path: &str, dir: bool, size: u64) -> Result<()> {
        if self.open.is_some() {
            return Err(refused("a new entry before the last file ended"));
        }
        if self.files + self.dirs >= MAX_ITEMS {
            return Err(refused(&format!("more than {MAX_ITEMS} entries")));
        }
        let parts = check_relative(path).map_err(|e| refused(&format!("a bad name ({e})")))?;
        if let Some(part) = parts.iter().find(|part| !crate::paths::fits_windows(part)) {
            let shown: String = crate::text::for_terminal(part).chars().take(64).collect();
            return Err(Error::CopyOut(format!(
                "{shown:?} is not a name Windows can hold, so the copy was stopped and nothing was kept; rename it in the sandbox first"
            )));
        }
        match &self.top {
            None if self.want_top.as_deref().is_some_and(|want| parts != [want]) => {
                return Err(refused("something other than what was asked for"));
            }
            None if parts.len() == 1 => {
                self.top = Some(parts[0].to_string());
                self.top_is_dir = dir;
            }
            None => return Err(refused("a first entry inside a folder")),
            Some(top) if self.top_is_dir && parts.len() >= 2 && parts[0] == top => {}
            Some(_) => return Err(refused("an entry outside what was asked for")),
        }
        let mut parts: Vec<String> = parts.iter().map(|p| p.to_string()).collect();
        if !dir && let Some(last) = parts.last_mut().filter(|n| read_by_explorer(n)) {
            last.push_str(".txt");
            self.renamed += 1;
        }
        let key: [u8; 32] = Sha256::digest(parts.join("/").to_lowercase()).into();
        if !self.seen.insert(key) {
            return Err(refused("the same name twice"));
        }
        let target = parts.iter().fold(self.root.clone(), |p, part| p.join(part));
        if dir {
            // `create_dir` needs the parent, so a folder must come before
            // what is in it.
            std::fs::create_dir(&target).map_err(|e| create_error("folder", e))?;
            self.dirs += 1;
            return Ok(());
        }
        if size > self.max_bytes - self.announced {
            return Err(Error::CopyOut(format!(
                "the copy is larger than its limit of {} MB; raise it with --max",
                self.max_bytes / 1_048_576
            )));
        }
        self.announced += size;
        let file = File::options()
            .write(true)
            .create_new(true)
            .open(&target)
            .map_err(|e| create_error("file", e))?;
        // Marked before any data, so even a copy cut short is marked.
        mark_from_internet(&target)?;
        self.open = Some(Receiving {
            file,
            left: size,
            hash: Sha256::new(),
        });
        Ok(())
    }

    /// Data of the file being received.
    pub fn data(&mut self, bytes: &[u8]) -> Result<()> {
        let Some(open) = self.open.as_mut() else {
            return Err(refused("file data with no file open"));
        };
        if bytes.len() as u64 > open.left {
            return Err(refused("a file larger than it announced"));
        }
        open.file.write_all(bytes).map_err(write_error)?;
        open.hash.update(bytes);
        open.left -= bytes.len() as u64;
        self.received += bytes.len() as u64;
        Ok(())
    }

    /// The end of the file being received, with its SHA-256 in hex.
    pub fn file_end(&mut self, sha256: &str) -> Result<()> {
        let Some(open) = self.open.take() else {
            return Err(refused("a file end with no file open"));
        };
        if open.left != 0 {
            return Err(refused("a file smaller than it announced"));
        }
        let got: String = open
            .hash
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        if !got.eq_ignore_ascii_case(sha256) {
            return Err(Error::Checksum("a file copied out of the sandbox".into()));
        }
        open.file.sync_all().map_err(write_error)?;
        self.files += 1;
        Ok(())
    }

    /// File data received so far.
    pub fn bytes(&self) -> u64 {
        self.received
    }

    /// Keeps what arrived. Without this, dropping the landing deletes it.
    pub fn finish(mut self) -> Result<Landed> {
        if self.open.is_some() {
            return Err(refused("a file that never ended"));
        }
        if self.top.is_none() {
            return Err(refused("nothing"));
        }
        // Fails if something took the destination's name meanwhile.
        std::fs::rename(&self.root, &self.dest).map_err(|e| {
            if self.dest.symlink_metadata().is_ok() {
                exists_error(&self.dest)
            } else {
                Error::io("naming the folder copied into", e)
            }
        })?;
        self.kept = true;
        Ok(Landed {
            files: self.files,
            dirs: self.dirs,
            bytes: self.received,
            renamed: self.renamed,
        })
    }
}

impl Drop for Landing {
    fn drop(&mut self) {
        if !self.kept {
            self.open = None;
            // Only this landing wrote here, and it makes no links, so this
            // deletes exactly what arrived.
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }
}

/// Gives a file the mark Windows puts on downloads (zone 3, the
/// internet), so Windows warns before it runs or opens it.
#[cfg(windows)]
fn mark_from_internet(path: &Path) -> Result<()> {
    let mut stream = path.as_os_str().to_owned();
    stream.push(":Zone.Identifier");
    std::fs::write(stream, "[ZoneTransfer]\r\nZoneId=3\r\n").map_err(|e| {
        Error::io(
            "marking a copied file as downloaded from the internet (the destination drive \
             may not hold that mark, as FAT and exFAT drives cannot; copy into a folder on an \
             NTFS drive)",
            e,
        )
    })
}

#[cfg(not(windows))]
fn mark_from_internet(_path: &Path) -> Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};

    fn sha(bytes: &[u8]) -> String {
        Sha256::digest(bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    fn send_file(l: &mut Landing, path: &str, bytes: &[u8]) -> Result<()> {
        l.item(path, false, bytes.len() as u64)?;
        for part in bytes.chunks(3) {
            l.data(part)?;
        }
        l.file_end(&sha(bytes))
    }

    #[test]
    fn a_folder_arrives_whole() {
        let tmp = tempfile::tempdir().unwrap();
        let dest = tmp.path().join("out");
        let mut l = Landing::new(&dest, 1024).unwrap();
        l.item("report", true, 0).unwrap();
        send_file(&mut l, "report/a.txt", b"hello").unwrap();
        l.item("report/sub", true, 0).unwrap();
        send_file(&mut l, "report/sub/b.bin", &[0, 1, 2, 3, 4, 5, 6]).unwrap();
        send_file(&mut l, "report/empty", b"").unwrap();
        assert_eq!(l.bytes(), 12);
        let landed = l.finish().unwrap();
        assert_eq!(
            landed,
            Landed {
                files: 3,
                dirs: 2,
                bytes: 12,
                renamed: 0,
            }
        );
        assert_eq!(std::fs::read(dest.join("report/a.txt")).unwrap(), b"hello");
        assert_eq!(
            std::fs::read(dest.join("report/sub/b.bin")).unwrap(),
            [0, 1, 2, 3, 4, 5, 6]
        );
    }

    #[test]
    fn a_single_file_arrives() {
        let tmp = tempfile::tempdir().unwrap();
        let dest = tmp.path().join("out");
        let mut l = Landing::new(&dest, 1024).unwrap();
        send_file(&mut l, "notes.txt", b"hi").unwrap();
        l.finish().unwrap();
        assert_eq!(std::fs::read(dest.join("notes.txt")).unwrap(), b"hi");
    }

    #[test]
    fn the_destination_must_be_new() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(Landing::new(tmp.path(), 1024).is_err());
        let missing_parent = tmp.path().join("no/such/out");
        assert!(Landing::new(&missing_parent, 1024).is_err());
        assert!(!tmp.path().join("no").exists());
    }

    /// Every way a guest might try to write outside the folder, or confuse
    /// it, ends the copy and leaves nothing.
    #[test]
    fn bad_names_and_orders_leave_nothing() {
        let bad: &[&[(&str, bool)]] = &[
            &[("../evil", false)],
            &[("/etc/passwd", false)],
            &[("C:/Windows/evil", false)],
            &[("a\\..\\..\\evil", false)],
            &[("con", false)],
            &[("COM1.txt", false)],
            &[("d", true), ("d/lpt¹", false)],
            &[("conin$", false)],
            &[("aux .log", false)],
            &[("trail.", false)],
            &[("trail ", false)],
            &[("a?b", false)],
            &[("x<y", false)],
            &[("pipe|", false)],
            &[("quote\"", false)],
            &[("star*", false)],
            &[("tab\tname", false)],
            &[("a:stream", false)],
            &[("report", true), ("other/x", false)],
            &[("report", true), ("report", true)],
            &[("report", true), ("report/sub/x", false)],
            &[("a", false), ("b", false)],
            &[("report", true), ("REPORT/x", false)],
            &[("report", true), ("report/x", false), ("report/X", false)],
            &[("", false)],
        ];
        for items in bad {
            let tmp = tempfile::tempdir().unwrap();
            let dest = tmp.path().join("out");
            let mut l = Landing::new(&dest, 1024).unwrap();
            let failed = items.iter().any(|(path, dir)| {
                if *dir {
                    l.item(path, true, 0).is_err()
                } else {
                    send_file(&mut l, path, b"x").is_err()
                }
            });
            assert!(failed, "{items:?} was accepted");
            drop(l);
            assert!(!dest.exists(), "{items:?} left files");
            assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 0);
        }
    }

    #[test]
    fn sizes_and_checksums_must_match() {
        type Case = dyn Fn(&mut Landing) -> Result<()>;
        let cases: [&Case; 5] = [
            // More data than announced.
            &|l| {
                l.item("f", false, 2)?;
                l.data(b"abc")
            },
            // Less data than announced.
            &|l| {
                l.item("f", false, 4)?;
                l.data(b"abc")?;
                l.file_end(&sha(b"abc"))
            },
            // The wrong checksum.
            &|l| {
                l.item("f", false, 3)?;
                l.data(b"abc")?;
                l.file_end(&sha(b"abd"))
            },
            // Data with no file open.
            &|l| l.data(b"abc"),
            // A new entry before the file ended.
            &|l| {
                l.item("d", true, 0)?;
                l.item("d/f", false, 3)?;
                l.data(b"abc")?;
                l.item("d/g", false, 0)
            },
        ];
        for (n, case) in cases.iter().enumerate() {
            let tmp = tempfile::tempdir().unwrap();
            let dest = tmp.path().join("out");
            let mut l = Landing::new(&dest, 1024).unwrap();
            assert!(case(&mut l).is_err(), "case {n} was accepted");
            drop(l);
            assert!(!dest.exists(), "case {n} left files");
        }
    }

    #[test]
    fn the_size_limit_counts_announced_sizes() {
        let tmp = tempfile::tempdir().unwrap();
        let dest = tmp.path().join("out");
        let mut l = Landing::new(&dest, 10).unwrap();
        l.item("d", true, 0).unwrap();
        send_file(&mut l, "d/a", b"123456").unwrap();
        // Announcing more than is left fails before any byte arrives.
        let over = l.item("d/b", false, 5);
        match over {
            Err(e) => assert!(e.to_string().contains("--max"), "{e}"),
            Ok(()) => panic!("accepted"),
        }
        drop(l);
        assert!(!dest.exists());
    }

    #[test]
    fn a_landing_that_is_not_finished_is_deleted() {
        let tmp = tempfile::tempdir().unwrap();
        let dest = tmp.path().join("out");
        let mut l = Landing::new(&dest, 1024).unwrap();
        l.item("d", true, 0).unwrap();
        send_file(&mut l, "d/a", b"abc").unwrap();
        drop(l);
        assert!(!dest.exists());
    }

    #[test]
    fn an_open_file_at_the_end_is_an_error() {
        let tmp = tempfile::tempdir().unwrap();
        let dest = tmp.path().join("out");
        let mut l = Landing::new(&dest, 1024).unwrap();
        l.item("f", false, 3).unwrap();
        l.data(b"ab").unwrap();
        assert!(l.finish().is_err());
        assert!(!dest.exists());
    }

    #[test]
    fn files_arrive_beside_the_destination_until_the_end() {
        let tmp = tempfile::tempdir().unwrap();
        let dest = tmp.path().join("out");
        let mut l = Landing::new(&dest, 1024).unwrap();
        l.item("d", true, 0).unwrap();
        l.item("d/half", false, 4).unwrap();
        l.data(b"ab").unwrap();
        assert!(!dest.exists(), "a half copy is visible at the destination");
        let partial = tmp.path().join("out.petri-partial");
        assert!(partial.join("d/half").is_file());
        #[cfg(windows)]
        {
            // Marked before any byte arrives, so a copy cut short by a
            // crash is marked too.
            let mut stream = partial.join("d/half").into_os_string();
            stream.push(":Zone.Identifier");
            assert!(
                std::fs::read_to_string(stream)
                    .unwrap()
                    .contains("ZoneId=3")
            );
        }
        l.data(b"cd").unwrap();
        l.file_end(&sha(b"abcd")).unwrap();
        l.finish().unwrap();
        assert_eq!(std::fs::read(dest.join("d/half")).unwrap(), b"abcd");
        assert!(!partial.exists());
    }

    #[test]
    fn a_leftover_partial_folder_blocks_the_copy() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir(tmp.path().join("out.petri-partial")).unwrap();
        assert!(Landing::new(&tmp.path().join("out"), 1024).is_err());
        assert!(tmp.path().join("out.petri-partial").is_dir());
    }

    /// Files Explorer reads on its own just by showing a folder can make
    /// it connect to a server named in them, so they land with `.txt`
    /// added.
    #[test]
    fn files_explorer_reads_by_itself_get_a_txt_end() {
        let tmp = tempfile::tempdir().unwrap();
        let dest = tmp.path().join("out");
        let mut l = Landing::new(&dest, 1024).unwrap();
        l.item("d", true, 0).unwrap();
        for name in [
            "a.URL",
            "b.lnk",
            "c.scf",
            "d.library-ms",
            "e.searchConnector-ms",
            "Desktop.INI",
        ] {
            send_file(&mut l, &format!("d/{name}"), b"x").unwrap();
        }
        send_file(&mut l, "d/plain.txt", b"x").unwrap();
        let landed = l.finish().unwrap();
        assert_eq!(landed.renamed, 6);
        for name in [
            "a.URL.txt",
            "b.lnk.txt",
            "c.scf.txt",
            "Desktop.INI.txt",
            "plain.txt",
        ] {
            assert!(dest.join("d").join(name).is_file(), "{name}");
        }
        assert!(!dest.join("d/a.URL").exists());
        // A folder by such a name is left alone; only files are read.
        let dest2 = tmp.path().join("out2");
        let mut l = Landing::new(&dest2, 1024).unwrap();
        l.item("x.lnk", true, 0).unwrap();
        assert_eq!(l.finish().unwrap().renamed, 0);
        assert!(dest2.join("x.lnk").is_dir());
    }

    #[test]
    fn the_top_must_be_what_was_asked_for() {
        let tmp = tempfile::tempdir().unwrap();
        let dest = tmp.path().join("out");
        let mut l = Landing::new(&dest, 1024).unwrap().expect_top("report");
        assert!(l.item("invoice.pdf.exe", false, 0).is_err());
        drop(l);
        let mut l = Landing::new(&dest, 1024).unwrap().expect_top("report");
        l.item("report", true, 0).unwrap();
        l.finish().unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn files_carry_the_internet_mark() {
        let tmp = tempfile::tempdir().unwrap();
        let dest = tmp.path().join("out");
        let mut l = Landing::new(&dest, 1024).unwrap();
        send_file(&mut l, "setup.exe", b"MZ").unwrap();
        l.finish().unwrap();
        let mut stream = dest.join("setup.exe").into_os_string();
        stream.push(":Zone.Identifier");
        let mark = std::fs::read_to_string(stream).unwrap();
        assert!(mark.contains("[ZoneTransfer]"), "{mark}");
        assert!(mark.contains("ZoneId=3"), "{mark}");
    }
}
