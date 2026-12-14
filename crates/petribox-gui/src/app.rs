//! The app's window: the picker, the setup jobs it starts, and starting
//! sandboxes; or, started as `run` or `view`, one sandbox's window.

use crate::display::Display;
use crate::mode::Mode;
use crate::picker::{Action, Host, Picker};
use crate::sandbox::{Out, Phase, Role, Sandbox};
use crate::session::{self, News, Reading};
use crate::settings::Settings;
use crate::setup::{Job, JobKind, Outcome, Progress};
use crate::systems::{CardState, catalog, issue_url, title_of};
use crate::theme::{self, Palette};
use eframe::egui::{self, Margin, RichText, Stroke, TextureHandle, TextureOptions};
use petribox_core::control::{Status, running};
use petribox_core::images::{KeptSandbox, list_images, list_kept_sandboxes};
use petribox_core::paths::{DataPaths, scrub};
use petribox_core::spec::NetworkMode;
use petribox_core::supervisor::DISPLAY_FILE;
use petribox_engine_qemu::host_check::{self, HostCheck};
use petribox_engine_qemu::locate::Whpx;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

/// How often the list of running sandboxes is read while the picker shows.
const RUNNING_EVERY: Duration = Duration::from_secs(2);
/// How long one sandbox may take to answer its status.
const STATUS_TIMEOUT: Duration = Duration::from_millis(500);
/// How long closing the window waits for an active setup job to clean up.
const STOP_SETUP_WAIT: Duration = Duration::from_secs(10);
/// Crisp 64x64 brand icon for the header bar.
const LOGO_PNG: &[u8] = include_bytes!("../../../assets/brand/petribox-64.png");

type RunningSnap = (Vec<Status>, Vec<KeptSandbox>);

pub struct App {
    mode: Mode,
    paths: Option<DataPaths>,
    settings: Settings,
    settings_path: PathBuf,
    /// Why the app cannot work at all, shown instead of everything else.
    problem: Option<String>,
    picker: Picker,
    logo: Option<TextureHandle>,
    job: Option<Job>,
    /// Set while the user asked to close the app during an active setup job.
    stopping_setup: Option<Instant>,
    host_check: Option<Receiver<HostCheck>>,
    running_check: Option<Receiver<RunningSnap>>,
    running_read: Option<Instant>,
    stopping: Option<Receiver<Result<(), String>>>,
    /// The hypervisor feature was turned on while the app was open.
    whp_turned_on: bool,
    /// Started as `run` or `view`: the sandbox this window shows.
    window: Option<Window>,
    /// The update check started (after the first frame, never before).
    update_asked: bool,
    update_manual: bool,
    update: Option<Receiver<Option<crate::update::Release>>>,
    update_install: Option<Receiver<crate::update::InstallOutcome>>,
    /// Open the new app once this one has closed.
    restart: bool,
}

