//! The folder one running sandbox owns: its sockets, logs and throwaway disk.
//!
//! The owner holds a lock on the `lock` file inside for as long as it lives.
//! The operating system drops that lock when the owner dies, however it dies,
//! and that is how `sweep` tells a crashed sandbox from a running one.

use crate::paths::DataPaths;
use crate::{Error, Result, os};
use std::fs::{self, File};
use std::hash::{BuildHasher, Hasher};
use std::io;
use std::path::{Path, PathBuf};
use std::thread::sleep;
use std::time::{Duration, Instant, SystemTime};

/// How long a run folder may exist without a lock file before `sweep` takes
/// it for abandoned. A folder is in that state for a moment while it is made.
pub const LOCKLESS_GRACE: Duration = Duration::from_secs(60);
/// A Unix socket address holds 108 bytes. This leaves room to spare.
const SOCKET_PATH_LIMIT: usize = 100;
const ID_LEN: usize = 8;
const LOCK_FILE: &str = "lock";
const CREATE_ATTEMPTS: usize = 8;
const REMOVE_TIMEOUT: Duration = Duration::from_secs(5);
const REMOVE_RETRY_INTERVAL: Duration = Duration::from_millis(100);

pub struct RunDir {
    pub id: String,
    pub path: PathBuf,
    lock: File,
}

/// A socket path must be plain text and short enough for Unix sockets.
fn check_socket_path(path: &Path) -> Result<()> {
    let Some(text) = path.to_str() else {
        return Err(Error::config(
            "data folder",
            "its path has characters Windows allows but sockets cannot use; \
             set PETRIBOX_HOME to a folder with plain letters",
        ));
    };
    if text.len() > SOCKET_PATH_LIMIT {
        return Err(Error::PathTooLong(text.len()));
    }
    Ok(())
}

impl RunDir {
    /// Makes `<data>/run/<id>` with a new 8 digit hex id, readable by the
    /// current user only, and takes its lock.
    pub fn create(paths: &DataPaths) -> Result<RunDir> {
        const CONTEXT: &str = "creating the run folder";
        paths.create_root()?;
        let run = paths.run();
        fs::create_dir_all(&run).map_err(|e| Error::io(CONTEXT, e))?;
        for _ in 0..CREATE_ATTEMPTS {
            let id = random_id();
            let path = run.join(&id);
            // Private from the start, also where the data folder is not.
            match os::create_private_dir(&path) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(Error::io(CONTEXT, e)),
            }
            let lock = File::options()
                .write(true)
                .create_new(true)
                .open(path.join(LOCK_FILE))
                .map_err(|e| Error::io(CONTEXT, e))?;
            if lock.try_lock().is_err() {
                // A sweep in another process got between the two calls above
                // and is deleting this folder. Start again with a new id.
                continue;
            }
            return Ok(RunDir { id, path, lock });
        }
        Err(Error::io(CONTEXT, io::Error::other("no free id was found")))
    }

    /// The path of a Unix socket in this folder.
    pub fn socket(&self, name: &str) -> Result<PathBuf> {
        let path = self.path.join(format!("{name}.sock"));
        check_socket_path(&path)?;
        Ok(path)
    }

    /// Lets go of the lock and deletes the folder with everything in it.
    /// An engine that was just ended can hold its files for a moment longer,
    /// so this keeps trying for a few seconds.
    pub fn remove(self) -> Result<()> {
        let RunDir { path, lock, .. } = self;
        drop(lock);
        let deadline = Instant::now() + REMOVE_TIMEOUT;
        loop {
            match fs::remove_dir_all(&path) {
                Ok(()) => return Ok(()),
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
                Err(e) if Instant::now() >= deadline => {
                    return Err(Error::io("deleting the run folder", e));
                }
                Err(_) => sleep(REMOVE_RETRY_INTERVAL),
            }
        }
    }
}

fn random_id() -> String {
    // Each `RandomState` has fresh random keys, so hashing nothing gives a
    // random number. The id only has to be unlikely to repeat.
    let number = std::collections::hash_map::RandomState::new()
        .build_hasher()
        .finish();
    format!("{:0width$x}", number as u32, width = ID_LEN)
}

