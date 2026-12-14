//! The user's own system, installed by hand from their own ISO and kept
//! exactly as they set it up (`petri image build custom --iso <file>`).
//!
//! The install itself is a supervised run (see `Install` in
//! `petribox_core::engine`); this module makes its files before it and
//! turns the disk into the `custom` image after it.

use crate::image_ubuntu::{check_cancel, seal};
use crate::locate::QemuInstall;
use crate::vm::{VARS_FILE, qemu_img};
use petribox_core::engine::Install;
use petribox_core::fetch::sha256_file;
use petribox_core::images::{ImageManifest, PartialImage, check_not_built, utc_timestamp};
use petribox_core::paths::DataPaths;
use petribox_core::spec::{GuestOs, SystemKind};
use petribox_core::supervisor::lock_sandbox;
use petribox_core::text::for_terminal;
use petribox_core::{Error, Result};
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::SystemTime;

const OS: GuestOs = GuestOs::Custom;
const BUILD_LOCK: &str = "the custom image (an install of it is running)";
/// The most of the ISO's file name kept as the image's release.
const RELEASE_CHARS: usize = 64;

/// What the user asked for.
#[derive(Clone, Debug)]
pub struct CustomBuild {
    pub iso: PathBuf,
    pub kind: SystemKind,
    /// `uefi` or `bios`.
    pub firmware: String,
    /// The size of the new disk, as qemu-img takes it, such as `64G`.
    pub disk_size: String,
}

/// Refuses anything but an existing file whose name ends in `.iso`.
pub fn check_iso(iso: &Path) -> Result<()> {
    let is_iso = iso
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("iso"));
    if !is_iso {
        return Err(Error::config(
            "iso",
            "expected a file whose name ends in .iso",
        ));
    }
    if !iso.is_file() {
        return Err(Error::config("iso", "there is no such file"));
    }
    Ok(())
}

/// The ISO's file name, made safe to show: control characters removed and
/// cut to `RELEASE_CHARS` characters. The folder it is in is never kept.
pub fn release_name(iso: &Path) -> String {
    let name = iso
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    for_terminal(&name)
        .chars()
        .filter(|c| !c.is_control())
        .take(RELEASE_CHARS)
        .collect()
}

/// The manifest of an installed system. The ISO's path is not in it: only
/// its file name, which says what was installed without saying where the
/// user keeps it.
fn manifest(
    build: &CustomBuild,
    sha256: String,
    disk_bytes: u64,
    now: SystemTime,
) -> ImageManifest {
    let release = release_name(&build.iso);
    ImageManifest {
        os: OS,
        source_url: format!("file:{release}"),
        release,
        source_sha256: sha256,
        built_utc: utc_timestamp(now),
        firmware: build.firmware.clone(),
        disk_bytes,
        idle_used_kb: 0,
        kernel: None,
        initrd: None,
        root: None,
        agent: None,
        kind: Some(build.kind),
    }
}

/// The files of an install, all in the image folder.
struct InstallFiles {
    disk: PathBuf,
    vars: PathBuf,
    sealed: PathBuf,
}

impl InstallFiles {
    fn new(dir: &Path) -> InstallFiles {
        InstallFiles {
            disk: dir.join("install.qcow2"),
            vars: dir.join("install-vars.fd"),
            sealed: dir.join("disk.sealed.qcow2"),
        }
    }

    fn all(&self) -> [&PathBuf; 3] {
        [&self.disk, &self.vars, &self.sealed]
    }
}

/// An install that is ready to run. Dropping it without `finish` removes
/// everything it made.
pub struct Prepared {
    _lock: File,
    partial: PartialImage,
    build: CustomBuild,
    files: InstallFiles,
    sha256: String,
    pub install: Install,
}

/// Checks the ISO, notes its SHA-256, and makes the empty disk the system
/// is installed on. Holds the image folder's build lock until the install
/// is finished or dropped.
/// Removes what an install that never finished left in the image folder.
/// Only called under the build lock when no image is kept, so a `vars.fd`
/// there is an orphan of an install stopped while it was being kept.
fn remove_leftovers(dir: &Path, files: &InstallFiles) -> Result<()> {
    let orphan = dir.join(VARS_FILE);
    for file in files.all().into_iter().chain([&orphan]) {
        remove_if_there(file)?;
    }
    // What a trimmed Windows build left, such as its setup stick.
    for name in crate::image_windows::BUILD_FILE_NAMES {
        remove_if_there(&dir.join(name))?;
    }
    Ok(())
}

