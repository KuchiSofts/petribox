//! `petri image`: the system images that sandboxes start from.

use crate::cmd::{data_paths, engine};
use crate::output;
use petribox_core::config::Overrides;
use petribox_core::images::{ImageManifest, check_not_built, list_images, remove_image};
use petribox_core::spec::{GuestOs, NetworkMode, SystemKind};
use petribox_core::{Error, Result};
use petribox_engine_qemu::image_custom::{self, CustomBuild};
use petribox_engine_qemu::image_ubuntu::{
    BuildStage, UBUNTU_DISK_BUDGET, UBUNTU_IDLE_BUDGET_KB, UBUNTU_RELEASE, build_ubuntu,
};
use petribox_engine_qemu::image_windows::{
    Answer, Edition, LICENSE_NOTICE, OwnWindows, Trim, build_own_windows, build_windows11,
};
use serde_json::{Value, json};
use std::io::{IsTerminal, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// The engine's image builders all take the same arguments.
type BuildFn = fn(
    &petribox_engine_qemu::locate::QemuInstall,
    &petribox_engine_qemu::args::Tuning,
    &petribox_core::paths::DataPaths,
    &mut dyn FnMut(BuildStage),
    &AtomicBool,
) -> Result<ImageManifest>;

/// A line that is drawn again and again stays within a narrow terminal.
const LINE_WIDTH: usize = 78;

#[derive(clap::Args)]
pub struct Args {
    #[command(subcommand)]
    pub action: Action,
    /// Print JSON
    #[arg(long, global = true)]
    pub json: bool,
}

#[derive(clap::Subcommand)]
pub enum Action {
    /// Download a system and prepare it. Ubuntu takes 5 to 15 minutes,
    /// Windows 11 about an hour
    Build {
        /// The system to build: ubuntu or windows11
        os: String,
        /// Suppress build progress output on stderr
        #[arg(short, long)]
        quiet: bool,
        /// Accept the system's license terms without being asked
        /// (Windows 11 Enterprise Evaluation)
        #[arg(long)]
        accept_license: bool,
        #[command(flatten)]
        own: Box<CustomFlags>,
    },
    /// Show the images that are built
    List,
    /// Delete an image and its download
    Remove {
        /// The system whose image to delete
        os: String,
    },
}

/// What `custom`, the user's own system, is installed from.
#[derive(clap::Args, Clone, Debug)]
pub struct CustomFlags {
    /// For custom: the installer ISO to install your own system from
    #[arg(long)]
    iso: Option<PathBuf>,
    /// For custom: windows, windows-7, windows-xp or other (the default).
    /// Windows needs a different CPU and disk setup, and Windows 7 and XP an
    /// old PC's hardware
    #[arg(long)]
    kind: Option<String>,
    /// For custom: uefi (the default), or bios for older systems. Windows 7
    /// and XP always start from bios
    #[arg(long)]
    firmware: Option<String>,
    /// For custom: the size of the new disk, such as 64G (the default) or 512M
    #[arg(long)]
    disk: Option<String>,
    /// For custom: the network during the install: internet, none or host
    #[arg(long)]
    net: Option<String>,
    /// For custom with --kind windows: install Windows 10 or 11 with no
    /// clicks and trim it, standard or super. Your product key, if any, is
    /// read from the PETRIBOX_PRODUCT_KEY environment variable
    #[arg(long)]
    trim: Option<String>,
    /// For --trim without a product key: pro (the default), education,
    /// enterprise, or first for the ISO's first edition. Windows stays
    /// unactivated until you activate it with your own license
    #[arg(long)]
    edition: Option<String>,
    /// For --trim: the ISO's language, such as en-US (the default)
    #[arg(long)]
    language: Option<String>,
}

/// The environment variable a product key is read from, so that it is in
/// no process list and no shell history.
const PRODUCT_KEY_VAR: &str = "PETRIBOX_PRODUCT_KEY";

/// What `petri image build custom` does.
#[derive(Debug)]
enum CustomJob {
    /// Install by hand in the Petribox window.
    Install(CustomBuild),
    /// Install Windows with no clicks and trim it.
    Trimmed(OwnWindows),
}

/// The job the flags ask for: `None` for a system Petribox builds. `key`
/// is the user's product key, read only for a trimmed install.
fn custom_job(os: GuestOs, flags: &CustomFlags, key: Option<String>) -> Result<Option<CustomJob>> {
    let custom_only = flags.kind.is_some()
        || flags.firmware.is_some()
        || flags.disk.is_some()
        || flags.net.is_some()
        || flags.trim.is_some()
        || flags.edition.is_some()
        || flags.language.is_some();
    if os != GuestOs::Custom && custom_only {
        return Err(Error::config(
            "custom",
            "--kind, --firmware, --disk, --net, --trim, --edition and --language are only for custom",
        ));
    }
    let Some(build) = custom_build(os, flags)? else {
        return Ok(None);
    };
    let Some(trim) = &flags.trim else {
        if flags.edition.is_some() || flags.language.is_some() {
            return Err(Error::config(
                "trim",
                "--edition and --language are only for --trim",
            ));
        }
        return Ok(Some(CustomJob::Install(build)));
    };
    let trim: Trim = trim
        .parse()
        .map_err(|()| Error::config("trim", "expected standard or super"))?;
    if build.kind != SystemKind::Windows {
        return Err(Error::config(
            "trim",
            "only Windows 10 and 11 are trimmed: add --kind windows",
        ));
    }
    if build.firmware != "uefi" {
        return Err(Error::config(
            "firmware",
            "a trimmed Windows always starts from uefi",
        ));
    }
    if flags.net.is_some() {
        return Err(Error::config(
            "net",
            "a trimmed Windows installs with no network",
        ));
    }
    let edition: Edition = flags
        .edition
        .as_deref()
        .unwrap_or("pro")
        .parse()
        .map_err(|()| Error::config("edition", "expected pro, education, enterprise or first"))?;
    let language = flags.language.as_deref().unwrap_or("en-US");
    let answer = Answer::new(edition, key, language, trim)?;
    Ok(Some(CustomJob::Trimmed(OwnWindows {
        iso: build.iso,
        answer,
        disk_size: build.disk_size,
    })))
}

/// The install the flags ask for: `None` for a system Petribox builds.
fn custom_build(os: GuestOs, flags: &CustomFlags) -> Result<Option<CustomBuild>> {
    match (os, &flags.iso) {
        (GuestOs::Custom, None) => Err(Error::config(
            "iso",
            "custom needs --iso <file>, the installer to install your own system from",
        )),
        (GuestOs::Custom, Some(iso)) => {
            let disk = flags.disk.as_deref().unwrap_or("64G");
            let kind: SystemKind =
                flags
                    .kind
                    .as_deref()
                    .unwrap_or("other")
                    .parse()
                    .map_err(|()| {
                        Error::config("kind", "expected windows, windows-7, windows-xp or other")
                    })?;
            let default_firmware = if kind.old_pc() { "bios" } else { "uefi" };
            let firmware = flags.firmware.as_deref().unwrap_or(default_firmware);
            if kind.old_pc() && firmware != "bios" {
                return Err(Error::config(
                    "firmware",
                    "Windows XP and 7 start only from bios",
                ));
            }
            if !matches!(firmware, "uefi" | "bios") {
                return Err(Error::config("firmware", "expected uefi or bios"));
            }
            if !disk_size_ok(disk) {
                return Err(Error::config(
                    "disk",
                    "expected a size from 512M to 4096G, such as 64G",
                ));
            }
            Ok(Some(CustomBuild {
                iso: iso.clone(),
                kind,
                firmware: firmware.to_string(),
                disk_size: disk.to_string(),
            }))
        }
        (_, Some(_)) => Err(Error::config(
            "iso",
            "only custom, your own system, is installed from an ISO you give",
        )),
        (_, None) => Ok(None),
    }
}

/// A disk size qemu-img takes, from 512M to 4096G.
fn disk_size_ok(size: &str) -> bool {
    let (number, megabytes_each) = if let Some(number) = size.strip_suffix('M') {
        (number, 1)
    } else if let Some(number) = size.strip_suffix('G') {
        (number, 1024)
    } else {
        return false;
    };
    if number.is_empty() || !number.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    number
        .parse::<u64>()
        .is_ok_and(|n| (512..=4096 * 1024).contains(&n.saturating_mul(megabytes_each)))
}

pub fn run(args: &Args) -> Result<bool> {
    match &args.action {
        Action::Build {
            os,
            quiet,
            accept_license,
            own,
        } => {
            let os = parse_os(os)?;
            let key = own
                .trim
                .as_ref()
                .and_then(|_| std::env::var(PRODUCT_KEY_VAR).ok())
                .filter(|key| !key.trim().is_empty());
            match custom_job(os, own, key)? {
                Some(CustomJob::Install(build)) => {
                    build_custom(build, own.net.as_deref(), args.json)
                }
                Some(CustomJob::Trimmed(own)) => build_trimmed(&own, args.json, *quiet),
                None => build(os, *accept_license, args.json, *quiet),
            }
        }
        Action::List => list(args.json),
        Action::Remove { os } => remove(parse_os(os)?, args.json),
    }
}

fn parse_os(name: &str) -> Result<GuestOs> {
    let unknown = |()| {
        Error::config(
            "os",
            "expected ubuntu, windows11, windowsxp, android or custom",
        )
    };
    name.parse().map_err(unknown)
}

fn gb(bytes: u64) -> String {
    const GIB: u64 = 1024 * 1024 * 1024;
    let tenths = (u128::from(bytes) * 10 + u128::from(GIB / 2)) / u128::from(GIB);
    format!("{}.{} GB", tenths / 10, tenths % 10)
}

fn mb(kib: u64) -> String {
    format!("{} MB", kib.saturating_add(512) / 1024)
}

fn table(images: &[ImageManifest]) -> String {
    if images.is_empty() {
        return "No images are built.\n".to_string();
    }
    let mut rows = vec![["OS", "RELEASE", "SIZE", "IDLE MEMORY", "BUILT"].map(String::from)];
    for image in images {
        rows.push([
            image.os.to_string(),
            image.release.clone(),
            gb(image.disk_bytes),
            mb(image.idle_used_kb),
            image.built_utc.clone(),
        ]);
    }
    output::columns(&rows)
}

fn summary(image: &ImageManifest) -> String {
    format!(
        "Built the {} image: {} on disk, {} of memory in use when idle.\n",
        image.os,
        gb(image.disk_bytes),
        mb(image.idle_used_kb)
    )
}

/// One sentence, without its full stop, for each budget the image is over.
/// Only Ubuntu has budgets.
fn budget_warnings(image: &ImageManifest) -> Vec<String> {
    let mut warnings = Vec::new();
    if image.os != GuestOs::Ubuntu {
        return warnings;
    }
    if image.disk_bytes > UBUNTU_DISK_BUDGET {
        warnings.push(format!(
            "the image takes {} on disk, over the budget of {}",
            gb(image.disk_bytes),
            gb(UBUNTU_DISK_BUDGET)
        ));
    }
    if image.idle_used_kb > UBUNTU_IDLE_BUDGET_KB {
        warnings.push(format!(
            "the idle system uses {} of memory, over the budget of {}",
            mb(image.idle_used_kb),
            mb(UBUNTU_IDLE_BUDGET_KB)
        ));
    }
    warnings
}

fn result_json(image: &ImageManifest) -> Value {
    let mut value = serde_json::to_value(image).expect("a manifest holds plain data");
    value["warnings"] = json!(budget_warnings(image));
    value
}

fn stage_title(os: GuestOs, stage: &BuildStage) -> &'static str {
    match stage {
        BuildStage::Download(..) if os == GuestOs::Windows11 => {
            "Downloading Windows 11 and its drivers"
        }
        BuildStage::Download(..) if os == GuestOs::Custom => "Downloading the Windows drivers",
        BuildStage::Download(..) => {
            const { assert!(matches!(UBUNTU_RELEASE.as_bytes(), b"26.04")) };
            "Downloading Ubuntu 26.04"
        }
        BuildStage::Install { .. } => "Installing the system",
        BuildStage::Settle => "Starting the new system once to measure it",
        BuildStage::Seal => "Packing the image",
    }
}

