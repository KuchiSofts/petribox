//! Builds the Windows 11 image from Microsoft's Windows 11 Enterprise
//! Evaluation ISO, downloaded on this PC. Windows installs itself with the
//! answer file in `assets/windows11-autounattend.xml`, then
//! `assets/windows11-first-logon.ps1` installs the virtio drivers and the
//! guest agent, trims the system, measures the idle desktop and shuts it
//! down. The disk is then packed into the image.
//!
//! Petribox never hosts or bundles any Microsoft file.

use crate::args::Tuning;
use crate::image_ubuntu::{
    Boot, BuildStage, LOG_FILE, Machine, REPORT_EVERY, check_cancel, last_console_line, read_tail,
    seal, with_log,
};
use crate::locate::{QemuInstall, WINDOWS_AGENT, agent_binary};
use crate::seed::write_setup_stick;
use crate::vm::{BootExtras, QemuEngine, QemuVm, qemu_img};
use petribox_core::config::{Overrides, resolve};
use petribox_core::fetch::{Digest, download_verified_until};
use petribox_core::images::{ImageManifest, PartialImage, check_not_built, utc_timestamp};
use petribox_core::paths::DataPaths;
use petribox_core::spec::{GuestOs, NetworkMode};
use petribox_core::supervisor::lock_sandbox;
use petribox_core::{Error, Result, os};
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant, SystemTime};

/// Microsoft's Evaluation Center link for the en-US x64 ISO. It needs no
/// form or sign-in and redirects to the current build.
pub const WINDOWS_ISO_URL: &str =
    "https://go.microsoft.com/fwlink/?LinkId=2382600&clcid=0x409&culture=en-us&country=us";
/// The SHA-256 Microsoft publishes for that ISO in support article
/// KB5130867 (https://support.microsoft.com/help/5130867). A new build
/// from Microsoft no longer matches, and Petribox must be updated.
pub const WINDOWS_ISO_SHA256: &str =
    "bc3f24086ebadc94489066b5ad78089e2cf5c3491e90e790bb81a2b199c10e38";
pub const WINDOWS_RELEASE: &str = "11 Enterprise Evaluation 26H2 (26300.9457)";
const WINDOWS_ISO_FILE: &str = "windows11-enterprise-eval-26h2-en-us.iso";
/// The size of the file `WINDOWS_ISO_SHA256` pins, for one progress bar
/// over both downloads.
const WINDOWS_ISO_BYTES: u64 = 8_225_329_152;
/// The edition inside the evaluation ISO; it has only this one.
const IMAGE_INDEX: u32 = 1;

/// The virtio drivers for Windows, at a fixed version, never "latest".
/// The project publishes no hash, so this one was taken by a maintainer
/// from a download on 2026-12-12. A changed file on the server is refused.
pub const VIRTIO_URL: &str = "https://fedorapeople.org/groups/virt/virtio-win/direct-downloads/archive-virtio/virtio-win-0.1.302-1/virtio-win-0.1.302.iso";
pub const VIRTIO_SHA256: &str = "303f7ae40dad495d6ae474fdc571df58958a4dbc5c37a522d80f9a203867949d";
const VIRTIO_FILE: &str = "virtio-win-0.1.302.iso";
const VIRTIO_BYTES: u64 = 877_373_440;

const OS: GuestOs = GuestOs::Windows11;
const AUTOUNATTEND: &str = include_str!("../assets/windows11-autounattend.xml");
const FIRST_LOGON: &str = include_str!("../assets/windows11-first-logon.ps1");
const START: &str = include_str!("../assets/windows11-start.ps1");
const DISK_SIZE: &str = "64G";
const INSTALL_LIMIT: Duration = Duration::from_secs(90 * 60);
const BUILD_LOCK: &str = "the windows11 image (a build of it is running)";
/// The firmware waits a few seconds for a key before it starts from the
/// Windows CD. Enter is pressed this often for this long.
const PRESS_EVERY: Duration = Duration::from_secs(1);
const PRESS_FOR: Duration = Duration::from_secs(30);
/// Drive letters the virtio-win CD may get in Windows setup.
const LETTERS: &str = "DEFGHIJKL";

const BUILD_OK: &str = "PETRI-BUILD-OK";
const BUILD_FAIL: &str = "PETRI-BUILD-FAIL";

