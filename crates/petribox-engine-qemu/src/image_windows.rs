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
use crate::vm::{BootExtras, DEAD_STATES, ImageBoot, QemuEngine, QemuVm, qemu_img};
use petribox_core::config::{Overrides, resolve};
use petribox_core::fetch::{Digest, download_verified_until};
use petribox_core::images::{ImageManifest, PartialImage, check_not_built, utc_timestamp};
use petribox_core::paths::DataPaths;
use petribox_core::spec::{GuestOs, NetworkMode, SystemKind};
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
/// Installs the bundled programs before the user exists (specialize pass).
const APPS: &str = include_str!("../assets/windows11-apps.ps1");
/// Turns the Windows Update scan off, as SYSTEM (first sign-in, after setup).
const QUIET: &str = include_str!("../assets/windows11-quiet.ps1");
const DISK_SIZE: &str = "64G";
const INSTALL_LIMIT: Duration = Duration::from_secs(90 * 60);
const BUILD_LOCK: &str = "the windows11 image (a build of it is running)";
const OWN_BUILD_LOCK: &str = "the custom image (a build of your Windows is running)";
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

/// How much the first-logon script takes out of Windows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Trim {
    /// Store apps, web search, OneDrive, consumer features and updates.
    #[default]
    Standard,
    /// Also telemetry services and tasks, Copilot, Recall, Widgets, error
    /// reporting, location, hibernation, more apps and the component store.
    Super,
}

impl Trim {
    pub fn as_str(self) -> &'static str {
        match self {
            Trim::Standard => "standard",
            Trim::Super => "super",
        }
    }
}

impl std::str::FromStr for Trim {
    type Err = ();

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s {
            "standard" => Ok(Trim::Standard),
            "super" => Ok(Trim::Super),
            _ => Err(()),
        }
    }
}

/// Which edition of a Windows ISO is installed when the user gives no key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Edition {
    /// The ISO's first edition: right for media with only one, such as the
    /// evaluation.
    First,
    Pro,
    Education,
    Enterprise,
}

impl Edition {
    /// The KMS client setup key Microsoft publishes for the edition on
    /// Microsoft Learn ("KMS client activation and product keys"). It picks
    /// the edition and leaves Windows unactivated.
    fn setup_key(self) -> Option<&'static str> {
        match self {
            Edition::First => None,
            Edition::Pro => Some("W269N-WFGWX-YVC9B-4J6C9-T83GX"), // privacy-check: allow (published by Microsoft)
            Edition::Education => Some("NW6C2-QMPVW-D7KKK-3GKT6-VCFB2"), // privacy-check: allow (published by Microsoft)
            Edition::Enterprise => Some("NPPR9-FWDCX-D2C8J-H872K-2YT43"), // privacy-check: allow (published by Microsoft)
        }
    }
}

impl std::str::FromStr for Edition {
    type Err = ();

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s {
            "first" => Ok(Edition::First),
            "pro" => Ok(Edition::Pro),
            "education" => Ok(Edition::Education),
            "enterprise" => Ok(Edition::Enterprise),
            _ => Err(()),
        }
    }
}

/// What goes into the answer file. Every value is checked when it is made,
/// so nothing in it can break the XML.
#[derive(Clone, PartialEq, Eq)]
pub struct Answer {
    /// The virtio-win folder of the disk driver setup loads: `w11` for the
    /// evaluation, `w10` for the user's own media, which starts both.
    drivers: &'static str,
    edition: Edition,
    key: Option<String>,
    language: String,
    pub trim: Trim,
}

impl std::fmt::Debug for Answer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Answer")
            .field("edition", &self.edition)
            .field("key", &self.key.as_ref().map(|_| "(hidden)"))
            .field("language", &self.language)
            .field("trim", &self.trim)
            .finish()
    }
}

impl Answer {
    /// Microsoft's evaluation: its only edition, no key, US English.
    pub fn evaluation() -> Answer {
        Answer {
            drivers: "w11",
            edition: Edition::First,
            key: None,
            language: "en-US".into(),
            trim: Trim::Super,
        }
    }

    /// `key`, when given, is the user's own product key and decides the
    /// edition. `language` is the ISO's language, such as `en-US`.
    pub fn new(
        edition: Edition,
        key: Option<String>,
        language: &str,
        trim: Trim,
    ) -> Result<Answer> {
        let key = match key {
            Some(key) => {
                let key = key.trim().to_ascii_uppercase();
                if !product_key_ok(&key) {
                    return Err(Error::config(
                        "key",
                        "expected a product key: five groups of five letters or digits",
                    ));
                }
                Some(key)
            }
            None => None,
        };
        if !language_ok(language) {
            return Err(Error::config(
                "language",
                "expected the ISO's language, such as en-US or de-DE",
            ));
        }
        Ok(Answer {
            drivers: "w10",
            edition,
            key,
            language: language.to_string(),
            trim,
        })
    }
}

