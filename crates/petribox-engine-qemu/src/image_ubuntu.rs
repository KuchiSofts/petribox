//! Builds the Ubuntu image: the stock cloud image, stripped down to a
//! desktop, a terminal and a file manager, set up to log in by itself.

use crate::args::{Firmware, Tuning};
use crate::locate::{AGENT_FILE, LINUX_AGENT, QemuInstall, agent_binary};
use crate::ready::parse_idle;
use crate::seed::{copy_from_volume, write_export_disk, write_seed};
use crate::vm::{BootExtras, QemuEngine, QemuVm, SERIAL_LOG, qemu_img, qemu_img_until};
use petribox_core::config::{Overrides, resolve};
use petribox_core::engine::{ShutdownMode, Vm};
use petribox_core::fetch::{Digest, download_verified_until, fetch_text, parse_sums};
use petribox_core::images::{
    ImageManifest, PartialImage, boot_files, check_not_built, utc_timestamp,
};
use petribox_core::paths::DataPaths;
use petribox_core::rundir::RunDir;
use petribox_core::spec::{GuestOs, VmSpec};
use petribox_core::supervisor::lock_sandbox;
use petribox_core::{Error, Result, os};
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::sleep;
use std::time::{Duration, Instant, SystemTime};

pub const UBUNTU_RELEASE: &str = "26.04";
pub const UBUNTU_BASE_URL: &str = "https://cloud-images.ubuntu.com/releases/26.04/release";
pub const UBUNTU_FILE: &str = "ubuntu-26.04-server-cloudimg-amd64.img";
/// What the built image should stay under. A build that goes over still
/// succeeds, and the caller warns.
pub const UBUNTU_DISK_BUDGET: u64 = 5 * 1024 * 1024 * 1024;
pub const UBUNTU_IDLE_BUDGET_KB: u64 = 1024 * 1024;

const OS: GuestOs = GuestOs::Ubuntu;
const USER_DATA: &str = include_str!("../assets/ubuntu-user-data.yaml");
const META_DATA: &str = "instance-id: petribox-ubuntu-26.04\nlocal-hostname: sandbox\n";
/// The size of the disk a sandbox sees. The image file holds only what is used.
const DISK_SIZE: &str = "20G";
const INSTALL_LIMIT: Duration = Duration::from_secs(45 * 60);
const SETTLE_LIMIT: Duration = Duration::from_secs(10 * 60);
/// How often the install reports what the console shows.
pub(crate) const REPORT_EVERY: Duration = Duration::from_secs(5);
const TICK: Duration = Duration::from_millis(100);
/// How much of the console log is read to find its last line.
const TAIL_BYTES: u64 = 4096;
const CONSOLE_LINE_CHARS: usize = 100;
/// Where the console output of the last build is kept, in the image folder.
pub const LOG_FILE: &str = "last-build.log";
/// The guest copies its kernel onto this disk, and the host keeps it beside
/// the image under the same name.
const EXPORT_DISK: &str = "export.img";
const KERNEL_FILE: &str = "vmlinuz";
/// The ramdisk older builds kept. Sandboxes of new images start without one.
const INITRD_FILE: &str = "initrd.img";
/// The root file system of the cloud image. The kernel has the virtio disk
/// and ext4 drivers built in, so it mounts this itself and no ramdisk is
/// needed, which saves about 2 s per start. The measuring boot of the build
/// starts the kernel this way, so an image that cannot is never kept.
const ROOT: &str = "/dev/vda1";
const BUILD_LOCK: &str = "the ubuntu image (a build of it is running)";

#[derive(Clone, Debug, PartialEq)]
pub enum BuildStage {
    /// Bytes received so far, and the full size when the server gave it.
    Download(u64, Option<u64>),
    /// The system installs itself. `last_line` is what its console shows,
    /// and `fraction` how far along it is, from 0 to 1, when that can be told.
    Install {
        elapsed_s: u64,
        last_line: String,
        fraction: Option<f32>,
    },
    /// The new system starts once, and its memory use is measured.
    Settle,
    /// The disk is packed into the image file.
    Seal,
}

impl BuildStage {
    /// How many seconds the stage usually takes, as (fast, slow), for a
    /// time estimate. The download depends on the line, so it has none.
    pub fn expected(&self) -> Option<(u64, u64)> {
        match self {
            BuildStage::Download(..) => None,
            BuildStage::Install { .. } => Some((240, 600)),
            BuildStage::Settle => Some((30, 120)),
            BuildStage::Seal => Some((20, 90)),
        }
    }
}

/// The files a build makes in the image folder. The temporary ones go when
/// the build ends; the kept ones go too unless the image is committed.
struct BuildFiles {
    disk: PathBuf,
    seed: PathBuf,
    sealed: PathBuf,
    export: PathBuf,
    kernel: PathBuf,
    initrd: PathBuf,
}

impl BuildFiles {
    fn new(dir: &Path) -> BuildFiles {
        BuildFiles {
            disk: dir.join("disk.partial.qcow2"),
            seed: dir.join("seed.img"),
            sealed: dir.join("disk.sealed.qcow2"),
            export: dir.join(EXPORT_DISK),
            kernel: dir.join(KERNEL_FILE),
            initrd: dir.join(INITRD_FILE),
        }
    }

