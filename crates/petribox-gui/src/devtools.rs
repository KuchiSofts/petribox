//! Step-3 sandbox developer tools: live guest command runner (`Run`),
//! real-time system & per-process sparkline monitor (`Monitor`), and safe
//! host-verified copy-out (`Copy out`).
//!
//! All long work runs on dedicated worker threads and wakes the UI only on new
//! events, keeping idle CPU at 0%. Every string from the guest passes through
//! `petribox_core::text::for_terminal` before reaching the UI.

use crate::sandbox::Usage;
use crate::theme::{self, Palette};
use eframe::egui::{self, Color32, CornerRadius, Margin, RichText, Stroke};
use petribox_core::engine::{
    COPY_OUT_MAX, CopyOutRequest, Landed, RUN_MAX_OUTPUT, RunEvent, RunReport, RunRequest,
};
use petribox_core::paths::{fits_windows, scrub};
use petribox_core::text::for_terminal;
use petribox_core::{Error, Result};
use petribox_proto::ProcSample;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::{Duration, Instant};

/// Maximum samples retained for each live sparkline chart.
const HISTORY_LEN: usize = 60;
/// Maximum retained UI text bytes for command output, so memory stays bounded.
const MAX_UI_OUTPUT: usize = 256 * 1024;
/// Maximum retained UI lines so rapid 1-byte chunks cannot freeze rendering.
const MAX_UI_LINES: usize = 2_000;
/// Maximum bytes held in a single rendered output line.
const MAX_LINE_BYTES: usize = 4096;
/// Maximum command history entries.
const MAX_CMD_HISTORY: usize = 30;
/// How often a watched guest PID is sampled.
const WATCH_EVERY: Duration = Duration::from_secs(1);