/// Five groups of five letters or digits.
fn product_key_ok(key: &str) -> bool {
    let groups: Vec<&str> = key.split('-').collect();
    groups.len() == 5
        && groups.iter().all(|g| {
            g.len() == 5
                && g.bytes()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
        })
}

/// A language tag such as `en-US` or `sr-Latn-RS`.
fn language_ok(language: &str) -> bool {
    let parts: Vec<&str> = language.split('-').collect();
    (2..=3).contains(&parts.len())
        && (2..=3).contains(&parts[0].len())
        && parts[0].bytes().all(|b| b.is_ascii_lowercase())
        && parts[1..]
            .iter()
            .all(|p| (2..=4).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_alphanumeric()))
}

/// The answer file with the language, the edition, the key, the trim and
/// the driver folders filled in.
pub fn autounattend(answer: &Answer) -> String {
    let version = answer.drivers;
    let paths: Vec<String> = LETTERS
        .chars()
        .enumerate()
        .map(|(n, letter)| {
            format!(
                "        <PathAndCredentials wcm:action=\"add\" wcm:keyValue=\"{}\">\n          <Path>{letter}:\\viostor\\{version}\\amd64</Path>\n        </PathAndCredentials>",
                n + 1
            )
        })
        .collect();
    let key = answer.key.as_deref().or(answer.edition.setup_key());
    let install_from = match key {
        // The key decides the edition.
        Some(_) => String::new(),
        None => "          <InstallFrom>\n            <MetaData wcm:action=\"add\">\n              <Key>/IMAGE/INDEX</Key>\n              <Value>1</Value>\n            </MetaData>\n          </InstallFrom>\n".to_string(),
    };
    let product_key = match key {
        Some(key) => format!(
            "        <ProductKey>\n          <Key>{key}</Key>\n          <WillShowUI>OnError</WillShowUI>\n        </ProductKey>"
        ),
        None => String::new(),
    };
    AUTOUNATTEND
        .replace("@@DRIVER_PATHS@@", &paths.join("\n"))
        .replace("@@INSTALL_FROM@@", &install_from)
        .replace("@@PRODUCT_KEY@@", &product_key)
        .replace("@@LANGUAGE@@", &answer.language)
        .replace("@@TRIM@@", answer.trim.as_str())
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
    /// The new disk. Setup that has written nothing to it after
    /// `quiet_limit` on the first start shows an error or waits for an
    /// answer nobody can give.
    disk: Option<PathBuf>,
    quiet_limit: Duration,
}

/// How long setup may run before it writes to the disk. It takes a few
/// minutes; an error, a key page or a language page never write.
const QUIET_LIMIT: Duration = Duration::from_secs(10 * 60);

fn file_size(path: &Path) -> u64 {
    fs::metadata(path).map(|m| m.len()).unwrap_or(0)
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
    let empty_disk = phase.disk.as_deref().map(file_size);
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
            if let (true, Some(disk), Some(empty)) = (phase.first, &phase.disk, empty_disk)
                && started.elapsed() >= phase.quiet_limit
                && file_size(disk) <= empty
            {
                return Err(Error::Engine(format!(
                    "Windows setup wrote nothing to the disk in {} minutes: it did not start \
                     from the ISO, or it stopped at an error or a question. With your own ISO, \
                     check that the edition or product key matches it and that the language is \
                     the ISO's",
                    phase.quiet_limit.as_secs() / 60
                )));
            }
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
            let tail = read_tail(serial);
            let written = phase.disk.as_deref().map_or(0, file_size);
            let fraction = install_fraction(written, &String::from_utf8_lossy(&tail));
            progress(BuildStage::Install {
                elapsed_s: phase.began.elapsed().as_secs(),
                last_line: last_console_line(&tail),
                fraction: Some(fraction.max(phase_floor(phase))),
            });
        }
        vm.guest_line();
    }
}

/// About how much a finished Windows install has written to its new disk.
const INSTALLED_BYTES: u64 = 10_000_000_000;

/// How far a Windows install is, from 0 to 1: setup filling the disk is the
/// first 70%, then each step first logon reports.
fn install_fraction(disk_bytes: u64, console: &str) -> f32 {
    let copied = (disk_bytes as f32 / INSTALLED_BYTES as f32).min(1.0) * 0.7;
    let step = [
        ("PETRI-STEP drivers", 0.75),
        ("PETRI-STEP agent", 0.8),
        ("PETRI-STEP apps", 0.82),
        ("PETRI-STEP trim", 0.85),
        ("PETRI-STEP cleanup", 0.93),
    ]
    .iter()
    .filter(|(marker, _)| console.contains(marker))
    .map(|(_, at)| *at)
    .fold(0.0, f32::max);
    copied.max(step).min(0.99)
}

/// Later starts are past setup's copy, which the disk size alone does not
/// show once Windows reuses space.
fn phase_floor(phase: &Phase) -> f32 {
    if phase.first { 0.0 } else { 0.7 }
}

/// The files a Windows build makes in the image folder.
pub(crate) const BUILD_FILE_NAMES: [&str; 3] =
    ["disk.partial.qcow2", "setup.img", "disk.sealed.qcow2"];

