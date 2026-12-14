//! Long setup steps that run on a thread of their own: installing QEMU,
//! turning on the Windows Hypervisor Platform, and building an image. The
//! window hears about them through a channel and draws again at most ten
//! times a second while one runs.

use crate::session;
use eframe::egui;
use petribox_core::Error;
use petribox_core::config::{Overrides, resolve};
use petribox_core::paths::{DataPaths, scrub};
use petribox_core::spec::{GuestOs, NetworkMode, SystemKind};
use petribox_core::supervisor::{Supervise, supervise};
use petribox_engine_qemu::host_check;
use petribox_engine_qemu::image_custom::{self, CustomBuild};
use petribox_engine_qemu::image_ubuntu::{BuildStage, build_ubuntu};
use petribox_engine_qemu::image_windows::{Answer, OwnWindows, build_own_windows, build_windows11};
use petribox_engine_qemu::locate;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

/// Options chosen in the "Install your own system" dialog.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CustomInstallOptions {
    pub iso: PathBuf,
    pub kind: SystemKind,
    /// `uefi` or `bios`.
    pub firmware: String,
    /// Virtual disk size such as `64G`.
    pub disk_size: String,
    pub network: NetworkMode,
    /// Install Windows 10 or 11 with no clicks and trim it.
    pub trim: Option<Answer>,
}

/// At most this many progress messages a second reach the window.
const REPORT_EVERY: Duration = Duration::from_millis(100);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JobKind {
    Qemu,
    Whp,
    /// Builds the image of the system with this key.
    Image(String),
    /// Installs the user's own system from an `.iso` file.
    InstallCustom(CustomInstallOptions),
    /// Removes and rebuilds the image of the system with this key.
    RebuildImage(String),
    /// Removes the image of the system with this key.
    RemoveImage(String),
    /// Deletes a kept sandbox's disk.
    ResetSandbox(String),
    /// Packs a kept sandbox into a `.petribox` file.
    ExportSandbox {
        name: String,
        file: PathBuf,
    },
    /// Opens a `.petribox` file as a kept sandbox.
    ImportSandbox(PathBuf),
}

impl JobKind {
    /// The system card key affected by an image build/rebuild/remove job.
    pub fn image_key(&self) -> Option<&str> {
        match self {
            JobKind::Image(k) | JobKind::RebuildImage(k) | JobKind::RemoveImage(k) => Some(k),
            JobKind::InstallCustom(_) => Some("custom"),
            _ => None,
        }
    }
}

/// How far a job has got.
#[derive(Clone, Debug, PartialEq)]
pub struct Progress {
    pub stage: String,
    /// The last thing the job said, such as the installer's last line.
    pub detail: String,
    /// From 0 to 1, when the job can tell.
    pub fraction: Option<f32>,
    /// Usual duration of this stage in seconds, as (fast, slow).
    pub expected: Option<(u64, u64)>,
    pub started: Instant,
}

