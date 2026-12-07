//! The app's window: the picker, the setup jobs it starts, and starting
//! sandboxes.

use crate::mode::Mode;
use crate::picker::{Action, Host, Picker};
use crate::settings::Settings;
use crate::setup::{Job, JobKind, Outcome, Progress};
use crate::systems::{CardState, catalog, issue_url};
use crate::theme;
use eframe::egui;
use petribox_core::control::{Status, running};
use petribox_core::images::list_images;
use petribox_core::paths::DataPaths;
use petribox_engine_qemu::host_check::{self, HostCheck};
use petribox_engine_qemu::locate::Whpx;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

/// How often the list of running sandboxes is read while the picker shows.
const RUNNING_EVERY: Duration = Duration::from_secs(2);
/// How long one sandbox may take to answer its status.
const STATUS_TIMEOUT: Duration = Duration::from_millis(500);

pub struct App {
    mode: Mode,
    paths: Option<DataPaths>,
    settings: Settings,
    settings_path: PathBuf,
    /// Why the app cannot work at all, shown instead of everything else.
    problem: Option<String>,
    picker: Picker,
    job: Option<Job>,
    host_check: Option<Receiver<HostCheck>>,
    running_check: Option<Receiver<Vec<Status>>>,
    running_read: Option<Instant>,
    /// The hypervisor feature was turned on while the app was open.
    whp_turned_on: bool,
}

impl App {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        mode: Result<Mode, String>,
        paths: Option<DataPaths>,
        settings_path: PathBuf,
    ) -> App {
        let settings = Settings::load(&settings_path);
        theme::install_fonts(&cc.egui_ctx);
        theme::apply(&cc.egui_ctx, settings.theme);
        let (mode, mut problem) = match mode {
            Ok(mode) => (mode, None),
            Err(message) => (Mode::Picker, Some(message)),
        };
        if paths.is_none() && problem.is_none() {
            problem = Some("Petribox cannot find its data folder.".into());
        }
        let images = paths
            .as_ref()
            .and_then(|p| list_images(p).ok())
            .unwrap_or_default();
        let picker = Picker::new(catalog(&images), settings.last_system.as_deref());
        let mut app = App {
            mode,
            paths,
            settings,
            settings_path,
            problem,
            picker,
            job: None,
            host_check: None,
            running_check: None,
            running_read: None,
            whp_turned_on: false,
        };
        app.check_host(&cc.egui_ctx);
        app
    }

    /// Looks at QEMU and the hypervisor on a thread of its own: starting
    /// QEMU to ask takes a second or two.
    fn check_host(&mut self, ctx: &egui::Context) {
        let Some(paths) = self.paths.clone() else {
            return;
        };
        self.picker.host = Host::Checking;
        let (tx, rx) = channel();
        let ctx = ctx.clone();
        let spawned = std::thread::Builder::new()
            .name("petribox-host-check".into())
            .spawn(move || {
                let found = host_check::check(&paths).unwrap_or(HostCheck {
                    qemu: None,
                    whpx: None,
                });
                let _ = tx.send(found);
                ctx.request_repaint();
            });
        if spawned.is_ok() {
            self.host_check = Some(rx);
        }
    }

    fn poll_host_check(&mut self) {
        let Some(rx) = &self.host_check else {
            return;
        };
        let Ok(check) = rx.try_recv() else {
            return;
        };
        self.host_check = None;
        self.picker.host = match (&check.qemu, &check.whpx) {
            (None, _) => Host::NoQemu,
            (Some(_), Some(Whpx::Ok)) => Host::Ready,
            // Turned on in this run: Windows needs a restart before it works.
            (Some(_), Some(Whpx::FeatureOff)) if self.whp_turned_on => Host::RestartNeeded,
            (Some(_), Some(Whpx::FeatureOff)) => Host::HypervisorOff,
            (Some(_), Some(Whpx::Failed(said))) => Host::Problem(said.clone()),
            (Some(_), None) => {
                Host::Problem("QEMU could not be asked about the hypervisor.".into())
            }
        };
    }

    /// Reads the running sandboxes every few seconds, on a thread.
    fn poll_running(&mut self, ctx: &egui::Context) {
        if let Some(rx) = &self.running_check {
            if let Ok(list) = rx.try_recv() {
                self.picker.running = list;
                self.running_check = None;
            }
            return;
        }
        let due = self
            .running_read
            .is_none_or(|at| at.elapsed() >= RUNNING_EVERY);
        let Some(paths) = self.paths.clone().filter(|_| due) else {
            if let Some(at) = self.running_read {
                ctx.request_repaint_after(RUNNING_EVERY.saturating_sub(at.elapsed()));
            }
            return;
        };
        self.running_read = Some(Instant::now());
        let (tx, rx) = channel();
        let repaint = ctx.clone();
        let spawned = std::thread::Builder::new()
            .name("petribox-list".into())
            .spawn(move || {
                let _ = tx.send(running(&paths, STATUS_TIMEOUT).unwrap_or_default());
                repaint.request_repaint();
            });
        if spawned.is_ok() {
            self.running_check = Some(rx);
        }
        ctx.request_repaint_after(RUNNING_EVERY);
    }

    fn poll_job(&mut self, ctx: &egui::Context) {
        let Some(job) = &mut self.job else {
            return;
        };
        let finished = job.poll();
        if let JobKind::Image(key) = &job.kind {
            if let Some(card) = self.picker.cards.iter_mut().find(|c| c.key == key.as_str()) {
                card.state = CardState::SettingUp(job.progress.clone());
            }
        } else {
            self.picker.notice = Some(job_line(&job.progress));
        }
        if !finished {
            // The elapsed time on the card moves once a second.
            ctx.request_repaint_after(Duration::from_secs(1));
            return;
        }
        let job = self.job.take().expect("checked above");
        self.picker.busy = false;
        let outcome = job.outcome.unwrap_or(Outcome::Cancelled);
        match job.kind {
            JobKind::Image(key) => {
                let images = self
                    .paths
                    .as_ref()
                    .and_then(|p| list_images(p).ok())
                    .unwrap_or_default();
                let fresh = catalog(&images);
                let log_tail = self.build_log_tail(&key);
                if let Some(card) = self.picker.cards.iter_mut().find(|c| c.key == key.as_str()) {
                    card.state = match outcome {
                        Outcome::Failed(message) => CardState::Failed { log_tail, message },
                        Outcome::Done(_) | Outcome::Cancelled => fresh
                            .into_iter()
                            .find(|c| c.key == key.as_str())
                            .map(|c| c.state)
                            .unwrap_or(CardState::ComingSoon),
                    };
                }
            }
            kind @ (JobKind::Qemu | JobKind::Whp) => {
                if kind == JobKind::Whp && matches!(outcome, Outcome::Done(_)) {
                    self.whp_turned_on = true;
                }
                self.picker.notice = match outcome {
                    Outcome::Done(text) => Some(text),
                    Outcome::Failed(text) => Some(text),
                    Outcome::Cancelled => None,
                };
                self.check_host(ctx);
            }
        }
    }

    /// The last lines of the build's log, for a failed card.
    fn build_log_tail(&self, key: &str) -> Vec<String> {
        let Some(paths) = &self.paths else {
            return Vec::new();
        };
        let Ok(os) = key.parse::<petribox_core::spec::GuestOs>() else {
            return Vec::new();
        };
        let log = paths
            .image_dir(os)
            .join(petribox_engine_qemu::image_ubuntu::LOG_FILE);
        let text = std::fs::read_to_string(log).unwrap_or_default();
        let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
        lines[lines.len().saturating_sub(5)..]
            .iter()
            .map(|line| petribox_core::paths::scrub(line))
            .collect()
    }

    fn act(&mut self, action: Action, ctx: &egui::Context) {
        match action {
            Action::Setup(kind) => {
                let Some(paths) = self.paths.clone() else {
                    return;
                };
                if self.job.is_some() {
                    return;
                }
                if let JobKind::Image(key) = &kind
                    && let Some(card) = self.picker.cards.iter_mut().find(|c| c.key == key.as_str())
                {
                    card.state = CardState::SettingUp(Progress::new("Starting"));
                }
                self.picker.busy = true;
                self.job = Some(Job::start(kind, paths, ctx.clone()));
            }
            Action::Cancel => {
                if let Some(job) = &self.job {
                    job.cancel();
                }
            }
            Action::Start(key) => {
                self.settings.last_system = Some(key);
                // Starting a sandbox from the picker comes with the sandbox
                // window, in the next part of the app.
            }
            Action::OpenWindow(_id) => {}
            Action::OpenIssue(issue) => {
                ctx.open_url(egui::OpenUrl::new_tab(issue_url(issue)));
            }
        }
    }
}

