//! Long setup steps that run on a thread of their own: installing QEMU,
//! turning on the Windows Hypervisor Platform, and building an image. The
//! window hears about them through a channel and draws again at most ten
//! times a second while one runs.

use eframe::egui;
use petribox_core::Error;
use petribox_core::paths::{DataPaths, scrub};
use petribox_engine_qemu::host_check;
use petribox_engine_qemu::image_ubuntu::{BuildStage, build_ubuntu};
use petribox_engine_qemu::locate;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

/// At most this many progress messages a second reach the window.
const REPORT_EVERY: Duration = Duration::from_millis(100);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JobKind {
    Qemu,
    Whp,
    /// Builds the image of the system with this key.
    Image(String),
}

/// How far a job has got.
#[derive(Clone, Debug, PartialEq)]
pub struct Progress {
    pub stage: String,
    /// The last thing the job said, such as the installer's last line.
    pub detail: String,
    /// From 0 to 1, when the job can tell.
    pub fraction: Option<f32>,
    pub started: Instant,
}

impl Progress {
    pub fn new(stage: &str) -> Progress {
        Progress {
            stage: stage.into(),
            detail: String::new(),
            fraction: None,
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
        };
        if let Err(e) = spawned {
            job.outcome = Some(Outcome::Failed(format!("Could not start: {e}")));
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
                } => {
                    self.progress.stage = stage;
                    self.progress.detail = detail;
                    self.progress.fraction = fraction;
                }
                Message::Finished(outcome) => self.outcome = Some(outcome),
            }
        }
        self.outcome.is_some()
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::SeqCst);
    }
}

fn first_stage(kind: &JobKind) -> &'static str {
    match kind {
        JobKind::Qemu => "Downloading QEMU",
        JobKind::Whp => "Waiting for Windows' permission",
        JobKind::Image(_) => "Getting ready",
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
            match locate::install_pinned(paths, &mut progress) {
                Ok(_) => Outcome::Done("QEMU is installed.".into()),
                Err(e) => failed(&e),
            }
        }
        JobKind::Whp => match host_check::turn_on_whpx() {
            Ok(()) => Outcome::Done("Restart Windows to finish.".into()),
            Err(e) => failed(&e),
        },
        JobKind::Image(key) if key == "ubuntu" => {
            let engine = match host_check::engine(paths, &|k| std::env::var(k).ok()) {
                Ok(engine) => engine,
                Err(e) => return failed(&e),
            };
            let mut progress = |stage: BuildStage| {
                let (name, detail, fraction) = describe(&stage);
                report.report(name, &detail, fraction);
            };
            match build_ubuntu(
                &engine.install,
                &engine.tuning,
                paths,
                &mut progress,
                cancel,
            ) {
                Ok(_) => Outcome::Done("Ubuntu is ready.".into()),
                Err(Error::Cancelled) => Outcome::Cancelled,
                Err(e) => failed(&e),
            }
        }
        JobKind::Image(key) => Outcome::Failed(format!("{key} cannot be set up yet.")),
    }
}

/// A build stage as the card shows it.
pub fn describe(stage: &BuildStage) -> (&'static str, String, Option<f32>) {
    match stage {
        BuildStage::Download(done, total) => {
            let fraction = total.filter(|t| *t > 0).map(|t| *done as f32 / t as f32);
            (
                "Downloading Ubuntu",
                format!("{} MB", done / 1_000_000),
                fraction,
            )
        }
        BuildStage::Install { last_line, .. } => ("Installing the system", last_line.clone(), None),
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
        assert_eq!(
            describe(&BuildStage::Download(420_000_000, Some(845_000_000))).0,
            "Downloading Ubuntu"
        );
        assert_eq!(elapsed_text(45), "45 s");
        assert_eq!(elapsed_text(75), "1 min 15 s");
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
