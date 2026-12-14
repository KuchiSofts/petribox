//! What is written down on disk about images and about sandboxes that keep
//! their data.

use crate::control::{Request, request};
use crate::paths::DataPaths;
use crate::rundir::{LOCKLESS_GRACE, list_ids, sweep};
use crate::spec::GuestOs;
use crate::supervisor::lock_sandbox;
use crate::{Error, Result};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const SANDBOX_FILE: &str = "sandbox.json";
const MANIFEST_FILE: &str = "manifest.json";
/// How long a running sandbox gets to say which system it runs.
const ASK_TIMEOUT: Duration = Duration::from_secs(1);

/// What is written beside a built image. An image counts as built once
/// this file exists.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct ImageManifest {
    pub os: GuestOs,
    pub release: String,
    /// Where the system came from, and the checksum it was verified with.
    pub source_url: String,
    pub source_sha256: String,
    pub built_utc: String,
    /// The firmware the image was installed under: `uefi` or `bios`.
    pub firmware: String,
    pub disk_bytes: u64,
    /// Memory in use, in KiB, once the desktop had settled.
    pub idle_used_kb: u64,
    /// The guest's kernel, and for older images its initial ramdisk,
    /// copied beside the disk so that QEMU can start the kernel itself.
    /// File names in the image folder. Images built before this was added
    /// have none.
    #[serde(default)]
    pub kernel: Option<String>,
    #[serde(default)]
    pub initrd: Option<String>,
    /// How the kernel finds the root file system, such as `LABEL=cloudimg-rootfs`.
    #[serde(default)]
    pub root: Option<String>,
    /// The guest agent's protocol version in the image. Images built before
    /// the agent existed have none.
    #[serde(default)]
    pub agent: Option<u32>,
    /// What the user said the system is, for an image installed from their
    /// own ISO. Images Petribox builds have none.
    #[serde(default)]
    pub kind: Option<crate::spec::SystemKind>,
}

/// The files for starting an image's kernel directly.
#[derive(Clone, Debug, PartialEq)]
pub struct BootFiles {
    pub kernel: PathBuf,
    /// `None` when the kernel mounts its root file system by itself.
    pub initrd: Option<PathBuf>,
    pub root: String,
}

/// The image's kernel, and its ramdisk when the manifest names one, if the
/// files named are there. Only plain file names in the image folder count, and only a root
/// of one word, so a changed manifest cannot point QEMU elsewhere or add
/// to the kernel's command line.
pub fn boot_files(paths: &DataPaths, manifest: &ImageManifest) -> Option<BootFiles> {
    let dir = paths.image_dir(manifest.os);
    let file = |name: &Option<String>| {
        let name = name.as_deref()?;
        let plain = Path::new(name).file_name().is_some_and(|n| n == name);
        let path = dir.join(name);
        (plain && path.is_file()).then_some(path)
    };
    let root = manifest.root.as_deref()?;
    let one_word = !root.is_empty() && !root.chars().any(char::is_whitespace);
    Some(BootFiles {
        kernel: file(&manifest.kernel)?,
        initrd: match &manifest.initrd {
            None => None,
            name => Some(file(name)?),
        },
        root: one_word.then(|| root.to_string())?,
    })
}

/// Reads `images/<os>/manifest.json`. `None` when that image is not built.
pub fn load_manifest(paths: &DataPaths, os: GuestOs) -> Result<Option<ImageManifest>> {
    read_json(&paths.image_dir(os).join(MANIFEST_FILE))
}

/// Whether sandboxes of `os` have the Petribox agent. Every system Petribox
/// builds has it; the user's own system has it only when Petribox installed
/// it, as for a trimmed Windows.
pub fn has_agent(paths: &DataPaths, os: GuestOs) -> bool {
    os != GuestOs::Custom
        || load_manifest(paths, os)
            .ok()
            .flatten()
            .is_some_and(|m| m.agent.is_some())
}

pub fn list_images(paths: &DataPaths) -> Result<Vec<ImageManifest>> {
    let mut images = Vec::new();
    for os in GuestOs::ALL {
        images.extend(load_manifest(paths, os)?);
    }
    Ok(images)
}