/// One line about a QEMU or hypervisor job, for the notice under the cards.
fn job_line(progress: &Progress) -> String {
    match progress.fraction {
        Some(f) => format!("{} {}%", progress.stage, (f * 100.0) as u32),
        None => progress.stage.clone(),
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        egui::Panel::top("toolbar")
            .exact_size(theme::TOOLBAR_HEIGHT)
            .show(ui, |ui| {
                ui.horizontal_centered(|ui| ui.strong("Petribox"));
            });
        if let Some(problem) = &self.problem {
            egui::Frame::central_panel(ui.style()).show(ui, |ui| {
                ui.set_min_size(ui.available_size());
                ui.colored_label(ui.visuals().error_fg_color, problem);
            });
            return;
        }
        self.poll_host_check();
        self.poll_job(&ctx);
        if matches!(self.mode, Mode::Picker) {
            self.poll_running(&ctx);
        }
        let action = egui::Frame::central_panel(ui.style())
            .show(ui, |ui| {
                ui.set_min_size(ui.available_size());
                self.picker.ui(ui)
            })
            .inner;
        if let Some(action) = action {
            self.act(action, &ctx);
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        if let Some(job) = &self.job {
            job.cancel();
        }
        self.settings.last_system = Some(self.picker.selected_key().to_string());
        // A settings file that cannot be written loses this run's choices only.
        let _ = self.settings.save(&self.settings_path);
    }
}