impl Progress {
    pub fn new(stage: &str) -> Progress {
        Progress {
            stage: stage.into(),
            detail: String::new(),
            fraction: None,
            expected: None,
            started: Instant::now(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Finished; the text says what happens next.
    Done(String),
    Failed(String),
    Cancelled,
}

enum Message {
    Progress {
        stage: String,
        detail: String,
        fraction: Option<f32>,
        expected: Option<(u64, u64)>,
    },
    Finished(Outcome),
}

/// Sends progress to the window, no more often than `REPORT_EVERY` unless
/// the stage changes.
pub struct Reporter {
    tx: Sender<Message>,
    ctx: egui::Context,
    last: Option<(Instant, String)>,
}

impl Reporter {
    pub fn report(&mut self, stage: &str, detail: &str, fraction: Option<f32>) {
        self.report_with(stage, detail, fraction, None);
    }

    pub fn report_with(
        &mut self,
        stage: &str,
        detail: &str,
        fraction: Option<f32>,
        expected: Option<(u64, u64)>,
    ) {
        let due = match &self.last {
            Some((at, last_stage)) => last_stage != stage || at.elapsed() >= REPORT_EVERY,
            None => true,
        };
        if !due {
            return;
        }
        self.last = Some((Instant::now(), stage.to_string()));
        let message = Message::Progress {
            stage: stage.into(),
            detail: detail.into(),
            fraction,
            expected,
        };
        if self.tx.send(message).is_ok() {
            self.ctx.request_repaint();
        }
    }
}

pub struct Job {
    pub kind: JobKind,
    pub progress: Progress,
    pub outcome: Option<Outcome>,
    rx: Receiver<Message>,
    cancel: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl Job {
    /// Starts the real work for `kind`.
    pub fn start(kind: JobKind, paths: DataPaths, ctx: egui::Context) -> Job {
        let work_kind = kind.clone();
        Job::run(kind, ctx, move |report, cancel| {
            work(&work_kind, &paths, report, cancel)
        })
    }

    /// Runs `work` on a thread of its own.
    pub fn run(
        kind: JobKind,
        ctx: egui::Context,
        work: impl FnOnce(&mut Reporter, &AtomicBool) -> Outcome + Send + 'static,
    ) -> Job {
        let (tx, rx) = channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let first = Progress::new(first_stage(&kind));
        let (thread_cancel, done_tx) = (cancel.clone(), tx.clone());
        let mut reporter = Reporter {
            tx,
            ctx: ctx.clone(),
            last: None,
        };
        let spawned = std::thread::Builder::new()
            .name("petribox-setup".into())
            .spawn(move || {
                let outcome = work(&mut reporter, &thread_cancel);
                let _ = done_tx.send(Message::Finished(outcome));
                ctx.request_repaint();
            });
        let mut job = Job {
            kind,
            progress: first,
            outcome: None,
            rx,
            cancel,
            handle: None,
        };
        match spawned {
            Ok(handle) => job.handle = Some(handle),
            Err(e) => job.outcome = Some(Outcome::Failed(format!("Could not start: {e}"))),
        }
        job
    }

    /// Takes what the thread sent. True once the job has finished.
    pub fn poll(&mut self) -> bool {
        while let Ok(message) = self.rx.try_recv() {
            match message {
                Message::Progress {
                    stage,
                    detail,
                    fraction,
                    expected,
                } => {
                    self.progress.stage = stage;
                    self.progress.detail = detail;
                    self.progress.fraction = fraction;
                    self.progress.expected = expected;
                }
                Message::Finished(outcome) => self.outcome = Some(outcome),
            }
        }
        self.outcome.is_some()
    }

    pub fn was_cancelled(&self) -> bool {
        self.cancel.load(Ordering::SeqCst)
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::SeqCst);
    }

    /// True once the worker thread has exited (or never started).
    pub fn is_finished(&self) -> bool {
        self.handle.as_ref().is_none_or(|h| h.is_finished())
    }

    /// Joins the worker thread once it has finished, releasing its handle.
    pub fn join_finished(&mut self) {
        if self.is_finished()
            && let Some(handle) = self.handle.take()
        {
            let _ = handle.join();
        }
    }

    /// Cancels the job and waits up to `timeout` for the worker thread to clean
    /// up and exit. Returns true if the thread exited before the deadline.
    pub fn cancel_and_wait(&mut self, timeout: Duration) -> bool {
        self.cancel();
        let deadline = Instant::now() + timeout;
        while !self.is_finished() && Instant::now() < deadline {
            self.poll();
            std::thread::sleep(Duration::from_millis(20));
        }
        self.poll();
        if self.is_finished() {
            self.join_finished();
            true
        } else {
            false
        }
    }
}

/// Removes temporary files left by a killed or crashed image setup, under the
/// image's build lock so an active build is never disturbed. Keeps cached
/// downloads and committed images intact.
pub fn clean_setup_leftovers(paths: &DataPaths) {
    use petribox_core::images::load_manifest;
    use petribox_core::spec::GuestOs;
    use petribox_core::supervisor::lock_sandbox;

    const TEMP_FILES: [&str; 7] = [
        "disk.partial.qcow2",
        "seed.img",
        "setup.img",
        "install.qcow2",
        "install-vars.fd",
        "disk.sealed.qcow2",
        "export.img",
    ];
    const UNCOMMITTED_FILES: [&str; 2] = ["vmlinuz", "initrd.img"];

    for os in [GuestOs::Ubuntu, GuestOs::Windows11, GuestOs::Custom] {
        let dir = paths.image_dir(os);
        if !dir.is_dir() {
            continue;
        }
        let Ok(_lock) = lock_sandbox(&dir, "cleaning setup leftovers") else {
            continue;
        };
        let committed =
            paths.golden_disk(os).is_file() && load_manifest(paths, os).ok().flatten().is_some();
        for name in TEMP_FILES {
            let _ = std::fs::remove_file(dir.join(name));
        }
        if !committed {
            for name in UNCOMMITTED_FILES {
                let _ = std::fs::remove_file(dir.join(name));
            }
        }
    }
}

fn first_stage(kind: &JobKind) -> &'static str {
    match kind {
        JobKind::Qemu => "Downloading QEMU",
        JobKind::Whp => "Waiting for Windows' permission",
        JobKind::Image(_) | JobKind::RebuildImage(_) => "Getting ready",
        JobKind::InstallCustom(_) => "Checking the ISO",
        JobKind::RemoveImage(_) => "Removing image",
        JobKind::ResetSandbox(_) => "Deleting saved sandbox",
        JobKind::ExportSandbox { .. } => "Packing the sandbox",
        JobKind::ImportSandbox(_) => "Checking the shared file",
    }
}

/// What a setup error says to the user, without the home folder's name.
fn failed(error: &Error) -> Outcome {
    Outcome::Failed(scrub(&error.to_string()))
}

fn work(kind: &JobKind, paths: &DataPaths, report: &mut Reporter, cancel: &AtomicBool) -> Outcome {
    match kind {
        JobKind::Qemu => {
            let mut progress = |done: u64, total: Option<u64>| {
                let fraction = total.filter(|t| *t > 0).map(|t| done as f32 / t as f32);
                report.report("Downloading QEMU", "", fraction);
            };
            match locate::install_pinned_until(paths, &mut progress, cancel) {
                Ok(_) => Outcome::Done("QEMU is installed.".into()),
                Err(Error::Cancelled) => Outcome::Cancelled,
                Err(e) => failed(&e),
            }
        }
        JobKind::Whp => match host_check::turn_on_whpx() {
            Ok(()) => Outcome::Done("Restart Windows to finish.".into()),
            Err(e) => failed(&e),
        },
        JobKind::RemoveImage(key) => {
            let Ok(os) = key.parse::<petribox_core::spec::GuestOs>() else {
                return Outcome::Failed(format!("Unknown system {key}."));
            };
            match petribox_core::images::remove_image(paths, os) {
                Ok(()) => Outcome::Done(format!("Removed the {key} image.")),
                Err(e) => failed(&e),
            }
        }
        JobKind::ResetSandbox(name) => match petribox_core::images::reset_sandbox(paths, name) {
            Ok(()) => Outcome::Done(format!("Deleted saved sandbox '{name}'.")),
            Err(e) => failed(&e),
        },
        JobKind::ExportSandbox { name, file } => share_job(paths, name, file),
        JobKind::ImportSandbox(file) => open_shared_job(paths, file),
        JobKind::RebuildImage(key) => {
            let Ok(os) = key.parse::<GuestOs>() else {
                return Outcome::Failed(format!("{key} cannot be set up yet."));
            };
            if !matches!(os, GuestOs::Ubuntu | GuestOs::Windows11) {
                return Outcome::Failed(format!("{key} cannot be set up yet."));
            }
            report.report("Removing old image", "", None);
            if let Err(e) = petribox_core::images::remove_image(paths, os)
                && !matches!(e, Error::MissingImage(_))
            {
                return failed(&e);
            }
            build_image_job(os, paths, report, cancel)
        }
        JobKind::InstallCustom(opts) => install_custom_job(opts, paths, report, cancel),
        JobKind::Image(key) => match key.parse::<GuestOs>() {
            Ok(os @ (GuestOs::Ubuntu | GuestOs::Windows11)) => {
                build_image_job(os, paths, report, cancel)
            }
            _ => Outcome::Failed(format!("{key} cannot be set up yet.")),
        },
    }
}

fn share_job(paths: &DataPaths, name: &str, file: &std::path::Path) -> Outcome {
    let engine = match host_check::engine(paths, &|k| std::env::var(k).ok()) {
        Ok(engine) => engine,
        Err(e) => return failed(&e),
    };
    let packed = petribox_core::share::export_sandbox(
        paths,
        name,
        file,
        // The save dialog asked before a file was replaced.
        true,
        env!("CARGO_PKG_VERSION"),
        &petribox_core::images::utc_timestamp(std::time::SystemTime::now()),
        &|from, to| petribox_engine_qemu::share::flatten_disk(&engine.install, from, to),
    );
    match packed {
        Ok(_) => {
            let file_name = file.file_name().unwrap_or_default().to_string_lossy();
            Outcome::Done(format!(
                "Saved '{name}' as {file_name}. {}",
                petribox_core::share::notice()
            ))
        }
        Err(e) => failed(&e),
    }
}

fn open_shared_job(paths: &DataPaths, file: &std::path::Path) -> Outcome {
    let engine = match host_check::engine(paths, &|k| std::env::var(k).ok()) {
        Ok(engine) => engine,
        Err(e) => return failed(&e),
    };
    let opened = petribox_core::share::import_sandbox(paths, file, None, &|disk| {
        petribox_engine_qemu::share::check_disk(&engine.install, disk)
    });
    match opened {
        Ok((name, _)) => Outcome::Done(format!(
            "Opened the shared sandbox as '{name}'. It is under Saved sandboxes."
        )),
        Err(e) => failed(&e),
    }
}

fn install_custom_job(
    opts: &CustomInstallOptions,
    paths: &DataPaths,
    report: &mut Reporter,
    cancel: &AtomicBool,
) -> Outcome {
    let engine = match host_check::engine(paths, &|k| std::env::var(k).ok()) {
        Ok(engine) => engine,
        Err(e) => return failed(&e),
    };
    if let Some(answer) = &opts.trim {
        return trimmed_windows_job(&engine, opts, answer, paths, report, cancel);
    }
    report.report("Checking the ISO", "", None);
    let build = CustomBuild {
        iso: opts.iso.clone(),
        kind: opts.kind,
        firmware: opts.firmware.clone(),
        disk_size: opts.disk_size.clone(),
    };
    let prepared = match image_custom::prepare(&engine.install, paths, build) {
        Ok(prepared) => prepared,
        Err(e) => return failed(&e),
    };
    if cancel.load(Ordering::SeqCst) {
        return Outcome::Cancelled;
    }
    let overrides = Overrides {
        net: Some(opts.network),
        ..Overrides::default()
    };
    let spec = match resolve("custom", &overrides, petribox_core::os::host_cpus()) {
        Ok(spec) => spec,
        Err(e) => return failed(&e),
    };
    let stop = Arc::new(AtomicBool::new(false));
    let powered_off = Arc::new(AtomicBool::new(false));
    // Mirror the job's cancel flag into the supervisor's stop flag.
    let forward_stop = stop.clone();
    let cancel_done = Arc::new(AtomicBool::new(false));
    let cancel_done_thread = cancel_done.clone();
    // SAFETY-free polling thread so clicking Cancel in the picker stops the install VM.
    let cancel_poll = std::thread::scope(|scope| {
        let _watcher = scope.spawn(move || {
            while !cancel_done_thread.load(Ordering::SeqCst) {
                if cancel.load(Ordering::SeqCst) {
                    forward_stop.store(true, Ordering::SeqCst);
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        });
        report.report(
            "Installing your own system",
            "Shut it down from inside when it is set up",
            None,
        );
        let mut opened = false;
        let mut open_error: Option<String> = None;
        let run = supervise(
            Supervise {
                engine: &engine,
                paths,
                spec,
                started: Instant::now(),
                ready_timeout: petribox_core::supervisor::READY_TIMEOUT,
                stop: stop.clone(),
                install: Some(prepared.install.clone()),
                powered_off: powered_off.clone(),
            },
            &mut |status| {
                if !opened && status.display.is_some() {
                    opened = true;
                    if let Err(e) = session::open_window(&session::view_command(&status.id)) {
                        open_error = Some(format!("Could not open the install window: {e}"));
                        stop.store(true, Ordering::SeqCst);
                    }
                }
            },
        );
        cancel_done.store(true, Ordering::SeqCst);
        run.map(|_| open_error)
    });
    match cancel_poll {
        Err(e) => return failed(&e),
        Ok(Some(why)) => {
            drop(prepared);
            return Outcome::Failed(why);
        }
        Ok(None) => {}
    }
    let stopped = cancel.load(Ordering::SeqCst) || stop.load(Ordering::SeqCst);
    if let Err(error) = image_custom::install_outcome(powered_off.load(Ordering::SeqCst), stopped) {
        drop(prepared);
        return match error {
            Error::Cancelled => Outcome::Cancelled,
            other => failed(&other),
        };
    }
    report.report("Keeping your system", "Packing the disk image", None);
    match image_custom::finish(&engine.install, paths, prepared, cancel) {
        Ok(_) => Outcome::Done("Your own system is ready.".into()),
        Err(Error::Cancelled) => Outcome::Cancelled,
        Err(e) => failed(&e),
    }
}

fn build_image_job(
    os: GuestOs,
    paths: &DataPaths,
    report: &mut Reporter,
    cancel: &AtomicBool,
) -> Outcome {
    let engine = match host_check::engine(paths, &|k| std::env::var(k).ok()) {
        Ok(engine) => engine,
        Err(e) => return failed(&e),
    };
    let mut progress = |stage: BuildStage| {
        let (name, detail, fraction) = describe_for(os, &stage);
        let expected = (os == GuestOs::Ubuntu).then(|| stage.expected()).flatten();
        report.report_with(name, &detail, fraction, expected);
    };
    let result = match os {
        GuestOs::Ubuntu => build_ubuntu(
            &engine.install,
            &engine.tuning,
            paths,
            &mut progress,
            cancel,
        ),
        GuestOs::Windows11 => build_windows11(
            &engine.install,
            &engine.tuning,
            paths,
            &mut progress,
            cancel,
        ),
        _ => return Outcome::Failed(format!("{os} cannot be set up yet.")),
    };
    match result {
        Ok(_) => Outcome::Done(match os {
            GuestOs::Ubuntu => "Ubuntu is ready.".into(),
            GuestOs::Windows11 => "Windows 11 is ready.".into(),
            _ => format!("{os} is ready."),
        }),
        Err(Error::Cancelled) => Outcome::Cancelled,
        Err(e) => failed(&e),
    }
}

/// Installs the user's own Windows with no clicks and trims it.
fn trimmed_windows_job(
    engine: &petribox_engine_qemu::vm::QemuEngine,
    opts: &CustomInstallOptions,
    answer: &Answer,
    paths: &DataPaths,
    report: &mut Reporter,
    cancel: &AtomicBool,
) -> Outcome {
    let own = OwnWindows {
        iso: opts.iso.clone(),
        answer: answer.clone(),
        disk_size: opts.disk_size.clone(),
    };
    let mut progress = |stage: BuildStage| {
        let (name, detail, fraction) = describe_for(GuestOs::Custom, &stage);
        report.report_with(name, &detail, fraction, None);
    };
    match build_own_windows(
        &engine.install,
        &engine.tuning,
        paths,
        &own,
        &mut progress,
        cancel,
    ) {
        Ok(_) => Outcome::Done("Your Windows is ready.".into()),
        Err(Error::Cancelled) => Outcome::Cancelled,
        Err(e) => failed(&e),
    }
}

/// A build stage for Ubuntu as the card shows it.
#[cfg(test)]
pub fn describe(stage: &BuildStage) -> (&'static str, String, Option<f32>) {
    describe_for(GuestOs::Ubuntu, stage)
}

/// A build stage for `os` as the card shows it.
pub fn describe_for(os: GuestOs, stage: &BuildStage) -> (&'static str, String, Option<f32>) {
    match stage {
        BuildStage::Download(done, total) => {
            let fraction = total.filter(|t| *t > 0).map(|t| *done as f32 / t as f32);
            let detail = match total.filter(|t| *t > 0) {
                Some(t) => format!("{} / {} MB", done / 1_000_000, t / 1_000_000),
                None => format!("{} MB", done / 1_000_000),
            };
            let title = match os {
                GuestOs::Windows11 => "Downloading Windows 11 and its drivers",
                GuestOs::Custom => "Downloading the Windows drivers",
                _ => "Downloading Ubuntu",
            };
            (title, detail, fraction)
        }
        BuildStage::Install {
            last_line,
            fraction,
            ..
        } => ("Installing the system", last_line.clone(), *fraction),
        BuildStage::Settle => ("Starting it once to measure it", String::new(), None),
        BuildStage::Seal => ("Packing the image", String::new(), None),
    }
}

/// "45 s" or "3 min 5 s".
pub fn elapsed_text(seconds: u64) -> String {
    if seconds < 60 {
        format!("{seconds} s")
    } else {
        format!("{} min {} s", seconds / 60, seconds % 60)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wait(job: &mut Job) -> Outcome {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !job.poll() {
            assert!(Instant::now() < deadline, "the job never finished");
            std::thread::sleep(Duration::from_millis(5));
        }
        job.outcome.clone().unwrap()
    }

    #[test]
    fn a_job_reports_progress_then_its_outcome() {
        let mut job = Job::run(JobKind::Qemu, egui::Context::default(), |report, _| {
            report.report("Downloading QEMU", "", Some(0.5));
            Outcome::Done("QEMU is installed.".into())
        });
        assert_eq!(wait(&mut job), Outcome::Done("QEMU is installed.".into()));
        assert_eq!(job.progress.fraction, Some(0.5));
    }

    #[test]
    fn a_cancelled_job_says_so() {
        let mut job = Job::run(
            JobKind::Image("ubuntu".into()),
            egui::Context::default(),
            |_, cancel| {
                while !cancel.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Outcome::Cancelled
            },
        );
        job.cancel();
        assert_eq!(wait(&mut job), Outcome::Cancelled);
    }

    #[test]
    fn progress_is_sent_at_most_ten_times_a_second() {
        let (tx, rx) = channel();
        let mut reporter = Reporter {
            tx,
            ctx: egui::Context::default(),
            last: None,
        };
        let began = Instant::now();
        for n in 0..1000 {
            reporter.report("Downloading QEMU", "", Some(n as f32 / 1000.0));
        }
        reporter.report("Installing QEMU", "", None);
        let sent = rx.try_iter().count();
        // One per 100 ms of the loop, plus the first and the new stage.
        let allowed = 2 + (began.elapsed().as_millis() / 100) as usize;
        assert!(
            sent >= 2 && sent <= allowed,
            "{sent} sent, {allowed} allowed"
        );
    }

    #[test]
    fn stages_read_plainly() {
        let (stage, detail, frac) = describe(&BuildStage::Download(420_000_000, Some(845_000_000)));
        assert_eq!(stage, "Downloading Ubuntu");
        assert_eq!(detail, "420 / 845 MB");
        assert!(frac.unwrap() > 0.49 && frac.unwrap() < 0.50);
        assert_eq!(elapsed_text(45), "45 s");
        assert_eq!(elapsed_text(75), "1 min 15 s");
    }

    #[test]
    fn windows11_stages_read_plainly() {
        use petribox_core::spec::GuestOs;
        let (stage, detail, frac) = describe_for(
            GuestOs::Windows11,
            &BuildStage::Download(4_500_000_000, Some(9_000_000_000)),
        );
        assert_eq!(stage, "Downloading Windows 11 and its drivers");
        assert_eq!(detail, "4500 / 9000 MB");
        assert!(frac.unwrap() > 0.49 && frac.unwrap() < 0.51);
        let (stage, detail, frac) = describe_for(
            GuestOs::Windows11,
            &BuildStage::Install {
                elapsed_s: 300,
                last_line: "PETRI-STEP drivers".into(),
                fraction: Some(0.75),
            },
        );
        assert_eq!(stage, "Installing the system");
        assert_eq!(detail, "PETRI-STEP drivers");
        // The card draws a bar for the install too.
        assert_eq!(frac, Some(0.75));
    }

    #[test]
    fn cancel_and_wait_joins_the_thread_and_leaves_no_partial_disk() {
        let dir = tempfile::tempdir().unwrap();
        let partial_disk = dir.path().join("disk.partial.qcow2");
        let work_dir = dir.path().to_path_buf();
        let disk_path = partial_disk.clone();
        let (created_tx, created_rx) = channel();

        let mut job = Job::run(
            JobKind::Image("ubuntu".into()),
            egui::Context::default(),
            move |_, cancel| {
                let mut guard = petribox_core::images::PartialImage::new(&work_dir);
                std::fs::write(&disk_path, b"partial").unwrap();
                guard.track(&disk_path);
                let _ = created_tx.send(());
                while !cancel.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(5));
                }
                // Drop guard cleans up disk.partial.qcow2 before the thread exits.
                Outcome::Cancelled
            },
        );
        created_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(partial_disk.exists());
        assert!(job.cancel_and_wait(Duration::from_secs(5)));
        assert_eq!(job.outcome, Some(Outcome::Cancelled));
        assert!(
            !partial_disk.exists(),
            "cancel_and_wait must wait until disk.partial.qcow2 is removed"
        );
    }

    #[test]
    fn clean_setup_leftovers_removes_orphaned_partials_under_lock() {
        use petribox_core::images::{ImageManifest, PartialImage};
        use petribox_core::spec::GuestOs;
        use petribox_core::supervisor::lock_sandbox;

        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().display().to_string();
        let paths = DataPaths::resolve(&|k| (k == "PETRIBOX_HOME").then(|| home.clone())).unwrap();
        let img = paths.image_dir(GuestOs::Ubuntu);
        let download = img.join("download");
        std::fs::create_dir_all(&download).unwrap();
        std::fs::write(download.join("cloud.img"), b"cached").unwrap();
        std::fs::write(img.join("disk.partial.qcow2"), b"partial").unwrap();
        std::fs::write(img.join("seed.img"), b"seed").unwrap();
        std::fs::write(img.join("vmlinuz"), b"kernel").unwrap();

        // While a build holds the lock, nothing is touched.
        let lock = lock_sandbox(&img, "active build").unwrap();
        clean_setup_leftovers(&paths);
        assert!(img.join("disk.partial.qcow2").exists());
        drop(lock);

        // Once unlocked, uncommitted leftovers are deleted while cached downloads remain.
        clean_setup_leftovers(&paths);
        assert!(!img.join("disk.partial.qcow2").exists());
        assert!(!img.join("seed.img").exists());
        assert!(!img.join("vmlinuz").exists());
        assert!(download.join("cloud.img").exists());

        // For a committed image, kernel/initrd and disk stay intact while stray partials go.
        std::fs::write(paths.golden_disk(GuestOs::Ubuntu), b"golden").unwrap();
        std::fs::write(img.join("vmlinuz"), b"kernel").unwrap();
        std::fs::write(img.join("disk.partial.qcow2"), b"stray").unwrap();
        PartialImage::new(&img)
            .commit(&ImageManifest {
                os: GuestOs::Ubuntu,
                release: "26.04".into(),
                source_url: "https://example.com".into(),
                source_sha256: "0".repeat(64),
                built_utc: "2026-12-11T00:00:00Z".into(),
                firmware: "uefi".into(),
                disk_bytes: 6,
                idle_used_kb: 500_000,
                kernel: Some("vmlinuz".into()),
                initrd: Some("initrd.img".into()),
                root: Some("LABEL=cloudimg-rootfs".into()),
                agent: Some(1),
                kind: None,
            })
            .unwrap();
        clean_setup_leftovers(&paths);
        assert!(!img.join("disk.partial.qcow2").exists());
        assert!(paths.golden_disk(GuestOs::Ubuntu).exists());
        assert!(img.join("vmlinuz").exists());
    }

    /// What "Download and set up" does in the app, on the real data folder:
    /// a build cancelled while the system installs leaves only the verified
    /// download, and a second build finishes. Run it with no Ubuntu image:
    /// `petri image remove ubuntu`, then
    /// `cargo test --release -p petribox-gui real_setup -- --ignored --nocapture`.
    #[test]
    #[ignore = "removes nothing, but needs QEMU, the network and up to 30 minutes"]
    fn real_setup_cancels_cleanly_then_finishes() {
        use petribox_core::images::list_images;
        use petribox_core::spec::GuestOs;
        let paths = DataPaths::resolve(&|k| std::env::var(k).ok()).unwrap();
        assert!(
            list_images(&paths).unwrap().is_empty(),
            "remove the ubuntu image first"
        );
        let ubuntu = || JobKind::Image("ubuntu".into());
        let ctx = egui::Context::default();

        let mut job = Job::start(ubuntu(), paths.clone(), ctx.clone());
        let deadline = Instant::now() + Duration::from_secs(20 * 60);
        while job.progress.stage != "Installing the system" {
            assert!(!job.poll(), "ended before the install: {:?}", job.outcome);
            assert!(Instant::now() < deadline, "the install never began");
            std::thread::sleep(Duration::from_millis(200));
        }
        std::thread::sleep(Duration::from_secs(20));
        let asked = Instant::now();
        job.cancel();
        while !job.poll() {
            std::thread::sleep(Duration::from_millis(50));
        }
        let took = asked.elapsed();
        eprintln!("cancel took {took:?}");
        assert_eq!(job.outcome, Some(Outcome::Cancelled));
        assert!(took < Duration::from_secs(5), "{took:?}");
        let mut left: Vec<String> = std::fs::read_dir(paths.image_dir(GuestOs::Ubuntu))
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        left.sort();
        eprintln!("left after the cancel: {left:?}");
        for name in &left {
            assert!(
                ["download", "last-build.log", "lock"].contains(&name.as_str()),
                "{name} was left behind: {left:?}"
            );
        }

        let mut job = Job::start(ubuntu(), paths.clone(), ctx);
        let began = Instant::now();
        while !job.poll() {
            assert!(
                began.elapsed() < Duration::from_secs(30 * 60),
                "the build took too long"
            );
            std::thread::sleep(Duration::from_millis(500));
        }
        eprintln!("second build: {:?} in {:?}", job.outcome, began.elapsed());
        assert!(
            matches!(job.outcome, Some(Outcome::Done(_))),
            "{:?}",
            job.outcome
        );
        assert_eq!(list_images(&paths).unwrap().len(), 1);
    }
}