/// Only folders with a name `create` could have made are ever listed or
/// deleted, so a `run` folder that holds other things is left alone.
pub fn is_run_id(name: &str) -> bool {
    name.len() == ID_LEN
        && name
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn folder_age(path: &Path) -> Duration {
    fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|modified| SystemTime::now().duration_since(modified).ok())
        .unwrap_or(Duration::ZERO)
}

/// Deletes the run folders whose owner is gone and returns their ids. A
/// folder that cannot be deleted yet is left for the next sweep.
pub fn sweep(paths: &DataPaths, lockless_grace: Duration) -> Result<Vec<String>> {
    let run = paths.run();
    let mut removed = Vec::new();
    for id in list_ids(paths)? {
        let path = run.join(&id);
        // The lock is held until the folder is gone, so a process that is
        // creating this very folder cannot take it in the meantime.
        let lock = match File::options().write(true).open(path.join(LOCK_FILE)) {
            Ok(file) if file.try_lock().is_ok() => Some(file),
            Ok(_) => continue, // the owner is alive
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                if folder_age(&path) < lockless_grace {
                    continue; // probably being created right now
                }
                None
            }
            Err(_) => continue,
        };
        let gone = fs::remove_dir_all(&path).is_ok();
        drop(lock);
        if gone {
            removed.push(id);
        }
    }
    Ok(removed)
}

