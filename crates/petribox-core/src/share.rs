//! Shared sandboxes: a kept sandbox packed into one `.petribox` file that
//! another Petribox opens as a kept sandbox of its own.
//!
//! The file is one header and one disk:
//!
//! ```text
//! MAGIC (16 bytes) | header length (u32, little-endian) | header (JSON) | disk (qcow2)
//! ```
//!
//! The disk has no backing file: export merges the sandbox's changes with
//! the image under them. A file from someone else is untrusted, so import
//! checks every part before the disk is used: the header, the disk's length
//! and SHA-256, and the qcow2 header, which must not point at any other
//! file (a backing file or an external data file would let the sandbox read
//! a file of this PC).

use crate::config::check_sandbox_name;
use crate::error::{Error, Result};
use crate::images::{SandboxInfo, load_manifest, load_sandbox_info, save_sandbox_info};
use crate::paths::DataPaths;
use crate::spec::GuestOs;
use crate::supervisor::lock_sandbox;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};

/// The file extension of a shared sandbox.
pub const EXTENSION: &str = "petribox";
/// The version of the file layout this Petribox reads and writes.
pub const FORMAT: u32 = 1;
const MAGIC: &[u8; 16] = b"PETRIBOX SHARE\n\x1a";
/// A header is a few hundred bytes; anything near this is not one.
const MAX_HEADER: u32 = 64 * 1024;
/// The largest disk a shared sandbox may say it has: 4 TiB.
const MAX_VIRTUAL_BYTES: u64 = 4 << 40;
const DISK_FILE: &str = "disk.qcow2";

/// What a shared sandbox says about itself.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct ShareHeader {
    pub format: u32,
    pub os: GuestOs,
    /// The release of the system the sandbox was made from.
    pub release: String,
    pub disk_sha256: String,
    pub disk_bytes: u64,
    pub created_utc: String,
    /// The Petribox version that wrote the file.
    pub petribox: String,
}

/// The systems a sandbox can be shared of: the ones Petribox builds itself.
/// A sandbox of the user's own ISO depends on that ISO's image.
pub fn shareable(os: GuestOs) -> bool {
    matches!(os, GuestOs::Ubuntu | GuestOs::Windows11)
}

/// What the person sharing should know before the file leaves this PC.
pub fn notice(os: GuestOs) -> &'static str {
    match os {
        GuestOs::Windows11 => {
            "The file holds everything in the sandbox, with browser history and saved \
             sign-ins, and a copy of Windows 11 Enterprise Evaluation, which Microsoft \
             licenses for your own testing: keep it on your own PCs."
        }
        _ => {
            "The file holds everything in the sandbox, with browser history and saved \
             sign-ins: share it only with people who may see them."
        }
    }
}