/// The license terms a person accepts before a build starts, in short. The
/// full text is in the evaluation itself, under Settings > System > About.
pub const LICENSE_NOTICE: &str = "\
Building this image installs Windows 11 Enterprise Evaluation, downloaded from Microsoft.
By going on you accept Microsoft's license terms for it (https://aka.ms/useterms). In short:
  - It is for testing and demos only: not for commercial, non-profit or
    revenue-generating work, and not after its 90 days.
  - One license is one running copy, so Petribox runs one Windows sandbox at a time.
  - Microsoft may collect data as its privacy statement says (https://aka.ms/privacy).
  - In the United States, disputes go to binding individual arbitration.
Setup's TPM and Secure Boot checks are skipped with registry values Microsoft does
not document, because QEMU on Windows has no TPM.";

/// The answer file with the edition and the driver folders filled in.
pub fn autounattend(image_index: u32) -> String {
    let paths: Vec<String> = LETTERS
        .chars()
        .enumerate()
        .map(|(n, letter)| {
            format!(
                "        <PathAndCredentials wcm:action=\"add\" wcm:keyValue=\"{}\">\n          <Path>{letter}:\\viostor\\w11\\amd64</Path>\n        </PathAndCredentials>",
                n + 1
            )
        })
        .collect();
    AUTOUNATTEND
        .replace("@@DRIVER_PATHS@@", &paths.join("\n"))
        .replace("@@IMAGE_INDEX@@", &image_index.to_string())
}

/// Progress over both downloads: `before` bytes of the earlier file and
/// `received` of this one.
fn download_stage(before: u64, received: u64) -> BuildStage {
    BuildStage::Download(before + received, Some(WINDOWS_ISO_BYTES + VIRTIO_BYTES))
}

/// What the first-logon script reported on the serial console.
#[derive(Debug, PartialEq)]
enum Report {
    Ok,
    Failed(String),
    Nothing,
}

fn first_logon_report(console: &str) -> Report {
    for line in console.lines().rev() {
        let line = line.trim();
        if line == BUILD_OK {
            return Report::Ok;
        }
        if let Some(reason) = line.strip_prefix(BUILD_FAIL) {
            let reason = petribox_core::text::for_terminal(reason);
            return Report::Failed(reason.trim().to_string());
        }
    }
    Report::Nothing
}

/// The memory in use, in KiB, that the first-logon script measured once
/// its work was done and the desktop had sat idle.
fn idle_from_console(console: &str) -> Option<u64> {
    console
        .lines()
        .rev()
        .find_map(|line| line.trim().strip_prefix("PETRI-IDLE used_kb="))
        .and_then(|kb| kb.parse().ok())
}

/// A machine Windows setup runs in: it can also press Enter, and say
/// whether QEMU still runs it.
trait SetupMachine: Machine {
    fn press_enter(&mut self);
    /// QEMU's run state, such as `running` or `internal-error`, when it
    /// answers.
    fn run_state(&mut self) -> Option<String>;
}

impl SetupMachine for QemuVm {
    fn press_enter(&mut self) {
        // A missed press only means the firmware waits for the next one.
        let _ = QemuVm::press_enter(self);
    }

    fn run_state(&mut self) -> Option<String> {
        QemuVm::run_state(self).ok()
    }
}

/// What QEMU writes to its log when the Windows hypervisor gives up on a
/// virtual CPU. QEMU still reports the machine as running after it.
const WHPX_CRASH: &str = "WHPX: Unexpected VP exit code";

/// The line in QEMU's log, next to the serial log, that says the guest's
/// CPU crashed, if there is one.
fn whpx_crash(serial: &Path) -> Option<String> {
    let log = read_tail(&serial.with_file_name("qemu.log"));
    String::from_utf8_lossy(&log)
        .lines()
        .find(|line| line.contains(WHPX_CRASH))
        .map(|line| {
            line[line.find(WHPX_CRASH).unwrap_or(0)..]
                .trim()
                .to_string()
        })
}

/// Run states in which QEMU has stopped the machine for good.
const DEAD_STATES: [&str; 3] = ["internal-error", "guest-panicked", "io-error"];

/// How one start of the machine ended.
#[derive(Debug, PartialEq)]
enum Finished {
    /// The first-logon script reported success and the machine powered off.
    Done,
    /// Setup restarted the machine, which ends QEMU under `-no-reboot`.
    Restarted,
}

/// Where one start of the machine stands within the whole install.
struct Phase {
    /// When the install began, over all starts.
    began: Instant,
    limit: Duration,
    /// The first start boots setup's CD, which waits for a key.
    first: bool,
}

/// Setup restarts the machine about four times. More than this means it
/// is going round in circles.
const MAX_STARTS: usize = 8;

/// Starts the machine with `start_once` until setup is done. Its argument
/// says whether this is the first start. A cancel stops it before the next
/// start.
fn install_until_done(
    cancel: &AtomicBool,
    start_once: &mut dyn FnMut(bool) -> Result<Finished>,
) -> Result<()> {
    for start in 0..MAX_STARTS {
        check_cancel(cancel)?;
        if start_once(start == 0)? == Finished::Done {
            return Ok(());
        }
    }
    Err(Error::Engine(format!(
        "Windows setup restarted {MAX_STARTS} times without finishing"
    )))
}

/// Watches one start of the machine while Windows installs itself, until
/// QEMU ends. A start that ends without a report from the first-logon
/// script is a restart of setup.
fn watch_install(
    vm: &mut dyn SetupMachine,
    serial: &Path,
    phase: &Phase,
    progress: &mut dyn FnMut(BuildStage),
    cancel: &AtomicBool,
) -> Result<Finished> {
    let started = Instant::now();
    let mut reported: Option<Instant> = None;
    let mut pressed: Option<Instant> = None;
    loop {
        check_cancel(cancel)?;
        if let Some(code) = vm.exit_code()? {
            if code != 0 {
                return Err(Error::Engine(format!(
                    "QEMU ended with code {code} while Windows was installing"
                )));
            }
            let console =
                String::from_utf8_lossy(&fs::read(serial).unwrap_or_default()).into_owned();
            return match first_logon_report(&console) {
                Report::Ok => Ok(Finished::Done),
                Report::Failed(reason) => Err(Error::Engine(format!(
                    "setting up the new Windows failed: {reason}"
                ))),
                Report::Nothing => Ok(Finished::Restarted),
            };
        }
        if phase.began.elapsed() >= phase.limit {
            return Err(Error::Timeout(format!(
                "installing Windows ({} minute limit)",
                phase.limit.as_secs() / 60
            )));
        }
        if phase.first
            && started.elapsed() < PRESS_FOR
            && pressed.is_none_or(|at| at.elapsed() >= PRESS_EVERY)
        {
            pressed = Some(Instant::now());
            vm.press_enter();
        }
        if reported.is_none_or(|at| at.elapsed() >= REPORT_EVERY) {
            reported = Some(Instant::now());
            if let Some(line) = whpx_crash(serial) {
                return Err(Error::Engine(format!(
                    "the virtual CPU crashed while Windows was installing ({line})"
                )));
            }
            if let Some(state) = vm.run_state().filter(|s| DEAD_STATES.contains(&s.as_str())) {
                return Err(Error::Engine(format!(
                    "QEMU stopped the machine while Windows was installing ({state}); \
                     its messages are in qemu.log"
                )));
            }
            progress(BuildStage::Install {
                elapsed_s: phase.began.elapsed().as_secs(),
                last_line: last_console_line(&read_tail(serial)),
            });
        }
        vm.guest_line();
    }
}

struct BuildFiles {
    disk: PathBuf,
    stick: PathBuf,
    sealed: PathBuf,
}

impl BuildFiles {
    fn new(dir: &Path) -> BuildFiles {
        BuildFiles {
            disk: dir.join("disk.partial.qcow2"),
            stick: dir.join("setup.img"),
            sealed: dir.join("disk.sealed.qcow2"),
        }
    }

    fn all(&self) -> [&PathBuf; 3] {
        [&self.disk, &self.stick, &self.sealed]
    }

    fn remove_leftovers(&self) -> Result<()> {
        for file in self.all() {
            match fs::remove_file(file) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(Error::io("removing what an earlier build left", e)),
            }
        }
        Ok(())
    }
}