    /// Includes the ramdisk an older build of this image kept.
    fn temporary(&self) -> [&PathBuf; 5] {
        [
            &self.disk,
            &self.seed,
            &self.sealed,
            &self.export,
            &self.initrd,
        ]
    }

    fn kept(&self) -> [&PathBuf; 1] {
        [&self.kernel]
    }

    /// Deletes what an earlier build left when it was killed.
    fn remove_leftovers(&self) -> Result<()> {
        for file in self.temporary().into_iter().chain(self.kept()) {
            match fs::remove_file(file) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(Error::io("removing what an earlier build left", e)),
            }
        }
        Ok(())
    }

    fn partial(&self, dir: &Path) -> PartialImage {
        let mut partial = PartialImage::new(dir);
        for file in self.temporary() {
            partial.track(file);
        }
        for file in self.kept() {
            partial.keep(file);
        }
        partial
    }
}

/// What the build's watch loops need from a running machine.
pub(crate) trait Machine {
    /// The exit code once the machine has ended.
    fn exit_code(&mut self) -> Result<Option<i32>>;
    /// Waits about one tick, and gives what the guest sent meanwhile.
    fn guest_line(&mut self) -> Option<String>;
}

impl Machine for QemuVm {
    fn exit_code(&mut self) -> Result<Option<i32>> {
        self.try_wait_exit()
    }

    fn guest_line(&mut self) -> Option<String> {
        self.next_guest_line().unwrap_or_else(|_| {
            sleep(TICK);
            None
        })
    }
}

pub(crate) fn check_cancel(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::SeqCst) {
        return Err(Error::Cancelled);
    }
    Ok(())
}

/// Removes terminal control sequences and other control characters, and
/// keeps line ends.
fn plain_text(bytes: &[u8]) -> String {
    enum At {
        Text,
        /// Right after the escape character.
        Escape,
        /// In a sequence such as a colour, which ends with a letter.
        Control,
        /// In a string sequence, which ends with a bell or with escape and
        /// one more character.
        Named,
        NamedEscape,
    }
    const ESCAPE: char = '\u{1b}';
    const BELL: char = '\u{7}';
    let mut at = At::Text;
    let mut text = String::new();
    for c in String::from_utf8_lossy(bytes).chars() {
        at = match (at, c) {
            (At::Text, ESCAPE) => At::Escape,
            (At::Text, '\n' | '\r') => {
                text.push('\n');
                At::Text
            }
            (At::Text, c) => {
                if !c.is_control() && c != char::REPLACEMENT_CHARACTER {
                    text.push(c);
                }
                At::Text
            }
            (At::Escape, '[') => At::Control,
            (At::Escape, ']' | 'P' | 'X' | '^' | '_') => At::Named,
            (At::Escape, _) => At::Text,
            (At::Control, '@'..='~') => At::Text,
            (At::Control, _) => At::Control,
            (At::Named, BELL) => At::Text,
            (At::Named, ESCAPE) => At::NamedEscape,
            (At::Named, _) => At::Named,
            (At::NamedEscape, _) => At::Text,
        };
    }
    text
}

/// The last line with something on it in what a console printed, as plain
/// text of at most `CONSOLE_LINE_CHARS` characters.
pub(crate) fn last_console_line(bytes: &[u8]) -> String {
    let text = plain_text(bytes);
    let last = text.lines().map(str::trim).rfind(|line| !line.is_empty());
    last.unwrap_or_default()
        .chars()
        .take(CONSOLE_LINE_CHARS)
        .collect()
}

/// The last `TAIL_BYTES` bytes of a file that may still be growing. Empty
/// when the file cannot be read.
pub(crate) fn read_tail(path: &Path) -> Vec<u8> {
    let mut bytes = Vec::new();
    if let Ok(mut file) = File::open(path) {
        let len = file.metadata().map_or(0, |meta| meta.len());
        if file
            .seek(SeekFrom::Start(len.saturating_sub(TAIL_BYTES)))
            .is_ok()
        {
            let _ = file.take(TAIL_BYTES).read_to_end(&mut bytes);
        }
    }
    bytes
}

/// Adds the console output of one boot to the build's log. The log is there
/// to help after a failure, so a failure to write it is not an error.
fn append_log(serial: &Path, log: &Path) {
    let Ok(mut from) = File::open(serial) else {
        return;
    };
    if let Ok(mut to) = File::options().create(true).append(true).open(log) {
        let _ = io::copy(&mut from, &mut to);
    }
}

/// The same error, with where to find the console output added to its text.
pub(crate) fn with_log(error: Error, log: &Path) -> Error {
    // The user asked for this one; there is nothing in the log to read.
    if matches!(error, Error::Cancelled) {
        return error;
    }
    let text = format!(
        "{error}. The console output of the system is in {}",
        log.display()
    );
    Error::remote(error.code(), text)
}

/// One boot of the build.
pub(crate) struct Boot<'a> {
    pub(crate) engine: &'a QemuEngine,
    pub(crate) spec: &'a VmSpec,
    pub(crate) paths: &'a DataPaths,
    pub(crate) disk: &'a Path,
    pub(crate) log: &'a Path,
}