pub type Runner = Arc<
    dyn Fn(&RunRequest, &mut dyn FnMut(RunEvent<'_>) -> bool) -> Result<RunReport> + Send + Sync,
>;
pub type Watcher = Arc<dyn Fn(u32) -> Result<ProcSample> + Send + Sync>;
pub type Fetcher =
    Arc<dyn Fn(&CopyOutRequest, &mut dyn FnMut(u64) -> bool) -> Result<Landed> + Send + Sync>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tab {
    Run,
    Monitor,
    CopyOut,
}

/// Actions the DevTools drawer asks the host window to perform.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DevOut {
    PickCopyOutFolder,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CwdChoice {
    Home,
    Desktop,
}

impl CwdChoice {
    fn as_opt(self) -> Option<String> {
        match self {
            CwdChoice::Home => None,
            CwdChoice::Desktop => Some("Desktop".into()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct OutputLine {
    err: bool,
    text: String,
    ended: bool,
}

enum RunMsg {
    Started(u32),
    Out { err: bool, text: String },
    Done(std::result::Result<RunReport, String>),
}

struct RunJob {
    rx: Receiver<RunMsg>,
    cancel: Arc<AtomicBool>,
    pid: Option<u32>,
    started: Instant,
}

impl Drop for RunJob {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::SeqCst);
    }
}

enum WatchMsg {
    Sample(ProcSample),
    Error(String),
}

struct WatchJob {
    pid: u32,
    rx: Receiver<WatchMsg>,
    stop: Arc<AtomicBool>,
    alive: bool,
    cpu: VecDeque<f32>,
    rss_mb: VecDeque<f32>,
    peak_rss_mb: f32,
    last_error: Option<String>,
}

impl Drop for WatchJob {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

enum FetchMsg {
    Progress(u64),
    Done(std::result::Result<Landed, String>),
}

struct FetchJob {
    rx: Receiver<FetchMsg>,
    cancel: Arc<AtomicBool>,
    bytes: u64,
    dest_display: String,
}

impl Drop for FetchJob {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::SeqCst);
    }
}

pub struct DevTools {
    pub open: bool,
    pub tab: Tab,
    pub runner: Option<Runner>,
    pub watcher: Option<Watcher>,
    pub fetcher: Option<Fetcher>,

    // Run tab
    command: String,
    cwd: CwdChoice,
    timeout_s: u32,
    history: Vec<String>,
    history_pos: Option<usize>,
    output: VecDeque<OutputLine>,
    output_bytes: usize,
    output_truncated: bool,
    run_job: Option<RunJob>,
    last_report: Option<std::result::Result<RunReport, String>>,
    last_pid: Option<u32>,

    // Monitor tab
    sys_cpu: VecDeque<f32>,
    sys_ram: VecDeque<f32>,
    sys_ram_total: u64,
    pid_input: String,
    watch_job: Option<WatchJob>,

    // Copy out tab
    guest_path: String,
    parent_dir: Option<PathBuf>,
    folder_name: String,
    max_bytes: u64,
    fetch_job: Option<FetchJob>,
    fetch_result: Option<std::result::Result<(Landed, String), String>>,
}

impl Default for DevTools {
    fn default() -> Self {
        Self::new()
    }
}

impl DevTools {
    pub fn new() -> DevTools {
        DevTools {
            open: false,
            tab: Tab::Run,
            runner: None,
            watcher: None,
            fetcher: None,
            command: String::new(),
            cwd: CwdChoice::Desktop,
            timeout_s: 120,
            history: Vec::new(),
            history_pos: None,
            output: VecDeque::new(),
            output_bytes: 0,
            output_truncated: false,
            run_job: None,
            last_report: None,
            last_pid: None,
            sys_cpu: VecDeque::with_capacity(HISTORY_LEN),
            sys_ram: VecDeque::with_capacity(HISTORY_LEN),
            sys_ram_total: 0,
            pid_input: String::new(),
            watch_job: None,
            guest_path: String::new(),
            parent_dir: None,
            folder_name: String::new(),
            max_bytes: COPY_OUT_MAX,
            fetch_job: None,
            fetch_result: None,
        }
    }

    /// True if the guest agent supports Step-3 tools (wired once the agent answers).
    pub fn available(&self) -> bool {
        self.runner.is_some()
    }

    /// Opens the drawer directly to `tab`.
    pub fn open_tab(&mut self, tab: Tab) {
        self.open = true;
        self.tab = tab;
    }

    /// Sets the chosen parent directory for Copy out (from Windows' folder dialog).
    pub fn set_copy_out_parent(&mut self, dir: PathBuf) {
        self.parent_dir = Some(dir);
    }

    /// Records a guest-wide CPU/RAM sample for the Monitor sparklines.
    pub fn record_usage(&mut self, usage: Usage) {
        push_capped(&mut self.sys_cpu, usage.cpu_percent as f32);
        push_capped(&mut self.sys_ram, usage.mem_used_mb as f32);
        if usage.mem_total_mb > 0 {
            self.sys_ram_total = usage.mem_total_mb;
        }
    }

    /// Drains background channels from running exec, watch, or copy-out jobs.
    pub fn poll(&mut self) {
        if let Some(job) = &mut self.run_job {
            let mut finished = None;
            loop {
                match job.rx.try_recv() {
                    Ok(RunMsg::Started(pid)) => {
                        job.pid = Some(pid);
                        self.last_pid = Some(pid);
                    }
                    Ok(RunMsg::Out { err, text }) => {
                        append_output(
                            &mut self.output,
                            &mut self.output_bytes,
                            &mut self.output_truncated,
                            err,
                            &text,
                        );
                    }
                    Ok(RunMsg::Done(res)) => {
                        finished = Some(res);
                        break;
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        finished = Some(Err("Command runner stopped unexpectedly.".into()));
                        break;
                    }
                }
            }
            if let Some(res) = finished {
                if let Ok(ref rep) = res {
                    self.last_pid = Some(rep.pid);
                }
                self.last_report = Some(res);
                self.run_job = None;
            }
        }
        if let Some(job) = &mut self.watch_job {
            loop {
                match job.rx.try_recv() {
                    Ok(WatchMsg::Sample(sample)) => {
                        job.alive = sample.alive;
                        job.last_error = None;
                        push_capped(&mut job.cpu, sample.cpu_percent.clamp(0.0, 1600.0));
                        let rss = sample.rss_kb as f32 / 1024.0;
                        if rss > job.peak_rss_mb {
                            job.peak_rss_mb = rss;
                        }
                        push_capped(&mut job.rss_mb, rss);
                    }
                    Ok(WatchMsg::Error(why)) => {
                        job.alive = false;
                        job.last_error = Some(why);
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        if job.alive {
                            job.alive = false;
                            if job.last_error.is_none() {
                                job.last_error = Some("Process monitor stopped.".into());
                            }
                        }
                        break;
                    }
                }
            }
        }
        if let Some(job) = &mut self.fetch_job {
            let mut finished = None;
            loop {
                match job.rx.try_recv() {
                    Ok(FetchMsg::Progress(bytes)) => job.bytes = bytes,
                    Ok(FetchMsg::Done(res)) => {
                        finished = Some(res);
                        break;
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        finished = Some(Err("Copy out stopped unexpectedly.".into()));
                        break;
                    }
                }
            }
            if let Some(res) = finished {
                let dest = job.dest_display.clone();
                self.fetch_result = Some(res.map(|landed| (landed, dest)));
                self.fetch_job = None;
            }
        }
    }

    /// Draws the bottom DevTools drawer when open.
    pub fn ui(&mut self, ui: &mut egui::Ui, p: Palette, running: bool) -> Option<DevOut> {
        let mut out = None;
        let ctx = ui.ctx().clone();
        egui::Panel::bottom("sandbox devtools")
            .resizable(true)
            .default_size(240.0)
            .min_size(170.0)
            .max_size(460.0)
            .frame(
                egui::Frame::NONE
                    .fill(p.surface)
                    .stroke(Stroke::new(1.0, p.border))
                    .inner_margin(Margin::symmetric(12, 8)),
            )
            .show(ui, |ui| {
                // Header tab bar
                ui.horizontal(|ui| {
                    for (tab, label) in [
                        (Tab::Run, "Run"),
                        (Tab::Monitor, "Monitor"),
                        (Tab::CopyOut, "Copy out"),
                    ] {
                        if ui.selectable_label(self.tab == tab, label).clicked() {
                            self.tab = tab;
                        }
                    }
                    if self.run_job.is_some() {
                        theme::pill(ui, "Running...", p.accent, p.accent_bg, Some(p.accent));
                    }
                    if let Some(job) = &self.watch_job {
                        let text = if job.alive {
                            format!("Watching PID {}", job.pid)
                        } else {
                            format!("PID {} exited", job.pid)
                        };
                        let (fg, bg, dot) = if job.alive {
                            (p.accent, p.accent_bg, Some(p.accent))
                        } else {
                            (p.text_muted, p.pill_bg, None)
                        };
                        theme::pill(ui, &text, fg, bg, dot);
                    }
                    if let Some(job) = &self.fetch_job {
                        theme::pill(
                            ui,
                            &format!("Copying out ({})", format_bytes(job.bytes)),
                            p.accent,
                            p.accent_bg,
                            Some(p.accent),
                        );
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.small_button("Close").clicked() {
                            self.open = false;
                        }
                    });
                });
                ui.add_space(4.0);
                ui.separator();
                ui.add_space(6.0);

                match self.tab {
                    Tab::Run => self.run_ui(ui, &ctx, p, running),
                    Tab::Monitor => self.monitor_ui(ui, &ctx, p, running),
                    Tab::CopyOut => out = self.copy_out_ui(ui, &ctx, p, running),
                }
            });
        out
    }

    fn run_ui(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, p: Palette, running: bool) {
        let can_run = running && self.runner.is_some() && self.run_job.is_none();

        // Command input row
        let mut submit = false;
        ui.horizontal(|ui| {
            let input_width = (ui.available_width() - 390.0).max(140.0);
            let edit = ui.add(
                egui::TextEdit::singleline(&mut self.command)
                    .hint_text("Command in guest, e.g. ls -la or uname -a")
                    .desired_width(input_width),
            );
            if edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) && can_run {
                submit = true;
            }
            if edit.has_focus() {
                if ui.input(|i| i.key_pressed(egui::Key::ArrowUp)) && !self.history.is_empty() {
                    let next = match self.history_pos {
                        None => self.history.len() - 1,
                        Some(idx) => idx.saturating_sub(1),
                    };
                    self.history_pos = Some(next);
                    self.command = self.history[next].clone();
                } else if ui.input(|i| i.key_pressed(egui::Key::ArrowDown))
                    && let Some(idx) = self.history_pos
                {
                    if idx + 1 < self.history.len() {
                        self.history_pos = Some(idx + 1);
                        self.command = self.history[idx + 1].clone();
                    } else {
                        self.history_pos = None;
                        self.command.clear();
                    }
                }
            }
            egui::ComboBox::from_label("Folder")
                .width(76.0)
                .selected_text(match self.cwd {
                    CwdChoice::Home => "Home",
                    CwdChoice::Desktop => "Desktop",
                })
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut self.cwd, CwdChoice::Desktop, "Desktop");
                    ui.selectable_value(&mut self.cwd, CwdChoice::Home, "Home");
                });
            egui::ComboBox::from_label("Timeout")
                .width(56.0)
                .selected_text(format!("{}s", self.timeout_s))
                .show_ui(ui, |ui| {
                    for (secs, label) in [(30, "30 s"), (120, "2 min"), (600, "10 min")] {
                        ui.selectable_value(&mut self.timeout_s, secs, label);
                    }
                });
            if let Some(job) = &self.run_job {
                if ui.add(theme::danger_button("Stop", p)).clicked() {
                    job.cancel.store(true, Ordering::SeqCst);
                }
            } else if ui
                .add_enabled(
                    can_run && !self.command.trim().is_empty(),
                    theme::primary_button("Run", egui::vec2(56.0, 24.0), p),
                )
                .clicked()
            {
                submit = true;
            }
        });

        // Quick-command chips + status bar
        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("Quick:").size(11.5).color(p.text_muted));
            for cmd in ["uname -a", "ps aux", "free -m", "df -h", "ls -la"] {
                if ui
                    .add_enabled(can_run, egui::Button::new(cmd).small())
                    .clicked()
                {
                    self.command = cmd.into();
                    submit = true;
                }
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if !self.output.is_empty() {
                    if ui.small_button("Clear").clicked() {
                        self.output.clear();
                        self.output_bytes = 0;
                        self.output_truncated = false;
                        self.last_report = None;
                    }
                    if ui.small_button("Copy output").clicked() {
                        let mut all = String::with_capacity(self.output_bytes);
                        for line in &self.output {
                            all.push_str(&line.text);
                            if line.ended {
                                all.push('\n');
                            }
                        }
                        ctx.copy_text(all);
                    }
                }
                if let Some(pid) = self.run_job.as_ref().and_then(|j| j.pid).or(self.last_pid)
                    && self.watcher.is_some()
                    && ui.small_button(format!("Watch PID {pid}")).clicked()
                {
                    self.start_watch(pid, ctx);
                    self.tab = Tab::Monitor;
                }
                self.run_status_pill(ui, p);
            });
        });

        if submit {
            self.start_run(ctx);
        }

        ui.add_space(4.0);
        egui::Frame::NONE
            .fill(p.surface_alt)
            .stroke(Stroke::new(1.0, p.border_subtle))
            .corner_radius(CornerRadius::same(6))
            .inner_margin(Margin::same(8))
            .show(ui, |ui| {
                if self.output_truncated {
                    ui.label(
                        RichText::new("(earlier output trimmed to stay within memory budget)")
                            .size(11.0)
                            .color(p.text_muted),
                    );
                }
                if self.output.is_empty() {
                    let msg = if self.run_job.is_some() {
                        "Waiting for output..."
                    } else {
                        "Run any program inside the sandbox. Output is sanitized before display."
                    };
                    ui.label(RichText::new(msg).size(12.0).color(p.text_muted));
                } else {
                    let row_height = ui.text_style_height(&egui::TextStyle::Monospace).max(16.0);
                    egui::ScrollArea::vertical()
                        .auto_shrink([false, false])
                        .stick_to_bottom(true)
                        .show_rows(ui, row_height, self.output.len(), |ui, row_range| {
                            for idx in row_range {
                                if let Some(line) = self.output.get(idx) {
                                    let color = if line.err { p.danger } else { p.text };
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(&line.text)
                                                .monospace()
                                                .size(12.0)
                                                .color(color),
                                        )
                                        .truncate(),
                                    );
                                }
                            }
                        });
                }
            });
    }

    fn run_status_pill(&self, ui: &mut egui::Ui, p: Palette) {
        if let Some(job) = &self.run_job {
            let secs = job.started.elapsed().as_secs();
            let text = match job.pid {
                Some(pid) => format!("PID {pid} · {secs} s"),
                None => format!("Starting · {secs} s"),
            };
            theme::pill(ui, &text, p.accent, p.accent_bg, Some(p.accent));
            return;
        }
        match &self.last_report {
            Some(Ok(rep)) if rep.timed_out => {
                theme::pill(ui, "Timed out", p.amber, p.amber_bg, Some(p.amber));
            }
            Some(Ok(rep)) if rep.output_cut => {
                theme::pill(ui, "Output cut", p.amber, p.amber_bg, Some(p.amber));
            }
            Some(Ok(rep)) if rep.code == Some(0) => {
                theme::pill(ui, "Exit 0", p.accent, p.accent_bg, Some(p.accent));
            }
            Some(Ok(rep)) => {
                let text = match (rep.code, rep.signal) {
                    (Some(c), _) => format!("Exit {c}"),
                    (_, Some(s)) => format!("Signal {s}"),
                    _ => "Ended".into(),
                };
                theme::pill(ui, &text, p.danger, p.danger_bg, Some(p.danger));
            }
            Some(Err(why)) => {
                theme::pill(ui, why, p.danger, p.danger_bg, Some(p.danger));
            }
            None => {}
        }
    }

    fn start_run(&mut self, ctx: &egui::Context) {
        let Some(runner) = self.runner.clone() else {
            return;
        };
        let line = self.command.trim().to_string();
        if line.is_empty() {
            return;
        }
        let argv = match parse_command(&line) {
            Ok(argv) => argv,
            Err(why) => {
                self.last_report = Some(Err(why));
                return;
            }
        };
        if self.history.last() != Some(&line) {
            self.history.push(line);
            if self.history.len() > MAX_CMD_HISTORY {
                self.history.remove(0);
            }
        }
        self.history_pos = None;
        self.output.clear();
        self.output_bytes = 0;
        self.output_truncated = false;
        self.last_report = None;

        let req = RunRequest {
            argv,
            cwd: self.cwd.as_opt(),
            timeout_s: self.timeout_s,
            max_output: RUN_MAX_OUTPUT,
        };
        let (tx, rx) = channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = cancel.clone();
        let repaint = ctx.clone();
        let _ = std::thread::Builder::new()
            .name("petribox-exec".into())
            .spawn(move || {
                let mut on = |event: RunEvent<'_>| -> bool {
                    if flag.load(Ordering::SeqCst) {
                        return false;
                    }
                    match event {
                        RunEvent::Started { pid } => {
                            let _ = tx.send(RunMsg::Started(pid));
                            repaint.request_repaint();
                        }
                        RunEvent::Output { err, text } => {
                            let clean = for_terminal(text);
                            if !clean.is_empty() {
                                let _ = tx.send(RunMsg::Out { err, text: clean });
                                repaint.request_repaint();
                            }
                        }
                        RunEvent::Tick => {}
                    }
                    !flag.load(Ordering::SeqCst)
                };
                let result = runner(&req, &mut on).map_err(|e| match e {
                    Error::Cancelled => "Cancelled".to_string(),
                    other => for_terminal(&scrub(&other.to_string())),
                });
                let _ = tx.send(RunMsg::Done(result));
                repaint.request_repaint();
            });
        self.run_job = Some(RunJob {
            rx,
            cancel,
            pid: None,
            started: Instant::now(),
        });
    }

    fn monitor_ui(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, p: Palette, running: bool) {
        ui.horizontal(|ui| {
            ui.label(RichText::new("Watch guest PID:").color(p.text_muted));
            let edit = ui.add(
                egui::TextEdit::singleline(&mut self.pid_input)
                    .hint_text("e.g. 1234")
                    .desired_width(88.0),
            );
            let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            let parsed = self.pid_input.trim().parse::<u32>().ok().filter(|&n| n > 0);
            let can_watch = running && self.watcher.is_some();
            if (ui
                .add_enabled(can_watch && parsed.is_some(), egui::Button::new("Watch"))
                .clicked()
                || (enter && can_watch))
                && let Some(pid) = parsed
            {
                self.start_watch(pid, ctx);
            }
            if self.watch_job.is_some() && ui.button("Stop watching").clicked() {
                self.watch_job = None;
            }
            if let Some(pid) = self.last_pid
                && self.watch_job.as_ref().is_none_or(|j| j.pid != pid)
                && ui
                    .add_enabled(
                        can_watch,
                        egui::Button::new(format!("Last run ({pid})")).small(),
                    )
                    .clicked()
            {
                self.start_watch(pid, ctx);
            }
        });
        ui.add_space(6.0);

        // Two-column live sparkline cards: Sandbox overall + Watched process.
        ui.columns(2, |cols| {
            // Left: Sandbox overall CPU & RAM
            let cpu_now = self.sys_cpu.back().copied().unwrap_or(0.0);
            let ram_now = self.sys_ram.back().copied().unwrap_or(0.0);
            let ram_max = (self.sys_ram_total as f32).max(ram_now).max(512.0);
            sparkline_card(
                &mut cols[0],
                "Sandbox CPU & RAM",
                &format!("CPU {cpu_now:.0}%   RAM {ram_now:.0} MB"),
                &self.sys_cpu,
                100.0,
                &self.sys_ram,
                ram_max,
                p,
            );

            // Right: Watched process CPU & RSS
            if let Some(job) = &self.watch_job {
                let p_cpu = job.cpu.back().copied().unwrap_or(0.0);
                let p_rss = job.rss_mb.back().copied().unwrap_or(0.0);
                let subtitle = if let Some(err) = &job.last_error {
                    err.clone()
                } else {
                    format!(
                        "PID {}  ·  CPU {p_cpu:.1}%  ·  RSS {p_rss:.1} MB (peak {:.1} MB)",
                        job.pid, job.peak_rss_mb
                    )
                };
                let max_cpu = job
                    .cpu
                    .iter()
                    .copied()
                    .fold(100.0f32, f32::max);
                let max_rss = job.peak_rss_mb.max(64.0);
                sparkline_card(
                    &mut cols[1],
                    "Watched process",
                    &subtitle,
                    &job.cpu,
                    max_cpu,
                    &job.rss_mb,
                    max_rss,
                    p,
                );
            } else {
                egui::Frame::NONE
                    .fill(p.surface_alt)
                    .stroke(Stroke::new(1.0, p.border_subtle))
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(Margin::same(10))
                    .show(&mut cols[1], |ui| {
                        ui.set_min_height(106.0);
                        ui.label(RichText::new("Watched process").strong().size(13.0));
                        ui.add_space(6.0);
                        ui.label(
                            RichText::new(
                                "Enter a guest PID above (or run a command and click Watch PID) to chart its CPU and memory over time.",
                            )
                            .size(12.0)
                            .color(p.text_muted),
                        );
                    });
            }
        });
    }

    fn start_watch(&mut self, pid: u32, ctx: &egui::Context) {
        let Some(watcher) = self.watcher.clone() else {
            return;
        };
        self.pid_input = pid.to_string();
        let (tx, rx) = channel();
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let repaint = ctx.clone();
        let _ = std::thread::Builder::new()
            .name("petribox-watch".into())
            .spawn(move || {
                while !flag.load(Ordering::SeqCst) {
                    let alive = match watcher(pid) {
                        Ok(sample) => {
                            let alive = sample.alive;
                            if tx.send(WatchMsg::Sample(sample)).is_err() {
                                return;
                            }
                            repaint.request_repaint();
                            alive
                        }
                        Err(e) => {
                            let _ = tx.send(WatchMsg::Error(for_terminal(&scrub(&e.to_string()))));
                            repaint.request_repaint();
                            false
                        }
                    };
                    if !alive {
                        return;
                    }
                    // Sleep in short slices so stop cancels promptly.
                    let deadline = Instant::now() + WATCH_EVERY;
                    while Instant::now() < deadline && !flag.load(Ordering::SeqCst) {
                        std::thread::sleep(Duration::from_millis(50));
                    }
                }
            });
        self.watch_job = Some(WatchJob {
            pid,
            rx,
            stop,
            alive: true,
            cpu: VecDeque::with_capacity(HISTORY_LEN),
            rss_mb: VecDeque::with_capacity(HISTORY_LEN),
            peak_rss_mb: 0.0,
            last_error: None,
        });
    }

    fn copy_out_ui(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        p: Palette,
        running: bool,
    ) -> Option<DevOut> {
        let mut out = None;
        let busy = self.fetch_job.is_some();

        egui::Grid::new("copy_out_grid")
            .num_columns(2)
            .spacing([12.0, 6.0])
            .show(ui, |ui| {
                ui.label(RichText::new("Guest path").color(p.text_muted));
                ui.horizontal(|ui| {
                    ui.add_enabled(
                        !busy,
                        egui::TextEdit::singleline(&mut self.guest_path)
                            .hint_text("Relative to guest home, e.g. Desktop/report.txt")
                            .desired_width(280.0),
                    );
                    egui::ComboBox::from_label("Max size")
                        .width(72.0)
                        .selected_text(format_bytes(self.max_bytes))
                        .show_ui(ui, |ui| {
                            for (bytes, label) in [
                                (100 * 1024 * 1024, "100 MB"),
                                (500 * 1024 * 1024, "500 MB"),
                                (1024 * 1024 * 1024, "1 GB"),
                                (4 * 1024 * 1024 * 1024, "4 GB"),
                            ] {
                                ui.selectable_value(&mut self.max_bytes, bytes, label);
                            }
                        });
                });
                ui.end_row();

                ui.label(RichText::new("Destination").color(p.text_muted));
                ui.horizontal(|ui| {
                    let parent_text = match &self.parent_dir {
                        Some(dir) => scrub(&dir.display().to_string()),
                        None => "Choose a parent folder...".into(),
                    };
                    ui.label(RichText::new(parent_text).monospace().size(11.5));
                    if ui
                        .add_enabled(!busy, egui::Button::new("Browse..."))
                        .clicked()
                    {
                        out = Some(DevOut::PickCopyOutFolder);
                    }
                    ui.label(RichText::new("New folder:").color(p.text_muted));
                    ui.add_enabled(
                        !busy,
                        egui::TextEdit::singleline(&mut self.folder_name)
                            .hint_text("e.g. sandbox-export")
                            .desired_width(150.0),
                    );
                });
                ui.end_row();
            });

        ui.add_space(6.0);
        ui.horizontal(|ui| {
            let ready = running
                && self.fetcher.is_some()
                && !busy
                && !normalize_guest_path(&self.guest_path).is_empty()
                && self.parent_dir.is_some()
                && !self.folder_name.is_empty();
            if let Some(job) = &self.fetch_job {
                ui.label(format!("Copying out: {} received...", format_bytes(job.bytes)));
                if ui.add(theme::danger_button("Cancel", p)).clicked() {
                    job.cancel.store(true, Ordering::SeqCst);
                }
            } else if ui
                .add_enabled(ready, theme::primary_button("Copy out", egui::vec2(96.0, 26.0), p))
                .clicked()
            {
                self.start_copy_out(ctx);
            }
            ui.label(
                RichText::new(
                    "Files land in a brand-new folder, get Windows' Mark-of-the-Web, and Explorer triggers (.lnk/.url) are defused.",
                )
                .size(11.5)
                .color(p.text_muted),
            );
        });

        if let Some(res) = &self.fetch_result {
            ui.add_space(4.0);
            match res {
                Ok((landed, dest)) => {
                    let mut text = format!(
                        "Copied {} file(s) ({}) to {dest}.",
                        landed.files,
                        format_bytes(landed.bytes)
                    );
                    if landed.renamed > 0 {
                        text.push_str(&format!(
                            " {} Explorer file(s) renamed with .txt for safety.",
                            landed.renamed
                        ));
                    }
                    theme::pill(ui, &text, p.accent, p.accent_bg, Some(p.accent));
                }
                Err(why) => {
                    theme::pill(ui, why, p.danger, p.danger_bg, Some(p.danger));
                }
            }
        }
        out
    }

    fn start_copy_out(&mut self, ctx: &egui::Context) {
        let (Some(fetcher), Some(parent)) = (self.fetcher.clone(), self.parent_dir.clone()) else {
            return;
        };
        let guest_path = normalize_guest_path(&self.guest_path);
        let folder = self.folder_name.clone();
        if guest_path.is_empty() || folder.is_empty() {
            return;
        }
        if folder == "." || folder == ".." || !fits_windows(&folder) {
            self.fetch_result = Some(Err(
                "Enter a valid Windows folder name (no trailing spaces or dots, no slashes, colons, or reserved names)."
                    .into(),
            ));
            return;
        }
        let dest = parent.join(&folder);
        if dest.exists() {
            self.fetch_result = Some(Err(
                "That folder already exists; pick a new folder name.".into()
            ));
            return;
        }
        let dest_display = scrub(&dest.display().to_string());
        let req = CopyOutRequest {
            path: guest_path,
            dest,
            max_bytes: self.max_bytes,
        };
        self.fetch_result = None;
        let (tx, rx) = channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = cancel.clone();
        let repaint = ctx.clone();
        let _ = std::thread::Builder::new()
            .name("petribox-copy-out".into())
            .spawn(move || {
                let mut last_sent = Instant::now() - Duration::from_secs(1);
                let mut on_progress = |done: u64| -> bool {
                    if flag.load(Ordering::SeqCst) {
                        return false;
                    }
                    if last_sent.elapsed() >= Duration::from_millis(100) {
                        last_sent = Instant::now();
                        let _ = tx.send(FetchMsg::Progress(done));
                        repaint.request_repaint();
                    }
                    true
                };
                let result = fetcher(&req, &mut on_progress).map_err(|e| match e {
                    Error::Cancelled => "Copy out cancelled (nothing was kept).".into(),
                    other => for_terminal(&scrub(&other.to_string())),
                });
                let _ = tx.send(FetchMsg::Done(result));
                repaint.request_repaint();
            });
        self.fetch_job = Some(FetchJob {
            rx,
            cancel,
            bytes: 0,
            dest_display,
        });
    }
}