/// `ImageExists` when the image of `os` is built, or when its disk is there
/// without a manifest. Sandboxes that keep their data are made on that disk,
/// so a build must never write over it.
pub fn check_not_built(paths: &DataPaths, os: GuestOs) -> Result<()> {
    if paths.golden_disk(os).exists() || load_manifest(paths, os)?.is_some() {
        return Err(Error::ImageExists(os));
    }
    Ok(())
}

/// The names of the kept sandboxes whose disk was made on the image of `os`.
/// A sandbox whose record cannot be read counts, to be on the safe side.
fn kept_sandboxes_on(paths: &DataPaths, os: GuestOs) -> Result<Vec<String>> {
    let entries = match fs::read_dir(paths.sandboxes()) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(Error::io("reading the sandboxes folder", e)),
    };
    let mut names = Vec::new();
    for entry in entries.flatten() {
        let uses_it = match load_sandbox_info(&entry.path()) {
            Ok(Some(info)) => info.os == os,
            Ok(None) => false,
            Err(_) => true,
        };
        if uses_it {
            names.push(entry.file_name().to_string_lossy().into_owned());
        }
    }
    names.sort();
    Ok(names)
}

/// The ids of the running sandboxes that use the image of `os`. One that
/// does not answer counts, to be on the safe side.
fn running_sandboxes_on(paths: &DataPaths, os: GuestOs) -> Result<Vec<String>> {
    sweep(paths, LOCKLESS_GRACE)?;
    let mut ids = list_ids(paths)?;
    ids.retain(|id| {
        let status = request(&paths.run().join(id), &Request::Status, ASK_TIMEOUT);
        status.map_or(true, |status| status.os == os)
    });
    Ok(ids)
}

/// Deletes the image of `os` with everything in its folder, the download
/// included. Refuses with `Busy` while a sandbox needs the image.
pub fn remove_image(paths: &DataPaths, os: GuestOs) -> Result<()> {
    let dir = paths.image_dir(os);
    if !dir.is_dir() {
        return Err(Error::MissingImage(os));
    }
    let kept = kept_sandboxes_on(paths, os)?;
    if !kept.is_empty() {
        let names = kept.join(", ");
        return Err(Error::Busy(format!(
            "the {os} image (kept sandboxes made on it: {names})"
        )));
    }
    let running = running_sandboxes_on(paths, os)?;
    if !running.is_empty() {
        let ids = running.join(", ");
        return Err(Error::Busy(format!(
            "the {os} image (running sandboxes: {ids})"
        )));
    }
    // A build holds this lock from its first step to its last.
    drop(lock_sandbox(
        &dir,
        &format!("the {os} image (a build of it is running)"),
    )?);
    // The built disk is read-only. Deleting it works all the same.
    fs::remove_dir_all(&dir).map_err(|e| Error::io("deleting the image", e))
}

/// The temporary files of an image build. Dropping this deletes them, so a
/// build that fails leaves nothing that could pass for an image.
pub struct PartialImage {
    dir: PathBuf,
    files: Vec<PathBuf>,
    kept: Vec<PathBuf>,
    committed: bool,
}

impl PartialImage {
    pub fn new(dir: &Path) -> Self {
        PartialImage {
            dir: dir.to_path_buf(),
            files: Vec::new(),
            kept: Vec::new(),
            committed: false,
        }
    }

    /// Marks `file` as part of the image: it stays once the image is
    /// committed and is deleted if the build fails before that.
    pub fn keep(&mut self, file: &Path) {
        self.kept.push(file.to_path_buf());
    }

    /// Marks `file` as temporary. It need not exist yet.
    pub fn track(&mut self, file: &Path) {
        self.files.push(file.to_path_buf());
    }

    /// Writes the manifest, which is what makes the image count as built.
    /// The temporary files are deleted either way.
    pub fn commit(mut self, manifest: &ImageManifest) -> Result<()> {
        write_json(&self.dir.join(MANIFEST_FILE), manifest)?;
        self.committed = true;
        Ok(())
    }
}

impl Drop for PartialImage {
    fn drop(&mut self) {
        let kept = if self.committed {
            &[][..]
        } else {
            &self.kept[..]
        };
        for file in self.files.iter().chain(kept) {
            let _ = fs::remove_file(file);
        }
    }
}