/// How far a step is, for the steps that can tell.
fn detail(stage: &BuildStage) -> Option<String> {
    match stage {
        BuildStage::Download(received, Some(total)) if *total > 0 => {
            Some(format!("{}%", received.saturating_mul(100) / total))
        }
        BuildStage::Download(received, _) => Some(mb(received / 1024)),
        BuildStage::Install {
            elapsed_s,
            last_line,
            fraction,
        } => {
            let mut parts = vec![format!("{} min", elapsed_s / 60)];
            parts.extend(fraction.map(|f| format!("{}%", (f * 100.0) as u32)));
            parts.extend((!last_line.is_empty()).then(|| last_line.clone()));
            Some(parts.join(", "))
        }
        BuildStage::Settle | BuildStage::Seal => None,
    }
}

/// `text` cut or padded to `LINE_WIDTH` characters, so that drawing it over
/// the line before leaves nothing of that line.
fn fit(text: &str) -> String {
    let cut: String = text.chars().take(LINE_WIDTH).collect();
    format!("{cut:<LINE_WIDTH$}")
}

/// Shows the build's progress on stderr. On a terminal a step that knows
/// how far it is redraws one line. Elsewhere each step gets one line.
struct Progress {
    watching: bool,
    quiet: bool,
    title: Option<&'static str>,
    /// A redrawn line is on screen and has no line end yet.
    open: bool,
    /// The system being built.
    os: GuestOs,
}