/// Splits a shell-like command string into `argv` without invoking a shell.
/// Supports single quotes, double quotes, and `\"` / `\\` escapes in double quotes.
pub fn parse_command(input: &str) -> std::result::Result<Vec<String>, String> {
    let mut args = Vec::new();
    let mut cur = String::new();
    let mut in_token = false;
    let mut quote: Option<char> = None;
    let mut chars = input.chars().peekable();

    while let Some(c) = chars.next() {
        match quote {
            Some('\'') => {
                if c == '\'' {
                    quote = None;
                } else {
                    cur.push(c);
                }
            }
            Some('"') => {
                if c == '"' {
                    quote = None;
                } else if c == '\\' {
                    if let Some(&next) = chars.peek()
                        && matches!(next, '"' | '\\')
                    {
                        cur.push(chars.next().unwrap());
                    } else {
                        cur.push(c);
                    }
                } else {
                    cur.push(c);
                }
            }
            Some(_) => unreachable!(),
            None => match c {
                '\'' | '"' => {
                    quote = Some(c);
                    in_token = true;
                }
                c if c.is_whitespace() => {
                    if in_token {
                        args.push(std::mem::take(&mut cur));
                        in_token = false;
                    }
                }
                _ => {
                    cur.push(c);
                    in_token = true;
                }
            },
        }
    }
    if quote.is_some() {
        return Err("Unclosed quote in command.".into());
    }
    if in_token {
        args.push(cur);
    }
    if args.is_empty() {
        return Err("Enter a program to run.".into());
    }
    Ok(args)
}