/// A point in time as text, for example `2026-12-07T10:00:00Z`.
pub fn utc_timestamp(time: SystemTime) -> String {
    let seconds = time
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs());
    let (days, rest) = (seconds / 86_400, seconds % 86_400);
    // Days since 1970-01-01 to a calendar date, after Howard Hinnant's
    // `civil_from_days`. Every value below is zero or more.
    let shifted = days + 719_468;
    let (era, day_of_era) = (shifted / 146_097, shifted % 146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    };
    let year = year_of_era + era * 400 + u64::from(month <= 2);
    let (hours, minutes, secs) = (rest / 3600, rest / 60 % 60, rest % 60);
    format!("{year:04}-{month:02}-{day:02}T{hours:02}:{minutes:02}:{secs:02}Z")
}

/// What is kept beside the disk of a sandbox that keeps its data.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct SandboxInfo {
    /// The system on the disk. The disk only works with that system's image.
    pub os: GuestOs,
}

/// Reads `sandbox.json` from the folder of a kept sandbox. `None` when the
/// folder has none.
pub fn load_sandbox_info(dir: &Path) -> Result<Option<SandboxInfo>> {
    read_json(&dir.join(SANDBOX_FILE))
}

/// A kept sandbox stored under `<data>/sandboxes/<name>`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeptSandbox {
    pub name: String,
    pub os: Option<GuestOs>,
}

/// Every kept sandbox in `<data>/sandboxes/`, sorted by name.
pub fn list_kept_sandboxes(paths: &DataPaths) -> Result<Vec<KeptSandbox>> {
    let entries = match fs::read_dir(paths.sandboxes()) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(Error::io("reading the sandboxes folder", e)),
    };
    let mut found = Vec::new();
    for entry in entries.flatten() {
        if !entry.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if crate::config::check_sandbox_name(&name).is_err() {
            continue;
        }
        let os = load_sandbox_info(&entry.path())
            .ok()
            .flatten()
            .map(|i| i.os);
        found.push(KeptSandbox { name, os });
    }
    found.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(found)
}

/// Deletes a kept sandbox after verifying its name and taking its lock.
pub fn reset_sandbox(paths: &DataPaths, name: &str) -> Result<()> {
    crate::config::check_sandbox_name(name)?;
    let dir = paths.sandbox_dir(name);
    if !dir.is_dir() {
        return Err(Error::NoSuchSavedSandbox(name.to_string()));
    }
    drop(lock_sandbox(&dir, name)?);
    fs::remove_dir_all(&dir).map_err(|e| Error::io("deleting the sandbox", e))
}

pub fn save_sandbox_info(dir: &Path, info: &SandboxInfo) -> Result<()> {
    write_json(&dir.join(SANDBOX_FILE), info)
}

fn file_name(path: &Path) -> String {
    let name = path.file_name().unwrap_or(path.as_os_str());
    name.to_string_lossy().into_owned()
}

fn read_json<T: DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    let context = || format!("reading {}", file_name(path));
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(Error::io(context(), e)),
    };
    let parsed = serde_json::from_str(&text);
    parsed
        .map(Some)
        .map_err(|e| Error::io(context(), io::Error::new(io::ErrorKind::InvalidData, e)))
}