impl Progress {
    fn new(os: GuestOs, quiet: bool) -> Progress {
        Progress {
            os,
            watching: std::io::stderr().is_terminal(),
            quiet,
            title: None,
            open: false,
        }
    }

    fn show(&mut self, stage: &BuildStage) {
        let mut err = std::io::stderr();
        self.write_stage(stage, &mut err);
    }

    fn write_stage(&mut self, stage: &BuildStage, out: &mut impl Write) {
        if self.quiet {
            return;
        }
        let title = stage_title(self.os, stage);
        let new_step = self.title != Some(title);
        if new_step {
            self.end_line_to(out);
            self.title = Some(title);
        }
        match detail(stage).filter(|_| self.watching) {
            Some(detail) => {
                let _ = write!(out, "\r{}", fit(&format!("{title}: {detail}")));
                let _ = out.flush();
                self.open = true;
            }
            None if new_step => {
                let _ = writeln!(out, "{title} ...");
            }
            None => {}
        }
    }

    fn end_line(&mut self) {
        let mut err = std::io::stderr();
        self.end_line_to(&mut err);
    }

    fn end_line_to(&mut self, out: &mut impl Write) {
        if std::mem::take(&mut self.open) {
            let _ = writeln!(out);
        }
    }
}

/// Whether an answer to "accept the license?" is a yes.
fn accepts(answer: &str) -> bool {
    answer.trim().eq_ignore_ascii_case("yes")
}