fn push_capped(buf: &mut VecDeque<f32>, value: f32) {
    if buf.len() >= HISTORY_LEN {
        buf.pop_front();
    }
    buf.push_back(value);
}

/// Normalizes a user-typed guest path: trims whitespace, strips leading `~/`
/// (or `~\`) and trailing slashes so the agent's relative-path check accepts it.
pub fn normalize_guest_path(raw: &str) -> String {
    let mut s = raw.trim().replace('\\', "/");
    if let Some(rest) = s.strip_prefix("~/") {
        s = rest.to_string();
    } else if s == "~" {
        s.clear();
    }
    while s.ends_with('/') {
        s.pop();
    }
    s
}

fn append_output(
    lines: &mut VecDeque<OutputLine>,
    bytes: &mut usize,
    truncated: &mut bool,
    err: bool,
    text: &str,
) {
    for piece in text.split_inclusive('\n') {
        let ended = piece.ends_with('\n');
        let body = piece.strip_suffix('\n').unwrap_or(piece);
        if let Some(last) = lines.back_mut()
            && !last.ended
            && last.err == err
            && last.text.len() + body.len() <= MAX_LINE_BYTES
        {
            last.text.push_str(body);
            last.ended = ended;
            *bytes += body.len();
        } else {
            let mut rest = body;
            loop {
                let take = if rest.len() <= MAX_LINE_BYTES {
                    rest.len()
                } else {
                    let mut cut = MAX_LINE_BYTES;
                    while !rest.is_char_boundary(cut) {
                        cut -= 1;
                    }
                    cut
                };
                let head = &rest[..take];
                rest = &rest[take..];
                let line_ended = ended && rest.is_empty();
                *bytes += head.len();
                lines.push_back(OutputLine {
                    err,
                    text: head.to_string(),
                    ended: line_ended,
                });
                if rest.is_empty() {
                    break;
                }
            }
        }
    }
    while (*bytes > MAX_UI_OUTPUT || lines.len() > MAX_UI_LINES) && lines.len() > 1 {
        if let Some(removed) = lines.pop_front() {
            *bytes = bytes.saturating_sub(removed.text.len());
            *truncated = true;
        }
    }
}

