//! Builds the Ubuntu image: the stock cloud image, stripped down to a
//! desktop, a terminal and a file manager, set up to log in by itself.

use crate::args::{Firmware, Tuning};
use crate::locate::{AGENT_FILE, QemuInstall, agent_binary};
use crate::ready::parse_idle;
use crate::seed::{copy_from_volume, write_export_disk, write_seed};
use crate::vm::{BootExtras, QemuEngine, QemuVm, SERIAL_LOG, qemu_img};
use petribox_core::config::{Overrides, resolve};
use petribox_core::engine::{ShutdownMode, Vm};
use petribox_core::fetch::{Digest, download_verified, fetch_text, parse_sums};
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
use std::path::Path;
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
const REPORT_EVERY: Duration = Duration::from_secs(5);
const TICK: Duration = Duration::from_millis(100);
/// How much of the console log is read to find its last line.
const TAIL_BYTES: u64 = 4096;
const CONSOLE_LINE_CHARS: usize = 100;
/// Where the console output of the last build is kept, in the image folder.
const LOG_FILE: &str = "last-build.log";
/// The guest copies its kernel and ramdisk onto this disk, under these
/// names, and the host keeps them beside the image under the same names.
const EXPORT_DISK: &str = "export.img";
const KERNEL_FILE: &str = "vmlinuz";
const INITRD_FILE: &str = "initrd.img";
/// How the kernel finds the root file system of the cloud image.
const ROOT: &str = "LABEL=cloudimg-rootfs";
const BUILD_LOCK: &str = "the ubuntu image (a build of it is running)";