/// The ids of all run folders, live or not, in order.
pub fn list_ids(paths: &DataPaths) -> Result<Vec<String>> {
    const CONTEXT: &str = "reading the run folder";
    let entries = match fs::read_dir(paths.run()) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(Error::io(CONTEXT, e)),
    };
    let mut ids = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| Error::io(CONTEXT, e))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let is_folder = entry.file_type().is_ok_and(|kind| kind.is_dir());
        if is_folder && is_run_id(&name) {
            ids.push(name);
        }
    }
    ids.sort();
    Ok(ids)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Error;
    use std::fs::{self, File};
    use std::path::PathBuf;
    use std::time::Duration;

    #[test]
    #[cfg(windows)]
    fn the_first_run_folder_makes_the_data_folder_private() {
        let dir = tempfile::tempdir().unwrap();
        let p = DataPaths {
            root: dir.path().join("data"),
        };
        let run = RunDir::create(&p).unwrap();
        assert_eq!(crate::os::access_entries(&p.root).len(), 1);
        assert_eq!(crate::os::access_entries(&run.path).len(), 1);
    }

    fn paths() -> (tempfile::TempDir, DataPaths) {
        let d = tempfile::tempdir().unwrap();
        let p = DataPaths {
            root: d.path().into(),
        };
        (d, p)
    }

    #[test]
    fn create_makes_a_locked_folder() {
        let (_d, p) = paths();
        let r = RunDir::create(&p).unwrap();
        assert!(r.id.len() == 8 && r.id.chars().all(|c| c.is_ascii_hexdigit()));
        assert_eq!(r.path, p.run().join(&r.id));
        let f = File::options()
            .write(true)
            .open(r.path.join("lock"))
            .unwrap();
        assert!(f.try_lock().is_err());
        #[cfg(windows)]
        {
            let out = std::process::Command::new("icacls")
                .arg(&r.path)
                .output()
                .unwrap();
            let listing = String::from_utf8_lossy(&out.stdout);
            assert_eq!(
                listing.lines().filter(|l| l.contains(":(")).count(),
                1,
                "{listing}"
            );
        }
    }

    #[test]
    fn two_run_folders_get_different_ids() {
        let (_d, p) = paths();
        assert_ne!(
            RunDir::create(&p).unwrap().id,
            RunDir::create(&p).unwrap().id
        );
    }

    #[test]
    fn sweep_removes_only_unlocked() {
        let (_d, p) = paths();
        let live = RunDir::create(&p).unwrap();
        let dead = p.run().join("deadbeef");
        fs::create_dir_all(&dead).unwrap();
        fs::write(dead.join("lock"), "").unwrap();
        assert_eq!(sweep(&p, LOCKLESS_GRACE).unwrap(), ["deadbeef"]);
        assert!(live.path.exists() && !dead.exists());
    }

    #[test]
    fn folder_without_lock_goes_after_the_grace_period() {
        let (_d, p) = paths();
        fs::create_dir_all(p.run().join("cafe0001")).unwrap();
        assert!(sweep(&p, LOCKLESS_GRACE).unwrap().is_empty());
        assert_eq!(sweep(&p, Duration::ZERO).unwrap(), ["cafe0001"]);
    }

    #[test]
    fn sweep_leaves_what_it_did_not_make() {
        // PETRIBOX_HOME may point at a folder that already has a `run` folder in it.
        let (_d, p) = paths();
        let theirs = p.run().join("my-project");
        fs::create_dir_all(&theirs).unwrap();
        fs::write(p.run().join("notes.txt"), "keep").unwrap();
        fs::write(p.run().join("abcd1234"), "a file, not a folder").unwrap();
        assert!(sweep(&p, Duration::ZERO).unwrap().is_empty());
        assert!(theirs.exists() && p.run().join("notes.txt").exists());
        assert!(p.run().join("abcd1234").exists());
    }

    #[test]
    fn sweep_without_a_run_folder_finds_nothing() {
        let (_d, p) = paths();
        assert!(sweep(&p, Duration::ZERO).unwrap().is_empty());
        assert!(list_ids(&p).unwrap().is_empty());
    }

    #[test]
    fn list_ids_names_the_run_folders_in_order() {
        let (_d, p) = paths();
        for name in ["ffff0000", "0000aaaa", "not-an-id"] {
            fs::create_dir_all(p.run().join(name)).unwrap();
        }
        assert_eq!(list_ids(&p).unwrap(), ["0000aaaa", "ffff0000"]);
    }

    #[test]
    fn remove_deletes_the_folder() {
        let (_d, p) = paths();
        let r = RunDir::create(&p).unwrap();
        let path = r.path.clone();
        fs::write(path.join("disk.qcow2"), "data").unwrap();
        r.remove().unwrap();
        assert!(!path.exists());
    }

    /// Windows refuses to delete a file another process still has open, and
    /// an engine that was just ended lets go of its disk a moment later.
    #[cfg(windows)]
    #[test]
    fn remove_waits_for_a_file_that_is_still_open() {
        use std::os::windows::fs::OpenOptionsExt;
        let (_d, p) = paths();
        let r = RunDir::create(&p).unwrap();
        let path = r.path.clone();
        let held = File::options()
            .write(true)
            .create(true)
            .truncate(true)
            .share_mode(0)
            .open(path.join("disk.qcow2"))
            .unwrap();
        let holder = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(400));
            drop(held);
        });
        r.remove().unwrap();
        assert!(!path.exists());
        holder.join().unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn sweep_passes_over_a_folder_it_cannot_delete_yet() {
        use std::os::windows::fs::OpenOptionsExt;
        let (_d, p) = paths();
        let dead = p.run().join("deadbeef");
        fs::create_dir_all(&dead).unwrap();
        fs::write(dead.join("lock"), "").unwrap();
        let held = File::options()
            .write(true)
            .create(true)
            .truncate(true)
            .share_mode(0)
            .open(dead.join("disk.qcow2"))
            .unwrap();
        assert!(sweep(&p, Duration::ZERO).unwrap().is_empty());
        assert!(dead.exists());
        drop(held);
        assert_eq!(sweep(&p, Duration::ZERO).unwrap(), ["deadbeef"]);
        assert!(!dead.exists());
    }

    #[cfg(windows)]
    #[test]
    fn a_socket_path_that_is_not_text_is_refused_up_front() {
        use std::os::windows::ffi::OsStringExt;
        // A lone surrogate: a valid Windows file name, not valid UTF-8.
        let odd = std::ffi::OsString::from_wide(&[0x61, 0xd800, 0x62]);
        let error = check_socket_path(&PathBuf::from("C:/data").join(odd)).unwrap_err();
        assert_eq!(error.code(), "config", "{error}");
        assert!(check_socket_path(Path::new("C:/data/run/ab12cd34/qmp.sock")).is_ok());
    }

    #[test]
    fn socket_path_limit() {
        let d = tempfile::tempdir().unwrap();
        for root in [
            d.path().join("x".repeat(120)),
            d.path().join("\u{e9}".repeat(60)),
        ] {
            let r = RunDir::create(&DataPaths { root }).unwrap();
            assert!(matches!(r.socket("qmp"), Err(Error::PathTooLong(_))));
        }
        let (_d2, p) = paths();
        let r = RunDir::create(&p).unwrap();
        assert_eq!(
            r.socket("qmp").unwrap(),
            PathBuf::from(&r.path).join("qmp.sock")
        );
    }
}