/// Shows the license notice and asks once. Without a terminal to ask on,
/// only `--accept-license` accepts.
fn confirm_license(os: GuestOs, accepted: bool, json: bool) -> Result<()> {
    if accepted {
        return Ok(());
    }
    let declined = || Error::LicenseNotAccepted(os.to_string());
    if json || !std::io::stdin().is_terminal() {
        return Err(declined());
    }
    eprintln!("{LICENSE_NOTICE}\n");
    eprint!("Type yes to accept and build: ");
    let _ = std::io::stderr().flush();
    let mut answer = String::new();
    std::io::stdin()
        .read_line(&mut answer)
        .map_err(|e| Error::io("reading the answer", e))?;
    if accepts(&answer) {
        Ok(())
    } else {
        Err(declined())
    }
}

/// Installs the user's own system by hand in a window, then keeps it once
/// the guest has shut down by itself.
fn build_custom(build: CustomBuild, net: Option<&str>, json: bool) -> Result<bool> {
    let net = match net {
        None => None,
        Some(text) => Some(
            NetworkMode::ALL
                .into_iter()
                .find(|mode| mode.as_str() == text)
                .ok_or_else(|| Error::config("net", "expected internet, none or host"))?,
        ),
    };
    let exe = std::env::current_exe().map_err(|e| Error::io("finding petri.exe", e))?;
    let window = crate::cmd::run::window_plan(&exe, false);
    let Some(app) = window.app else {
        return Err(Error::config(
            "window",
            "an install needs the Petribox app next to petri.exe to show the installer",
        ));
    };
    let paths = data_paths()?;
    let engine = engine(&paths)?;
    if !json {
        output::say("Checking the ISO ...\n");
    }
    let prepared = image_custom::prepare(&engine.install, &paths, build)?;
    let overrides = Overrides {
        net,
        ..Overrides::default()
    };
    let spec =
        petribox_core::config::resolve("custom", &overrides, petribox_core::os::host_cpus())?;
    let started = std::time::Instant::now();
    let stop = Arc::new(AtomicBool::new(false));
    let (_, powered_off) = crate::cmd::run::run_attached(
        &paths,
        &engine,
        spec,
        started,
        json,
        Some(&app),
        Some(prepared.install.clone()),
        stop.clone(),
    )?;
    if let Err(error) = image_custom::install_outcome(powered_off, stop.load(Ordering::SeqCst)) {
        drop(prepared);
        if !json && error.code() == "cancelled" {
            output::say("The install was not saved. To keep a system, shut it down from inside.\n");
        }
        return Err(error);
    }
    if !json {
        output::say("Keeping your system ...\n");
    }
    // Ctrl+C still sets `stop`, which cancels the packing too.
    let image = image_custom::finish(&engine.install, &paths, prepared, &stop)?;
    if json {
        output::print_json(&result_json(&image));
    } else {
        output::say(&format!(
            "Kept your own system ({}), {} on disk. Start it with `petri run custom`.\n",
            image.release,
            gb(image.disk_bytes)
        ));
    }
    Ok(true)
}