#[derive(Clone, Debug, PartialEq)]
pub enum BuildStage {
    /// Bytes received so far, and the full size when the server gave it.
    Download(u64, Option<u64>),
    /// The system installs itself. `last_line` is what its console shows.
    Install { elapsed_s: u64, last_line: String },
    /// The new system starts once, and its memory use is measured.
    Settle,
    /// The disk is packed into the image file.
    Seal,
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
fn last_console_line(bytes: &[u8]) -> String {
    let text = plain_text(bytes);
    let last = text.lines().map(str::trim).rfind(|line| !line.is_empty());
    last.unwrap_or_default()
        .chars()
        .take(CONSOLE_LINE_CHARS)
        .collect()
}

/// The last `TAIL_BYTES` bytes of a file that may still be growing. Empty
/// when the file cannot be read.
fn read_tail(path: &Path) -> Vec<u8> {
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
fn with_log(error: Error, log: &Path) -> Error {
    let text = format!(
        "{error}. The console output of the system is in {}",
        log.display()
    );
    Error::remote(error.code(), text)
}

/// One boot of the build.
struct Boot<'a> {
    engine: &'a QemuEngine,
    spec: &'a VmSpec,
    paths: &'a DataPaths,
    disk: &'a Path,
    log: &'a Path,
}

impl Boot<'_> {
    /// Starts the machine in a run folder of its own and hands it to
    /// `watch`. However that ends, the machine is gone, its console output
    /// is in the log and its run folder is deleted when this returns.
    fn run<T>(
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

/// Waits about one tick, and takes what the guest sent meanwhile.
fn next_line(vm: &mut QemuVm) -> Option<String> {
    vm.next_guest_line().unwrap_or_else(|_| {
        sleep(TICK);
        None
    })
}

/// Waits for the system to install itself and power off.
fn watch_install(
    vm: &mut QemuVm,
    serial: &Path,
    progress: &mut dyn FnMut(BuildStage),
) -> Result<()> {
    let began = Instant::now();
    let mut reported: Option<Instant> = None;
    loop {
        if let Some(code) = vm.try_wait_exit()? {
            return match code {
                0 => Ok(()),
                code => Err(Error::Engine(format!(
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
            });
        }
        next_line(vm);
    }
}

/// Waits for the desktop of the new system to report its memory use and
/// for the system to power off. Returns the memory in use, in KiB.
fn watch_settle(vm: &mut QemuVm) -> Result<u64> {
    let began = Instant::now();
    let mut idle_used_kb = None;
    loop {
        if let Some(code) = vm.try_wait_exit()? {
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
        if let Some(used) = next_line(vm).as_deref().and_then(parse_idle) {
            idle_used_kb = Some(used);
        }
    }
}

/// Packs the disk into `golden` as a read-only file and returns its size.
fn seal(q: &QemuInstall, disk: &Path, sealed: &Path, golden: &Path) -> Result<u64> {
    const CONTEXT: &str = "putting the image in place";
    let mut args = ["convert", "-O", "qcow2"].map(OsStr::new).to_vec();
    args.extend([disk.as_os_str(), sealed.as_os_str()]);
    qemu_img(q, &args, "qemu-img could not pack the image")?;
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
pub fn build_ubuntu(
    q: &QemuInstall,
    tuning: &Tuning,
    paths: &DataPaths,
    progress: &mut dyn FnMut(BuildStage),
) -> Result<ImageManifest> {
    let dir = paths.image_dir(OS);
    paths.create_root()?;
    fs::create_dir_all(&dir).map_err(|e| Error::io("creating the image folder", e))?;
    let _lock = lock_sandbox(&dir, BUILD_LOCK)?;
    check_not_built(paths, OS)?;
    // Found before the long download, so a missing agent fails at once.
    let agent = fs::read(agent_binary()?).map_err(|e| Error::io("reading the guest agent", e))?;

    let source_url = format!("{UBUNTU_BASE_URL}/{UBUNTU_FILE}");
    let sums = fetch_text(&format!("{UBUNTU_BASE_URL}/SHA256SUMS"))?;
    let source_sha256 = parse_sums(&sums, UBUNTU_FILE).ok_or_else(|| {
        Error::Engine(format!(
            "the checksum list of the release does not name {UBUNTU_FILE}"
        ))
    })?;
    let download = dir.join("download").join(UBUNTU_FILE);
    let digest = Digest::Sha256(source_sha256.clone());
    download_verified(&source_url, &digest, &download, &mut |received, total| {
        progress(BuildStage::Download(received, total));
    })?;

    let mut partial = PartialImage::new(&dir);
    let (disk, seed) = (dir.join("disk.partial.qcow2"), dir.join("seed.img"));
    let (sealed, export) = (dir.join("disk.sealed.qcow2"), dir.join(EXPORT_DISK));
    for file in [&disk, &seed, &sealed, &export] {
        partial.track(file);
    }
    let (kernel, initrd) = (dir.join(KERNEL_FILE), dir.join(INITRD_FILE));
    for file in [&kernel, &initrd] {
        partial.keep(file);
    }
    fs::copy(&download, &disk).map_err(|e| Error::io("copying the downloaded system", e))?;
    let resize = ["resize", "-q"].map(OsStr::new);
    let resize = [&resize[..], &[disk.as_os_str(), OsStr::new(DISK_SIZE)]].concat();
    qemu_img(q, &resize, "qemu-img could not resize the disk")?;
    write_seed(&seed, USER_DATA, META_DATA, &[(AGENT_FILE, &agent)])?;
    write_export_disk(&export)?;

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
        disk: &disk,
        log: &log,
    };
    let install = &mut |vm: &mut QemuVm, serial: &Path| watch_install(vm, serial, progress);
    let first_boot = BootExtras {
        seed: Some(&seed),
        export: Some(&export),
        ..BootExtras::default()
    };
    boot.run(&first_boot, install)
        .map_err(|error| with_log(error, &log))?;
    for (name, to) in [(KERNEL_FILE, &kernel), (INITRD_FILE, &initrd)] {
        copy_from_volume(&export, name, to).map_err(|error| with_log(error, &log))?;
    }

    // The measuring boot starts the kernel the way every sandbox will, so
    // an image whose kernel does not start this way is never built.
    progress(BuildStage::Settle);
    let append = format!("root={ROOT} {}", crate::vm::KERNEL_ARGS);
    let settle_boot = BootExtras {
        kernel: Some((&kernel, &initrd, &append)),
        ..BootExtras::default()
    };
    let settle = &mut |vm: &mut QemuVm, _: &Path| watch_settle(vm);
    let idle_used_kb = boot
        .run(&settle_boot, settle)
        .map_err(|error| with_log(error, &log))?;

    progress(BuildStage::Seal);
    let golden = paths.golden_disk(OS);
    let disk_bytes = seal(q, &disk, &sealed, &golden)?;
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
        initrd: Some(INITRD_FILE.to_string()),
        root: Some(ROOT.to_string()),
        agent: Some(petribox_proto::VERSION),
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

    #[test]
    fn an_image_that_is_built_is_never_replaced() {
        let (_d, paths) = home();
        let disk = paths.golden_disk(GuestOs::Ubuntu);
        fs::create_dir_all(disk.parent().unwrap()).unwrap();
        fs::write(&disk, "disk").unwrap();
        let mut stages = Vec::new();
        let built = build_ubuntu(&no_engine(), &Tuning::default(), &paths, &mut |stage| {
            stages.push(stage)
        });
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
        let built = build_ubuntu(&no_engine(), &Tuning::default(), &paths, &mut |_| {});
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
        for file in ["/boot/vmlinuz", "/boot/initrd.img"] {
            assert!(step.contains(file), "{file}");
        }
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