fn format_bytes(bytes: u64) -> String {
    const KIB: u64 = 1024;
    const MIB: u64 = 1024 * KIB;
    const GIB: u64 = 1024 * MIB;
    if bytes >= GIB {
        format!("{:.1} GB", bytes as f64 / GIB as f64)
    } else if bytes >= MIB {
        format!("{:.1} MB", bytes as f64 / MIB as f64)
    } else if bytes >= KIB {
        format!("{:.0} KB", bytes as f64 / KIB as f64)
    } else {
        format!("{bytes} B")
    }
}

#[allow(clippy::too_many_arguments)]
fn sparkline_card(
    ui: &mut egui::Ui,
    title: &str,
    subtitle: &str,
    primary: &VecDeque<f32>,
    primary_max: f32,
    secondary: &VecDeque<f32>,
    secondary_max: f32,
    p: Palette,
) {
    egui::Frame::NONE
        .fill(p.surface_alt)
        .stroke(Stroke::new(1.0, p.border_subtle))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::same(10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(RichText::new(title).strong().size(13.0));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(RichText::new(subtitle).size(11.5).color(p.text_muted));
                });
            });
            ui.add_space(6.0);
            let desired = egui::vec2(ui.available_width().max(120.0), 74.0);
            let (rect, _) = ui.allocate_exact_size(desired, egui::Sense::hover());
            let painter = ui.painter_at(rect);
            painter.rect_filled(rect, CornerRadius::same(4), p.surface);
            painter.rect_stroke(
                rect,
                CornerRadius::same(4),
                Stroke::new(1.0, p.border_subtle),
                egui::StrokeKind::Inside,
            );
            // Subtle horizontal mid-line.
            let mid_y = rect.center().y;
            painter.line_segment(
                [
                    egui::pos2(rect.left(), mid_y),
                    egui::pos2(rect.right(), mid_y),
                ],
                Stroke::new(0.5, p.border_subtle),
            );
            let ram_color = Color32::from_rgb(0x38, 0xbd, 0xf8);
            draw_series(&painter, rect, secondary, secondary_max, ram_color, 1.5);
            draw_series(&painter, rect, primary, primary_max, p.accent, 2.0);
        });
}