fn begin(paths: &DataPaths) -> Result<File> {
    let dir = paths.image_dir(OS);
    paths.create_root()?;
    fs::create_dir_all(&dir).map_err(|e| Error::io("creating the image folder", e))?;
    let lock = lock_sandbox(&dir, BUILD_LOCK)?;
    check_not_built(paths, OS)?;
    BuildFiles::new(&dir).remove_leftovers()?;
    Ok(lock)
}

/// Builds the Windows 11 image under `images/windows11`. The caller has
/// shown [`LICENSE_NOTICE`] and the person accepted it.
///
/// A build that fails leaves the downloads and `last-build.log` and nothing
/// else. An image that is there already is never replaced.
pub fn build_windows11(
    q: &QemuInstall,
    tuning: &Tuning,
    paths: &DataPaths,
    progress: &mut dyn FnMut(BuildStage),
    cancel: &AtomicBool,
) -> Result<ImageManifest> {
    let dir = paths.image_dir(OS);
    let _lock = begin(paths)?;
    let agent = fs::read(agent_binary(&WINDOWS_AGENT)?)
        .map_err(|e| Error::io("reading the guest agent", e))?;

    let downloads = dir.join("download");
    let windows_iso = downloads.join(WINDOWS_ISO_FILE);
    let virtio_iso = downloads.join(VIRTIO_FILE);
    for (url, sha256, dest, before, bytes) in [
        (
            WINDOWS_ISO_URL,
            WINDOWS_ISO_SHA256,
            &windows_iso,
            0,
            WINDOWS_ISO_BYTES,
        ),
        (
            VIRTIO_URL,
            VIRTIO_SHA256,
            &virtio_iso,
            WINDOWS_ISO_BYTES,
            VIRTIO_BYTES,
        ),
    ] {
        let digest = Digest::Sha256(sha256.to_string());
        download_verified_until(
            url,
            &digest,
            dest,
            &mut |received, _| progress(download_stage(before, received)),
            cancel,
        )
        .map_err(|error| match error {
            Error::Checksum { .. } if url == WINDOWS_ISO_URL => {
                Error::Engine("Microsoft published a new Windows 11 build; update Petribox".into())
            }
            other => other,
        })?;
        // A file already on disk and verified reports no progress of its own.
        progress(download_stage(before, bytes));
        check_cancel(cancel)?;
    }

    let files = BuildFiles::new(&dir);
    let mut partial = PartialImage::new(&dir);
    for file in files.all() {
        partial.track(file);
    }
    let create = ["create", "-q", "-f", "qcow2"].map(OsStr::new);
    let create = [
        &create[..],
        &[files.disk.as_os_str(), OsStr::new(DISK_SIZE)],
    ]
    .concat();
    qemu_img(q, &create, "qemu-img could not make the disk")?;
    let answer = autounattend(IMAGE_INDEX);
    write_setup_stick(
        &files.stick,
        &[
            ("Autounattend.xml", answer.as_bytes()),
            ("first-logon.ps1", FIRST_LOGON.as_bytes()),
            ("start.ps1", START.as_bytes()),
            (WINDOWS_AGENT.name, &agent),
        ],
    )?;

    let log = dir.join(LOG_FILE);
    let _ = fs::remove_file(&log);
    let engine = QemuEngine {
        install: q.clone(),
        tuning: tuning.clone(),
        paths: paths.clone(),
    };
    // No network while it installs: setup cannot fetch updates or ask for
    // an online account.
    let overrides = Overrides {
        headless: true,
        net: Some(NetworkMode::None),
        ..Overrides::default()
    };
    let spec = resolve(OS.as_str(), &overrides, os::host_cpus())?;
    let boot = Boot {
        engine: &engine,
        spec: &spec,
        paths,
        disk: &files.disk,
        log: &log,
    };
    let cdroms = [windows_iso.as_path(), virtio_iso.as_path()];
    let setup = BootExtras {
        cdroms: &cdroms,
        setup_stick: Some(&files.stick),
        no_reboot: true,
        ..BootExtras::default()
    };
    let began = Instant::now();
    install_until_done(cancel, &mut |first| {
        let phase = Phase {
            began,
            limit: INSTALL_LIMIT,
            first,
        };
        let watch = &mut |vm: &mut QemuVm, serial: &Path| {
            watch_install(vm, serial, &phase, progress, cancel)
        };
        boot.run(&setup, watch)
    })
    .map_err(|error| with_log(error, &log))?;

    let console = fs::read_to_string(&log).unwrap_or_default();
    let idle_used_kb = idle_from_console(&console).ok_or_else(|| {
        with_log(
            Error::Engine("Windows did not report its idle memory use".into()),
            &log,
        )
    })?;

    check_cancel(cancel)?;
    progress(BuildStage::Seal);
    let golden = paths.golden_disk(OS);
    let disk_bytes = seal(q, &files.disk, &files.sealed, &golden, cancel)?;
    let manifest = ImageManifest {
        os: OS,
        release: WINDOWS_RELEASE.to_string(),
        source_url: WINDOWS_ISO_URL.to_string(),
        source_sha256: WINDOWS_ISO_SHA256.to_string(),
        built_utc: utc_timestamp(SystemTime::now()),
        firmware: "uefi".to_string(),
        disk_bytes,
        idle_used_kb,
        kernel: None,
        initrd: None,
        root: None,
        agent: Some(petribox_proto::VERSION),
        kind: None,
    };
    if let Err(error) = partial.commit(&manifest) {
        let _ = fs::remove_file(&golden);
        return Err(error);
    }
    Ok(manifest)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    #[test]
    fn the_answer_file_has_every_blank_filled() {
        let xml = autounattend(1);
        assert!(!xml.contains("@@"), "a placeholder is left");
        assert!(xml.contains("<Value>1</Value>"));
        for letter in LETTERS.chars() {
            assert!(
                xml.contains(&format!("<Path>{letter}:\\viostor\\w11\\amd64</Path>")),
                "{letter}"
            );
        }
        assert_eq!(xml.matches("wcm:keyValue=").count(), LETTERS.len());
    }

    #[test]
    fn the_answer_file_makes_tester_and_runs_the_first_logon_script() {
        let xml = autounattend(1);
        assert!(xml.contains("<Name>tester</Name>"));
        assert!(xml.contains("<HideOnlineAccountScreens>true</HideOnlineAccountScreens>"));
        assert!(xml.contains("first-logon.ps1 -Stick %d:"));
        assert!(xml.contains("<ComputerName>SANDBOX</ComputerName>"));
        // Setup numbers the USB stick 0: its driver is built in, while the
        // virtio disk's driver loads later from the CD. Disk 1 is the one
        // Windows goes on, and nothing touches disk 0.
        assert_eq!(xml.matches("<DiskID>1</DiskID>").count(), 2);
        assert!(!xml.contains("<DiskID>0</DiskID>"));
        for check in ["BypassTPMCheck", "BypassSecureBootCheck", "BypassRAMCheck"] {
            assert!(xml.contains(check), "{check}");
        }
    }

    #[test]
    fn the_answer_file_is_well_formed_xml() {
        // Every element that opens also closes, in order.
        let xml = autounattend(1);
        let mut open: Vec<String> = Vec::new();
        let mut rest = xml.as_str();
        while let Some(start) = rest.find('<') {
            let end = rest[start..].find('>').unwrap() + start;
            let tag = &rest[start + 1..end];
            rest = &rest[end + 1..];
            if tag.starts_with('?') || tag.starts_with('!') || tag.ends_with('/') {
                continue;
            }
            let name = tag.split_whitespace().next().unwrap();
            match name.strip_prefix('/') {
                Some(closing) => assert_eq!(open.pop().as_deref(), Some(closing)),
                None => open.push(name.to_string()),
            }
        }
        assert!(open.is_empty(), "left open: {open:?}");
    }

    #[test]
    fn the_elevated_task_runs_a_script_only_administrators_can_change() {
        // ProgramData lets every user add files; Program Files does not.
        assert!(FIRST_LOGON.contains(r#"Copy-Item "$Stick\start.ps1" "$install\start.ps1""#));
        assert!(FIRST_LOGON.contains(r#"-File `"$install\start.ps1`""#));
        assert!(!FIRST_LOGON.contains(r"$home_dir\start.ps1"));
    }

    #[test]
    fn the_scripts_are_plain_ascii() {
        // Windows PowerShell 5.1 reads a file without a byte order mark in
        // the system code page, so anything but ASCII could change meaning.
        for (name, text) in [("first-logon", FIRST_LOGON), ("start", START)] {
            assert!(text.is_ascii(), "{name}");
        }
    }

    #[test]
    fn both_downloads_fill_one_progress_bar() {
        let all = Some(WINDOWS_ISO_BYTES + VIRTIO_BYTES);
        assert_eq!(download_stage(0, 0), BuildStage::Download(0, all));
        assert_eq!(
            download_stage(WINDOWS_ISO_BYTES, 0),
            BuildStage::Download(WINDOWS_ISO_BYTES, all),
            "the drivers start where Windows ended"
        );
        assert_eq!(
            download_stage(WINDOWS_ISO_BYTES, VIRTIO_BYTES),
            BuildStage::Download(WINDOWS_ISO_BYTES + VIRTIO_BYTES, all)
        );
    }

    #[test]
    fn the_idle_memory_comes_from_the_console() {
        let console = "PETRI-STEP trim\r\nPETRI-IDLE used_kb=2345678\r\nPETRI-BUILD-OK\r\n";
        assert_eq!(idle_from_console(console), Some(2_345_678));
        assert_eq!(idle_from_console("PETRI-BUILD-OK\n"), None);
        assert_eq!(idle_from_console("PETRI-IDLE used_kb=lots\n"), None);
    }

    #[test]
    fn the_report_is_the_last_mark_on_the_console() {
        assert_eq!(
            first_logon_report("boot\nPETRI-STEP trim\nPETRI-BUILD-OK\n"),
            Report::Ok
        );
        assert_eq!(
            first_logon_report("PETRI-BUILD-FAIL the virtio-win CD is not in the machine\r\n"),
            Report::Failed("the virtio-win CD is not in the machine".into())
        );
        assert_eq!(
            first_logon_report("PETRI-BUILD-FAIL bad\x1b]0;title\x07 drive\n"),
            Report::Failed("bad]0;title drive".into()),
            "the guest's text cannot send terminal commands"
        );
        assert_eq!(first_logon_report("PETRI-STEP drivers\n"), Report::Nothing);
        assert_eq!(first_logon_report(""), Report::Nothing);
    }

    /// A machine that ends with `code` after `ticks` ticks.
    struct Fake {
        ticks: u32,
        code: i32,
        presses: u32,
        lines: VecDeque<String>,
        state: &'static str,
    }

    impl Machine for Fake {
        fn exit_code(&mut self) -> Result<Option<i32>> {
            Ok((self.ticks == 0).then_some(self.code))
        }
        fn guest_line(&mut self) -> Option<String> {
            self.ticks = self.ticks.saturating_sub(1);
            std::thread::sleep(Duration::from_millis(1));
            self.lines.pop_front()
        }
    }

    impl SetupMachine for Fake {
        fn press_enter(&mut self) {
            self.presses += 1;
        }
        fn run_state(&mut self) -> Option<String> {
            Some(self.state.to_string())
        }
    }

    fn fake(ticks: u32, code: i32) -> Fake {
        Fake {
            ticks,
            code,
            presses: 0,
            lines: VecDeque::new(),
            state: "running",
        }
    }

    fn watch(vm: &mut Fake, console: &str, limit: Duration) -> Result<Finished> {
        let d = tempfile::tempdir().unwrap();
        let serial = d.path().join("serial.log");
        fs::write(&serial, console).unwrap();
        let phase = Phase {
            began: Instant::now(),
            limit,
            first: true,
        };
        watch_install(vm, &serial, &phase, &mut |_| {}, &AtomicBool::new(false))
    }

    const HOUR: Duration = Duration::from_secs(3600);

    #[test]
    fn an_install_that_reports_ok_and_powers_off_is_done() {
        let mut vm = fake(3, 0);
        assert_eq!(
            watch(&mut vm, "PETRI-BUILD-OK\n", HOUR).unwrap(),
            Finished::Done
        );
        assert_eq!(vm.presses, 1, "Enter is pressed for the CD prompt");
    }

    #[test]
    fn a_failed_first_logon_gives_its_reason() {
        let error = watch(
            &mut fake(1, 0),
            "PETRI-BUILD-FAIL pnputil could not install NetKVM (5)\n",
            HOUR,
        )
        .unwrap_err()
        .to_string();
        assert!(
            error.contains("pnputil could not install NetKVM (5)"),
            "{error}"
        );
    }

    #[test]
    fn ending_without_a_report_is_a_restart() {
        // QEMU runs with -no-reboot, so each restart of setup ends it.
        assert_eq!(
            watch(&mut fake(1, 0), "", HOUR).unwrap(),
            Finished::Restarted
        );
    }

    #[test]
    fn enter_is_pressed_only_on_the_first_start() {
        // Later starts must boot from the disk, not setup's CD again.
        let d = tempfile::tempdir().unwrap();
        let serial = d.path().join("serial.log");
        fs::write(&serial, "").unwrap();
        let mut vm = fake(3, 0);
        let phase = Phase {
            began: Instant::now(),
            limit: HOUR,
            first: false,
        };
        watch_install(
            &mut vm,
            &serial,
            &phase,
            &mut |_| {},
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(vm.presses, 0);
    }

    #[test]
    fn setup_is_started_again_until_it_is_done() {
        let mut starts = Vec::new();
        install_until_done(&AtomicBool::new(false), &mut |first| {
            starts.push(first);
            Ok(if starts.len() == 4 {
                Finished::Done
            } else {
                Finished::Restarted
            })
        })
        .unwrap();
        assert_eq!(starts, [true, false, false, false]);
    }

    #[test]
    fn a_cancel_at_a_restart_starts_no_new_machine() {
        let cancel = AtomicBool::new(false);
        let mut starts = 0;
        let error = install_until_done(&cancel, &mut |_| {
            starts += 1;
            cancel.store(true, std::sync::atomic::Ordering::SeqCst);
            Ok(Finished::Restarted)
        })
        .unwrap_err();
        assert_eq!(starts, 1);
        assert_eq!(error.code(), "cancelled");
    }

    #[test]
    fn setup_that_never_finishes_stops_after_a_few_starts() {
        let mut starts = 0;
        let error = install_until_done(&AtomicBool::new(false), &mut |_| {
            starts += 1;
            Ok(Finished::Restarted)
        })
        .unwrap_err()
        .to_string();
        assert_eq!(starts, MAX_STARTS);
        assert!(error.contains("restarted"), "{error}");
    }

    #[test]
    fn the_time_limit_covers_every_start() {
        let phase = Phase {
            began: Instant::now() - Duration::from_secs(120),
            limit: Duration::from_secs(60),
            first: false,
        };
        let d = tempfile::tempdir().unwrap();
        let serial = d.path().join("serial.log");
        let error = watch_install(
            &mut fake(u32::MAX, 0),
            &serial,
            &phase,
            &mut |_| {},
            &AtomicBool::new(false),
        )
        .unwrap_err();
        assert!(matches!(error, Error::Timeout(_)), "{error}");
    }

    #[test]
    fn qemu_failing_is_an_error_even_with_a_report() {
        let error = watch(&mut fake(1, 1), "PETRI-BUILD-OK\n", HOUR)
            .unwrap_err()
            .to_string();
        assert!(error.contains("code 1"), "{error}");
    }

    #[test]
    fn a_machine_qemu_stopped_fails_at_once() {
        let mut vm = fake(u32::MAX, 0);
        vm.state = "internal-error";
        let error = watch(&mut vm, "", HOUR).unwrap_err().to_string();
        assert!(error.contains("internal-error"), "{error}");
    }

    #[test]
    fn a_whpx_crash_in_qemus_log_fails_at_once() {
        // QEMU keeps saying "running" after this; only its log tells.
        let d = tempfile::tempdir().unwrap();
        let serial = d.path().join("serial.log");
        fs::write(&serial, "").unwrap();
        fs::write(
            d.path().join("qemu.log"),
            "qemu-system-x86_64.exe: failed to get xsave state: No error\n\
             qemu-system-x86_64.exe: WHPX: Unexpected VP exit code 4\n",
        )
        .unwrap();
        let phase = Phase {
            began: Instant::now(),
            limit: HOUR,
            first: true,
        };
        let error = watch_install(
            &mut fake(u32::MAX, 0),
            &serial,
            &phase,
            &mut |_| {},
            &AtomicBool::new(false),
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("Unexpected VP exit code 4"), "{error}");
    }

    #[test]
    fn an_install_that_never_ends_times_out() {
        let error = watch(&mut fake(u32::MAX, 0), "", Duration::from_millis(50)).unwrap_err();
        assert!(matches!(error, Error::Timeout(_)), "{error}");
    }

    #[test]
    fn a_cancelled_build_stops_at_once() {
        let d = tempfile::tempdir().unwrap();
        let serial = d.path().join("serial.log");
        let cancel = AtomicBool::new(true);
        let phase = Phase {
            began: Instant::now(),
            limit: HOUR,
            first: true,
        };
        let outcome = watch_install(
            &mut fake(u32::MAX, 0),
            &serial,
            &phase,
            &mut |_| {},
            &cancel,
        );
        assert!(outcome.is_err());
    }

    #[test]
    fn the_pinned_hashes_are_sha256() {
        for hash in [WINDOWS_ISO_SHA256, VIRTIO_SHA256] {
            assert_eq!(hash.len(), 64);
            assert!(
                hash.bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            );
        }
    }
}