/// Installs and trims the user's own Windows into the `custom` image.
fn build_trimmed(own: &OwnWindows, json: bool, quiet: bool) -> Result<bool> {
    let paths = data_paths()?;
    paths.create_root()?;
    check_not_built(&paths, GuestOs::Custom)?;
    let engine = engine(&paths)?;
    let mut progress = Progress::new(GuestOs::Custom, quiet || json);
    if !json && !quiet {
        output::say(
            "Installing and trimming your Windows. This takes about an hour. Ctrl+C stops it.\n",
        );
    }
    let cancel = Arc::new(AtomicBool::new(false));
    let flag = cancel.clone();
    ctrlc::set_handler(move || flag.store(true, Ordering::SeqCst))
        .map_err(|e| Error::io("setting up Ctrl+C", std::io::Error::other(e)))?;
    let built = build_own_windows(
        &engine.install,
        &engine.tuning,
        &paths,
        own,
        &mut |stage| progress.show(&stage),
        &cancel,
    );
    progress.end_line();
    let image = built?;
    if json {
        output::print_json(&result_json(&image));
    } else {
        output::say(&format!(
            "Your Windows ({}) is ready, {} on disk. Start it with `petri run custom`.\n",
            image.release,
            gb(image.disk_bytes)
        ));
    }
    Ok(true)
}

fn build(os: GuestOs, accept_license: bool, json: bool, quiet: bool) -> Result<bool> {
    let (minutes, builder): (&str, BuildFn) = match os {
        GuestOs::Ubuntu => ("5 to 15 minutes", build_ubuntu),
        GuestOs::Windows11 => {
            confirm_license(os, accept_license, json)?;
            ("about an hour", build_windows11)
        }
        _ => return Err(Error::UnsupportedImage(os)),
    };
    let paths = data_paths()?;
    paths.create_root()?;
    check_not_built(&paths, os)?;
    let engine = engine(&paths)?;
    let mut progress = Progress::new(os, quiet || json);
    if !json && !quiet {
        output::say(&format!(
            "Building the {os} image. This takes {minutes}. Ctrl+C stops it.\n"
        ));
    }
    // Ctrl+C ends the build cleanly: the machine is stopped and only the
    // verified download is kept for the next try.
    let cancel = Arc::new(AtomicBool::new(false));
    let flag = cancel.clone();
    ctrlc::set_handler(move || flag.store(true, Ordering::SeqCst))
        .map_err(|e| Error::io("setting up Ctrl+C", std::io::Error::other(e)))?;
    let built = builder(
        &engine.install,
        &engine.tuning,
        &paths,
        &mut |stage| progress.show(&stage),
        &cancel,
    );
    progress.end_line();
    let image = built?;
    if json {
        output::print_json(&result_json(&image));
    } else {
        output::say(&summary(&image));
        for warning in budget_warnings(&image) {
            output::say(&format!("Warning: {warning}.\n"));
        }
    }
    Ok(true)
}

fn list(json: bool) -> Result<bool> {
    let images = list_images(&data_paths()?)?;
    if json {
        output::print_json(&images);
    } else {
        output::say(&table(&images));
    }
    Ok(true)
}

