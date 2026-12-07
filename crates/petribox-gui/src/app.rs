//! The app's window: the picker, the setup jobs it starts, and starting
//! sandboxes; or, started as `run` or `view`, one sandbox's window.

use crate::display::Display;
use crate::mode::Mode;
use crate::picker::{Action, Host, Picker};
use crate::sandbox::{Out, Phase, Role, Sandbox};
use crate::session::{self, News, Reading};
use crate::settings::Settings;
use crate::setup::{Job, JobKind, Outcome, Progress};
use crate::systems::{CardState, catalog, issue_url};
use crate::theme;
use eframe::egui;
use petribox_core::control::{Status, running};
use petribox_core::images::list_images;
use petribox_core::paths::DataPaths;
use petribox_core::spec::NetworkMode;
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
    /// Started as `run` or `view`: the sandbox this window shows.
    window: Option<Window>,
    /// The update check started (after the first frame, never before).
    update_asked: bool,
    update: Option<Receiver<Option<crate::update::Release>>>,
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
            window: None,
            update_asked: false,
            update: None,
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
                let sandbox = Sandbox::new(&args.target, Role::Owner { keep: false }, network);
                let starting = session::start(args, paths, ctx.clone());
                app.window = Some(Window::new(sandbox, starting));
            }
            (Mode::View { id }, Some(paths)) if app.problem.is_none() => {
                let mut sandbox = Sandbox::new("", Role::Viewer, NetworkMode::Internet);
                sandbox.id = Some(id.clone());
                let found = session::find(id, paths, ctx.clone());
                app.window = Some(Window::new(sandbox, found));
            }
            _ => app.check_host(ctx),
        }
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

    /// Opens a project page in the browser, through Windows' own "open".
    fn open_page(&mut self, url: &str) {
        if let Err(e) = petribox_core::os::open_web_page(url) {
            self.picker.notice = Some(format!("The page could not open: {e}"));
        }
    }

    /// Asks GitHub for a newer release once the window is up, at most once a
    /// day, and only when the settings allow it.
    fn check_for_update(&mut self, ctx: &egui::Context) {
        if self.update_asked {
            if let Some(rx) = &self.update
                && let Ok(found) = rx.try_recv()
            {
                self.update = None;
                self.picker.update = found;
            }
            return;
        }
        self.update_asked = true;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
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
                let line = session::run_command(&key, self.settings.per_system.get(&key));
                self.settings.last_system = Some(key);
                // Each sandbox gets a window and a process of its own; the
                // picker stays open.
                self.picker.notice = session::open_window(&line)
                    .err()
                    .map(|e| format!("The sandbox window could not open: {e}"));
            }
            Action::OpenWindow(id) => {
                self.picker.notice = session::open_window(&session::view_command(&id))
                    .err()
                    .map(|e| format!("The sandbox window could not open: {e}"));
            }
            Action::OpenIssue(issue) => self.open_page(&issue_url(issue)),
            Action::OpenRelease(url) => self.open_page(&url),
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
            Some(Out::Screenshot) => self.screenshot(),
            Some(Out::PickCopy { folder }) => {
                let paths = pick_to_copy(folder);
                self.sandbox.copy_in(paths, &ctx);
            }
            None => {}
        }
    }

    fn poll(&mut self, ctx: &egui::Context, paths: &DataPaths) {
        while let Some(news) = self.starting.as_ref().and_then(|rx| rx.try_recv().ok()) {
            match news {
                News::Id(id) => self.sandbox.id = Some(id),
                News::Running(status) => {
                    self.starting = None;
                    self.running(status, ctx, paths);
                }
                News::Failed(why) => {
                    self.starting = None;
                    self.sandbox.phase = Phase::Failed(why);
                }
            }
        }
        while let Some(reading) = self.stats.as_ref().and_then(|rx| rx.try_recv().ok()) {
            match reading {
                Reading::Usage(usage) => {
                    self.sandbox.usage = Some(usage);
                    // Guest numbers come from the agent, so it is there.
                    if self.sandbox.copier.is_none()
                        && let Some(dir) = &self.run_dir
                    {
                        self.sandbox.copier = Some(copier_for(dir.clone()));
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
                Ok(path) => format!(
                    "Saved {}",
                    petribox_core::paths::scrub(&path.display().to_string())
                ),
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
        self.sandbox.id = Some(status.id.clone());
        self.sandbox.network = status.network;
        self.sandbox.phase = Phase::Running;
        match &status.display {
            Some(socket) => match Display::connect(socket, ctx.clone()) {
                Ok(display) => self.sandbox.display = Some(display),
                Err(e) => {
                    self.sandbox.phase =
                        Phase::Failed(format!("The screen could not be opened: {e}"))
                }
            },
            None => self.sandbox.phase = Phase::Failed("This sandbox has no screen.".into()),
        }
        // Only a sandbox with the guest agent can take files. One that is
        // still starting gets Copy in with its first guest numbers.
        if status.agent.is_some() {
            self.sandbox.copier = Some(copier_for(run_dir.clone()));
        }
        self.stats = Some(session::watch(run_dir.clone(), ctx.clone()));
        self.run_dir = Some(run_dir);
    }

    fn screenshot(&mut self) {
        let (Some(dir), None) = (&self.run_dir, &self.shot) else {
            return;
        };
        let name = format!(
            "{} screenshot.png",
            crate::systems::title_of(&self.sandbox.system)
        );
        if let Some(path) = save_dialog(&name) {
            self.shot = Some(session::screenshot(dir.clone(), path));
        }
    }
}

/// Copies files into the sandbox whose run folder is `run_dir`.
fn copier_for(run_dir: PathBuf) -> crate::copy::Copier {
    std::sync::Arc::new(move |paths, progress| {
        petribox_core::control::copy_in(&run_dir, paths, progress)
    })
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
        egui::Panel::top("toolbar")
            .exact_size(theme::TOOLBAR_HEIGHT)
            .show(ui, |ui| {
                ui.horizontal_centered(|ui| ui.strong("Petribox"));
            });
        // The first frame is drawn before anything goes to the network.
        if ctx.cumulative_frame_nr() > 0 {
            self.check_for_update(&ctx);
        }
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
        if self.window.is_some() {
            // A sandbox window changes no settings.
            return;
        }
        if let Some(job) = &self.job {
            job.cancel();
        }
        self.settings.last_system = Some(self.picker.selected_key().to_string());
        // A settings file that cannot be written loses this run's choices only.
        let _ = self.settings.save(&self.settings_path);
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
        }))
        .unwrap();
        window.poll(&ctx, &paths);
        assert!(window.sandbox.copier.is_some());
    }
}