/// Removes what an earlier hand install or trimmed Windows build left in
/// the custom image folder. Only for a folder with no image in it.
pub fn remove_custom_leftovers(dir: &Path) -> Result<()> {
    remove_leftovers(dir, &InstallFiles::new(dir))
}

fn remove_if_there(file: &Path) -> Result<()> {
    match fs::remove_file(file) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(Error::io("removing what an earlier install left", e)),
    }
}

/// Whether an install that has ended is kept. Only a power-off from inside
/// keeps it; a stop from here is a cancel, and any other end is a failure.
pub fn install_outcome(powered_off: bool, stopped: bool) -> Result<()> {
    match (powered_off, stopped) {
        (true, _) => Ok(()),
        (false, true) => Err(Error::Cancelled),
        (false, false) => Err(Error::Engine(
            "the install ended before the system shut itself down, so nothing was kept".into(),
        )),
    }
}

/// Windows XP and 7 start only from BIOS. Checked here for every front end.
fn check_firmware(build: &CustomBuild) -> Result<()> {
    if build.kind.old_pc() && build.firmware != "bios" {
        return Err(Error::config(
            "firmware",
            "Windows XP and 7 start only from bios",
        ));
    }
    Ok(())
}

pub fn prepare(q: &QemuInstall, paths: &DataPaths, build: CustomBuild) -> Result<Prepared> {
    check_firmware(&build)?;
    check_iso(&build.iso)?;
    let dir = paths.image_dir(OS);
    paths.create_root()?;
    fs::create_dir_all(&dir).map_err(|e| Error::io("creating the image folder", e))?;
    let lock = lock_sandbox(&dir, BUILD_LOCK)?;
    check_not_built(paths, OS)?;
    let files = InstallFiles::new(&dir);
    remove_leftovers(&dir, &files)?;
    let mut partial = PartialImage::new(&dir);
    for file in files.all() {
        partial.track(file);
    }
    let sha256 = sha256_file(&build.iso)?;
    let args = [
        OsStr::new("create"),
        OsStr::new("-q"),
        OsStr::new("-f"),
        OsStr::new("qcow2"),
        files.disk.as_os_str(),
        OsStr::new(&build.disk_size),
    ];
    qemu_img(q, &args, "qemu-img could not make the disk")?;
    let install = Install {
        iso: build.iso.clone(),
        disk: files.disk.clone(),
        vars: files.vars.clone(),
        kind: build.kind,
        firmware: build.firmware.clone(),
    };
    Ok(Prepared {
        _lock: lock,
        partial,
        build,
        files,
        sha256,
        install,
    })
}

/// Turns the installed disk into the `custom` image. Call it only after the
/// guest powered off by itself.
pub fn finish(
    q: &QemuInstall,
    paths: &DataPaths,
    prepared: Prepared,
    cancel: &AtomicBool,
) -> Result<ImageManifest> {
    check_cancel(cancel)?;
    let Prepared {
        _lock,
        mut partial,
        build,
        files,
        sha256,
        install: _,
    } = prepared;
    let golden = paths.golden_disk(OS);
    let vars = paths.image_dir(OS).join(VARS_FILE);
    // Both stay only if the manifest is written; a failure deletes them.
    partial.keep(&golden);
    partial.keep(&vars);
    // The golden disk comes last, just before the manifest: on its own it
    // would pass for an image.
    if files.vars.is_file() {
        keep_read_only(&files.vars, &vars)?;
    }
    let disk_bytes = seal(q, &files.disk, &files.sealed, &golden, cancel)?;
    let manifest = manifest(&build, sha256, disk_bytes, SystemTime::now());
    partial.commit(&manifest)?;
    Ok(manifest)
}