fn remove(os: GuestOs, json: bool) -> Result<bool> {
    remove_image(&data_paths()?, os)?;
    if json {
        output::print_json(&json!({ "removed": os }));
    } else {
        output::say(&format!("Removed the {os} image.\n"));
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest(disk_bytes: u64, idle_used_kb: u64) -> ImageManifest {
        ImageManifest {
            os: GuestOs::Ubuntu,
            release: "26.04".into(),
            source_url: "https://example.com/u.img".into(),
            source_sha256: "00".into(),
            built_utc: "2026-12-07T10:00:00Z".into(),
            firmware: "uefi".into(),
            disk_bytes,
            idle_used_kb,
            kernel: None,
            initrd: None,
            root: None,
            agent: None,
            kind: None,
        }
    }

    const GIB: u64 = 1024 * 1024 * 1024;

    #[test]
    fn only_yes_accepts_the_license() {
        for yes in ["yes", "YES\n", "  Yes \r\n"] {
            assert!(accepts(yes), "{yes:?}");
        }
        for no in ["", "y", "no", "yes please", "\n"] {
            assert!(!accepts(no), "{no:?}");
        }
    }

    #[test]
    fn sizes_are_rounded_for_people() {
        assert_eq!(gb(0), "0.0 GB");
        assert_eq!(gb(3 * GIB), "3.0 GB");
        assert_eq!(gb(3 * GIB + GIB / 2), "3.5 GB");
        assert_eq!(gb(5 * GIB - 1), "5.0 GB");
        assert_eq!(mb(614_400), "600 MB");
        assert_eq!(mb(1023), "1 MB");
        assert_eq!(mb(0), "0 MB");
    }

    #[test]
    fn an_empty_list_says_so() {
        assert_eq!(table(&[]), "No images are built.\n");
    }

    #[test]
    fn the_table_has_one_row_per_image() {
        let text = table(&[manifest(3 * GIB, 614_400)]);
        assert_eq!(
            text,
            "OS      RELEASE  SIZE    IDLE MEMORY  BUILT\nubuntu  26.04    3.0 GB  600 MB       2026-12-07T10:00:00Z\n"
        );
    }

    #[test]
    fn a_build_within_its_budgets_has_no_warnings() {
        let m = manifest(UBUNTU_DISK_BUDGET, UBUNTU_IDLE_BUDGET_KB);
        assert!(budget_warnings(&m).is_empty());
        assert_eq!(
            summary(&manifest(3 * GIB, 614_400)),
            "Built the ubuntu image: 3.0 GB on disk, 600 MB of memory in use when idle.\n"
        );
    }

    #[test]
    fn each_budget_that_is_exceeded_gets_a_warning() {
        let big = budget_warnings(&manifest(6 * GIB, 614_400));
        assert_eq!(
            big,
            ["the image takes 6.0 GB on disk, over the budget of 5.0 GB"]
        );
        let hungry = budget_warnings(&manifest(3 * GIB, 1_536_000));
        assert_eq!(
            hungry,
            ["the idle system uses 1500 MB of memory, over the budget of 1024 MB"]
        );
        assert_eq!(budget_warnings(&manifest(6 * GIB, 1_536_000)).len(), 2);
    }

    fn own(iso: Option<&str>) -> CustomFlags {
        CustomFlags {
            iso: iso.map(PathBuf::from),
            kind: None,
            firmware: None,
            disk: None,
            net: None,
            trim: None,
            edition: None,
            language: None,
        }
    }

    fn custom_build_for_test(os: GuestOs, flags: &CustomFlags) -> Result<Option<CustomBuild>> {
        custom_job(os, flags, None).map(|job| match job {
            Some(CustomJob::Install(build)) => Some(build),
            Some(CustomJob::Trimmed(_)) => panic!("not trimmed here"),
            None => None,
        })
    }

    fn job(flags: &CustomFlags, key: Option<&str>) -> Result<Option<CustomJob>> {
        custom_job(GuestOs::Custom, flags, key.map(str::to_string))
    }

    fn trimmed(flags: &CustomFlags, key: Option<&str>) -> OwnWindows {
        match job(flags, key).unwrap() {
            Some(CustomJob::Trimmed(own)) => own,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn your_windows_can_be_trimmed() {
        let mut flags = own(Some("D:/isos/win11.iso"));
        flags.kind = Some("windows".into());
        flags.trim = Some("super".into());
        let own = trimmed(&flags, None);
        assert_eq!(own.answer.trim, Trim::Super);
        assert_eq!(own.disk_size, "64G");
        assert!(
            format!("{:?}", own.answer).contains("Pro"),
            "Pro is the default edition"
        );
        flags.edition = Some("first".into());
        flags.language = Some("de-DE".into());
        let own = trimmed(&flags, None);
        assert!(format!("{:?}", own.answer).contains("First"));
        assert!(format!("{:?}", own.answer).contains("de-DE"));
    }

    #[test]
    fn your_key_comes_from_the_environment_and_is_checked() {
        let mut flags = own(Some("a.iso"));
        flags.kind = Some("windows".into());
        flags.trim = Some("standard".into());
        trimmed(
            &flags,
            Some(&["ABCDE", "FGHIJ", "KLMNO", "PQRST", "UVW12"].join("-")),
        );
        let error = job(&flags, Some("not a key")).unwrap_err();
        assert!(error.to_string().contains("product key"), "{error}");
        // Without --trim the key is not used, so it is not asked for.
        flags.trim = None;
        assert!(matches!(
            job(&flags, Some("not a key")).unwrap(),
            Some(CustomJob::Install(_))
        ));
    }

    #[test]
    fn only_windows_is_trimmed() {
        for kind in ["other", "windows-7", "windows-xp"] {
            let mut flags = own(Some("a.iso"));
            flags.kind = Some(kind.into());
            flags.trim = Some("super".into());
            let error = job(&flags, None).unwrap_err();
            assert!(
                error.to_string().contains("--kind windows"),
                "{kind}: {error}"
            );
        }
        let mut flags = own(Some("a.iso"));
        flags.kind = Some("windows".into());
        flags.trim = Some("everything".into());
        assert!(job(&flags, None).is_err());
        for set in [
            |f: &mut CustomFlags| f.edition = Some("pro".into()),
            |f: &mut CustomFlags| f.language = Some("en-US".into()),
        ] {
            let mut flags = own(Some("a.iso"));
            flags.kind = Some("windows".into());
            set(&mut flags);
            let error = job(&flags, None).unwrap_err();
            assert!(error.to_string().contains("--trim"), "{error}");
        }
        let mut flags = own(Some("a.iso"));
        flags.kind = Some("windows".into());
        flags.trim = Some("super".into());
        flags.firmware = Some("bios".into());
        let error = job(&flags, None).unwrap_err();
        assert!(error.to_string().contains("uefi"), "{error}");
    }

    #[test]
    fn custom_needs_an_iso() {
        let error = custom_build_for_test(GuestOs::Custom, &own(None)).unwrap_err();
        assert_eq!(error.code(), "config");
        assert!(error.to_string().contains("--iso"), "{error}");
        let build = custom_build_for_test(GuestOs::Custom, &own(Some("C:/isos/a.iso")))
            .unwrap()
            .unwrap();
        assert_eq!(build.iso, PathBuf::from("C:/isos/a.iso"));
        assert_eq!(build.kind, SystemKind::Other);
        assert_eq!(
            (build.firmware.as_str(), build.disk_size.as_str()),
            ("uefi", "64G")
        );
    }

    #[test]
    fn only_custom_takes_an_iso() {
        assert!(
            custom_build_for_test(GuestOs::Ubuntu, &own(None))
                .unwrap()
                .is_none()
        );
        let error = custom_build_for_test(GuestOs::Windows11, &own(Some("a.iso"))).unwrap_err();
        assert!(error.to_string().contains("custom"), "{error}");
        for set in [
            |f: &mut CustomFlags| f.kind = Some("windows".into()),
            |f: &mut CustomFlags| f.firmware = Some("bios".into()),
            |f: &mut CustomFlags| f.disk = Some("64G".into()),
            |f: &mut CustomFlags| f.net = Some("none".into()),
        ] {
            let mut flags = own(None);
            set(&mut flags);
            let error = custom_build_for_test(GuestOs::Ubuntu, &flags).unwrap_err();
            assert!(error.to_string().contains("only for custom"), "{error}");
        }
    }

    #[test]
    fn custom_choices_are_checked() {
        let with = |f: fn(&mut CustomFlags)| {
            let mut flags = own(Some("a.iso"));
            f(&mut flags);
            custom_build_for_test(GuestOs::Custom, &flags)
        };
        assert!(with(|f| f.kind = Some("linux".into())).is_err());
        assert!(with(|f| f.firmware = Some("coreboot".into())).is_err());
        for bad in [
            "", "64", "G", "0G", "-1G", "+64G", "64T", "64 G", "99999G", "64é",
        ] {
            let mut flags = own(Some("a.iso"));
            flags.disk = Some(bad.into());
            assert!(
                custom_build_for_test(GuestOs::Custom, &flags).is_err(),
                "{bad}"
            );
        }
        let windows = with(|f| {
            f.kind = Some("windows".into());
            f.firmware = Some("bios".into());
            f.disk = Some("512M".into());
        })
        .unwrap()
        .unwrap();
        assert_eq!(windows.kind, SystemKind::Windows);
        assert_eq!(
            (windows.firmware.as_str(), windows.disk_size.as_str()),
            ("bios", "512M")
        );
    }

    #[test]
    fn windows_7_starts_from_bios() {
        let mut flags = own(Some("a.iso"));
        flags.kind = Some("windows-7".into());
        let seven = custom_build_for_test(GuestOs::Custom, &flags)
            .unwrap()
            .unwrap();
        assert_eq!(seven.kind, SystemKind::Windows7);
        assert_eq!(seven.firmware, "bios");
        flags.firmware = Some("uefi".into());
        assert!(custom_build_for_test(GuestOs::Custom, &flags).is_err());
    }

    #[test]
    fn windows_xp_starts_from_bios() {
        let mut flags = own(Some("a.iso"));
        flags.kind = Some("windows-xp".into());
        let xp = custom_build_for_test(GuestOs::Custom, &flags)
            .unwrap()
            .unwrap();
        assert_eq!(xp.kind, SystemKind::WindowsXp);
        assert_eq!(xp.firmware, "bios");
        flags.firmware = Some("uefi".into());
        let error = custom_build_for_test(GuestOs::Custom, &flags).unwrap_err();
        assert!(error.to_string().contains("bios"), "{error}");
    }

    #[test]
    fn ubuntu_budgets_do_not_apply_to_windows() {
        let mut windows = manifest(10 * GIB, 2_800_000);
        windows.os = GuestOs::Windows11;
        assert!(budget_warnings(&windows).is_empty());
        assert_eq!(result_json(&windows)["warnings"], json!([]));
    }

    #[test]
    fn the_result_as_json_is_the_manifest_with_its_warnings() {
        let v = result_json(&manifest(6 * GIB, 614_400));
        assert_eq!(v["os"], "ubuntu");
        assert_eq!(v["disk_bytes"], 6 * GIB);
        assert_eq!(v["warnings"].as_array().unwrap().len(), 1);
        assert!(
            result_json(&manifest(GIB, 1))["warnings"]
                .as_array()
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn progress_says_which_step_runs_and_how_far_it_is() {
        let download = BuildStage::Download(50, Some(200));
        assert_eq!(
            stage_title(GuestOs::Ubuntu, &download),
            "Downloading Ubuntu 26.04"
        );
        assert_eq!(
            stage_title(GuestOs::Windows11, &download),
            "Downloading Windows 11 and its drivers"
        );
        assert_eq!(detail(&download).as_deref(), Some("25%"));
        let no_size = BuildStage::Download(300 * 1024 * 1024, None);
        assert_eq!(detail(&no_size).as_deref(), Some("300 MB"));
        assert_eq!(
            detail(&BuildStage::Download(5, Some(0))).as_deref(),
            Some("0 MB")
        );

        let install = BuildStage::Install {
            elapsed_s: 185,
            last_line: "Setting up gdm3".into(),
            fraction: None,
        };
        assert_eq!(
            stage_title(GuestOs::Ubuntu, &install),
            "Installing the system"
        );
        assert_eq!(detail(&install).as_deref(), Some("3 min, Setting up gdm3"));
        let quiet = BuildStage::Install {
            elapsed_s: 59,
            last_line: String::new(),
            fraction: None,
        };
        assert_eq!(detail(&quiet).as_deref(), Some("0 min"));
        let windows = BuildStage::Install {
            elapsed_s: 300,
            last_line: "PETRI-STEP trim".into(),
            fraction: Some(0.857),
        };
        assert_eq!(
            detail(&windows).as_deref(),
            Some("5 min, 85%, PETRI-STEP trim")
        );

        assert_eq!(
            stage_title(GuestOs::Ubuntu, &BuildStage::Settle),
            "Starting the new system once to measure it"
        );
        assert_eq!(
            stage_title(GuestOs::Ubuntu, &BuildStage::Seal),
            "Packing the image"
        );
        assert_eq!(detail(&BuildStage::Settle), None);
        assert_eq!(detail(&BuildStage::Seal), None);
    }

    #[test]
    fn a_redrawn_line_always_has_the_same_width() {
        assert_eq!(fit("short").chars().count(), LINE_WIDTH);
        assert!(fit("short").starts_with("short "));
        let long = "é".repeat(3 * LINE_WIDTH);
        assert_eq!(fit(&long).chars().count(), LINE_WIDTH);
    }

    #[test]
    fn a_system_name_is_one_of_the_known_ones() {
        assert_eq!(parse_os("ubuntu").unwrap(), GuestOs::Ubuntu);
        assert_eq!(parse_os("android").unwrap(), GuestOs::Android);
        for bad in ["solaris", "", "Ubuntu", "../ubuntu"] {
            assert_eq!(parse_os(bad).unwrap_err().code(), "config", "{bad}");
        }
    }

    #[test]
    fn quiet_progress_writes_nothing_and_non_tty_writes_one_line_per_step() {
        let mut quiet = Progress {
            os: GuestOs::Ubuntu,
            watching: false,
            quiet: true,
            title: None,
            open: false,
        };
        let mut buf = Vec::new();
        quiet.write_stage(&BuildStage::Download(10, Some(100)), &mut buf);
        quiet.write_stage(&BuildStage::Seal, &mut buf);
        quiet.end_line_to(&mut buf);
        assert!(buf.is_empty(), "quiet mode must not write progress lines");

        let mut noisy = Progress {
            os: GuestOs::Ubuntu,
            watching: false,
            quiet: false,
            title: None,
            open: false,
        };
        noisy.write_stage(&BuildStage::Download(10, Some(100)), &mut buf);
        noisy.write_stage(&BuildStage::Download(50, Some(100)), &mut buf);
        noisy.write_stage(&BuildStage::Seal, &mut buf);
        let text = String::from_utf8(buf).unwrap();
        assert_eq!(
            text,
            "Downloading Ubuntu 26.04 ...\nPacking the image ...\n"
        );
    }
}