impl Boot<'_> {
    /// Starts the machine in a run folder of its own and hands it to
    /// `watch`. However that ends, the machine is gone, its console output
    /// is in the log and its run folder is deleted when this returns.
    pub(crate) fn run<T>(
        &self,
        extras: &BootExtras,
        watch: &mut dyn FnMut(&mut QemuVm, &Path) -> Result<T>,
    ) -> Result<T> {
        let run = RunDir::create(self.paths)?;
        let serial = run.path.join(SERIAL_LOG);
        let outcome = self
            .engine
            .start(self.spec, &run, self.disk, extras)
            .and_then(|mut vm| {
                let outcome = watch(&mut vm, &serial);
                if outcome.is_err() {
                    let _ = vm.shutdown(ShutdownMode::Kill);
                }
                outcome
            });
        append_log(&serial, self.log);
        let removed = run.remove();
        let value = outcome?;
        removed?;
        Ok(value)
    }
}

/// The line the guest prints when the install went wrong, before it powers
/// off, so the build stops at once instead of waiting for a desktop.
const FAILURE_MARK: &str = "petri: build failed: ";
/// How much of the end of the console log is searched for that line.
const FAILURE_SEARCH_BYTES: u64 = 256 * 1024;

/// The reason the guest gave for a failed install, if it gave one.
fn reported_failure(serial: &Path) -> Option<String> {
    let mut bytes = Vec::new();
    let mut file = File::open(serial).ok()?;
    let len = file.metadata().ok()?.len();
    file.seek(SeekFrom::Start(len.saturating_sub(FAILURE_SEARCH_BYTES)))
        .ok()?;
    file.take(FAILURE_SEARCH_BYTES)
        .read_to_end(&mut bytes)
        .ok()?;
    let text = plain_text(&bytes);
    let line = text.lines().rfind(|line| line.contains(FAILURE_MARK))?;
    let reason = line.split_once(FAILURE_MARK)?.1.trim();
    Some(reason.chars().take(CONSOLE_LINE_CHARS).collect())
}

/// Waits for the system to install itself and power off.
fn watch_install(
    vm: &mut dyn Machine,
    serial: &Path,
    progress: &mut dyn FnMut(BuildStage),
    cancel: &AtomicBool,
) -> Result<()> {
    let began = Instant::now();
    let mut reported: Option<Instant> = None;
    loop {
        check_cancel(cancel)?;
        if let Some(code) = vm.exit_code()? {
            return match (code, reported_failure(serial)) {
                (_, Some(reason)) => Err(Error::Engine(format!(
                    "the system could not install itself: {reason}"
                ))),
                (0, None) => Ok(()),
                (code, None) => Err(Error::Engine(format!(
                    "QEMU ended with code {code} while the system was installing"
                ))),
            };
        }
        if began.elapsed() >= INSTALL_LIMIT {
            return Err(Error::Timeout(
                "installing the system (45 minute limit)".into(),
            ));
        }
        if reported.is_none_or(|at| at.elapsed() >= REPORT_EVERY) {
            reported = Some(Instant::now());
            progress(BuildStage::Install {
                elapsed_s: began.elapsed().as_secs(),
                last_line: last_console_line(&read_tail(serial)),
                fraction: None,
            });
        }
        vm.guest_line();
    }
}

/// Waits for the desktop of the new system to report its memory use and
/// for the system to power off. Returns the memory in use, in KiB.
pub(crate) fn watch_settle(vm: &mut dyn Machine, cancel: &AtomicBool) -> Result<u64> {
    let began = Instant::now();
    let mut idle_used_kb = None;
    loop {
        check_cancel(cancel)?;
        if let Some(code) = vm.exit_code()? {
            return match (idle_used_kb, code) {
                (Some(used), 0) => Ok(used),
                (Some(_), code) => Err(Error::Engine(format!(
                    "QEMU ended with code {code} while the system was shutting down"
                ))),
                (None, _) => Err(Error::Engine(
                    "the new system shut down before its desktop reported".into(),
                )),
            };
        }
        if began.elapsed() >= SETTLE_LIMIT {
            let waiting_for = match idle_used_kb {
                None => "the desktop of the new system to report",
                Some(_) => "the new system to shut down",
            };
            return Err(Error::Timeout(format!(
                "waiting for {waiting_for} (10 minute limit)"
            )));
        }
        if let Some(used) = vm.guest_line().as_deref().and_then(parse_idle) {
            idle_used_kb = Some(used);
        }
    }
}

/// Packs the disk into `golden` as a read-only file and returns its size.
pub(crate) fn seal(
    q: &QemuInstall,
    disk: &Path,
    sealed: &Path,
    golden: &Path,
    cancel: &AtomicBool,
) -> Result<u64> {
    const CONTEXT: &str = "putting the image in place";
    let mut args = ["convert", "-O", "qcow2"].map(OsStr::new).to_vec();
    args.extend([disk.as_os_str(), sealed.as_os_str()]);
    qemu_img_until(q, &args, "qemu-img could not pack the image", cancel)?;
    let meta = fs::metadata(sealed).map_err(|e| Error::io(CONTEXT, e))?;
    let mut read_only = meta.permissions();
    read_only.set_readonly(true);
    fs::set_permissions(sealed, read_only).map_err(|e| Error::io(CONTEXT, e))?;
    fs::rename(sealed, golden).map_err(|e| Error::io(CONTEXT, e))?;
    Ok(meta.len())
}