/// Writes the whole file under another name and then renames it, so a crash
/// never leaves half a file under the real name.
fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let context = || format!("writing {}", file_name(path));
    let mut text = serde_json::to_string(value).expect("stored types hold plain data");
    text.push('\n');
    let partial = path.with_extension("json.partial");
    let written = fs::write(&partial, text).and_then(|()| fs::rename(&partial, path));
    if written.is_err() {
        let _ = fs::remove_file(&partial);
    }
    written.map_err(|e| Error::io(context(), e))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spec::GuestOs;
    use std::fs;

    #[test]
    fn an_old_manifest_has_no_kind() {
        let text = serde_json::to_string(&manifest()).unwrap();
        let mut value: serde_json::Value = serde_json::from_str(&text).unwrap();
        value.as_object_mut().unwrap().remove("kind");
        let old: ImageManifest = serde_json::from_value(value).unwrap();
        assert_eq!(old.kind, None);
        let mut custom = manifest();
        custom.kind = Some(crate::spec::SystemKind::Windows);
        let text = serde_json::to_string(&custom).unwrap();
        assert!(text.contains(r#""kind":"windows""#), "{text}");
    }

    #[test]
    fn sandbox_info_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(load_sandbox_info(dir.path()).unwrap(), None);
        let info = SandboxInfo {
            os: GuestOs::Ubuntu,
        };
        save_sandbox_info(dir.path(), &info).unwrap();
        assert_eq!(load_sandbox_info(dir.path()).unwrap(), Some(info));
        let text = fs::read_to_string(dir.path().join("sandbox.json")).unwrap();
        assert_eq!(text.trim(), r#"{"os":"ubuntu"}"#);
        let left: Vec<_> = fs::read_dir(dir.path()).unwrap().collect();
        assert_eq!(left.len(), 1, "no temporary file stays behind");
    }

    #[test]
    fn saving_again_replaces_the_file() {
        let dir = tempfile::tempdir().unwrap();
        save_sandbox_info(
            dir.path(),
            &SandboxInfo {
                os: GuestOs::Ubuntu,
            },
        )
        .unwrap();
        save_sandbox_info(
            dir.path(),
            &SandboxInfo {
                os: GuestOs::Android,
            },
        )
        .unwrap();
        let info = load_sandbox_info(dir.path()).unwrap().unwrap();
        assert_eq!(info.os, GuestOs::Android);
    }

    #[test]
    fn damaged_sandbox_info_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("sandbox.json"), "{").unwrap();
        assert!(load_sandbox_info(dir.path()).is_err());
    }

    use crate::Error;
    use crate::paths::DataPaths;
    use std::time::{Duration, UNIX_EPOCH};

    fn home() -> (tempfile::TempDir, DataPaths) {
        let dir = tempfile::tempdir().unwrap();
        let paths = DataPaths {
            root: dir.path().into(),
        };
        (dir, paths)
    }

    #[test]
    fn a_custom_image_has_the_agent_only_when_petribox_put_it_there() {
        let d = tempfile::tempdir().unwrap();
        let paths = DataPaths {
            root: d.path().to_path_buf(),
        };
        assert!(has_agent(&paths, GuestOs::Ubuntu));
        assert!(!has_agent(&paths, GuestOs::Custom), "no image yet");
        let mut custom = manifest();
        custom.os = GuestOs::Custom;
        fs::create_dir_all(paths.image_dir(GuestOs::Custom)).unwrap();
        let mut partial = PartialImage::new(&paths.image_dir(GuestOs::Custom));
        partial.track(&paths.image_dir(GuestOs::Custom).join("x"));
        partial.commit(&custom).unwrap();
        assert!(!has_agent(&paths, GuestOs::Custom), "installed by hand");
        custom.agent = Some(1);
        PartialImage::new(&paths.image_dir(GuestOs::Custom))
            .commit(&custom)
            .unwrap();
        assert!(has_agent(&paths, GuestOs::Custom), "a trimmed Windows");
    }

    fn manifest() -> ImageManifest {
        ImageManifest {
            os: GuestOs::Ubuntu,
            release: "26.04".into(),
            source_url: "https://example.com/u.img".into(),
            source_sha256: "ab".repeat(32),
            built_utc: "2026-12-07T10:00:00Z".into(),
            firmware: "uefi".into(),
            disk_bytes: 3_000_000_000,
            idle_used_kb: 600_000,
            kernel: None,
            initrd: None,
            root: None,
            agent: None,
            kind: None,
        }
    }

    fn with_boot_files(kernel: &str, initrd: &str, root: &str) -> ImageManifest {
        ImageManifest {
            kernel: Some(kernel.into()),
            initrd: Some(initrd.into()),
            root: Some(root.into()),
            ..manifest()
        }
    }

    #[test]
    fn kept_files_are_deleted_unless_the_image_is_committed() {
        let (_dir, paths) = home();
        let image = paths.image_dir(GuestOs::Ubuntu);
        fs::create_dir_all(&image).unwrap();
        let kernel = image.join("vmlinuz");
        for commit in [false, true] {
            fs::write(&kernel, "k").unwrap();
            let mut partial = PartialImage::new(&image);
            partial.keep(&kernel);
            if commit {
                partial.commit(&manifest()).unwrap();
            } else {
                drop(partial);
            }
            assert_eq!(kernel.exists(), commit);
        }
    }

    #[test]
    fn a_manifest_from_before_direct_boot_still_loads() {
        let (_dir, paths) = home();
        let image = paths.image_dir(GuestOs::Ubuntu);
        fs::create_dir_all(&image).unwrap();
        let mut old = serde_json::to_value(manifest()).unwrap();
        for key in ["kernel", "initrd", "root"] {
            old.as_object_mut().unwrap().remove(key);
        }
        fs::write(image.join("manifest.json"), old.to_string()).unwrap();
        let loaded = load_manifest(&paths, GuestOs::Ubuntu).unwrap().unwrap();
        assert_eq!(loaded, manifest());
        assert!(boot_files(&paths, &loaded).is_none());
    }

    #[test]
    fn boot_files_are_found_beside_the_disk() {
        let (_dir, paths) = home();
        let image = paths.image_dir(GuestOs::Ubuntu);
        fs::create_dir_all(&image).unwrap();
        fs::write(image.join("vmlinuz"), "k").unwrap();
        fs::write(image.join("initrd.img"), "i").unwrap();
        let m = with_boot_files("vmlinuz", "initrd.img", "LABEL=cloudimg-rootfs");
        let found = boot_files(&paths, &m).unwrap();
        assert_eq!(found.kernel, image.join("vmlinuz"));
        assert_eq!(found.initrd, Some(image.join("initrd.img")));
        assert_eq!(found.root, "LABEL=cloudimg-rootfs");
    }

    #[test]
    fn a_kernel_can_start_without_a_ramdisk() {
        let (_dir, paths) = home();
        let image = paths.image_dir(GuestOs::Ubuntu);
        fs::create_dir_all(&image).unwrap();
        fs::write(image.join("vmlinuz"), "k").unwrap();
        let m = ImageManifest {
            kernel: Some("vmlinuz".into()),
            root: Some("/dev/vda1".into()),
            ..manifest()
        };
        let found = boot_files(&paths, &m).unwrap();
        assert_eq!(found.initrd, None);
        assert_eq!(found.root, "/dev/vda1");
        // A ramdisk the manifest names must be there.
        let missing = with_boot_files("vmlinuz", "initrd.img", "/dev/vda1");
        assert!(boot_files(&paths, &missing).is_none());
    }

    /// The manifest is a file anyone with the user's rights can edit. It
    /// must not point QEMU at a file outside the image folder, or add
    /// words to the kernel's command line.
    #[test]
    fn boot_files_must_be_plain_names_in_the_image_folder() {
        let (_dir, paths) = home();
        let image = paths.image_dir(GuestOs::Ubuntu);
        fs::create_dir_all(&image).unwrap();
        fs::write(image.join("vmlinuz"), "k").unwrap();
        fs::write(image.join("initrd.img"), "i").unwrap();
        // Every file named below exists, so only the name check refuses it.
        fs::create_dir_all(image.join("sub")).unwrap();
        fs::write(image.join("sub").join("initrd.img"), "i").unwrap();
        fs::write(image.parent().unwrap().join("vmlinuz"), "k").unwrap();
        let outside = image.parent().unwrap().join("elsewhere");
        fs::write(&outside, "k").unwrap();
        let outside = outside.to_str().unwrap();
        let root = "LABEL=cloudimg-rootfs";
        for bad in [
            with_boot_files("../vmlinuz", "initrd.img", root),
            with_boot_files("vmlinuz", "sub/initrd.img", root),
            with_boot_files(outside, "initrd.img", root),
            with_boot_files("", "initrd.img", root),
            with_boot_files("missing", "initrd.img", root),
            with_boot_files("vmlinuz", "initrd.img", "LABEL=x init=/bin/sh"),
            with_boot_files("vmlinuz", "initrd.img", ""),
        ] {
            assert!(boot_files(&paths, &bad).is_none(), "{bad:?}");
        }
    }

    /// An image folder with a disk and a manifest, as a build leaves it.
    fn built_image(paths: &DataPaths) {
        let dir = paths.image_dir(GuestOs::Ubuntu);
        fs::create_dir_all(dir.join("download")).unwrap();
        fs::write(dir.join("download").join("u.img"), "cache").unwrap();
        let disk = paths.golden_disk(GuestOs::Ubuntu);
        fs::write(&disk, "disk").unwrap();
        let mut read_only = fs::metadata(&disk).unwrap().permissions();
        read_only.set_readonly(true);
        fs::set_permissions(&disk, read_only).unwrap();
        PartialImage::new(&dir).commit(&manifest()).unwrap();
    }

    #[test]
    fn dropped_guard_removes_partial_image() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("disk.partial.qcow2");
        fs::write(&f, "x").unwrap();
        {
            let mut g = PartialImage::new(d.path());
            g.track(&f);
            g.track(&d.path().join("never-made.img"));
        }
        assert!(!f.exists() && !d.path().join("manifest.json").exists());
    }

    #[test]
    fn a_failed_build_removes_its_read_only_files_too() {
        let d = tempfile::tempdir().unwrap();
        let golden = d.path().join("golden.qcow2");
        fs::write(&golden, "x").unwrap();
        let mut read_only = fs::metadata(&golden).unwrap().permissions();
        read_only.set_readonly(true);
        fs::set_permissions(&golden, read_only).unwrap();
        {
            let mut g = PartialImage::new(d.path());
            g.keep(&golden);
        }
        assert!(
            !golden.exists(),
            "a sealed disk without a manifest stays behind"
        );
    }

    #[test]
    fn committed_guard_writes_the_manifest() {
        let (_d, paths) = home();
        let dir = paths.image_dir(GuestOs::Ubuntu);
        fs::create_dir_all(&dir).unwrap();
        let (partial, seed) = (dir.join("disk.partial.qcow2"), dir.join("seed.img"));
        fs::write(&partial, "x").unwrap();
        fs::write(&seed, "y").unwrap();
        fs::write(paths.golden_disk(GuestOs::Ubuntu), "disk").unwrap();
        let mut guard = PartialImage::new(&dir);
        guard.track(&partial);
        guard.track(&seed);
        guard.commit(&manifest()).unwrap();
        assert_eq!(
            load_manifest(&paths, GuestOs::Ubuntu).unwrap(),
            Some(manifest())
        );
        assert!(
            !partial.exists() && !seed.exists(),
            "the temporary files are gone"
        );
        assert!(
            paths.golden_disk(GuestOs::Ubuntu).exists(),
            "the image stays"
        );
    }

    #[test]
    fn images_are_listed_from_their_manifests() {
        let (_d, paths) = home();
        assert_eq!(load_manifest(&paths, GuestOs::Ubuntu).unwrap(), None);
        assert!(list_images(&paths).unwrap().is_empty());
        built_image(&paths);
        assert_eq!(list_images(&paths).unwrap(), [manifest()]);
    }

    #[test]
    fn remove_deletes_the_whole_image_folder() {
        let (_d, paths) = home();
        built_image(&paths);
        remove_image(&paths, GuestOs::Ubuntu).unwrap();
        assert!(!paths.image_dir(GuestOs::Ubuntu).exists());
        assert!(list_images(&paths).unwrap().is_empty());
        let again = remove_image(&paths, GuestOs::Ubuntu);
        assert!(matches!(again, Err(Error::MissingImage(GuestOs::Ubuntu))));
    }

    #[test]
    fn remove_refuses_while_a_persistent_sandbox_uses_it() {
        let (_d, paths) = home();
        built_image(&paths);
        for (name, os) in [("box-1", GuestOs::Ubuntu), ("other", GuestOs::Android)] {
            let dir = paths.sandbox_dir(name);
            fs::create_dir_all(&dir).unwrap();
            save_sandbox_info(&dir, &SandboxInfo { os }).unwrap();
        }
        let refused = remove_image(&paths, GuestOs::Ubuntu);
        let Err(Error::Busy(said)) = refused else {
            panic!("expected Busy")
        };
        assert!(said.contains("box-1") && !said.contains("other"), "{said}");
        assert!(paths.golden_disk(GuestOs::Ubuntu).exists());

        fs::remove_dir_all(paths.sandbox_dir("box-1")).unwrap();
        remove_image(&paths, GuestOs::Ubuntu).unwrap();
        assert!(!paths.golden_disk(GuestOs::Ubuntu).exists());
    }

    #[test]
    fn remove_refuses_while_a_sandbox_runs() {
        let (_d, paths) = home();
        built_image(&paths);
        let run = crate::rundir::RunDir::create(&paths).unwrap();
        let refused = remove_image(&paths, GuestOs::Ubuntu);
        let Err(Error::Busy(said)) = refused else {
            panic!("expected Busy")
        };
        assert!(said.contains(&run.id), "{said}");
        run.remove().unwrap();
        remove_image(&paths, GuestOs::Ubuntu).unwrap();
    }

    #[test]
    fn an_image_counts_as_built_by_its_disk_or_by_its_manifest() {
        let (_d, paths) = home();
        check_not_built(&paths, GuestOs::Ubuntu).unwrap();
        let dir = paths.image_dir(GuestOs::Ubuntu);
        fs::create_dir_all(dir.join("download")).unwrap();
        check_not_built(&paths, GuestOs::Ubuntu).unwrap();

        let exists = |paths: &DataPaths| {
            matches!(
                check_not_built(paths, GuestOs::Ubuntu),
                Err(Error::ImageExists(GuestOs::Ubuntu))
            )
        };
        fs::write(paths.golden_disk(GuestOs::Ubuntu), "disk").unwrap();
        assert!(exists(&paths), "a disk without a manifest");
        fs::remove_file(paths.golden_disk(GuestOs::Ubuntu)).unwrap();
        PartialImage::new(&dir).commit(&manifest()).unwrap();
        assert!(exists(&paths), "a manifest without a disk");
    }

    #[test]
    fn remove_refuses_while_the_image_is_being_built() {
        let (_d, paths) = home();
        built_image(&paths);
        let dir = paths.image_dir(GuestOs::Ubuntu);
        let build = crate::supervisor::lock_sandbox(&dir, "a build").unwrap();
        let refused = remove_image(&paths, GuestOs::Ubuntu);
        assert!(matches!(refused, Err(Error::Busy(_))));
        assert!(paths.golden_disk(GuestOs::Ubuntu).exists());
        drop(build);
        remove_image(&paths, GuestOs::Ubuntu).unwrap();
        assert!(!dir.exists());
    }

    #[test]
    fn a_dropped_guard_also_removes_a_read_only_file() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("disk.sealed.qcow2");
        fs::write(&f, "x").unwrap();
        let mut read_only = fs::metadata(&f).unwrap().permissions();
        read_only.set_readonly(true);
        fs::set_permissions(&f, read_only).unwrap();
        PartialImage::new(d.path()).track(&f);
        let mut guard = PartialImage::new(d.path());
        guard.track(&f);
        drop(guard);
        assert!(!f.exists());
    }

    #[test]
    fn timestamps_are_utc_text() {
        let at = |seconds: u64| utc_timestamp(UNIX_EPOCH + Duration::from_secs(seconds));
        assert_eq!(at(0), "1970-01-01T00:00:00Z");
        assert_eq!(at(951_782_400), "2000-02-29T00:00:00Z");
        assert_eq!(at(1_700_000_000), "2023-11-14T22:13:20Z");
        assert_eq!(at(4_102_444_799), "2099-12-31T23:59:59Z");
    }

    #[test]
    fn list_and_reset_kept_sandboxes() {
        let (_d, paths) = home();
        assert!(list_kept_sandboxes(&paths).unwrap().is_empty());

        let beta = paths.sandbox_dir("beta");
        let alpha = paths.sandbox_dir("alpha");
        let ignored = paths.sandboxes().join("..bad");
        fs::create_dir_all(&beta).unwrap();
        fs::create_dir_all(&alpha).unwrap();
        fs::create_dir_all(&ignored).unwrap();
        save_sandbox_info(
            &alpha,
            &SandboxInfo {
                os: GuestOs::Ubuntu,
            },
        )
        .unwrap();

        let kept = list_kept_sandboxes(&paths).unwrap();
        assert_eq!(
            kept,
            vec![
                KeptSandbox {
                    name: "alpha".into(),
                    os: Some(GuestOs::Ubuntu),
                },
                KeptSandbox {
                    name: "beta".into(),
                    os: None,
                },
            ]
        );

        // Busy sandbox cannot be reset while locked.
        let lock = crate::supervisor::lock_sandbox(&alpha, "alpha").unwrap();
        assert!(matches!(
            reset_sandbox(&paths, "alpha"),
            Err(Error::Busy(_))
        ));
        drop(lock);

        reset_sandbox(&paths, "alpha").unwrap();
        assert!(!alpha.exists());
        assert!(matches!(
            reset_sandbox(&paths, "alpha"),
            Err(Error::NoSuchSavedSandbox(_))
        ));
        assert!(matches!(
            reset_sandbox(&paths, "../escape"),
            Err(Error::Config { .. })
        ));
    }
}