fn keep_read_only(from: &Path, to: &Path) -> Result<()> {
    const CONTEXT: &str = "keeping the firmware settings";
    fs::rename(from, to).map_err(|e| Error::io(CONTEXT, e))?;
    let mut permissions = fs::metadata(to)
        .map_err(|e| Error::io(CONTEXT, e))?
        .permissions();
    permissions.set_readonly(true);
    fs::set_permissions(to, permissions).map_err(|e| Error::io(CONTEXT, e))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_power_off_keeps_an_install() {
        install_outcome(true, false).unwrap();
        install_outcome(true, true).unwrap();
        assert_eq!(
            install_outcome(false, true).unwrap_err().code(),
            "cancelled"
        );
        let ended = install_outcome(false, false).unwrap_err();
        assert_eq!(ended.code(), "engine");
        assert!(ended.to_string().contains("nothing was kept"), "{ended}");
    }

    #[test]
    fn firmware_settings_left_by_an_unkept_install_are_removed() {
        let dir = tempfile::tempdir().unwrap();
        let files = InstallFiles::new(dir.path());
        let orphan = dir.path().join(VARS_FILE);
        fs::write(&orphan, b"settings").unwrap();
        let mut read_only = fs::metadata(&orphan).unwrap().permissions();
        read_only.set_readonly(true);
        fs::set_permissions(&orphan, read_only).unwrap();
        fs::write(&files.disk, b"disk").unwrap();

        remove_leftovers(dir.path(), &files).unwrap();

        assert!(!orphan.exists());
        assert!(!files.disk.exists());
    }

    fn build(iso: &str) -> CustomBuild {
        CustomBuild {
            iso: PathBuf::from(iso),
            kind: SystemKind::Other,
            firmware: "bios".into(),
            disk_size: "64G".into(),
        }
    }

    #[test]
    fn windows_xp_is_refused_with_uefi() {
        let build = |kind, firmware: &str| CustomBuild {
            iso: "D:/isos/xp.iso".into(),
            kind,
            firmware: firmware.into(),
            disk_size: "64G".into(),
        };
        check_firmware(&build(SystemKind::WindowsXp, "bios")).unwrap();
        check_firmware(&build(SystemKind::Windows, "uefi")).unwrap();
        for old in [SystemKind::WindowsXp, SystemKind::Windows7] {
            let error = check_firmware(&build(old, "uefi")).unwrap_err();
            assert!(error.to_string().contains("bios"), "{error}");
        }
    }

    /// A hand install and a trimmed Windows build share the folder. What
    /// either left, such as a setup stick with a product key, goes before
    /// the next one.
    #[test]
    fn leftovers_of_both_kinds_of_install_are_removed() {
        let d = tempfile::tempdir().unwrap();
        let names = [
            "install.qcow2",
            "disk.sealed.qcow2",
            "vars.fd",
            "disk.partial.qcow2",
            "setup.img",
        ];
        for name in names {
            fs::write(d.path().join(name), b"x").unwrap();
        }
        fs::write(d.path().join("manifest.json"), b"{}").unwrap();
        remove_custom_leftovers(d.path()).unwrap();
        for name in names {
            assert!(!d.path().join(name).exists(), "{name}");
        }
        assert!(d.path().join("manifest.json").exists());
    }

    #[test]
    fn a_file_that_is_not_an_iso_is_refused() {
        let d = tempfile::tempdir().unwrap();
        let img = d.path().join("disk.img");
        fs::write(&img, b"x").unwrap();
        assert_eq!(check_iso(&img).unwrap_err().code(), "config");
        assert_eq!(
            check_iso(&d.path().join("gone.iso")).unwrap_err().code(),
            "config"
        );
        let folder = d.path().join("folder.iso");
        fs::create_dir(&folder).unwrap();
        assert!(check_iso(&folder).is_err(), "a folder is not an ISO");
        let iso = d.path().join("Alpine.ISO");
        fs::write(&iso, b"x").unwrap();
        check_iso(&iso).unwrap();
    }

    #[test]
    fn the_release_is_a_clean_file_name() {
        assert_eq!(
            release_name(Path::new(r"D:\isos\alpine-3.21.iso")),
            "alpine-3.21.iso"
        );
        assert_eq!(
            release_name(Path::new("bad\u{1b}]0;x\u{7}name.iso")),
            "bad]0;xname.iso"
        );
        let long = format!("{}.iso", "a".repeat(300));
        assert_eq!(
            release_name(Path::new(&long)).chars().count(),
            RELEASE_CHARS
        );
    }

    #[test]
    fn the_manifest_never_holds_the_iso_path() {
        let b = CustomBuild {
            kind: SystemKind::Windows,
            ..build(r"D:\private-folder\Downloads\win.iso")
        };
        let m = manifest(&b, "abc".into(), 5, SystemTime::UNIX_EPOCH);
        let text = serde_json::to_string(&m).unwrap();
        assert!(!text.contains("private-folder"), "{text}");
        assert!(!text.contains("Downloads"), "{text}");
        assert_eq!(m.release, "win.iso");
        assert_eq!(m.source_url, "file:win.iso");
        assert_eq!(m.os, GuestOs::Custom);
        assert_eq!(m.kind, Some(SystemKind::Windows));
        assert_eq!(m.firmware, "bios");
        assert_eq!(m.agent, None);
    }
}