struct BuildFiles {
    disk: PathBuf,
    stick: PathBuf,
    sealed: PathBuf,
}

impl BuildFiles {
    fn new(dir: &Path) -> BuildFiles {
        BuildFiles {
            disk: dir.join(BUILD_FILE_NAMES[0]),
            stick: dir.join(BUILD_FILE_NAMES[1]),
            sealed: dir.join(BUILD_FILE_NAMES[2]),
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

fn begin(paths: &DataPaths, os: GuestOs, label: &str) -> Result<File> {
    let dir = paths.image_dir(os);
    paths.create_root()?;
    fs::create_dir_all(&dir).map_err(|e| Error::io("creating the image folder", e))?;
    let lock = lock_sandbox(&dir, label)?;
    check_not_built(paths, os)?;
    BuildFiles::new(&dir).remove_leftovers()?;
    Ok(lock)
}

/// Progress over all downloads: `before` bytes of the earlier files and
/// `received` of this one, out of `all`.
fn download_stage(before: u64, received: u64, all: u64) -> BuildStage {
    BuildStage::Download(before + received, Some(all))
}

/// Downloads one file Petribox pins by hash, reporting progress from
/// `before` bytes over `all`.
fn fetch(
    url: &str,
    sha256: &str,
    dest: &Path,
    (before, bytes, all): (u64, u64, u64),
    progress: &mut dyn FnMut(BuildStage),
    cancel: &AtomicBool,
) -> Result<()> {
    let digest = Digest::Sha256(sha256.to_string());
    download_verified_until(
        url,
        &digest,
        dest,
        &mut |received, _| progress(download_stage(before, received, all)),
        cancel,
    )
    .map_err(|error| match error {
        Error::Checksum { .. } if url == WINDOWS_ISO_URL => {
            Error::Engine("Microsoft published a new Windows 11 build; update Petribox".into())
        }
        other => other,
    })?;
    // A file already on disk and verified reports no progress of its own.
    progress(download_stage(before, bytes, all));
    check_cancel(cancel)
}

/// One Windows install, from `windows_iso` into the image folder of `os`.
struct WindowsBuild<'a> {
    os: GuestOs,
    windows_iso: &'a Path,
    virtio_iso: &'a Path,
    answer: &'a Answer,
    disk_size: &'a str,
    /// The Windows guest agent, read before anything is downloaded.
    agent: &'a [u8],
    /// The installer of VLC Redesign, or why it was left out.
    player: &'a Player,
}

/// The checked VLC Redesign installer, or the note that says why the image
/// is built without it.
type Player = std::result::Result<Vec<u8>, String>;

/// What the stick holds for the bundled programs: `apps.ps1`, and the
/// installer or the note for the build log.
fn player_files(player: &Player) -> Vec<(&'static str, &[u8])> {
    let mut files = vec![("apps.ps1", APPS.as_bytes())];
    match player {
        Ok(setup) => files.push((crate::apps::vlc::WINDOWS_FILE, setup)),
        Err(note) => files.push(("apps-notes.txt", note.as_bytes())),
    }
    files
}

/// `setup` if it is the pinned installer. The file is read after its check,
/// so the bytes that go on the stick are checked again.
fn checked_installer(setup: Vec<u8>) -> Player {
    use sha2::{Digest as _, Sha256};
    let sum: String = Sha256::digest(&setup)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    if sum == crate::apps::vlc::WINDOWS_SHA256 {
        Ok(setup)
    } else {
        Err("VLC Redesign was left out: its setup changed on disk after it was checked".into())
    }
}

/// Downloads the pinned VLC Redesign installer into `downloads` and reads
/// it. The player is optional: a download that fails or does not match the
/// pin leaves it out and the build goes on. Only a cancel stops the build.
fn fetch_vlc(
    downloads: &Path,
    (before, all): (u64, u64),
    progress: &mut dyn FnMut(BuildStage),
    cancel: &AtomicBool,
) -> Result<Player> {
    use crate::apps::vlc;
    let dest = downloads.join(vlc::WINDOWS_DOWNLOAD);
    let got = fetch(
        vlc::WINDOWS_URL,
        vlc::WINDOWS_SHA256,
        &dest,
        (before, vlc::WINDOWS_BYTES, all),
        progress,
        cancel,
    );
    check_cancel(cancel)?;
    Ok(match got {
        Err(e) => Err(format!("VLC Redesign was left out: {e}")),
        Ok(()) => match fs::read(&dest) {
            Err(e) => Err(format!("VLC Redesign was left out: reading its setup: {e}")),
            Ok(setup) => checked_installer(setup),
        },
    })
}

fn read_agent() -> Result<Vec<u8>> {
    fs::read(agent_binary(&WINDOWS_AGENT)?).map_err(|e| Error::io("reading the guest agent", e))
}

/// Installs and trims Windows, then packs the disk into the image. Returns
/// the packed size, the idle memory use and the image not yet committed.
fn install_and_seal(
    q: &QemuInstall,
    tuning: &Tuning,
    paths: &DataPaths,
    build: &WindowsBuild,
    progress: &mut dyn FnMut(BuildStage),
    cancel: &AtomicBool,
) -> Result<(u64, u64, PartialImage)> {
    let dir = paths.image_dir(build.os);
    let files = BuildFiles::new(&dir);
    let mut partial = PartialImage::new(&dir);
    for file in files.all() {
        partial.track(file);
    }
    let create = ["create", "-q", "-f", "qcow2"].map(OsStr::new);
    let create = [
        &create[..],
        &[files.disk.as_os_str(), OsStr::new(build.disk_size)],
    ]
    .concat();
    qemu_img(q, &create, "qemu-img could not make the disk")?;
    // The stick may hold the user's product key. It is one of the build's
    // temporary files, so it is deleted when the build ends either way.
    let answer = autounattend(build.answer);
    let mut stick = vec![
        ("Autounattend.xml", answer.as_bytes()),
        ("first-logon.ps1", FIRST_LOGON.as_bytes()),
        ("quiet.ps1", QUIET.as_bytes()),
        (WINDOWS_AGENT.name, build.agent),
    ];
    stick.extend(player_files(build.player));
    write_setup_stick(&files.stick, &stick)?;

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
    let spec = resolve(build.os.as_str(), &overrides, os::host_cpus())?;
    let boot = Boot {
        engine: &engine,
        spec: &spec,
        paths,
        disk: &files.disk,
        log: &log,
    };
    let cdroms = [build.windows_iso, build.virtio_iso];
    let setup = BootExtras {
        cdroms: &cdroms,
        setup_stick: Some(&files.stick),
        no_reboot: true,
        image: ImageBoot {
            windows_cpu: true,
            ..ImageBoot::default()
        },
        ..BootExtras::default()
    };
    let began = Instant::now();
    install_until_done(cancel, &mut |first| {
        let phase = Phase {
            began,
            limit: INSTALL_LIMIT,
            first,
            disk: Some(files.disk.clone()),
            quiet_limit: QUIET_LIMIT,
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
    let golden = paths.golden_disk(build.os);
    let disk_bytes = seal(q, &files.disk, &files.sealed, &golden, cancel)?;
    Ok((disk_bytes, idle_used_kb, partial))
}

/// Writes the manifest, which makes the image count as built.
fn commit(paths: &DataPaths, partial: PartialImage, manifest: &ImageManifest) -> Result<()> {
    if let Err(error) = partial.commit(manifest) {
        let _ = fs::remove_file(paths.golden_disk(manifest.os));
        return Err(error);
    }
    Ok(())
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
    let _lock = begin(paths, OS, BUILD_LOCK)?;
    let agent = read_agent()?;
    let downloads = dir.join("download");
    let windows_iso = downloads.join(WINDOWS_ISO_FILE);
    let virtio_iso = downloads.join(VIRTIO_FILE);
    let vlc_bytes = crate::apps::vlc::WINDOWS_BYTES;
    let all = WINDOWS_ISO_BYTES + VIRTIO_BYTES + vlc_bytes;
    fetch(
        WINDOWS_ISO_URL,
        WINDOWS_ISO_SHA256,
        &windows_iso,
        (0, WINDOWS_ISO_BYTES, all),
        progress,
        cancel,
    )?;
    fetch(
        VIRTIO_URL,
        VIRTIO_SHA256,
        &virtio_iso,
        (WINDOWS_ISO_BYTES, VIRTIO_BYTES, all),
        progress,
        cancel,
    )?;
    let player = fetch_vlc(
        &downloads,
        (WINDOWS_ISO_BYTES + VIRTIO_BYTES, all),
        progress,
        cancel,
    )?;

    let build = WindowsBuild {
        os: OS,
        windows_iso: &windows_iso,
        virtio_iso: &virtio_iso,
        answer: &Answer::evaluation(),
        disk_size: DISK_SIZE,
        agent: &agent,
        player: &player,
    };
    let (disk_bytes, idle_used_kb, partial) =
        install_and_seal(q, tuning, paths, &build, progress, cancel)?;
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
    commit(paths, partial, &manifest)?;
    Ok(manifest)
}

/// The user's own Windows 10 or 11 ISO, installed with no clicks and
/// trimmed.
#[derive(Clone, Debug)]
pub struct OwnWindows {
    pub iso: PathBuf,
    pub answer: Answer,
    /// The size of the new disk, as qemu-img takes it, such as `64G`.
    pub disk_size: String,
}

/// Builds the `custom` image from the user's own Windows ISO: an
/// unattended install with the virtio drivers, the agent and the trim, as
/// for the Windows 11 image. Only the virtio drivers and VLC Redesign are
/// downloaded.
pub fn build_own_windows(
    q: &QemuInstall,
    tuning: &Tuning,
    paths: &DataPaths,
    own: &OwnWindows,
    progress: &mut dyn FnMut(BuildStage),
    cancel: &AtomicBool,
) -> Result<ImageManifest> {
    const CUSTOM: GuestOs = GuestOs::Custom;
    crate::image_custom::check_iso(&own.iso)?;
    let dir = paths.image_dir(CUSTOM);
    let _lock = begin(paths, CUSTOM, OWN_BUILD_LOCK)?;
    // A hand install shares the folder; what it left goes too.
    crate::image_custom::remove_custom_leftovers(&dir)?;
    let agent = read_agent()?;
    let downloads = dir.join("download");
    let virtio_iso = downloads.join(VIRTIO_FILE);
    let all = VIRTIO_BYTES + crate::apps::vlc::WINDOWS_BYTES;
    fetch(
        VIRTIO_URL,
        VIRTIO_SHA256,
        &virtio_iso,
        (0, VIRTIO_BYTES, all),
        progress,
        cancel,
    )?;
    let player = fetch_vlc(&downloads, (VIRTIO_BYTES, all), progress, cancel)?;
    let sha256 = petribox_core::fetch::sha256_file(&own.iso)?;
    check_cancel(cancel)?;

    let build = WindowsBuild {
        os: CUSTOM,
        windows_iso: &own.iso,
        virtio_iso: &virtio_iso,
        answer: &own.answer,
        disk_size: &own.disk_size,
        agent: &agent,
        player: &player,
    };
    let (disk_bytes, idle_used_kb, partial) =
        install_and_seal(q, tuning, paths, &build, progress, cancel)?;
    let release = crate::image_custom::release_name(&own.iso);
    let manifest = ImageManifest {
        os: CUSTOM,
        source_url: format!("file:{release}"),
        release,
        source_sha256: sha256,
        built_utc: utc_timestamp(SystemTime::now()),
        firmware: "uefi".to_string(),
        disk_bytes,
        idle_used_kb,
        kernel: None,
        initrd: None,
        root: None,
        agent: Some(petribox_proto::VERSION),
        kind: Some(SystemKind::Windows),
    };
    commit(paths, partial, &manifest)?;
    Ok(manifest)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    /// Made at run time, so that no key-shaped text is in the source.
    fn test_key() -> String {
        ["ABCDE", "FGHIJ", "KLMNO", "PQRST", "UVW12"].join("-")
    }

    fn own(edition: Edition, key: Option<&str>, language: &str, trim: Trim) -> Result<Answer> {
        Answer::new(edition, key.map(str::to_string), language, trim)
    }

    #[test]
    fn the_evaluation_installs_its_only_edition_with_no_key() {
        let xml = autounattend(&Answer::evaluation());
        assert!(xml.contains("<Key>/IMAGE/INDEX</Key>") && xml.contains("<Value>1</Value>"));
        assert!(!xml.contains("<ProductKey>"));
        assert!(xml.contains("<UILanguage>en-US</UILanguage>"));
        assert!(xml.contains("-Trim super"));
    }

    #[test]
    fn your_key_picks_the_edition() {
        let answer = own(
            Edition::First,
            Some(" abcde-fghij-klmno-pqrst-uvw12 "),
            "en-US",
            Trim::Super,
        )
        .unwrap();
        let xml = autounattend(&answer);
        assert!(xml.contains(&format!("<Key>{}</Key>", test_key())), "{xml}");
        assert!(!xml.contains("/IMAGE/INDEX"), "the key decides the edition");
        assert!(xml.contains("-Trim super"));
    }

    /// Microsoft publishes these KMS client setup keys on Microsoft Learn
    /// ("KMS client activation and product keys"). Windows installs with
    /// them and stays unactivated until the user activates it.
    #[test]
    fn without_a_key_the_edition_gets_microsofts_setup_key() {
        for (edition, key) in [
            (Edition::Pro, "W269N-WFGWX-YVC9B-4J6C9-T83GX"), // privacy-check: allow (published by Microsoft)
            (Edition::Education, "NW6C2-QMPVW-D7KKK-3GKT6-VCFB2"), // privacy-check: allow (published by Microsoft)
            (Edition::Enterprise, "NPPR9-FWDCX-D2C8J-H872K-2YT43"), // privacy-check: allow (published by Microsoft)
        ] {
            let xml = autounattend(&own(edition, None, "en-US", Trim::Standard).unwrap());
            assert!(xml.contains(&format!("<Key>{key}</Key>")), "{edition:?}");
            assert!(!xml.contains("/IMAGE/INDEX"));
        }
    }

    #[test]
    fn the_language_goes_everywhere_setup_reads_one() {
        let xml = autounattend(&own(Edition::Pro, None, "de-DE", Trim::Standard).unwrap());
        assert_eq!(xml.matches("de-DE").count(), 9, "{xml}");
        assert!(!xml.contains("en-US"));
    }

    #[test]
    fn values_that_could_break_the_xml_are_refused() {
        for key in ["<Key>", "AAAAA-BBBBB", "AAAAA-BBBBB-CCCCC-DDDDD-EEEE&", ""] {
            assert!(
                own(Edition::First, Some(key), "en-US", Trim::Standard).is_err(),
                "{key}"
            );
        }
        for language in ["", "en", "en-US<", "en_US", "english-language"] {
            assert!(
                own(Edition::Pro, None, language, Trim::Standard).is_err(),
                "{language}"
            );
        }
        own(Edition::Pro, None, "sr-Latn-RS", Trim::Standard).unwrap();
    }

    #[test]
    fn a_key_is_never_shown_in_debug_output() {
        let answer = own(Edition::First, Some(&test_key()), "en-US", Trim::Standard).unwrap();
        assert!(!format!("{answer:?}").contains("ABCDE"));
    }

    /// Setup stops with 0x80070103 when two folders hold the same disk
    /// driver, so only one version is listed. The Windows 10 driver also
    /// starts Windows 11 setup; the evaluation keeps the one it was built
    /// with.
    #[test]
    fn one_disk_driver_version_is_listed() {
        let xml = autounattend(&Answer::evaluation());
        assert!(xml.contains(":\\viostor\\w11\\amd64</Path>"));
        assert!(!xml.contains("\\w10\\"));
        let own = autounattend(&own(Edition::Pro, None, "en-US", Trim::Super).unwrap());
        assert!(own.contains(":\\viostor\\w10\\amd64</Path>"));
        assert!(!own.contains("\\w11\\"));
        assert_eq!(own.matches("wcm:keyValue=").count(), LETTERS.len());
    }

    #[test]
    fn setup_that_writes_nothing_to_the_disk_fails_early() {
        let d = tempfile::tempdir().unwrap();
        let serial = d.path().join("serial.log");
        fs::write(&serial, "").unwrap();
        let disk = d.path().join("disk.qcow2");
        fs::write(&disk, [0u8; 1000]).unwrap();
        let phase = Phase {
            began: Instant::now(),
            limit: HOUR,
            first: true,
            disk: Some(disk),
            quiet_limit: Duration::ZERO,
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
        assert!(error.contains("wrote nothing to the disk"), "{error}");
        assert!(error.contains("edition"), "{error}");
    }

    /// The evaluation image is for fast throwaway sandboxes, so it gets the
    /// full trim, and Super makes the desktop quick over the sandbox screen.
    #[test]
    fn the_evaluation_image_is_trimmed_super_and_fast() {
        assert_eq!(Answer::evaluation().trim, Trim::Super);
        for setting in [
            "VisualFXSetting",
            "EnableTransparency",
            "LetAppsRunInBackground",
            "StartupDelayInMSec",
            "SCHEME_MIN",
        ] {
            assert!(FIRST_LOGON.contains(setting), "{setting}");
        }
    }

    /// `New-Item -Force` on a registry key that exists deletes it with all
    /// its values, so a key with several policies kept only the last one.
    #[test]
    fn the_script_never_recreates_a_registry_key() {
        let keys = FIRST_LOGON
            .lines()
            .filter(|l| l.contains("New-Item ") && !l.contains("Directory"));
        for line in keys {
            assert!(line.contains("Test-Path"), "unguarded: {line}");
        }
    }

    #[test]
    fn the_install_shows_how_far_it_is() {
        assert_eq!(install_fraction(0, ""), 0.0);
        assert!((install_fraction(INSTALLED_BYTES / 2, "") - 0.35).abs() < 0.01);
        assert!((install_fraction(INSTALLED_BYTES * 2, "") - 0.7).abs() < 0.01);
        let trim = "PETRI-STEP drivers\nPETRI-STEP agent\nPETRI-STEP trim super\n";
        assert!((install_fraction(INSTALLED_BYTES, trim) - 0.85).abs() < 0.01);
        // Never 100% before the build really ends.
        let all = "PETRI-STEP cleanup\n";
        assert!(install_fraction(u64::MAX, all) < 1.0);
    }

    #[test]
    fn only_the_first_start_checks_the_disk() {
        // Later starts boot Windows from the disk, which may not grow.
        let d = tempfile::tempdir().unwrap();
        let serial = d.path().join("serial.log");
        fs::write(&serial, "").unwrap();
        let disk = d.path().join("disk.qcow2");
        fs::write(&disk, [0u8; 1000]).unwrap();
        let phase = Phase {
            began: Instant::now(),
            limit: HOUR,
            first: false,
            disk: Some(disk),
            quiet_limit: Duration::ZERO,
        };
        let end = watch_install(
            &mut fake(3, 0),
            &serial,
            &phase,
            &mut |_| {},
            &AtomicBool::new(false),
        );
        assert!(end.is_ok(), "{end:?}");
    }

    #[test]
    fn the_trim_keeps_defender_and_removes_setups_answer_copy() {
        assert!(!FIRST_LOGON.contains("DisableRealtimeMonitoring"));
        assert!(!FIRST_LOGON.contains("DisableAntiSpyware"));
        assert!(FIRST_LOGON.contains("Panther"));
        assert!(FIRST_LOGON.contains("$Trim -eq 'super'"));
        assert!(FIRST_LOGON.contains("w10"));
        // The installed key is cleared from the registry, where any program
        // could read it.
        assert!(FIRST_LOGON.contains("slmgr.vbs") && FIRST_LOGON.contains("/cpky"));
        // slmgr leaves a plain-text copy here.
        assert!(FIRST_LOGON.contains("Remove-ItemProperty $spp BackupProductKeyDefault"));
        // The first user already has its own copy of each app.
        assert!(FIRST_LOGON.contains("Remove-AppxPackage -Package"));
    }

    #[test]
    fn trim_levels_read_and_print_the_same() {
        for trim in [Trim::Standard, Trim::Super] {
            assert_eq!(trim.as_str().parse(), Ok(trim));
        }
        assert!("off".parse::<Trim>().is_err());
    }

    #[test]
    fn the_answer_file_has_every_blank_filled() {
        let xml = autounattend(&Answer::evaluation());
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

    /// Windows Update and its helpers busied a new sandbox for a minute,
    /// two minutes after every start. Only SYSTEM may turn them off for
    /// good, and Windows setup turns the update service back on, so it is
    /// done at the first sign-in, after setup.
    #[test]
    fn windows_update_is_turned_off_as_system_after_setup() {
        let xml = autounattend(&Answer::evaluation());
        assert!(!xml.contains("quiet.ps1"), "setup would undo it");
        assert!(FIRST_LOGON.contains("\\quiet.ps1"));
        assert!(FIRST_LOGON.contains("NT AUTHORITY\\SYSTEM"));
        // It waits for the task, then removes it.
        assert!(QUIET.contains("quiet.done"));
        assert!(FIRST_LOGON.contains("quiet.done"));
        assert!(FIRST_LOGON.contains("Unregister-ScheduledTask -TaskName 'Petribox quiet'"));
        let run = FIRST_LOGON
            .find("Start-ScheduledTask -TaskName 'Petribox quiet'")
            .unwrap();
        let notes = FIRST_LOGON.find("quiet-notes.txt").unwrap();
        assert!(run < notes, "its notes are read after it ran");
        // The component cleanup turns the update service back on.
        let cleanup = FIRST_LOGON.find("/StartComponentCleanup").unwrap();
        assert!(cleanup < run, "it runs after the component cleanup");
        for service in ["UsoSvc", "WaaSMedicSvc"] {
            assert!(QUIET.contains(&format!("'{service}'")), "{service}");
        }
        assert!(QUIET.contains("-Name Start -Value 4"));
        for tasks in [
            "\\Microsoft\\Windows\\UpdateOrchestrator\\",
            "\\Microsoft\\Windows\\WaaSMedic\\",
        ] {
            assert!(QUIET.contains(tasks), "{tasks}");
        }
        // Optional: a failure is noted, never thrown.
        assert!(!QUIET.contains("throw"));
        // Running it is optional too, and the SYSTEM task never outlives
        // the build, even when it fails or overruns.
        let step = &FIRST_LOGON[run - 600..];
        let step = &step[..step.find("quiet-notes.txt").unwrap()];
        assert!(step.contains("try {"), "{step}");
        assert!(step.contains("PETRI-NOTE"), "{step}");
        let finally = step.find("} finally {").expect("cleanup in finally");
        assert!(step[finally..].contains("Stop-ScheduledTask -TaskName 'Petribox quiet'"));
        assert!(step[finally..].contains("Unregister-ScheduledTask"));
    }

    #[test]
    fn nothing_updates_itself_after_a_sandbox_starts() {
        assert!(FIRST_LOGON.contains("Set-Policy 'WindowsStore' 'AutoDownload' 2"));
        assert!(FIRST_LOGON.contains("'edgeupdate'"));
        assert!(FIRST_LOGON.contains("MicrosoftEdgeUpdate"));
    }

    #[test]
    fn the_answer_file_makes_tester_and_runs_the_first_logon_script() {
        let xml = autounattend(&Answer::evaluation());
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

    /// The setup runs as SYSTEM in the guest: the bytes put on the stick
    /// are the ones checked, even if the file changed after its check.
    #[test]
    fn a_media_player_setup_that_changed_after_its_check_is_left_out() {
        let note = checked_installer(b"not the pinned setup".to_vec()).unwrap_err();
        assert!(note.contains("VLC Redesign was left out"), "{note}");
    }

    #[test]
    fn a_media_player_left_out_says_why_in_the_build_log() {
        let left_out: Player = Err("VLC Redesign was left out: no network".into());
        let files = player_files(&left_out);
        let names: Vec<&str> = files.iter().map(|(name, _)| *name).collect();
        assert_eq!(names, ["apps.ps1", "apps-notes.txt"]);
        assert_eq!(files[1].1, b"VLC Redesign was left out: no network");
        // apps.ps1 passes the stick's note on, and the first sign-in reports it.
        assert!(APPS.contains("apps-notes.txt"));
        assert!(FIRST_LOGON.contains("Test-Path \"$Stick\\apps.ps1\""));

        let ready: Player = Ok(vec![1, 2, 3]);
        let names: Vec<&str> = player_files(&ready).iter().map(|(name, _)| *name).collect();
        assert_eq!(names, ["apps.ps1", crate::apps::vlc::WINDOWS_FILE]);
    }

    #[test]
    fn the_media_player_installs_before_the_user_exists() {
        // Windows gives a new user the defaults imported before the user's
        // first sign-in, so the player goes in during the specialize pass.
        let xml = autounattend(&Answer::evaluation());
        let specialize = &xml[xml.find("pass=\"specialize\"").unwrap()..];
        let specialize = &specialize[..specialize.find("</settings>").unwrap()];
        assert!(specialize.contains("RunSynchronous"), "{specialize}");
        assert!(specialize.contains("apps.ps1 -Stick %d:"), "{specialize}");
    }

    #[test]
    fn the_media_player_installs_without_going_online() {
        assert!(APPS.contains(crate::apps::vlc::WINDOWS_FILE));
        assert!(APPS.contains("'/VERYSILENT'"));
        // No daily update check and no online subtitles: a sandbox sends
        // nothing on its own.
        for switch in ["/NOUPDATECHECK", "/NOONLINESUBS", "/ALLUSERS"] {
            assert!(APPS.contains(switch), "{switch}");
        }
    }

    #[test]
    fn a_media_player_setup_that_hangs_cannot_hold_up_the_build() {
        // Start-Process -Wait also waits for every program setup started,
        // such as the player itself, which never ends.
        assert!(!APPS.contains("-Wait"));
        assert!(APPS.contains(".WaitForExit(600000)"));
        assert!(APPS.contains("/LOG="));
        // Nothing setup opened keeps running into the image.
        assert!(APPS.contains("Get-Process -Name 'vlc*'"));
    }

    #[test]
    fn the_media_player_opens_videos_and_music_by_default() {
        assert!(APPS.contains("/Import-DefaultAppAssociations:"));
        for ext in [".mp4", ".mkv", ".mp3", ".flac"] {
            assert!(APPS.contains(&format!("'{ext}'")), "{ext}");
        }
        assert!(APPS.contains("VLCRedesign$ext"));
        // A policy read at sign-in does not replace a choice Windows made.
        assert!(!FIRST_LOGON.contains("DefaultAssociationsConfiguration"));
    }

    #[test]
    fn a_media_player_that_fails_to_install_does_not_fail_the_build() {
        // The script notes what went wrong and goes on; the first sign-in
        // reports the notes. Only the system itself is required.
        assert!(APPS.contains("try {"));
        assert!(!APPS.contains("throw"));
        let step = &FIRST_LOGON[FIRST_LOGON.find("PETRI-STEP apps").unwrap()..];
        let step = &step[..step.find("PETRI-STEP trim").unwrap()];
        assert!(step.contains("apps-notes.txt"), "{step}");
        assert!(step.contains("PETRI-NOTE"), "{step}");
    }

    #[test]
    fn the_answer_file_is_well_formed_xml() {
        // Every element that opens also closes, in order.
        let xml = autounattend(&Answer::evaluation());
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
    fn the_elevated_task_runs_a_program_only_administrators_can_change() {
        // ProgramData lets every user add files; Program Files does not.
        assert!(FIRST_LOGON.contains(r"$install = 'C:\Program Files\Petribox'"));
        assert!(FIRST_LOGON.contains(r#"-Execute "$install\petribox-agent.exe""#));
    }

    /// Windows PowerShell takes about 8 s to start while the desktop signs
    /// in, and the sandbox is ready only once the agent says hello. The
    /// logon task starts the agent itself, which restarts on its own.
    #[test]
    fn the_agent_starts_at_sign_in_without_powershell() {
        let task = FIRST_LOGON
            .lines()
            .find(|line| line.contains("New-ScheduledTaskAction") && line.contains("$action"))
            .expect("the agent's task action");
        assert!(!task.contains("powershell"), "{task}");
        assert!(!FIRST_LOGON.contains("start.ps1"));
    }

    #[test]
    fn the_scripts_are_plain_ascii() {
        // Windows PowerShell 5.1 reads a file without a byte order mark in
        // the system code page, so anything but ASCII could change meaning.
        for (name, text) in [("first-logon", FIRST_LOGON), ("quiet", QUIET)] {
            assert!(text.is_ascii(), "{name}");
        }
    }

    #[test]
    fn both_downloads_fill_one_progress_bar() {
        let total = WINDOWS_ISO_BYTES + VIRTIO_BYTES;
        let all = Some(total);
        assert_eq!(download_stage(0, 0, total), BuildStage::Download(0, all));
        assert_eq!(
            download_stage(WINDOWS_ISO_BYTES, 0, total),
            BuildStage::Download(WINDOWS_ISO_BYTES, all),
            "the drivers start where Windows ended"
        );
        assert_eq!(
            download_stage(WINDOWS_ISO_BYTES, VIRTIO_BYTES, total),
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
            disk: None,
            quiet_limit: HOUR,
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
            disk: None,
            quiet_limit: HOUR,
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
            disk: None,
            quiet_limit: HOUR,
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
            disk: None,
            quiet_limit: HOUR,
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
            disk: None,
            quiet_limit: HOUR,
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