fn draw_series(
    painter: &egui::Painter,
    rect: egui::Rect,
    values: &VecDeque<f32>,
    max_val: f32,
    color: Color32,
    width: f32,
) {
    if values.len() < 2 || max_val <= 0.0 {
        return;
    }
    let pad = 4.0;
    let inner = rect.shrink(pad);
    let step = inner.width() / (HISTORY_LEN - 1) as f32;
    let start_x = inner.right() - step * (values.len() - 1) as f32;
    let points: Vec<egui::Pos2> = values
        .iter()
        .enumerate()
        .map(|(i, &v)| {
            let x = start_x + i as f32 * step;
            let frac = (v / max_val).clamp(0.0, 1.0);
            let y = inner.bottom() - frac * inner.height();
            egui::pos2(x, y)
        })
        .collect();
    painter.add(egui::Shape::line(points, Stroke::new(width, color)));
}

/// Wires `petribox_core::control::run_program` for `run_dir`.
pub fn runner_for(run_dir: PathBuf) -> Runner {
    Arc::new(move |req, on| petribox_core::control::run_program(&run_dir, req, on))
}

/// Wires `petribox_core::control::proc_stats` for `run_dir`.
pub fn watcher_for(run_dir: PathBuf) -> Watcher {
    Arc::new(move |pid| petribox_core::control::proc_stats(&run_dir, pid))
}