fn bad(reason: impl Into<String>) -> Error {
    Error::BadShare(reason.into())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Packs the kept sandbox `name` into `dest`. `flatten` writes a qcow2 disk
/// with no backing file from the sandbox's disk (qemu-img convert). The
/// sandbox must not be running. `dest` is never overwritten.
pub fn export_sandbox(
    paths: &DataPaths,
    name: &str,
    dest: &Path,
    version: &str,
    created_utc: &str,
    flatten: &dyn Fn(&Path, &Path) -> Result<()>,
) -> Result<ShareHeader> {
    check_sandbox_name(name)?;
    let dir = paths.sandbox_dir(name);
    let info = load_sandbox_info(&dir)?.ok_or_else(|| Error::NoSuchSavedSandbox(name.into()))?;
    if !shareable(info.os) {
        return Err(Error::Unsupported(format!("sharing a {} sandbox", info.os)));
    }
    let disk = dir.join(DISK_FILE);
    if !disk.is_file() {
        return Err(Error::config(
            "name",
            format!("sandbox '{name}' has not been started yet, so there is nothing to share"),
        ));
    }
    if dest.exists() {
        return Err(Error::config(
            "file",
            format!("{} exists already; pick another file name", dest.display()),
        ));
    }
    let _lock = lock_sandbox(&dir, name)?;
    let release = load_manifest(paths, info.os)?
        .map(|m| m.release)
        .unwrap_or_default();

    let flat = with_suffix(dest, ".disk.partial");
    let partial = with_suffix(dest, ".partial");
    let packed = flatten(&disk, &flat).and_then(|()| {
        let (disk_sha256, disk_bytes) = hash_file(&flat)?;
        let header = ShareHeader {
            format: FORMAT,
            os: info.os,
            release,
            disk_sha256,
            disk_bytes,
            created_utc: created_utc.to_string(),
            petribox: version.to_string(),
        };
        write_package(&partial, &header, &flat)?;
        fs::rename(&partial, dest).map_err(|e| Error::io("putting the shared file in place", e))?;
        Ok(header)
    });
    let _ = fs::remove_file(&flat);
    if packed.is_err() {
        let _ = fs::remove_file(&partial);
    }
    packed
}

/// Opens the shared sandbox in `file` as the kept sandbox `name`, or a
/// name made from the file's name. `check` runs qemu-img's own check on the
/// disk once its qcow2 header passed. Nothing is left behind if any check
/// fails, and an existing sandbox is never touched.
pub fn import_sandbox(
    paths: &DataPaths,
    file: &Path,
    name: Option<&str>,
    check: &dyn Fn(&Path) -> Result<()>,
) -> Result<(String, ShareHeader)> {
    let opened = File::open(file).map_err(|e| Error::io("opening the shared file", e))?;
    let mut reader = BufReader::new(opened);
    let header = read_header(&mut reader)?;
    let name = match name {
        Some(name) => name.to_string(),
        None => name_from_file(file, header.os),
    };
    check_sandbox_name(&name)?;
    if load_manifest(paths, header.os)?.is_none() {
        return Err(Error::MissingImage(header.os));
    }
    let dir = paths.sandbox_dir(&name);
    if dir.exists() {
        return Err(Error::config(
            "name",
            format!("a sandbox named '{name}' exists already; give the shared one another name"),
        ));
    }
    fs::create_dir_all(&dir).map_err(|e| Error::io("creating the sandbox folder", e))?;
    let lock = lock_sandbox(&dir, &name);
    let opened = lock.and_then(|lock| {
        let partial = dir.join("disk.qcow2.partial");
        let unpacked = unpack_disk(&mut reader, &header, &partial)
            .and_then(|()| check(&partial))
            .and_then(|()| save_sandbox_info(&dir, &SandboxInfo { os: header.os }))
            .and_then(|()| {
                fs::rename(&partial, dir.join(DISK_FILE))
                    .map_err(|e| Error::io("putting the disk in place", e))
            });
        drop(lock);
        unpacked
    });
    if let Err(error) = opened {
        let _ = fs::remove_dir_all(&dir);
        return Err(error);
    }
    Ok((name, header))
}

/// Reads and checks the header at the start of a shared sandbox.
pub fn read_header(reader: &mut impl Read) -> Result<ShareHeader> {
    let not_ours = || bad("This is not a shared Petribox sandbox.");
    let mut magic = [0u8; MAGIC.len()];
    reader.read_exact(&mut magic).map_err(|_| not_ours())?;
    if &magic != MAGIC {
        return Err(not_ours());
    }
    let mut size = [0u8; 4];
    reader.read_exact(&mut size).map_err(|_| not_ours())?;
    let size = u32::from_le_bytes(size);
    if size == 0 || size > MAX_HEADER {
        return Err(bad(
            "The shared file is damaged: its header has a wrong size.",
        ));
    }
    let mut text = vec![0u8; size as usize];
    reader
        .read_exact(&mut text)
        .map_err(|_| bad("The shared file is cut short."))?;
    // Read as a value first, so a file from a newer Petribox says so
    // instead of failing on a field this one does not know.
    let value: serde_json::Value = serde_json::from_slice(&text)
        .map_err(|_| bad("The shared file is damaged: its header is not readable."))?;
    if value.get("format").and_then(|f| f.as_u64()) != Some(u64::from(FORMAT)) {
        return Err(bad(
            "This shared sandbox was made by a newer Petribox. Update Petribox to open it.",
        ));
    }
    let header: ShareHeader = serde_json::from_value(value)
        .map_err(|_| bad("The shared file is damaged: its header is not readable."))?;
    let sha_ok = header.disk_sha256.len() == 64
        && header
            .disk_sha256
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    if !sha_ok || header.disk_bytes == 0 {
        return Err(bad(
            "The shared file is damaged: its header is not readable.",
        ));
    }
    if !shareable(header.os) {
        return Err(bad(format!(
            "This shared sandbox runs {}, which Petribox does not open from a shared file.",
            header.os
        )));
    }
    Ok(header)
}

/// Checks the first bytes of a qcow2 disk: it must be qcow2, have no
/// backing file, no external data file and a sane size.
pub fn check_qcow2_header(head: &[u8]) -> Result<()> {
    let damaged = || bad("The shared disk is not a disk Petribox opens.");
    let be32 = |at: usize| -> Option<u32> {
        head.get(at..at + 4)
            .map(|b| u32::from_be_bytes(b.try_into().unwrap()))
    };
    let be64 = |at: usize| -> Option<u64> {
        head.get(at..at + 8)
            .map(|b| u64::from_be_bytes(b.try_into().unwrap()))
    };
    if be32(0) != Some(0x5146_49fb) {
        return Err(damaged());
    }
    let version = be32(4).ok_or_else(damaged)?;
    if !(2..=3).contains(&version) {
        return Err(damaged());
    }
    if be64(8).ok_or_else(damaged)? != 0 || be32(16).ok_or_else(damaged)? != 0 {
        return Err(bad(
            "The shared disk points at another file, which could be a file of this PC. It was not opened.",
        ));
    }
    if be64(24).ok_or_else(damaged)? > MAX_VIRTUAL_BYTES {
        return Err(bad("The shared disk is larger than 4 TiB."));
    }
    if version == 3 {
        // Bit 2 of the incompatible features: the data is in another file.
        let incompatible = be64(72).ok_or_else(damaged)?;
        if incompatible & 0b100 != 0 {
            return Err(bad(
                "The shared disk keeps its data in another file, which could be a file of this PC. It was not opened.",
            ));
        }
    }
    Ok(())
}

/// A sandbox name made from a file name: `My Tools.petribox` is `my-tools`.
fn name_from_file(file: &Path, os: GuestOs) -> String {
    let stem = file
        .file_stem()
        .map(|s| s.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let mut name = String::new();
    for c in stem.chars() {
        let c = if c.is_ascii_lowercase() || c.is_ascii_digit() {
            c
        } else {
            '-'
        };
        if !(c == '-' && (name.is_empty() || name.ends_with('-'))) {
            name.push(c);
        }
    }
    let mut name: String = name.chars().take(32).collect();
    while name.ends_with('-') {
        name.pop();
    }
    if check_sandbox_name(&name).is_ok() {
        name
    } else {
        format!("shared-{}", os.as_str())
    }
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

fn hash_file(path: &Path) -> Result<(String, u64)> {
    let mut file = File::open(path).map_err(|e| Error::io("reading the packed disk", e))?;
    let mut hasher = Sha256::new();
    let bytes = io::copy(&mut file, &mut HashWriter(&mut hasher))
        .map_err(|e| Error::io("reading the packed disk", e))?;
    Ok((hex(&hasher.finalize()), bytes))
}

struct HashWriter<'a>(&'a mut Sha256);

impl Write for HashWriter<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.update(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn write_package(dest: &Path, header: &ShareHeader, disk: &Path) -> Result<()> {
    const CONTEXT: &str = "writing the shared file";
    let text = serde_json::to_vec(header).map_err(|e| Error::io(CONTEXT, io::Error::other(e)))?;
    let file = File::create(dest).map_err(|e| Error::io(CONTEXT, e))?;
    let mut out = BufWriter::new(file);
    let mut source = File::open(disk).map_err(|e| Error::io(CONTEXT, e))?;
    out.write_all(MAGIC)
        .and_then(|()| out.write_all(&(text.len() as u32).to_le_bytes()))
        .and_then(|()| out.write_all(&text))
        .and_then(|()| io::copy(&mut source, &mut out).map(|_| ()))
        .and_then(|()| out.flush())
        .and_then(|()| out.get_ref().sync_all())
        .map_err(|e| Error::io(CONTEXT, e))
}

/// Copies the disk out of a shared file, checking its length, its SHA-256
/// and its qcow2 header. Bytes after the disk make the file damaged.
fn unpack_disk(reader: &mut impl Read, header: &ShareHeader, to: &Path) -> Result<()> {
    const CONTEXT: &str = "unpacking the shared disk";
    let file = File::create(to).map_err(|e| Error::io(CONTEXT, e))?;
    let mut out = BufWriter::new(file);
    let mut hasher = Sha256::new();
    let mut head = Vec::with_capacity(104);
    let mut left = header.disk_bytes;
    let mut buffer = vec![0u8; 1 << 20];
    while left > 0 {
        let want = buffer
            .len()
            .min(usize::try_from(left).unwrap_or(usize::MAX));
        let read = reader
            .read(&mut buffer[..want])
            .map_err(|e| Error::io(CONTEXT, e))?;
        if read == 0 {
            return Err(bad("The shared file is cut short."));
        }
        let chunk = &buffer[..read];
        if head.len() < 104 {
            let take = (104 - head.len()).min(chunk.len());
            head.extend_from_slice(&chunk[..take]);
        }
        hasher.update(chunk);
        out.write_all(chunk).map_err(|e| Error::io(CONTEXT, e))?;
        left -= read as u64;
    }
    let mut extra = [0u8; 1];
    if reader.read(&mut extra).map_err(|e| Error::io(CONTEXT, e))? != 0 {
        return Err(bad(
            "The shared file is damaged: it has more data than its header says.",
        ));
    }
    if hex(&hasher.finalize()) != header.disk_sha256 {
        return Err(bad(
            "The shared file is damaged or was changed: its disk does not match its checksum.",
        ));
    }
    out.flush()
        .and_then(|()| out.get_ref().sync_all())
        .map_err(|e| Error::io(CONTEXT, e))?;
    check_qcow2_header(&head)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::images::ImageManifest;

    fn home() -> (tempfile::TempDir, DataPaths) {
        let d = tempfile::tempdir().unwrap();
        let paths = DataPaths::resolve(&|key| {
            (key == "PETRIBOX_HOME").then(|| d.path().to_string_lossy().into_owned())
        })
        .unwrap();
        (d, paths)
    }

    /// A qcow2 v3 header of `size` bytes with nothing else in it.
    fn qcow2(size: u64) -> Vec<u8> {
        let mut head = vec![0u8; 512];
        head[0..4].copy_from_slice(&0x5146_49fbu32.to_be_bytes());
        head[4..8].copy_from_slice(&3u32.to_be_bytes());
        head[24..32].copy_from_slice(&size.to_be_bytes());
        head[100..104].copy_from_slice(&104u32.to_be_bytes());
        head
    }

    fn built(paths: &DataPaths, os: GuestOs) {
        let dir = paths.image_dir(os);
        fs::create_dir_all(&dir).unwrap();
        let manifest = ImageManifest {
            os,
            release: "26.04".into(),
            source_url: "https://example.invalid/x".into(),
            source_sha256: "0".repeat(64),
            built_utc: "2026-12-14T00:00:00Z".into(),
            firmware: "uefi".into(),
            disk_bytes: 1,
            idle_used_kb: 1,
            kernel: None,
            initrd: None,
            root: None,
            agent: Some(1),
            kind: None,
        };
        fs::write(
            dir.join("manifest.json"),
            serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();
    }

    fn kept(paths: &DataPaths, name: &str, os: GuestOs, disk: &[u8]) {
        let dir = paths.sandbox_dir(name);
        fs::create_dir_all(&dir).unwrap();
        save_sandbox_info(&dir, &SandboxInfo { os }).unwrap();
        fs::write(dir.join(DISK_FILE), disk).unwrap();
    }

    /// Stands in for qemu-img convert: copies the disk as it is.
    fn copy_flat(from: &Path, to: &Path) -> Result<()> {
        fs::copy(from, to)
            .map(|_| ())
            .map_err(|e| Error::io("copy", e))
    }

    fn no_check(_: &Path) -> Result<()> {
        Ok(())
    }

    fn export(paths: &DataPaths, name: &str, dest: &Path) -> Result<ShareHeader> {
        export_sandbox(
            paths,
            name,
            dest,
            "0.1.3",
            "2026-12-14T10:00:00Z",
            &copy_flat,
        )
    }

    #[test]
    fn a_shared_sandbox_opens_on_another_pc_with_the_same_disk() {
        let (_a, mine) = home();
        built(&mine, GuestOs::Ubuntu);
        let disk = qcow2(1 << 30);
        kept(&mine, "tools", GuestOs::Ubuntu, &disk);
        let out = tempfile::tempdir().unwrap();
        let file = out.path().join("My Tools.petribox");
        let header = export(&mine, "tools", &file).unwrap();
        assert_eq!(header.os, GuestOs::Ubuntu);
        assert_eq!(header.release, "26.04");
        assert_eq!(header.disk_bytes, disk.len() as u64);

        let (_b, theirs) = home();
        built(&theirs, GuestOs::Ubuntu);
        let (name, read) = import_sandbox(&theirs, &file, None, &no_check).unwrap();
        assert_eq!(name, "my-tools");
        assert_eq!(read, header);
        let dir = theirs.sandbox_dir("my-tools");
        assert_eq!(fs::read(dir.join(DISK_FILE)).unwrap(), disk);
        assert_eq!(
            load_sandbox_info(&dir).unwrap(),
            Some(SandboxInfo {
                os: GuestOs::Ubuntu
            })
        );
        assert!(!dir.join("disk.qcow2.partial").exists());
    }

    #[test]
    fn export_leaves_no_temporary_files_and_never_overwrites() {
        let (_a, paths) = home();
        kept(&paths, "tools", GuestOs::Ubuntu, &qcow2(1 << 20));
        let out = tempfile::tempdir().unwrap();
        let file = out.path().join("tools.petribox");
        export(&paths, "tools", &file).unwrap();
        let names: Vec<_> = fs::read_dir(out.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        assert_eq!(names, ["tools.petribox"]);
        let before = fs::read(&file).unwrap();
        assert!(export(&paths, "tools", &file).is_err());
        assert_eq!(fs::read(&file).unwrap(), before);
    }

    #[test]
    fn only_kept_sandboxes_of_built_in_systems_are_shared() {
        let (_a, paths) = home();
        let out = tempfile::tempdir().unwrap();
        let file = out.path().join("x.petribox");
        assert!(matches!(
            export(&paths, "nothing", &file),
            Err(Error::NoSuchSavedSandbox(_))
        ));
        kept(&paths, "mine", GuestOs::Custom, &qcow2(1 << 20));
        assert!(matches!(
            export(&paths, "mine", &file),
            Err(Error::Unsupported(_))
        ));
        assert!(!file.exists());
    }

    #[test]
    fn a_sandbox_that_is_running_is_not_exported() {
        let (_a, paths) = home();
        kept(&paths, "tools", GuestOs::Ubuntu, &qcow2(1 << 20));
        let _running = lock_sandbox(&paths.sandbox_dir("tools"), "tools").unwrap();
        let out = tempfile::tempdir().unwrap();
        let file = out.path().join("tools.petribox");
        assert!(matches!(
            export(&paths, "tools", &file),
            Err(Error::Busy(_))
        ));
        assert!(!file.exists());
    }

    fn shared(disk: &[u8]) -> (tempfile::TempDir, PathBuf) {
        let (d, paths) = home();
        kept(&paths, "tools", GuestOs::Ubuntu, disk);
        let file = d.path().join("tools.petribox");
        export(&paths, "tools", &file).unwrap();
        (d, file)
    }

    fn receiver() -> (tempfile::TempDir, DataPaths) {
        let (d, paths) = home();
        built(&paths, GuestOs::Ubuntu);
        (d, paths)
    }

    fn assert_refused(paths: &DataPaths, file: &Path, name: &str) -> String {
        let error = import_sandbox(paths, file, Some(name), &no_check).unwrap_err();
        assert!(matches!(error, Error::BadShare(_)), "{error}");
        assert!(!paths.sandbox_dir(name).exists(), "nothing is left behind");
        error.to_string()
    }

    #[test]
    fn a_changed_disk_is_refused() {
        let (_a, file) = shared(&qcow2(1 << 20));
        let mut bytes = fs::read(&file).unwrap();
        let last = bytes.len() - 1;
        bytes[last] ^= 1;
        fs::write(&file, bytes).unwrap();
        let (_b, theirs) = receiver();
        let said = assert_refused(&theirs, &file, "tools");
        assert!(said.contains("checksum"), "{said}");
    }

    #[test]
    fn a_cut_or_padded_file_is_refused() {
        let (_a, file) = shared(&qcow2(1 << 20));
        let bytes = fs::read(&file).unwrap();
        let (_b, theirs) = receiver();
        fs::write(&file, &bytes[..bytes.len() - 10]).unwrap();
        assert!(assert_refused(&theirs, &file, "tools").contains("cut short"));
        let mut more = bytes.clone();
        more.extend_from_slice(b"extra");
        fs::write(&file, more).unwrap();
        assert!(assert_refused(&theirs, &file, "tools").contains("more data"));
    }

    #[test]
    fn a_file_that_is_not_a_shared_sandbox_is_refused() {
        let (_b, theirs) = receiver();
        let d = tempfile::tempdir().unwrap();
        let file = d.path().join("x.petribox");
        fs::write(&file, qcow2(1 << 20)).unwrap();
        assert!(assert_refused(&theirs, &file, "x").contains("not a shared"));
        let mut huge = MAGIC.to_vec();
        huge.extend_from_slice(&u32::MAX.to_le_bytes());
        fs::write(&file, huge).unwrap();
        assert!(assert_refused(&theirs, &file, "x").contains("wrong size"));
    }

    fn package(header: &serde_json::Value, disk: &[u8]) -> Vec<u8> {
        let text = serde_json::to_vec(header).unwrap();
        let mut bytes = MAGIC.to_vec();
        bytes.extend_from_slice(&(text.len() as u32).to_le_bytes());
        bytes.extend_from_slice(&text);
        bytes.extend_from_slice(disk);
        bytes
    }

    fn header_for(disk: &[u8]) -> serde_json::Value {
        serde_json::json!({
            "format": 1, "os": "ubuntu", "release": "26.04",
            "disk_sha256": hex(&Sha256::digest(disk)), "disk_bytes": disk.len(),
            "created_utc": "2026-12-14T10:00:00Z", "petribox": "0.1.3"
        })
    }

    #[test]
    fn a_disk_that_points_at_a_file_of_this_pc_is_refused() {
        let (_b, theirs) = receiver();
        let d = tempfile::tempdir().unwrap();
        let file = d.path().join("x.petribox");

        let mut backing = qcow2(1 << 20);
        backing[8..16].copy_from_slice(&512u64.to_be_bytes());
        backing[16..20].copy_from_slice(&9u32.to_be_bytes());
        backing.extend_from_slice(b"C:\\secret");
        fs::write(&file, package(&header_for(&backing), &backing)).unwrap();
        assert!(assert_refused(&theirs, &file, "x").contains("points at another file"));

        let mut external = qcow2(1 << 20);
        external[72..80].copy_from_slice(&0b100u64.to_be_bytes());
        fs::write(&file, package(&header_for(&external), &external)).unwrap();
        assert!(assert_refused(&theirs, &file, "x").contains("another file"));

        let raw = vec![0u8; 4096];
        fs::write(&file, package(&header_for(&raw), &raw)).unwrap();
        assert!(assert_refused(&theirs, &file, "x").contains("not a disk"));
    }

    #[test]
    fn a_newer_format_or_another_system_is_refused() {
        let (_b, theirs) = receiver();
        let d = tempfile::tempdir().unwrap();
        let file = d.path().join("x.petribox");
        let disk = qcow2(1 << 20);
        let mut newer = header_for(&disk);
        newer["format"] = 2.into();
        newer["extra"] = "from the future".into();
        fs::write(&file, package(&newer, &disk)).unwrap();
        assert!(assert_refused(&theirs, &file, "x").contains("newer Petribox"));
        let mut custom = header_for(&disk);
        custom["os"] = "custom".into();
        fs::write(&file, package(&custom, &disk)).unwrap();
        assert!(assert_refused(&theirs, &file, "x").contains("does not open"));
    }

    #[test]
    fn import_never_touches_a_sandbox_that_exists() {
        let (_a, file) = shared(&qcow2(1 << 20));
        let (_b, theirs) = receiver();
        kept(&theirs, "tools", GuestOs::Ubuntu, b"mine");
        let error = import_sandbox(&theirs, &file, Some("tools"), &no_check).unwrap_err();
        assert!(error.to_string().contains("exists already"), "{error}");
        assert_eq!(
            fs::read(theirs.sandbox_dir("tools").join(DISK_FILE)).unwrap(),
            b"mine"
        );
    }

    #[test]
    fn import_needs_the_system_set_up_first() {
        let (_a, file) = shared(&qcow2(1 << 20));
        let (_b, theirs) = home();
        assert!(matches!(
            import_sandbox(&theirs, &file, None, &no_check),
            Err(Error::MissingImage(GuestOs::Ubuntu))
        ));
        assert!(!theirs.sandbox_dir("tools").exists());
    }

    #[test]
    fn a_disk_qemu_img_finds_broken_is_not_kept() {
        let (_a, file) = shared(&qcow2(1 << 20));
        let (_b, theirs) = receiver();
        let broken = |_: &Path| Err(bad("qemu-img found errors"));
        assert!(import_sandbox(&theirs, &file, Some("tools"), &broken).is_err());
        assert!(!theirs.sandbox_dir("tools").exists());
    }

    #[test]
    fn sharing_says_what_goes_into_the_file() {
        for os in [GuestOs::Ubuntu, GuestOs::Windows11] {
            assert!(notice(os).contains("browser history"));
        }
        assert!(notice(GuestOs::Windows11).contains("your own PCs"));
    }

    #[test]
    fn names_are_made_from_file_names() {
        let os = GuestOs::Ubuntu;
        assert_eq!(
            name_from_file(Path::new("My Tools.petribox"), os),
            "my-tools"
        );
        assert_eq!(name_from_file(Path::new("--a__b--.petribox"), os), "a-b");
        assert_eq!(
            name_from_file(Path::new("שלום.petribox"), os),
            "shared-ubuntu"
        );
        // Windows reads con as a device, so it is never a folder name.
        assert_eq!(
            name_from_file(Path::new("CON.petribox"), os),
            "shared-ubuntu"
        );
    }
}