/// A sandbox window and the threads that feed it.
struct Window {
    sandbox: Sandbox,
    starting: Option<Receiver<News>>,
    stats: Option<Receiver<Reading>>,
    shot: Option<Receiver<Result<PathBuf, String>>>,
    run_dir: Option<PathBuf>,
    title: String,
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
        let logo = load_logo(&cc.egui_ctx);
        let (mut mode, mut problem) = match mode {
            Ok(mode) => (mode, None),
            Err(message) => (Mode::Picker, Some(message)),
        };
        // "Open my last system right away" skips the picker.
        if matches!(mode, Mode::Picker)
            && settings.open_last_right_away
            && let Some(last) = &settings.last_system
        {
            let mut line = vec!["Petribox".to_string()];
            line.extend(session::run_command(last, settings.per_system.get(last)));
            if let Ok(run) = crate::mode::parse(&line) {
                mode = run;
            }
        }
        if paths.is_none() && problem.is_none() {
            problem = Some("Petribox cannot find its data folder.".into());
        }
        let images = paths
            .as_ref()
            .and_then(|p| list_images(p).ok())
            .unwrap_or_default();
        let startup_pick = settings
            .default_system
            .as_deref()
            .or(settings.last_system.as_deref());
        let mut picker = Picker::new(catalog(&images), startup_pick);
        if let Some(p) = &paths {
            picker.data_folder = scrub(&p.root.display().to_string());
            picker.kept = list_kept_sandboxes(p).unwrap_or_default();
        }
        let mut app = App {
            mode,
            paths,
            settings,
            settings_path,
            problem,
            picker,
            logo,
            job: None,
            stopping_setup: None,
            host_check: None,
            running_check: None,
            running_read: None,
            stopping: None,
            whp_turned_on: false,
            window: None,
            update_asked: false,
            update_manual: false,
            update: None,
            update_install: None,
            restart: false,
        };
        let ctx = &cc.egui_ctx;
        match (app.mode.clone(), app.paths.clone()) {
            (Mode::Run(args), Some(paths)) if app.problem.is_none() => {
                let network = if args.no_net {
                    NetworkMode::None
                } else {
                    session::overrides(&args)
                        .net
                        .unwrap_or(NetworkMode::Internet)
                };
                let mut sandbox = Sandbox::new(
                    &args.target,
                    Role::Owner {
                        keep: args.keep.is_some(),
                    },
                    network,
                );
                sandbox.name = args.keep.clone();
                let starting = session::start(args, paths, ctx.clone());
                app.window = Some(Window::new(sandbox, starting));
            }
            (Mode::View { id }, Some(paths)) if app.problem.is_none() => {
                let mut sandbox = Sandbox::new("", Role::Viewer, NetworkMode::Internet);
                sandbox.id = Some(id.clone());
                let found = session::find(id, paths, ctx.clone());
                app.window = Some(Window::new(sandbox, found));
            }
            _ => {
                if let Some(paths) = app.paths.clone() {
                    let _ = std::thread::Builder::new()
                        .name("petribox-clean".into())
                        .spawn(move || crate::setup::clean_setup_leftovers(&paths));
                }
                app.check_host(ctx);
            }
        }
        app
    }

    fn save_settings(&self) {
        if let Some(paths) = &self.paths {
            let _ = paths.create_root();
        }
        let _ = self.settings.save(&self.settings_path);
    }

    fn refresh_cards(&mut self) {
        let images = self
            .paths
            .as_ref()
            .and_then(|p| list_images(p).ok())
            .unwrap_or_default();
        self.picker.cards = catalog(&images);
        if let Some(paths) = &self.paths {
            self.picker.kept = list_kept_sandboxes(paths).unwrap_or_default();
        }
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

    /// Reads the running and saved sandboxes every few seconds, on a thread.
    fn poll_running(&mut self, ctx: &egui::Context) {
        if let Some(rx) = &self.stopping
            && let Ok(res) = rx.try_recv()
        {
            self.stopping = None;
            self.running_read = None;
            if let Err(why) = res {
                self.picker.notice = Some(format!("Could not stop sandbox: {why}"));
            }
        }
        if let Some(rx) = &self.running_check {
            if let Ok((list, kept)) = rx.try_recv() {
                self.picker.running = list;
                self.picker.kept = kept;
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
                let list = running(&paths, STATUS_TIMEOUT).unwrap_or_default();
                let kept = list_kept_sandboxes(&paths).unwrap_or_default();
                let _ = tx.send((list, kept));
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
        if let Some(key) = job.kind.image_key() {
            if let Some(card) = self.picker.cards.iter_mut().find(|c| c.key == key) {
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
        if !job.is_finished() {
            ctx.request_repaint_after(Duration::from_millis(50));
            return;
        }
        let mut job = self.job.take().expect("checked above");
        job.join_finished();
        self.picker.busy = false;
        let cancelled = job.was_cancelled();
        let outcome = job.outcome.unwrap_or(Outcome::Cancelled);
        // A first setup that ends well opens the system: choosing it was the
        // wish to use it. Not after a rebuild, a failure or a cancel.
        let wanted = match (&job.kind, &outcome) {
            (JobKind::Image(key), Outcome::Done(_)) if !cancelled => Some(key.clone()),
            _ => None,
        };
        match job.kind {
            JobKind::Image(key) | JobKind::RebuildImage(key) => {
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
            JobKind::InstallCustom(_) => {
                let images = self
                    .paths
                    .as_ref()
                    .and_then(|p| list_images(p).ok())
                    .unwrap_or_default();
                let fresh = catalog(&images);
                if let Outcome::Done(ref text) = outcome {
                    self.picker.notice = Some(text.clone());
                }
                if let Some(card) = self.picker.cards.iter_mut().find(|c| c.key == "custom") {
                    card.state = match outcome {
                        Outcome::Failed(message) => CardState::Failed {
                            log_tail: Vec::new(),
                            message,
                        },
                        Outcome::Done(_) | Outcome::Cancelled => fresh
                            .into_iter()
                            .find(|c| c.key == "custom")
                            .map(|c| c.state)
                            .unwrap_or(CardState::NeedsIso),
                    };
                }
            }
            JobKind::RemoveImage(_)
            | JobKind::ResetSandbox(_)
            | JobKind::ExportSandbox { .. }
            | JobKind::ImportSandbox(_) => {
                self.refresh_cards();
                self.picker.notice = match outcome {
                    Outcome::Done(text) | Outcome::Failed(text) => Some(text),
                    Outcome::Cancelled => None,
                };
            }
            kind @ (JobKind::Qemu | JobKind::Whp) => {
                if kind == JobKind::Whp && matches!(outcome, Outcome::Done(_)) {
                    self.whp_turned_on = true;
                }
                self.picker.notice = match outcome {
                    Outcome::Done(text) | Outcome::Failed(text) => Some(text),
                    Outcome::Cancelled => None,
                };
                self.check_host(ctx);
            }
        }
        if let Some(start) = wanted.and_then(|key| self.picker.auto_start_action(&key)) {
            self.act(start, ctx);
        }
    }

    fn read_build_log(&self, key: &str) -> String {
        let Some(paths) = &self.paths else {
            return String::new();
        };
        let Ok(os) = key.parse::<petribox_core::spec::GuestOs>() else {
            return String::new();
        };
        let log = paths
            .image_dir(os)
            .join(petribox_engine_qemu::image_ubuntu::LOG_FILE);
        let text = std::fs::read_to_string(log).unwrap_or_default();
        scrub(&text)
    }

    /// The last lines of the build's log, for a failed card.
    fn build_log_tail(&self, key: &str) -> Vec<String> {
        let text = self.read_build_log(key);
        let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
        lines[lines.len().saturating_sub(5)..]
            .iter()
            .map(|line| (*line).to_string())
            .collect()
    }

    /// Opens a project page in the browser, through Windows' own "open".
    fn open_page(&mut self, url: &str) {
        if let Err(e) = petribox_core::os::open_web_page(url) {
            self.picker.notice = Some(format!("The page could not open: {e}"));
        }
    }

    /// Asks GitHub for a newer release once the window is up, at most once a
    /// day, and only when the settings allow it.
    fn check_for_update(&mut self, ctx: &egui::Context) {
        let finished = match &self.update_install {
            Some(rx) => match rx.try_recv() {
                Ok(outcome) => Some(outcome),
                Err(std::sync::mpsc::TryRecvError::Empty) => None,
                // The worker ended without an answer.
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    Some(crate::update::InstallOutcome::Failed(
                        "The update stopped without a result.".into(),
                    ))
                }
            },
            None => None,
        };
        if let Some(outcome) = finished {
            self.update_install = None;
            self.picker.installing_update = false;
            self.picker.busy = self.job.is_some();
            if let crate::update::InstallOutcome::Updated { latest, attested } = &outcome {
                self.picker.update = None;
                self.picker.update_installed = Some(latest.clone());
                self.picker.update_unattested = !attested;
            } else {
                let (clear_banner, text) = crate::update::install_notice(&outcome);
                if clear_banner {
                    self.picker.update = None;
                }
                self.picker.notice = Some(text);
            }
        }
        if self.update_asked {
            if let Some(rx) = &self.update
                && let Ok(found) = rx.try_recv()
            {
                self.update = None;
                let manual = std::mem::take(&mut self.update_manual);
                if found.is_none() && manual {
                    self.picker.notice = Some(format!(
                        "Petribox v{} is up to date.",
                        env!("CARGO_PKG_VERSION")
                    ));
                }
                self.picker.update =
                    crate::update::still_new(found, self.picker.update_installed.as_deref());
            }
            return;
        }
        self.update_asked = true;
        let now = unix_now();
        if crate::update::should_check(&self.settings, now) {
            self.settings.last_update_check = Some(now);
            self.update = Some(crate::update::start(ctx.clone()));
        }
    }

    fn act(&mut self, action: Action, ctx: &egui::Context) {
        match action {
            Action::Setup(kind) => {
                let Some(paths) = self.paths.clone() else {
                    return;
                };
                // The update swaps the programs a setup runs.
                if self.job.is_some() || self.update_install.is_some() {
                    return;
                }
                if let Some(key) = kind.image_key()
                    && let Some(card) = self.picker.cards.iter_mut().find(|c| c.key == key)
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
                let line = session::run_command(&key, self.settings.per_system.get(&key));
                self.settings.last_system = Some(key);
                self.save_settings();
                // Each sandbox gets a window and a process of its own; the
                // picker stays open.
                self.picker.notice = session::open_window(&line)
                    .err()
                    .map(|e| format!("The sandbox window could not open: {e}"));
            }
            Action::StartKept { os, name } => {
                let line = session::run_kept_command(&os, &name, self.settings.per_system.get(&os));
                self.settings.last_system = Some(os);
                self.save_settings();
                self.picker.notice = session::open_window(&line)
                    .err()
                    .map(|e| format!("The sandbox window could not open: {e}"));
            }
            Action::OpenConfig => {
                if let Some(path) = open_config_dialog() {
                    let line = session::config_command(&path);
                    self.picker.notice = session::open_window(&line)
                        .err()
                        .map(|e| format!("The sandbox window could not open: {e}"));
                }
            }
            Action::ShareSandbox(name) => {
                if let Some(file) = share_dialog(&name) {
                    self.act(Action::Setup(JobKind::ExportSandbox { name, file }), ctx);
                }
            }
            Action::OpenShared => {
                if let Some(file) = open_shared_dialog() {
                    self.act(Action::Setup(JobKind::ImportSandbox(file)), ctx);
                }
            }
            Action::PickCustomIso => {
                if let Some(path) = pick_iso_dialog() {
                    self.picker.set_custom_iso(path);
                }
            }
            Action::OpenWindow(id) => {
                self.picker.notice = session::open_window(&session::view_command(&id))
                    .err()
                    .map(|e| format!("The sandbox window could not open: {e}"));
            }
            Action::StopSandbox { id, force } => {
                if let Some(paths) = &self.paths
                    && let Ok(run_dir) = session::run_dir_of(paths, &id)
                {
                    self.stopping = Some(session::stop_sandbox(run_dir, force, ctx.clone()));
                }
            }
            Action::StopAllSandboxes => {
                if let Some(paths) = &self.paths {
                    let targets: Vec<_> = self
                        .picker
                        .running
                        .iter()
                        .filter_map(|status| {
                            session::run_dir_of(paths, &status.id)
                                .ok()
                                .map(|dir| (dir, status.persist.is_none()))
                        })
                        .collect();
                    if !targets.is_empty() {
                        self.stopping = Some(session::stop_sandboxes(targets, ctx.clone()));
                    }
                }
            }
            Action::RecheckHost => {
                if self.job.is_none() {
                    self.check_host(ctx);
                }
            }
            Action::ViewBuildLog(key) => {
                let log = self.read_build_log(&key);
                self.picker.build_log = Some((title_of(&key), log));
            }
            Action::OpenIssue(issue) => self.open_page(&issue_url(issue)),
            Action::OpenRelease(url) => self.open_page(&url),
            Action::ApplyTheme(theme) => {
                self.settings.theme = theme;
                theme::apply(ctx, theme);
                self.save_settings();
            }
            Action::SaveSettings => self.save_settings(),
            Action::CheckUpdateNow => {
                if self.update_install.is_some() {
                    return;
                }
                self.settings.last_update_check = Some(unix_now());
                self.save_settings();
                self.update_manual = true;
                self.update = Some(crate::update::start(ctx.clone()));
            }
            Action::InstallUpdate => {
                if self.update_install.is_some() || self.job.is_some() {
                    return;
                }
                self.picker.installing_update = true;
                // No setup or start while the programs are being swapped.
                self.picker.busy = true;
                self.picker.notice = None;
                self.update_install = Some(crate::update::install(ctx.clone()));
            }
            Action::RestartApp => {
                self.restart = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            Action::ConfirmCloseDuringInstall => {
                if let Some(job) = &self.job {
                    job.cancel();
                }
                self.stopping_setup = Some(Instant::now());
            }
        }
    }
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn load_logo(ctx: &egui::Context) -> Option<TextureHandle> {
    let icon = eframe::icon_data::from_png_bytes(LOGO_PNG).ok()?;
    let image = egui::ColorImage::from_rgba_unmultiplied(
        [icon.width as usize, icon.height as usize],
        &icon.rgba,
    );
    Some(ctx.load_texture("petribox logo", image, TextureOptions::LINEAR))
}

/// One line about a QEMU or hypervisor job, for the notice under the cards.
fn job_line(progress: &Progress) -> String {
    match progress.fraction {
        Some(f) => format!("{} {}%", progress.stage, (f * 100.0) as u32),
        None => progress.stage.clone(),
    }
}

impl Window {
    fn new(sandbox: Sandbox, starting: Receiver<News>) -> Window {
        Window {
            sandbox,
            starting: Some(starting),
            stats: None,
            shot: None,
            run_dir: None,
            title: String::new(),
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, paths: &DataPaths) {
        let ctx = ui.ctx().clone();
        self.poll(&ctx, paths);
        let title = self.sandbox.title();
        if title != self.title {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.clone()));
            self.title = title;
        }
        match self.sandbox.ui(ui) {
            Some(Out::Close) => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            Some(Out::StopAndClose { force }) => match &self.run_dir {
                Some(dir) => session::stop_then_close(dir.clone(), force, ctx),
                None => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            },
            Some(Out::Screenshot) => self.screenshot(&ctx),
            Some(Out::PickCopy { folder }) => {
                let paths = pick_to_copy(folder);
                self.sandbox.copy_in(paths, &ctx);
            }
            Some(Out::Fullscreen(on)) => {
                ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(on));
            }
            Some(Out::PickCopyOutFolder) => {
                if let Some(dir) = pick_copy_out_parent() {
                    self.sandbox.devtools.set_copy_out_parent(dir);
                }
            }
            None => {}
        }
    }

    fn poll(&mut self, ctx: &egui::Context, paths: &DataPaths) {
        while let Some(news) = self.starting.as_ref().and_then(|rx| rx.try_recv().ok()) {
            match news {
                News::Id(id) => {
                    let run_dir = paths.run().join(&id);
                    self.sandbox.id = Some(id);
                    // Connect to the VNC socket right away on a worker thread
                    // so the user can watch the guest boot without delay.
                    if self.sandbox.display.is_none() {
                        let sock = run_dir.join(DISPLAY_FILE);
                        self.sandbox.display = Some(Display::connect(&sock, ctx.clone()));
                    }
                    self.run_dir = Some(run_dir);
                }
                News::Running(status) => {
                    self.starting = None;
                    self.running(status, ctx, paths);
                }
                // `petri stop` came first: the window goes with the sandbox.
                News::Gone => {
                    self.starting = None;
                    self.sandbox.display = None;
                    self.sandbox.phase = Phase::Ended;
                }
                News::Failed(why) => {
                    self.starting = None;
                    self.sandbox.display = None;
                    self.sandbox.phase = Phase::Failed(why);
                }
            }
        }
        while let Some(reading) = self.stats.as_ref().and_then(|rx| rx.try_recv().ok()) {
            match reading {
                Reading::Usage(usage) => {
                    if self.sandbox.has_agent {
                        self.sandbox.usage = Some(usage);
                        self.sandbox.devtools.record_usage(usage);
                        // Guest numbers come from the agent, so it is there.
                        if self.sandbox.copier.is_none()
                            && let Some(dir) = self.run_dir.clone()
                        {
                            self.attach_agent_tools(&dir);
                        }
                    }
                }
                Reading::Gone => {
                    self.stats = None;
                    self.sandbox.phase = Phase::Ended;
                    self.sandbox.display = None;
                }
            }
        }
        if let Some(result) = self.shot.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.shot = None;
            self.sandbox.notice(match result {
                Ok(path) => format!("Saved {}", scrub(&path.display().to_string())),
                Err(why) => format!("The screenshot failed: {why}"),
            });
        }
    }

    fn running(&mut self, status: Status, ctx: &egui::Context, paths: &DataPaths) {
        let run_dir = paths.run().join(&status.id);
        if let Role::Owner { .. } = self.sandbox.role {
            self.sandbox.role = Role::Owner {
                keep: status.persist.is_some(),
            };
        }
        self.sandbox.system = status.os.to_string();
        self.sandbox.has_agent = petribox_core::images::has_agent(paths, status.os);
        self.sandbox.installing = status.os == petribox_core::spec::GuestOs::Custom
            && !paths
                .golden_disk(petribox_core::spec::GuestOs::Custom)
                .is_file();
        self.sandbox.id = Some(status.id.clone());
        self.sandbox.name = status.persist.clone();
        self.sandbox.network = status.network;
        self.sandbox.phase = Phase::Running;
        if self
            .sandbox
            .display
            .as_ref()
            .is_none_or(|d| d.ended().is_some())
        {
            match &status.display {
                Some(socket) => {
                    self.sandbox.display = Some(Display::connect(socket, ctx.clone()));
                }
                None => self.sandbox.phase = Phase::Failed("This sandbox has no screen.".into()),
            }
        }
        // Only a sandbox with the guest agent can take files or run tools. One
        // that is still starting gets them with its first guest numbers.
        if self.sandbox.has_agent && status.agent.is_some() {
            self.attach_agent_tools(&run_dir);
        }
        self.stats = Some(session::watch(run_dir.clone(), ctx.clone()));
        self.run_dir = Some(run_dir);
    }

    fn attach_agent_tools(&mut self, run_dir: &std::path::Path) {
        let dir = run_dir.to_path_buf();
        self.sandbox.copier = Some(copier_for(dir.clone()));
        self.sandbox.devtools.runner = Some(crate::devtools::runner_for(dir.clone()));
        self.sandbox.devtools.watcher = Some(crate::devtools::watcher_for(dir.clone()));
        self.sandbox.devtools.fetcher = Some(crate::devtools::fetcher_for(dir));
    }

    fn screenshot(&mut self, ctx: &egui::Context) {
        let (Some(dir), None) = (&self.run_dir, &self.shot) else {
            return;
        };
        let label = self.sandbox.name.as_deref().or(self.sandbox.id.as_deref());
        let name = screenshot_filename(&self.sandbox.system, label, std::time::SystemTime::now());
        if let Some(path) = save_dialog(&name) {
            self.shot = Some(session::screenshot(dir.clone(), path, ctx.clone()));
        }
    }
}

/// Default Windows-safe PNG filename with a UTC timestamp so repeated
/// screenshots never overwrite each other.
fn screenshot_filename(system: &str, label: Option<&str>, at: std::time::SystemTime) -> String {
    let stamp = petribox_core::images::utc_timestamp(at)
        .replace('T', " ")
        .replace(':', "-")
        .trim_end_matches('Z')
        .to_string();
    let title = title_of(system);
    match label {
        Some(tag) if !tag.is_empty() => format!("{title} ({tag}) {stamp}.png"),
        _ => format!("{title} {stamp}.png"),
    }
}

/// Copies files into the sandbox whose run folder is `run_dir`.
fn copier_for(run_dir: PathBuf) -> crate::copy::Copier {
    std::sync::Arc::new(move |paths, progress| {
        petribox_core::control::copy_in(&run_dir, paths, progress)
    })
}

/// Where to save a shared sandbox.
#[cfg(windows)]
fn share_dialog(name: &str) -> Option<PathBuf> {
    rfd::FileDialog::new()
        .set_title("Share the sandbox")
        .set_file_name(format!("{name}.{}", petribox_core::share::EXTENSION))
        .add_filter("Shared sandbox", &[petribox_core::share::EXTENSION])
        .save_file()
}

#[cfg(not(windows))]
fn share_dialog(_name: &str) -> Option<PathBuf> {
    None
}

/// A `.petribox` file to open.
#[cfg(windows)]
fn open_shared_dialog() -> Option<PathBuf> {
    rfd::FileDialog::new()
        .set_title("Open a shared sandbox")
        .add_filter("Shared sandbox", &[petribox_core::share::EXTENSION])
        .pick_file()
}

#[cfg(not(windows))]
fn open_shared_dialog() -> Option<PathBuf> {
    None
}

/// Where to save a screenshot, asked with Windows' own save dialog.
#[cfg(windows)]
fn save_dialog(name: &str) -> Option<PathBuf> {
    rfd::FileDialog::new()
        .set_title("Save the screenshot")
        .set_file_name(name)
        .add_filter("PNG picture", &["png"])
        .save_file()
}

#[cfg(not(windows))]
fn save_dialog(_name: &str) -> Option<PathBuf> {
    None
}

/// A `.toml` sandbox config file to start.
#[cfg(windows)]
fn open_config_dialog() -> Option<PathBuf> {
    rfd::FileDialog::new()
        .set_title("Open sandbox config")
        .add_filter("Sandbox config", &["toml"])
        .pick_file()
}

#[cfg(not(windows))]
fn open_config_dialog() -> Option<PathBuf> {
    None
}

/// Picks a `.iso` installer image for "Your own system".
#[cfg(windows)]
fn pick_iso_dialog() -> Option<PathBuf> {
    rfd::FileDialog::new()
        .set_title("Choose an installer ISO")
        .add_filter("ISO disc image", &["iso"])
        .pick_file()
}

#[cfg(not(windows))]
fn pick_iso_dialog() -> Option<PathBuf> {
    None
}

/// Parent folder where Copy out will create a brand-new export folder.
#[cfg(windows)]
fn pick_copy_out_parent() -> Option<PathBuf> {
    rfd::FileDialog::new()
        .set_title("Choose where to create the export folder")
        .pick_folder()
}

#[cfg(not(windows))]
fn pick_copy_out_parent() -> Option<PathBuf> {
    None
}

/// Files, or one folder, to copy in, asked with Windows' own open dialog.
#[cfg(windows)]
fn pick_to_copy(folder: bool) -> Vec<PathBuf> {
    let dialog = rfd::FileDialog::new().set_title("Copy into the sandbox");
    if folder {
        dialog.pick_folders().unwrap_or_default()
    } else {
        dialog.pick_files().unwrap_or_default()
    }
}

#[cfg(not(windows))]
fn pick_to_copy(_folder: bool) -> Vec<PathBuf> {
    Vec::new()
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        if let (Some(window), Some(paths)) = (&mut self.window, &self.paths) {
            window.ui(ui, paths);
            return;
        }
        let p = Palette::of(ui);
        egui::Panel::top("toolbar")
            .exact_size(theme::HEADER_HEIGHT)
            .frame(
                egui::Frame::NONE
                    .fill(p.surface)
                    .stroke(Stroke::new(1.0, p.border_subtle))
                    .inner_margin(Margin::symmetric(20, 6)),
            )
            .show(ui, |ui| {
                ui.horizontal_centered(|ui| {
                    if let Some(logo) = &self.logo {
                        ui.add(
                            egui::Image::new((logo.id(), egui::vec2(24.0, 24.0)))
                                .corner_radius(egui::CornerRadius::same(5)),
                        );
                    }
                    ui.label(RichText::new("Petribox").size(16.0).strong());
                    theme::pill(
                        ui,
                        concat!("v", env!("CARGO_PKG_VERSION")),
                        p.text_muted,
                        p.pill_bg,
                        None,
                    );
                    match &self.picker.host {
                        Host::Ready => {
                            theme::pill(ui, "Ready", p.accent, p.accent_bg, Some(p.accent));
                        }
                        Host::Checking => {
                            theme::pill(
                                ui,
                                "Checking PC...",
                                p.text_muted,
                                p.pill_bg,
                                Some(p.amber),
                            );
                        }
                        Host::NoQemu
                        | Host::HypervisorOff
                        | Host::RestartNeeded
                        | Host::Problem(_) => {
                            theme::pill(ui, "Setup needed", p.amber, p.amber_bg, Some(p.amber));
                        }
                    }
                    let running_count = self.picker.running.len();
                    if running_count > 0 {
                        theme::pill(
                            ui,
                            &format!("{running_count} running"),
                            p.accent,
                            p.accent_bg,
                            Some(p.accent),
                        );
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("Settings").clicked() {
                            self.picker.show_settings = true;
                        }
                    });
                });
            });
        // The first frame is drawn before anything goes to the network.
        if ctx.cumulative_frame_nr() > 0 {
            self.check_for_update(&ctx);
        }
        if let Some(problem) = &self.problem {
            egui::Frame::central_panel(ui.style()).show(ui, |ui| {
                ui.set_min_size(ui.available_size());
                ui.colored_label(p.danger, problem);
            });
            return;
        }
        if self.stopping_setup.is_some() {
            self.handle_close_during_setup(ui, &ctx, p);
            return;
        }
        if ui.input(|i| i.viewport().close_requested()) && self.job.is_some() {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            if matches!(&self.job, Some(j) if matches!(j.kind, JobKind::InstallCustom(_))) {
                self.picker.ask_close_install();
            } else {
                if let Some(job) = &self.job {
                    job.cancel();
                }
                self.stopping_setup = Some(Instant::now());
                self.handle_close_during_setup(ui, &ctx, p);
                return;
            }
        }
        self.poll_host_check();
        self.poll_job(&ctx);
        if matches!(self.mode, Mode::Picker) {
            self.poll_running(&ctx);
        }
        let action = egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(p.canvas))
            .show(ui, |ui| self.picker.ui(ui, &mut self.settings))
            .inner;
        if let Some(action) = action {
            self.act(action, &ctx);
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        if self.window.is_some() {
            // A sandbox window changes no settings.
            return;
        }
        if let Some(mut job) = self.job.take() {
            job.cancel_and_wait(STOP_SETUP_WAIT);
        }
        self.settings.last_system = Some(self.picker.selected_key().to_string());
        // A settings file that cannot be written loses this run's choices only.
        self.save_settings();
        if self.restart {
            // Nothing else can be shown now; a failed start leaves the old
            // way, opening Petribox by hand.
            let _ = crate::update::restart();
        }
    }
}

impl App {
    fn handle_close_during_setup(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, p: Palette) {
        let Some(since) = self.stopping_setup else {
            return;
        };
        let done = self.job.as_mut().is_none_or(|job| {
            job.poll();
            job.is_finished()
        });
        if done || since.elapsed() >= STOP_SETUP_WAIT {
            if let Some(mut job) = self.job.take() {
                job.join_finished();
            }
            self.stopping_setup = None;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(p.canvas))
            .show(ui, |ui| {
                let _ = self.picker.ui(ui, &mut self.settings);
            });
        egui::Modal::new(egui::Id::unique("stopping setup")).show(ctx, |ui| {
            ui.set_max_width(360.0);
            ui.label(RichText::new("Stopping setup...").strong().size(15.5));
            ui.add_space(6.0);
            ui.label(
                RichText::new(
                    "Cleaning up temporary files so nothing is left behind before closing.",
                )
                .color(p.text_muted),
            );
        });
        ctx.request_repaint_after(Duration::from_millis(100));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::sandbox::Usage;
    use std::sync::mpsc::channel;

    /// A window opened while the sandbox starts has no agent to ask yet; the
    /// first guest numbers come from the agent, so Copy in turns on then.
    #[test]
    fn a_window_that_came_early_gets_copy_in_once_the_agent_answers() {
        let d = tempfile::tempdir().unwrap();
        let home = d.path().display().to_string();
        let paths = DataPaths::resolve(&|k| (k == "PETRIBOX_HOME").then(|| home.clone())).unwrap();
        let (_news, starting) = channel();
        let sandbox = Sandbox::new("ubuntu", Role::Viewer, NetworkMode::Internet);
        let mut window = Window::new(sandbox, starting);
        window.run_dir = Some(paths.run().join("ab12cd34"));
        let (tx, readings) = channel();
        window.stats = Some(readings);
        let ctx = egui::Context::default();
        window.poll(&ctx, &paths);
        assert!(window.sandbox.copier.is_none());
        tx.send(Reading::Usage(Usage {
            cpu_percent: 1,
            mem_used_mb: 600,
            mem_total_mb: 4096,
            disk_free_tenths_gb: Some(120),
        }))
        .unwrap();
        window.poll(&ctx, &paths);
        assert!(window.sandbox.copier.is_some());
    }

    #[test]
    fn screenshot_filenames_include_label_and_windows_safe_timestamp() {
        let at = std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let named = screenshot_filename("ubuntu", Some("dev-box"), at);
        assert_eq!(named, "Ubuntu 26.04 (dev-box) 2023-11-14 22-13-20.png");
        assert!(!named.contains(':'));
        assert_eq!(
            screenshot_filename("ubuntu", None, at),
            "Ubuntu 26.04 2023-11-14 22-13-20.png"
        );
    }
}