/// Builds the Ubuntu image under `images/ubuntu`: downloads the pinned
/// release, lets it install itself with the settings in
/// `assets/ubuntu-user-data.yaml`, starts it once more to measure it, and
/// packs the result. This is one of the two places that use the network.
///
/// A build that fails leaves the download and `last-build.log` and nothing
/// else. An image that is there already is never replaced.
/// Takes the build lock, makes sure there is no image yet, and removes what
/// a killed build left. Holds the lock for as long as the file lives.
fn begin(paths: &DataPaths) -> Result<File> {
    let dir = paths.image_dir(OS);
    paths.create_root()?;
    fs::create_dir_all(&dir).map_err(|e| Error::io("creating the image folder", e))?;
    let lock = lock_sandbox(&dir, BUILD_LOCK)?;
    // Only once it is sure no image is there: its kernel has the same name.
    check_not_built(paths, OS)?;
    BuildFiles::new(&dir).remove_leftovers()?;
    Ok(lock)
}

pub fn build_ubuntu(
    q: &QemuInstall,
    tuning: &Tuning,
    paths: &DataPaths,
    progress: &mut dyn FnMut(BuildStage),
    cancel: &AtomicBool,
) -> Result<ImageManifest> {
    let dir = paths.image_dir(OS);
    let _lock = begin(paths)?;
    // Found before the long download, so a missing agent fails at once.
    let agent = fs::read(agent_binary(&LINUX_AGENT)?)
        .map_err(|e| Error::io("reading the guest agent", e))?;

    let source_url = format!("{UBUNTU_BASE_URL}/{UBUNTU_FILE}");
    let sums = fetch_text(&format!("{UBUNTU_BASE_URL}/SHA256SUMS"))?;
    let source_sha256 = parse_sums(&sums, UBUNTU_FILE).ok_or_else(|| {
        Error::Engine(format!(
            "the checksum list of the release does not name {UBUNTU_FILE}"
        ))
    })?;
    let download = dir.join("download").join(UBUNTU_FILE);
    let digest = Digest::Sha256(source_sha256.clone());
    download_verified_until(
        &source_url,
        &digest,
        &download,
        &mut |received, total| progress(BuildStage::Download(received, total)),
        cancel,
    )?;
    check_cancel(cancel)?;

    let files = BuildFiles::new(&dir);
    let partial = files.partial(&dir);
    let BuildFiles {
        disk,
        seed,
        sealed,
        export,
        kernel,
        initrd: _,
    } = &files;
    fs::copy(&download, disk).map_err(|e| Error::io("copying the downloaded system", e))?;
    let resize = ["resize", "-q"].map(OsStr::new);
    let resize = [&resize[..], &[disk.as_os_str(), OsStr::new(DISK_SIZE)]].concat();
    qemu_img(q, &resize, "qemu-img could not resize the disk")?;
    write_seed(seed, USER_DATA, META_DATA, &[(AGENT_FILE, &agent)])?;
    write_export_disk(export)?;

    let log = dir.join(LOG_FILE);
    let _ = fs::remove_file(&log);
    let engine = QemuEngine {
        install: q.clone(),
        tuning: tuning.clone(),
        paths: paths.clone(),
    };
    let overrides = Overrides {
        headless: true,
        ..Overrides::default()
    };
    let spec = resolve(OS.as_str(), &overrides, os::host_cpus())?;
    let boot = Boot {
        engine: &engine,
        spec: &spec,
        paths,
        disk,
        log: &log,
    };
    let install = &mut |vm: &mut QemuVm, serial: &Path| watch_install(vm, serial, progress, cancel);
    let first_boot = BootExtras {
        seed: Some(seed),
        export: Some(export),
        ..BootExtras::default()
    };
    boot.run(&first_boot, install)
        .map_err(|error| with_log(error, &log))?;
    copy_from_volume(export, KERNEL_FILE, kernel).map_err(|error| with_log(error, &log))?;

    // The measuring boot starts the kernel the way every sandbox will, so
    // an image whose kernel does not start this way is never built.
    progress(BuildStage::Settle);
    let append = format!("root={ROOT} {}", crate::vm::KERNEL_ARGS);
    let settle_boot = BootExtras {
        kernel: Some((kernel, None, &append)),
        ..BootExtras::default()
    };
    check_cancel(cancel)?;
    let settle = &mut |vm: &mut QemuVm, _: &Path| watch_settle(vm, cancel);
    let idle_used_kb = boot
        .run(&settle_boot, settle)
        .map_err(|error| with_log(error, &log))?;

    check_cancel(cancel)?;
    progress(BuildStage::Seal);
    let golden = paths.golden_disk(OS);
    let disk_bytes = seal(q, disk, sealed, &golden, cancel)?;
    let manifest = ImageManifest {
        os: OS,
        release: UBUNTU_RELEASE.to_string(),
        source_url,
        source_sha256,
        built_utc: utc_timestamp(SystemTime::now()),
        firmware: match tuning.firmware {
            Firmware::Uefi => "uefi",
            Firmware::Bios => "bios",
        }
        .to_string(),
        disk_bytes,
        idle_used_kb,
        kernel: Some(KERNEL_FILE.to_string()),
        initrd: None,
        root: Some(ROOT.to_string()),
        agent: Some(petribox_proto::VERSION),
        kind: None,
    };
    if boot_files(paths, &manifest).is_none() {
        let _ = fs::remove_file(&golden);
        return Err(Error::Engine(
            "the kernel of the new system was not kept".to_string(),
        ));
    }
    if let Err(error) = partial.commit(&manifest) {
        // Without its manifest the disk would block the next build.
        let _ = fs::remove_file(&golden);
        return Err(error);
    }
    Ok(manifest)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ready::parse_ready;

    fn home() -> (tempfile::TempDir, DataPaths) {
        let dir = tempfile::tempdir().unwrap();
        let paths = DataPaths {
            root: dir.path().into(),
        };
        (dir, paths)
    }

    /// An engine that is not there. A build that gets as far as using it,
    /// or as far as the network, has gone too far for these tests.
    fn no_engine() -> QemuInstall {
        QemuInstall {
            dir: "no-such-folder".into(),
            version: (11, 1, 0),
        }
    }

    /// A machine that never ends and prints nothing.
    struct Hung;

    impl Machine for Hung {
        fn exit_code(&mut self) -> Result<Option<i32>> {
            Ok(None)
        }

        fn guest_line(&mut self) -> Option<String> {
            sleep(TICK);
            None
        }
    }

    /// Every file under `dir`, as paths relative to it.
    fn files_under(dir: &Path) -> Vec<String> {
        let mut found = Vec::new();
        for entry in fs::read_dir(dir).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                for inner in files_under(&path) {
                    found.push(format!("{}/{inner}", entry.file_name().to_string_lossy()));
                }
            } else {
                found.push(entry.file_name().to_string_lossy().into_owned());
            }
        }
        found.sort();
        found
    }

    /// The image folder with a verified download and every file a build
    /// makes, as a build that got as far as the install would leave it.
    fn half_built(paths: &DataPaths) -> (PathBuf, BuildFiles) {
        let dir = paths.image_dir(OS);
        let download = dir.join("download").join(UBUNTU_FILE);
        fs::create_dir_all(download.parent().unwrap()).unwrap();
        fs::write(&download, b"verified").unwrap();
        let files = BuildFiles::new(&dir);
        for file in files.temporary().into_iter().chain(files.kept()) {
            fs::write(file, b"part").unwrap();
        }
        (dir, files)
    }

    #[test]
    fn a_cancelled_build_leaves_only_the_download() {
        let (_d, paths) = home();
        let (dir, files) = half_built(&paths);
        let partial = files.partial(&dir);
        let cancel = AtomicBool::new(false);
        let serial = dir.join("serial.log");
        let (result, took) = std::thread::scope(|scope| {
            scope.spawn(|| {
                sleep(Duration::from_millis(300));
                cancel.store(true, Ordering::SeqCst);
            });
            let began = Instant::now();
            let result = watch_install(&mut Hung, &serial, &mut |_| {}, &cancel);
            (result, began.elapsed())
        });
        assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
        assert!(took < Duration::from_millis(2300), "{took:?}");
        drop(partial);
        assert_eq!(files_under(&dir), [format!("download/{UBUNTU_FILE}")]);
    }

    /// A machine that has already powered off cleanly.
    struct Off;

    impl Machine for Off {
        fn exit_code(&mut self) -> Result<Option<i32>> {
            Ok(Some(0))
        }

        fn guest_line(&mut self) -> Option<String> {
            None
        }
    }

    #[test]
    fn the_media_player_package_is_checked_before_apt_sees_it() {
        use crate::apps::vlc;
        let data = USER_DATA;
        let fetch = data
            .find(vlc::DEB_URL)
            .expect("user-data downloads VLC Redesign");
        let check = data
            .find(&format!("{}  /var/tmp/vlc-redesign.deb", vlc::DEB_SHA256))
            .expect("user-data checks the pinned sum");
        let install = data
            .find("install -y /var/tmp/vlc-redesign.deb")
            .expect("user-data installs the package");
        assert!(fetch < check && check < install);
        assert!(data[check..install].contains("sha256sum -c"));
        // A package that hangs cannot hold up the build.
        assert!(data[check..install].contains("timeout 900 apt-get"));
    }

    #[test]
    fn the_media_player_opens_videos_and_music_by_default() {
        assert!(USER_DATA.contains("org.kuchisofts.VLCRedesign.desktop"));
        assert!(USER_DATA.contains("/etc/xdg/mimeapps.list"));
    }

    #[test]
    fn a_failed_package_install_ends_the_build_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let serial = dir.path().join("serial.log");
        let cancel = AtomicBool::new(false);
        fs::write(&serial, "[  OK  ] Started\r\nok\r\n").unwrap();
        assert!(watch_install(&mut Off, &serial, &mut |_| {}, &cancel).is_ok());

        fs::write(
            &serial,
            "noise\r\npetri: build failed: packages missing: gdm3 nautilus\r\nmore\r\n",
        )
        .unwrap();
        let said = watch_install(&mut Off, &serial, &mut |_| {}, &cancel)
            .unwrap_err()
            .to_string();
        assert!(said.contains("packages missing: gdm3 nautilus"), "{said}");
        assert!(
            include_str!("../assets/ubuntu-user-data.yaml")
                .contains("petri: build failed: packages missing"),
            "the guest says it"
        );
    }

    #[test]
    fn a_cancel_is_not_turned_into_a_failure() {
        let log = Path::new("images/ubuntu/last-build.log");
        assert!(matches!(with_log(Error::Cancelled, log), Error::Cancelled));
        let failed = with_log(Error::Engine("boom".into()), log).to_string();
        assert!(
            failed.contains("boom") && failed.contains("last-build.log"),
            "{failed}"
        );
    }

    #[test]
    fn a_cancel_stops_the_measuring_boot() {
        let cancel = AtomicBool::new(true);
        assert!(matches!(
            watch_settle(&mut Hung, &cancel),
            Err(Error::Cancelled)
        ));
    }

    #[test]
    fn leftovers_from_a_killed_build_are_removed_at_the_next_start() {
        let (_d, paths) = home();
        let (dir, _) = half_built(&paths);
        fs::write(dir.join(LOG_FILE), b"the last build's console").unwrap();
        let _lock = begin(&paths).unwrap();
        let left = files_under(&dir);
        for name in [
            "disk.partial.qcow2",
            "seed.img",
            "export.img",
            "disk.sealed.qcow2",
            KERNEL_FILE,
            INITRD_FILE,
        ] {
            assert!(
                !left.iter().any(|f| f == name),
                "{name} is still there: {left:?}"
            );
        }
        assert!(
            left.contains(&format!("download/{UBUNTU_FILE}")),
            "{left:?}"
        );
        assert!(
            left.iter().any(|f| f == LOG_FILE),
            "the log of the last build stays"
        );
    }

    #[test]
    fn the_files_of_a_built_image_are_never_cleaned_up() {
        let (_d, paths) = home();
        let (dir, _) = half_built(&paths);
        fs::write(paths.golden_disk(OS), b"image").unwrap();
        assert!(matches!(begin(&paths), Err(Error::ImageExists(_))));
        assert!(dir.join(KERNEL_FILE).exists() && paths.golden_disk(OS).exists());
    }

    #[test]
    fn image_list_never_shows_a_partial_image() {
        let (_d, paths) = home();
        half_built(&paths);
        assert!(
            petribox_core::images::list_images(&paths)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn stages_say_how_long_they_take() {
        let install = BuildStage::Install {
            elapsed_s: 0,
            last_line: String::new(),
            fraction: None,
        };
        assert_eq!(install.expected(), Some((240, 600)));
        assert_eq!(BuildStage::Settle.expected(), Some((30, 120)));
        assert_eq!(BuildStage::Seal.expected(), Some((20, 90)));
        assert_eq!(BuildStage::Download(0, None).expected(), None);
    }

    #[test]
    fn an_image_that_is_built_is_never_replaced() {
        let (_d, paths) = home();
        let disk = paths.golden_disk(GuestOs::Ubuntu);
        fs::create_dir_all(disk.parent().unwrap()).unwrap();
        fs::write(&disk, "disk").unwrap();
        let mut stages = Vec::new();
        let built = build_ubuntu(
            &no_engine(),
            &Tuning::default(),
            &paths,
            &mut |stage| stages.push(stage),
            &AtomicBool::new(false),
        );
        assert!(matches!(built, Err(Error::ImageExists(GuestOs::Ubuntu))));
        assert_eq!(fs::read_to_string(&disk).unwrap(), "disk");
        assert!(stages.is_empty());
    }

    #[test]
    fn two_builds_never_run_at_once() {
        let (_d, paths) = home();
        let dir = paths.image_dir(GuestOs::Ubuntu);
        fs::create_dir_all(&dir).unwrap();
        let _other_build = lock_sandbox(&dir, "a build").unwrap();
        let built = build_ubuntu(
            &no_engine(),
            &Tuning::default(),
            &paths,
            &mut |_| {},
            &AtomicBool::new(false),
        );
        assert!(matches!(built, Err(Error::Busy(_))));
    }

    #[test]
    fn the_tail_of_a_console_log_is_read() {
        let d = tempfile::tempdir().unwrap();
        let log = d.path().join("serial.log");
        assert!(read_tail(&log).is_empty(), "no file yet");
        let mut text = "x".repeat(3 * TAIL_BYTES as usize);
        text.push_str("\nthe last line\n");
        fs::write(&log, &text).unwrap();
        let tail = read_tail(&log);
        assert_eq!(tail.len() as u64, TAIL_BYTES);
        assert_eq!(last_console_line(&tail), "the last line");
    }

    #[test]
    fn console_output_of_every_boot_is_kept_in_one_log() {
        let d = tempfile::tempdir().unwrap();
        let (serial, log) = (d.path().join("serial.log"), d.path().join("last-build.log"));
        append_log(&serial, &log);
        assert!(!log.exists(), "nothing to copy yet");
        fs::write(&serial, "first boot\n").unwrap();
        append_log(&serial, &log);
        fs::write(&serial, "second boot\n").unwrap();
        append_log(&serial, &log);
        assert_eq!(
            fs::read_to_string(&log).unwrap(),
            "first boot\nsecond boot\n"
        );
    }

    #[test]
    fn user_data_follows_the_design() {
        let y: serde_yaml::Value = serde_yaml::from_str(USER_DATA).unwrap();
        assert_eq!(y["hostname"], "sandbox");
        assert_eq!(y["timezone"], "Etc/UTC");
        assert_eq!(y["users"][0]["name"], "tester");
        let text = USER_DATA;
        assert!(text.starts_with("#cloud-config\n"));
        assert!(text.contains("APT::Install-Recommends \"false\""));
        let pkgs: Vec<&str> = y["packages"]
            .as_sequence()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert!(!pkgs.contains(&"snapd") && pkgs.contains(&"ubuntu-session"));
        assert!(y["runcmd"][0].as_str().unwrap().contains("snapd"));
        assert!(
            text.contains("name=petribox.agent") || text.contains("ATTR{name}==\"petribox.agent\"")
        );
    }

    /// The lines the guest script prints must be the ones the host reads.
    /// The script in the image that reports to the host.
    fn ready_script() -> String {
        let y: serde_yaml::Value = serde_yaml::from_str(USER_DATA).unwrap();
        let files = y["write_files"].as_sequence().unwrap();
        let script = files
            .iter()
            .find(|f| f["path"] == "/usr/local/bin/petribox-ready")
            .unwrap();
        script["content"].as_str().unwrap().to_string()
    }

    /// The session starts the script about a second before the desktop is
    /// drawn. A screenshot taken on the first ready line showed the
    /// firmware's picture, in the firmware's size.
    #[test]
    fn ready_is_reported_once_the_desktop_is_on_screen() {
        let script = ready_script();
        let picture = "allocated by = gnome-shell";
        let wait = script
            .lines()
            .find(|line| line.contains(picture))
            .expect("the script waits for the picture of the desktop");
        assert!(script.find(picture).unwrap() < script.find("printf 'READY ").unwrap());
        assert!(wait.contains("sudo -n "), "read as root, never ask");
        assert!(
            wait.contains("/sys/kernel/debug/dri/*/framebuffer"),
            "the number of the card differs between firmwares"
        );
        assert!(
            wait.contains("-ge 200") && wait.contains("sleep 0.05"),
            "ready is reported after 10 seconds whatever happens"
        );
    }

    #[test]
    fn the_guest_script_speaks_the_host_format() {
        let script = ready_script();
        let format_of = |start: &str| {
            let line = script.lines().find(|line| line.contains(start)).unwrap();
            let from = line.find(start).unwrap();
            let to = from + line[from..].find("\\n'").unwrap();
            line[from..to].to_string()
        };
        let ready = format_of("READY ");
        let values = ["4", "4005432", "612344", "1", "Some CPU @ 2.00GHz"];
        let ready = values
            .iter()
            .fold(ready, |line, value| line.replacen("%s", value, 1));
        let facts = parse_ready(&ready).unwrap_or_else(|| panic!("not a ready line: {ready}"));
        assert_eq!(
            (facts.cpus, facts.nics, facts.cpu_name.as_str()),
            (4, 1, "Some CPU @ 2.00GHz")
        );
        assert_eq!(
            parse_idle(&format_of("IDLE ").replacen("%s", "700000", 1)),
            Some(700_000)
        );
    }

    #[test]
    fn the_image_is_stripped_down() {
        let y: serde_yaml::Value = serde_yaml::from_str(USER_DATA).unwrap();
        let purge = y["runcmd"][0].as_str().unwrap();
        for gone in [
            "snapd",
            "unattended-upgrades",
            "apport",
            "packagekit",
            "plymouth",
        ] {
            assert!(purge.contains(gone), "{gone} is not removed");
        }
        let pkgs: Vec<&str> = y["packages"]
            .as_sequence()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        for kept in ["gdm3", "ubuntu-session", "gnome-terminal", "nautilus"] {
            assert!(pkgs.contains(&kept), "{kept} is missing");
        }
        assert!(pkgs.len() <= 12, "the package list grew to {}", pkgs.len());
    }

    /// A package script that asks systemd to start a service from the
    /// early-boot hook waits for the boot to go on, and the boot waits for
    /// the hook. The first real build stood still for 44 minutes that way.
    /// The second removal list takes server tools a desktop test machine
    /// does not need. apt may pull more packages along with them, so the
    /// list runs only when a dry run shows nothing the system needs goes too.
    #[test]
    fn user_data_installs_the_agent_from_the_seed() {
        let y: serde_yaml::Value = serde_yaml::from_str(USER_DATA).unwrap();
        let steps = serde_yaml::to_string(&y["runcmd"]).unwrap();
        let install = steps
            .lines()
            .find(|l| l.contains("petribox-agent"))
            .expect("a step installs the agent");
        assert!(install.contains("mount -o ro LABEL=CIDATA"), "{install}");
        assert!(install.contains("install -m 0755"), "{install}");
        assert!(
            install.contains("/usr/local/bin/petribox-agent"),
            "{install}"
        );
        assert!(install.contains("umount"), "{install}");
    }

    #[test]
    fn the_ready_script_hands_over_to_the_agent() {
        let script = ready_script();
        let last = script.lines().rev().find(|l| !l.trim().is_empty()).unwrap();
        assert_eq!(last.trim(), "exec /usr/local/bin/petribox-agent");
        let idle = script
            .find("IDLE used_kb")
            .expect("the build still measures memory");
        assert!(idle < script.find("exec /usr/local/bin/petribox-agent").unwrap());
        // The build path ends before the agent starts.
        assert!(script.contains("exit 0"));
    }

    #[test]
    fn the_second_removal_runs_only_after_a_dry_run_passes() {
        let y: serde_yaml::Value = serde_yaml::from_str(USER_DATA).unwrap();
        let block = y["runcmd"][1].as_str().unwrap();
        let dry = block.find(" -s purge --autoremove ").expect("a dry run");
        let real = block.find("purge --autoremove -y ").expect("the removal");
        assert!(dry < real);
        assert!(block.contains("DEBIAN_FRONTEND=noninteractive"));
        assert!(block.contains("timeout 900 "), "the build never hangs here");
        assert!(
            block.contains("< /dev/null"),
            "no question may stop the build"
        );
        let guard = block
            .lines()
            .find(|line| line.starts_with("if grep -E"))
            .expect("the dry run is checked");
        for needed in [
            "linux-(image|modules",
            "systemd",
            "gdm3",
            "gnome-shell",
            "sudo",
        ] {
            assert!(guard.contains(needed), "{needed} is not protected");
        }
        let list = block
            .lines()
            .find(|line| line.starts_with("for p in "))
            .unwrap();
        for wanted in [
            "man-db",
            "command-not-found",
            "bpftrace",
            "linux-perf",
            "rsyslog",
        ] {
            assert!(list.split(' ').any(|w| w == wanted), "{wanted} stays");
        }
        for kept in [
            "linux-headers",
            "nano",
            "apparmor",
            "sudo",
            "gdm3",
            "ubuntu-session",
        ] {
            assert!(
                !list.contains(kept),
                "{kept} is needed or drags the kernel along"
            );
        }
    }

    /// The kernel and its ramdisk change whenever packages do, so they are
    /// copied out after the last package change and the boot loader update.
    #[test]
    fn the_kernel_is_handed_over_after_the_last_package_change() {
        let y: serde_yaml::Value = serde_yaml::from_str(USER_DATA).unwrap();
        let steps: Vec<String> = y["runcmd"]
            .as_sequence()
            .unwrap()
            .iter()
            .map(|step| step.as_str().unwrap().to_string())
            .collect();
        let at = |needle: &str| steps.iter().position(|s| s.contains(needle)).unwrap();
        let copy = at("LABEL=PETRIEXPORT");
        assert!(copy > at("purge --autoremove -y ") && copy > at("update-grub"));
        assert!(copy < at("cloud-init.disabled"));
        let step = &steps[copy];
        assert!(step.contains("/boot/vmlinuz"));
        assert!(
            !step.contains("initrd"),
            "sandboxes start without a ramdisk"
        );
        assert!(step.contains("cp -L "), "the names in /boot are links");
        assert!(step.contains("umount"), "written out before power-off");
    }

    #[test]
    fn packages_are_only_touched_late_in_the_boot() {
        let y: serde_yaml::Value = serde_yaml::from_str(USER_DATA).unwrap();
        assert!(
            y.get("bootcmd").is_none(),
            "bootcmd runs before the system is up"
        );
        let first = y["runcmd"][0].as_str().unwrap();
        assert!(
            first.contains("DEBIAN_FRONTEND=noninteractive"),
            "no question may stop the build"
        );
        for line in first.lines().filter(|line| line.contains("apt-get ")) {
            assert!(
                line.contains("DPkg::Lock::Timeout="),
                "this waits for no lock: {line}"
            );
        }
        let early =
            ["write_files", "users", "apt"].map(|key| serde_yaml::to_string(&y[key]).unwrap());
        assert!(!early.concat().contains("apt-get"));
    }

    #[test]
    fn the_source_is_the_pinned_release_over_https() {
        assert_eq!(UBUNTU_RELEASE, "26.04");
        assert_eq!(
            UBUNTU_BASE_URL,
            "https://cloud-images.ubuntu.com/releases/26.04/release"
        );
        assert_eq!(UBUNTU_FILE, "ubuntu-26.04-server-cloudimg-amd64.img");
        assert_eq!(UBUNTU_DISK_BUDGET, 5 * 1024 * 1024 * 1024);
        assert_eq!(UBUNTU_IDLE_BUDGET_KB, 1024 * 1024);
        assert_eq!(
            META_DATA,
            "instance-id: petribox-ubuntu-26.04\nlocal-hostname: sandbox\n"
        );
    }

    #[test]
    fn the_last_console_line_is_cleaned_up() {
        let esc = '\u{1b}';
        let log = format!(
            "first\r\n{esc}[0;32m  OK  {esc}[0m] Reached target {esc}[0;1;39mGraphical{esc}[0m.\r\n\r\n"
        );
        assert_eq!(
            last_console_line(log.as_bytes()),
            "OK  ] Reached target Graphical."
        );
        assert_eq!(last_console_line(b""), "");
        assert_eq!(last_console_line(b"no newline yet"), "no newline yet");
        let long = "y".repeat(500);
        assert_eq!(
            last_console_line(long.as_bytes()).chars().count(),
            CONSOLE_LINE_CHARS
        );
        assert_eq!(last_console_line(&[b'a', 0xff, 0xfe, b'b', b'\n']), "ab");
    }

    #[test]
    fn a_failed_build_names_the_console_log() {
        let log = std::path::Path::new("images")
            .join("ubuntu")
            .join("last-build.log");
        let error = with_log(Error::Timeout("installing the system".into()), &log);
        assert_eq!(error.code(), "timeout");
        let text = error.to_string();
        assert!(
            text.starts_with("timed out: installing the system. "),
            "{text}"
        );
        assert!(text.contains("last-build.log"), "{text}");
    }
}