/// Wires `petribox_core::control::copy_out` for `run_dir`.
pub fn fetcher_for(run_dir: PathBuf) -> Fetcher {
    Arc::new(move |req, progress| petribox_core::control::copy_out(&run_dir, req, progress))
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui_kittest::Harness;
    use egui_kittest::kittest::Queryable;

    fn harness(dev: DevTools) -> Harness<'static, DevTools> {
        let mut h = Harness::builder()
            .with_size([960.0, 520.0])
            .with_context_setup(|ctx| {
                crate::theme::install_fonts(ctx);
                crate::theme::apply(ctx, crate::settings::Theme::Dark);
            })
            .build_ui_state(
                |ui, dev: &mut DevTools| {
                    dev.poll();
                    let p = Palette::of(ui);
                    dev.ui(ui, p, true);
                },
                dev,
            );
        h.run_steps(2);
        h
    }

    #[test]
    fn parse_command_splits_quotes_and_rejects_unclosed() {
        assert_eq!(
            parse_command("python3 -c \"print('hi there')\"").unwrap(),
            vec!["python3", "-c", "print('hi there')"]
        );
        assert_eq!(
            parse_command("echo 'a  b' \"c\\\"d\"").unwrap(),
            vec!["echo", "a  b", "c\"d"]
        );
        assert!(parse_command("   ").is_err());
        assert!(parse_command("echo \"unclosed").is_err());
    }

    #[test]
    fn run_tab_streams_sanitized_output_and_shows_exit_badge() {
        let mut dev = DevTools::new();
        dev.open = true;
        dev.command = "uname -a".into();
        dev.runner = Some(Arc::new(|req, on| {
            assert_eq!(req.argv, vec!["uname", "-a"]);
            on(RunEvent::Started { pid: 4242 });
            on(RunEvent::Output {
                err: false,
                text: "Linux \u{1b}]52;c;evil\u{7}sandbox\n",
            });
            Ok(RunReport {
                pid: 4242,
                code: Some(0),
                signal: None,
                timed_out: false,
                output_cut: false,
            })
        }));

        let mut h = harness(dev);
        h.query_all_by_label("Run").last().unwrap().click();
        let deadline = Instant::now() + Duration::from_secs(3);
        while h.query_by_label("Exit 0").is_none() {
            assert!(Instant::now() < deadline, "command never finished");
            h.step();
            std::thread::sleep(Duration::from_millis(10));
        }
        // Terminal escape sequences were stripped before rendering.
        let combined: String = h.state().output.iter().map(|l| l.text.as_str()).collect();
        assert!(!combined.contains('\u{1b}'));
        assert!(combined.contains("sandbox"));
    }

    #[test]
    fn copy_out_tab_reports_landed_files_and_renamed_count() {
        let dir = tempfile::tempdir().unwrap();
        let mut dev = DevTools::new();
        dev.open_tab(Tab::CopyOut);
        dev.guest_path = "Desktop/report".into();
        dev.parent_dir = Some(dir.path().to_path_buf());
        dev.folder_name = "out-1".into();
        dev.fetcher = Some(Arc::new(|req, progress| {
            assert_eq!(req.path, "Desktop/report");
            assert!(req.dest.ends_with("out-1"));
            progress(2048);
            Ok(Landed {
                files: 3,
                dirs: 1,
                bytes: 4096,
                renamed: 1,
            })
        }));

        let mut h = harness(dev);
        h.query_all_by_label("Copy out").last().unwrap().click();
        let deadline = Instant::now() + Duration::from_secs(3);
        while h.query_by_label_contains("Copied 3 file(s)").is_none() {
            assert!(Instant::now() < deadline, "copy-out never finished");
            h.step();
            std::thread::sleep(Duration::from_millis(10));
        }
        h.get_by_label_contains("1 Explorer file(s) renamed with .txt");
    }

    #[test]
    fn copy_out_rejects_unsafe_or_existing_folder_names() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("taken")).unwrap();

        let mut dev = DevTools::new();
        dev.open_tab(Tab::CopyOut);
        dev.guest_path = "~/Desktop/a.txt/".into();
        dev.parent_dir = Some(dir.path().to_path_buf());
        dev.fetcher = Some(Arc::new(|_, _| panic!("fetcher must not run")));

        let mut h = harness(dev);
        for bad in ["../escape", "out.", "out ", "a<b>c", "CON"] {
            h.state_mut().folder_name = bad.into();
            h.run_steps(1);
            h.query_all_by_label("Copy out").last().unwrap().click();
            h.run_steps(2);
            h.get_by_label_contains("valid Windows folder name");
        }

        h.state_mut().folder_name = "taken".into();
        h.run_steps(1);
        h.query_all_by_label("Copy out").last().unwrap().click();
        h.run_steps(2);
        h.get_by_label_contains("already exists");
    }

    #[test]
    fn normalize_guest_path_strips_tilde_and_trailing_slashes() {
        assert_eq!(normalize_guest_path("~/Desktop/report/"), "Desktop/report");
        assert_eq!(normalize_guest_path("Desktop/"), "Desktop");
        assert_eq!(normalize_guest_path("~\\Desktop\\a.txt"), "Desktop/a.txt");
        assert_eq!(normalize_guest_path("~/"), "");
        assert_eq!(normalize_guest_path("~"), "");
        assert!(DevTools::new().guest_path.is_empty());
    }

    #[test]
    fn append_output_caps_alternating_one_byte_chunks() {
        let mut lines = VecDeque::new();
        let mut bytes = 0;
        let mut truncated = false;
        for i in 0..5_000 {
            append_output(&mut lines, &mut bytes, &mut truncated, i % 2 == 0, "x");
        }
        assert!(truncated);
        assert!(lines.len() <= MAX_UI_LINES);
        assert!(bytes <= MAX_UI_OUTPUT);
    }

    #[test]
    fn disconnected_workers_clear_active_jobs_with_error() {
        let mut dev = DevTools::new();
        let (run_tx, run_rx) = channel();
        drop(run_tx);
        dev.run_job = Some(RunJob {
            rx: run_rx,
            cancel: Arc::new(AtomicBool::new(false)),
            pid: None,
            started: Instant::now(),
        });
        let (fetch_tx, fetch_rx) = channel();
        drop(fetch_tx);
        dev.fetch_job = Some(FetchJob {
            rx: fetch_rx,
            cancel: Arc::new(AtomicBool::new(false)),
            bytes: 0,
            dest_display: "out".into(),
        });
        let (watch_tx, watch_rx) = channel();
        drop(watch_tx);
        dev.watch_job = Some(WatchJob {
            pid: 99,
            rx: watch_rx,
            stop: Arc::new(AtomicBool::new(false)),
            alive: true,
            cpu: VecDeque::new(),
            rss_mb: VecDeque::new(),
            peak_rss_mb: 0.0,
            last_error: None,
        });

        dev.poll();
        assert!(dev.run_job.is_none());
        assert!(matches!(dev.last_report, Some(Err(_))));
        assert!(dev.fetch_job.is_none());
        assert!(matches!(dev.fetch_result, Some(Err(_))));
        let watch = dev.watch_job.as_ref().unwrap();
        assert!(!watch.alive);
        assert!(watch.last_error.is_some());
    }

    #[test]
    fn watch_error_marks_process_not_alive() {
        let mut dev = DevTools::new();
        dev.open_tab(Tab::Monitor);
        dev.pid_input = "888".into();
        dev.watcher = Some(Arc::new(|_| Err(Error::Engine("agent gone".into()))));

        let mut h = harness(dev);
        h.get_by_label("Watch").click();
        let deadline = Instant::now() + Duration::from_secs(3);
        while h
            .state()
            .watch_job
            .as_ref()
            .is_none_or(|j| j.last_error.is_none())
        {
            assert!(Instant::now() < deadline, "watch error never arrived");
            h.step();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!h.state().watch_job.as_ref().unwrap().alive);
        assert!(h.query_by_label("Watching PID 888").is_none());
    }

    #[test]
    fn pressing_enter_in_run_and_monitor_inputs_submits() {
        let mut dev = DevTools::new();
        dev.open = true;
        dev.command = "echo ok".into();
        dev.runner = Some(Arc::new(|req, _| {
            assert_eq!(req.argv, vec!["echo", "ok"]);
            Ok(RunReport {
                pid: 55,
                code: Some(0),
                signal: None,
                timed_out: false,
                output_cut: false,
            })
        }));

        let mut h = harness(dev);
        h.get_by_role(egui::accesskit::Role::TextInput).focus();
        h.run_steps(1);
        h.key_press(egui::Key::Enter);
        let deadline = Instant::now() + Duration::from_secs(3);
        while h.query_by_label("Exit 0").is_none() {
            assert!(Instant::now() < deadline, "Enter did not submit Run");
            h.step();
            std::thread::sleep(Duration::from_millis(10));
        }

        // Also test Enter inside the Monitor PID box.
        let mut dev = DevTools::new();
        dev.open_tab(Tab::Monitor);
        dev.pid_input = "321".into();
        dev.watcher = Some(Arc::new(|pid| {
            Ok(ProcSample {
                pid,
                alive: false,
                cpu_percent: 10.0,
                rss_kb: 64 * 1024,
            })
        }));
        let mut h = harness(dev);
        h.get_by_role(egui::accesskit::Role::TextInput).focus();
        h.run_steps(1);
        h.key_press(egui::Key::Enter);
        let deadline = Instant::now() + Duration::from_secs(3);
        while h.query_by_label("PID 321 exited").is_none() {
            assert!(Instant::now() < deadline, "Enter did not submit Monitor");
            h.step();
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn monitor_tab_watches_pid_and_updates_peak_rss() {
        let mut dev = DevTools::new();
        dev.open_tab(Tab::Monitor);
        dev.pid_input = "777".into();
        dev.watcher = Some(Arc::new(|pid| {
            Ok(ProcSample {
                pid,
                alive: false,
                cpu_percent: 42.5,
                rss_kb: 128 * 1024,
            })
        }));

        let mut h = harness(dev);
        h.get_by_label("Watch").click();
        let deadline = Instant::now() + Duration::from_secs(3);
        while h.query_by_label_contains("peak 128.0 MB").is_none() {
            assert!(Instant::now() < deadline, "watch never sampled");
            h.step();
            std::thread::sleep(Duration::from_millis(10));
        }
        h.get_by_label("PID 777 exited");
    }
}
