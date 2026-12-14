//! The sandbox window: the guest's screen, its toolbar, and what closing the
//! window does.

use crate::copy::{self, Copier, CopyJob, CopyState, NEEDS_REBUILD};
use crate::devtools::{DevOut, DevTools, Tab};
use crate::display::{self, Display};
use crate::screen::{self, Keyboard, combo};
use crate::theme::{self, Palette};
use crate::toolbar::{Bar, Tool};
use eframe::egui::{self, Align2, Color32, CornerRadius, Margin, RichText, Sense, Stroke};
use petribox_core::spec::NetworkMode;
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// Who this window is to the sandbox.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    /// This window started the sandbox; the sandbox ends with it.
    /// `keep` when the sandbox keeps its data.
    Owner { keep: bool },
    /// The sandbox was started elsewhere.
    Viewer,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Phase {
    Starting {
        since: Instant,
    },
    Running,
    Failed(String),
    /// The sandbox closed.
    Ended,
}

/// CPU, memory, and disk use in the guest, rounded as shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Usage {
    pub cpu_percent: u32,
    pub mem_used_mb: u64,
    pub mem_total_mb: u64,
    /// Guest free disk space in tenths of a GB (`Some(142)` = `14.2 GB`), when reported.
    pub disk_free_tenths_gb: Option<u64>,
}

/// What the window asks the app to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Out {
    /// Stop the sandbox, then close the window.
    StopAndClose {
        force: bool,
    },
    /// Close the window and leave the sandbox running.
    Close,
    Screenshot,
    /// Ask which files (or folder) to copy in.
    PickCopy {
        folder: bool,
    },
    /// Toggle OS window fullscreen.
    Fullscreen(bool),
    /// Ask which host parent folder to create a copy-out destination inside.
    PickCopyOutFolder,
}

/// Shown at the top of the sandbox window while installing a user's own ISO.
pub const INSTALLING_NOTICE: &str = "Installing your own system. Shut it down from inside when it is set up; Petribox then keeps it.";

pub struct Sandbox {
    pub system: String,
    pub id: Option<String>,
    /// Friendly name of a saved sandbox, when persistent.
    pub name: Option<String>,
    pub role: Role,
    pub phase: Phase,
    pub network: NetworkMode,
    /// False for `custom` sandboxes, which have no Petribox guest agent.
    pub has_agent: bool,
    /// True while installing the user's own system from an ISO.
    pub installing: bool,
    pub usage: Option<Usage>,
    pub display: Option<Display>,
    pub devtools: DevTools,
    keyboard: Keyboard,
    actual_size: bool,
    fullscreen: bool,
    asking: Option<Ask>,
    /// The window is closing; let the close through.
    closing: bool,
    /// A short message at the bottom of the screen, and when it was set.
    notice: Option<(String, Instant)>,
    /// Copies files in; `None` when the sandbox has no agent to take them.
    pub copier: Option<Copier>,
    copy: Option<CopyJob>,
    /// What the last copy left out, until the user closes the list.
    skipped: Vec<String>,
}

/// The question on screen when the window is asked to close.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ask {
    DeleteEverything,
    WindowOrSandbox,
}

impl Sandbox {
    pub fn new(system: &str, role: Role, network: NetworkMode) -> Sandbox {
        Sandbox {
            system: system.to_string(),
            id: None,
            name: None,
            role,
            phase: Phase::Starting {
                since: Instant::now(),
            },
            network,
            has_agent: system != "custom",
            installing: false,
            usage: None,
            display: None,
            devtools: DevTools::new(),
            keyboard: Keyboard::default(),
            actual_size: false,
            fullscreen: false,
            asking: None,
            closing: false,
            notice: None,
            copier: None,
            copy: None,
            skipped: Vec::new(),
        }
    }

    /// Copies `paths` onto the guest's Desktop.
    pub fn copy_in(&mut self, paths: Vec<PathBuf>, ctx: &egui::Context) {
        if paths.is_empty() || !self.has_agent {
            return;
        }
        if matches!(&self.copy, Some(job) if matches!(job.state, CopyState::Copying { .. })) {
            self.notice("A copy is already running; drop again when it is done.".into());
            return;
        }
        match &self.copier {
            Some(copier) if self.phase == Phase::Running => {
                self.skipped.clear();
                self.copy = Some(CopyJob::start(paths, copier.clone(), ctx.clone()));
            }
            Some(_) => self.notice("The sandbox is not running.".into()),
            None => self.notice(NEEDS_REBUILD.into()),
        }
    }

    /// Follows the copy: its state for the toolbar, and its end.
    fn poll_copy(&mut self, ctx: &egui::Context) {
        let Some(job) = &mut self.copy else {
            return;
        };
        let showing = job.poll();
        match &job.state {
            CopyState::Done { at, skipped } => {
                if !job.listed {
                    job.listed = true;
                    self.skipped = skipped.clone();
                }
                ctx.request_repaint_after(copy::DONE_SHOWN.saturating_sub(at.elapsed()));
            }
            CopyState::Cancelled { at } => {
                ctx.request_repaint_after(copy::DONE_SHOWN.saturating_sub(at.elapsed()));
            }
            CopyState::Failed(why) => {
                let why = why.clone();
                self.notice(why);
            }
            CopyState::Copying { .. } => {}
        }
        if !showing {
            self.copy = None;
        }
    }

    /// Shows `text` at the bottom of the screen for a few seconds.
    pub fn notice(&mut self, text: String) {
        self.notice = Some((text, Instant::now()));
    }

    /// The window title: `Petribox - Ubuntu 26.04 (<name or id>)`.
    pub fn title(&self) -> String {
        if self.installing {
            return "Petribox - Installing your own system".into();
        }
        let system = crate::systems::title_of(&self.system);
        match self.name.as_deref().or(self.id.as_deref()) {
            Some(label) => format!("Petribox - {system} ({label})"),
            None => format!("Petribox - {system}"),
        }
    }

    pub fn ui(&mut self, ui: &mut egui::Ui) -> Option<Out> {
        let p = Palette::of(ui);
        let mut out = None;
        let ctx = ui.ctx().clone();
        let dropped: Vec<PathBuf> = ui.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .map(|f| f.path().to_path_buf())
                .collect()
        });
        self.copy_in(dropped, &ctx);
        self.poll_copy(&ctx);
        self.devtools.poll();
        if ui.input(|i| i.viewport().close_requested()) && !self.closing {
            out = self.close_requested(ui.ctx());
        }
        let resolution = self.display.as_mut().and_then(|d| {
            d.update(ui.ctx());
            d.texture().map(|t| {
                let [w, h] = t.resolution();
                (w as u16, h as u16)
            })
        });
        let screen_up = resolution.is_some();
        egui::Panel::top("sandbox toolbar")
            .exact_size(theme::TOOLBAR_HEIGHT)
            .frame(
                egui::Frame::NONE
                    .fill(p.surface)
                    .stroke(Stroke::new(1.0, p.border_subtle))
                    .inner_margin(Margin::symmetric(10, 4)),
            )
            .show(ui, |ui| {
                let bar = Bar {
                    usage: self.has_agent.then_some(self.usage).flatten(),
                    network: self.network,
                    actual_size: &mut self.actual_size,
                    fullscreen: self.fullscreen,
                    has_agent: self.has_agent,
                    tools_open: self.has_agent && self.devtools.open,
                    can_tools: self.has_agent
                        && self.devtools.available()
                        && self.phase == Phase::Running,
                    screen: screen_up,
                    resolution,
                    saved_name: self.name.as_deref(),
                    can_copy: self.has_agent
                        && self.copier.is_some()
                        && self.phase == Phase::Running,
                    copy: self.copy.as_ref().map(|job| &job.state),
                };
                match bar.ui(ui) {
                    Some(Tool::Screenshot) => out = Some(Out::Screenshot),
                    Some(Tool::CopyIn { folder }) => out = Some(Out::PickCopy { folder }),
                    Some(Tool::CancelCopy) => {
                        if let Some(job) = &self.copy {
                            job.cancel();
                        }
                    }
                    Some(Tool::Keys(keys)) => {
                        if let Some(d) = &self.display {
                            d.keys(&combo(&keys));
                        }
                    }
                    Some(Tool::ToggleFullscreen) => {
                        self.fullscreen = !self.fullscreen;
                        out = Some(Out::Fullscreen(self.fullscreen));
                    }
                    Some(Tool::ToggleTools) => {
                        self.devtools.open = !self.devtools.open;
                    }
                    Some(Tool::OpenCopyOut) => {
                        self.devtools.open_tab(Tab::CopyOut);
                    }
                    None => {}
                }
            });
        if self.installing {
            egui::Panel::top("installing notice")
                .frame(
                    egui::Frame::NONE
                        .fill(p.accent_bg)
                        .stroke(Stroke::new(1.0, p.accent))
                        .inner_margin(Margin::symmetric(12, 6)),
                )
                .show(ui, |ui| {
                    ui.label(RichText::new(INSTALLING_NOTICE).strong().color(p.text));
                });
        }
        if self.has_agent
            && self.devtools.open
            && let Some(DevOut::PickCopyOutFolder) =
                self.devtools.ui(ui, p, self.phase == Phase::Running)
        {
            out = Some(Out::PickCopyOutFolder);
        }
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(Color32::from_rgb(0x09, 0x0b, 0x0f)))
            .show(ui, |ui| {
                self.screen(ui);
                self.overlay(ui, p);
                self.show_notice(ui, p);
                self.drop_overlay(ui, p);
                self.skipped_list(ui, p);
            });
        if let Some(answer) = self.question(ui.ctx(), p) {
            out = Some(answer);
        }
        // The sandbox ended (Ctrl+C in petri, `petri stop`): the window goes
        // with it. A failure stays on screen to be read.
        if self.phase == Phase::Ended && !self.closing && out.is_none() {
            out = Some(Out::Close);
        }
        if let Some(Out::Close | Out::StopAndClose { .. }) = out {
            self.closing = true;
        }
        if matches!(self.phase, Phase::Starting { .. }) {
            // The seconds count up.
            ui.ctx().request_repaint_after(Duration::from_secs(1));
        }
        out
    }

    /// The window was asked to close: ask what to do, or do it.
    fn close_requested(&mut self, ctx: &egui::Context) -> Option<Out> {
        let ended = matches!(self.phase, Phase::Ended | Phase::Failed(_));
        let now = match (self.role, ended) {
            (_, true) => Some(Out::Close),
            (Role::Owner { keep: true }, _) => Some(Out::StopAndClose { force: false }),
            (Role::Owner { keep: false }, _) => {
                self.asking = Some(Ask::DeleteEverything);
                None
            }
            (Role::Viewer, _) => {
                self.asking = Some(Ask::WindowOrSandbox);
                None
            }
        };
        // Only a plain close goes through now; a stop closes the window once
        // the sandbox has been told.
        if now != Some(Out::Close) {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
        }
        now
    }

    fn question(&mut self, ctx: &egui::Context, p: Palette) -> Option<Out> {
        let ask = self.asking?;
        let mut answer = None;
        let mut cancel = ctx.input(|i| i.key_pressed(egui::Key::Escape));
        egui::Modal::new(egui::Id::unique("close question")).show(ctx, |ui| {
            ui.set_max_width(400.0);
            match ask {
                Ask::DeleteEverything => {
                    ui.label(
                        RichText::new("Close and delete everything in this sandbox?")
                            .strong()
                            .size(15.0),
                    );
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new("Its temporary disk will be discarded immediately.")
                            .color(p.text_muted),
                    );
                    ui.add_space(14.0);
                    ui.horizontal(|ui| {
                        if ui.add(theme::danger_button("Delete", p)).clicked() {
                            answer = Some(Out::StopAndClose { force: true });
                        }
                        if ui.button("Cancel").clicked() {
                            cancel = true;
                        }
                    });
                }
                Ask::WindowOrSandbox => {
                    ui.label(
                        RichText::new("Close the window only, or close the sandbox too?")
                            .strong()
                            .size(15.0),
                    );
                    ui.add_space(14.0);
                    ui.horizontal(|ui| {
                        if ui.button("Close the window").clicked() {
                            answer = Some(Out::Close);
                        }
                        if ui
                            .add(theme::danger_button("Close the sandbox", p))
                            .clicked()
                        {
                            answer = Some(Out::StopAndClose { force: false });
                        }
                        if ui.button("Cancel").clicked() {
                            cancel = true;
                        }
                    });
                }
            }
        });
        if answer.is_some() || cancel {
            self.asking = None;
        }
        answer
    }

    /// The guest's screen, and the keys and pointer that go to it.
    fn screen(&mut self, ui: &mut egui::Ui) {
        let Some((texture, size)) = self
            .display
            .as_ref()
            .and_then(|d| Some((d.texture()?.id(), d.size()?)))
        else {
            return;
        };
        let ppp = ui.ctx().pixels_per_point();
        let actual = self.actual_size;
        let guest_points = egui::vec2(f32::from(size.0) / ppp, f32::from(size.1) / ppp);
        let available = ui.available_size();
        if actual && (guest_points.x > available.x || guest_points.y > available.y) {
            egui::ScrollArea::both()
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    let (rect, response) =
                        ui.allocate_exact_size(guest_points, Sense::click_and_drag());
                    self.paint_and_handle_screen(ui, texture, size, rect, rect, response);
                });
        } else {
            let space = ui.available_rect_before_wrap();
            let view = screen::fit(space, size, ppp, actual);
            let id = ui.scope_id().with("guest screen");
            let response = ui.interact(space, id, Sense::click_and_drag());
            self.paint_and_handle_screen(ui, texture, size, space, view, response);
        }
    }

    fn paint_and_handle_screen(
        &mut self,
        ui: &mut egui::Ui,
        texture: egui::TextureId,
        size: (u16, u16),
        clip: egui::Rect,
        view: egui::Rect,
        response: egui::Response,
    ) {
        let Some(display) = &mut self.display else {
            return;
        };
        ui.painter_at(clip).image(
            texture,
            view,
            egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
            Color32::WHITE,
        );
        if response.clicked() || response.drag_started() {
            response.request_focus();
        }
        let focused = response.has_focus() && self.asking.is_none();
        if focused {
            // Subtle accent ring shows keyboard input is going to the guest.
            ui.painter_at(clip).rect_stroke(
                view,
                0.0,
                Stroke::new(2.0, theme::ACCENT),
                egui::StrokeKind::Inside,
            );
            // Tab, the arrows and Escape belong to the guest.
            ui.memory_mut(|m| {
                m.set_focus_lock_filter(
                    response.id,
                    egui::EventFilter {
                        tab: true,
                        horizontal_arrows: true,
                        vertical_arrows: true,
                        escape: true,
                    },
                )
            });
        }
        let (events, modifiers) = ui.input(|i| (i.events.clone(), i.modifiers));
        let keys = self.keyboard.events(focused, &events, modifiers);
        display.keys(&keys);
        if self.asking.is_some() {
            return;
        }
        let pointer = ui.input(|i| {
            let mut buttons = 0;
            if i.pointer.primary_down() {
                buttons |= display::LEFT;
            }
            if i.pointer.middle_down() {
                buttons |= display::MIDDLE;
            }
            if i.pointer.secondary_down() {
                buttons |= display::RIGHT;
            }
            (i.pointer.hover_pos(), buttons)
        });
        if let (Some(pos), buttons) = pointer
            && response.hovered()
            && let Some(at) = screen::to_guest(pos, view, size)
        {
            display.pointer(at, buttons);
            for event in &events {
                if let egui::Event::MouseWheel { delta, .. } = event
                    && delta.y != 0.0
                {
                    display.wheel(delta.y > 0.0);
                }
            }
        }
    }

    fn show_notice(&mut self, ui: &mut egui::Ui, p: Palette) {
        const SHOWN: Duration = Duration::from_secs(5);
        let Some((text, since)) = &self.notice else {
            return;
        };
        let left = SHOWN.saturating_sub(since.elapsed());
        if left.is_zero() {
            self.notice = None;
            return;
        }
        ui.ctx().request_repaint_after(left);
        egui::Area::new(egui::Id::unique("sandbox notice"))
            .fixed_pos(ui.max_rect().center_bottom() - egui::vec2(0.0, 18.0))
            .pivot(Align2::CENTER_BOTTOM)
            .interactable(false)
            .show(ui.ctx(), |ui| {
                egui::Frame::NONE
                    .fill(p.surface)
                    .stroke(Stroke::new(1.0, p.border))
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(Margin::symmetric(14, 8))
                    .show(ui, |ui| ui.label(text.as_str()));
            });
    }

    /// While files are dragged over the window.
    fn drop_overlay(&self, ui: &mut egui::Ui, p: Palette) {
        if !self.has_agent || !ui.input(|i| !i.raw.hovered_files.is_empty()) {
            return;
        }
        let rect = ui.max_rect();
        ui.painter()
            .rect_filled(rect, 0.0, Color32::from_black_alpha(175));
        let inset = rect.shrink(20.0);
        if inset.is_positive() {
            let border = if self.copier.is_some() {
                theme::ACCENT
            } else {
                p.amber
            };
            ui.painter().rect_stroke(
                inset,
                CornerRadius::same(12),
                Stroke::new(2.0, border),
                egui::StrokeKind::Inside,
            );
        }
        let text = if self.copier.is_some() {
            "Drop to copy into the sandbox"
        } else {
            NEEDS_REBUILD
        };
        egui::Area::new(egui::Id::unique("drop overlay"))
            .fixed_pos(rect.center())
            .pivot(Align2::CENTER_CENTER)
            .interactable(false)
            .show(ui.ctx(), |ui| {
                ui.vertical_centered(|ui| {
                    ui.label(
                        RichText::new(text)
                            .size(22.0)
                            .strong()
                            .color(Color32::WHITE),
                    );
                    if self.copier.is_some() {
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new("Copied one-way onto the guest's Desktop")
                                .size(13.0)
                                .color(Color32::from_gray(200)),
                        );
                    }
                });
            });
    }

    /// What the last copy left out, with a button to put the list away.
    fn skipped_list(&mut self, ui: &mut egui::Ui, p: Palette) {
        if self.skipped.is_empty() {
            return;
        }
        let mut close = false;
        egui::Area::new(egui::Id::unique("skipped list"))
            .fixed_pos(ui.max_rect().right_bottom() - egui::vec2(16.0, 16.0))
            .pivot(Align2::RIGHT_BOTTOM)
            .show(ui.ctx(), |ui| {
                egui::Frame::NONE
                    .fill(p.surface)
                    .stroke(Stroke::new(1.0, p.border))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::same(14))
                    .show(ui, |ui| {
                        ui.set_max_width(360.0);
                        ui.label(RichText::new("Not copied").strong());
                        ui.add_space(4.0);
                        egui::ScrollArea::vertical()
                            .max_height(160.0)
                            .show(ui, |ui| {
                                for line in &self.skipped {
                                    ui.label(RichText::new(line.as_str()).color(p.text_muted));
                                }
                            });
                        ui.add_space(6.0);
                        close = ui.button("Close").clicked();
                    });
            });
        if close {
            self.skipped.clear();
        }
    }

    fn overlay(&self, ui: &mut egui::Ui, p: Palette) {
        let has_frame = self.display.as_ref().is_some_and(|d| d.texture().is_some());
        let (text, is_error, floating) = match &self.phase {
            Phase::Starting { since } => (
                format!("Starting, {} s", since.elapsed().as_secs()),
                false,
                has_frame,
            ),
            Phase::Failed(why) => (why.clone(), true, false),
            Phase::Ended => ("The sandbox has closed.".to_string(), false, false),
            Phase::Running => match self.display.as_ref().and_then(Display::ended) {
                Some(why) => (why, false, false),
                None if has_frame => return,
                None => ("Connecting to the screen".to_string(), false, false),
            },
        };
        let colour = if is_error {
            p.danger
        } else {
            Color32::from_gray(235)
        };
        let rect = ui.max_rect();
        let (pos, pivot) = if floating {
            // While booting live, show a subtle top pill so the guest screen stays visible.
            (
                rect.center_top() + egui::vec2(0.0, 14.0),
                Align2::CENTER_TOP,
            )
        } else {
            (rect.center(), Align2::CENTER_CENTER)
        };
        egui::Area::new(egui::Id::unique("sandbox overlay"))
            .fixed_pos(pos)
            .pivot(pivot)
            .interactable(false)
            .show(ui.ctx(), |ui| {
                egui::Frame::NONE
                    .fill(Color32::from_rgba_unmultiplied(0x11, 0x13, 0x18, 220))
                    .stroke(Stroke::new(
                        1.0,
                        if is_error {
                            p.danger
                        } else {
                            Color32::from_gray(55)
                        },
                    ))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::symmetric(18, 10))
                    .show(ui, |ui| {
                        ui.label(
                            RichText::new(text)
                                .size(if floating { 13.5 } else { 17.0 })
                                .color(colour),
                        );
                    });
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::display::tests::{still_screen, wait_for_screen};
    use egui::{ViewportEvent, ViewportId};
    use egui_kittest::Harness;
    use egui_kittest::kittest::Queryable;
    use std::time::Duration;

    type State = (Sandbox, Vec<Out>);

    fn harness(sandbox: Sandbox) -> Harness<'static, State> {
        let mut h = Harness::builder()
            .with_size([1024.0, 700.0])
            .with_context_setup(|ctx| {
                crate::theme::install_fonts(ctx);
                crate::theme::apply(ctx, crate::settings::Theme::Dark);
            })
            .build_ui_state(
                |ui, state: &mut State| {
                    if let Some(out) = state.0.ui(ui) {
                        state.1.push(out);
                    }
                },
                (sandbox, Vec::new()),
            );
        h.run_steps(2);
        h
    }

    fn running(role: Role, network: NetworkMode) -> Sandbox {
        let mut s = Sandbox::new("ubuntu", role, network);
        s.id = Some("ab12cd34".into());
        s.phase = Phase::Running;
        s
    }

    fn ask_to_close(h: &mut Harness<'static, State>) {
        h.input_mut()
            .viewports
            .entry(ViewportId::ROOT)
            .or_default()
            .events
            .push(ViewportEvent::Close);
        h.run_steps(2);
    }

    /// Ctrl+C in `petri run`, or `petri stop`: the window goes with the
    /// sandbox.
    #[test]
    fn an_ended_sandbox_closes_its_window() {
        let mut h = harness(running(Role::Viewer, NetworkMode::Internet));
        assert_eq!(h.state().1, []);
        h.state_mut().0.phase = Phase::Ended;
        h.run_steps(2);
        assert_eq!(h.state().1, [Out::Close], "once");
    }

    #[test]
    fn starting_overlay_counts_seconds() {
        let mut s = Sandbox::new("ubuntu", Role::Owner { keep: false }, NetworkMode::Internet);
        s.phase = Phase::Starting {
            since: Instant::now() - Duration::from_secs(7),
        };
        let h = harness(s);
        h.get_by_label("Starting, 7 s");
    }

    #[test]
    fn closing_a_throwaway_sandbox_asks_first() {
        let mut h = harness(running(Role::Owner { keep: false }, NetworkMode::Internet));
        ask_to_close(&mut h);
        h.get_by_label("Close and delete everything in this sandbox?");
        assert!(h.state().1.is_empty(), "nothing happens before the answer");
        h.get_by_label("Cancel").click();
        h.run_steps(2);
        assert!(
            h.query_by_label("Close and delete everything in this sandbox?")
                .is_none()
        );
        assert!(h.state().1.is_empty());
        ask_to_close(&mut h);
        h.get_by_label("Delete").click();
        h.run_steps(2);
        assert_eq!(h.state().1, [Out::StopAndClose { force: true }]);
    }

    #[test]
    fn closing_a_kept_sandbox_asks_nothing() {
        let mut h = harness(running(Role::Owner { keep: true }, NetworkMode::Internet));
        ask_to_close(&mut h);
        assert!(h.query_by_label_contains("?").is_none(), "no question");
        assert_eq!(
            h.state().1,
            [Out::StopAndClose { force: false }],
            "shut down cleanly"
        );
    }

    #[test]
    fn a_viewer_asks_window_or_sandbox() {
        let mut h = harness(running(Role::Viewer, NetworkMode::Internet));
        ask_to_close(&mut h);
        h.get_by_label("Close the window only, or close the sandbox too?");
        h.get_by_label("Close the window").click();
        h.run_steps(2);
        assert_eq!(h.state().1, [Out::Close]);
        let mut h = harness(running(Role::Viewer, NetworkMode::Internet));
        ask_to_close(&mut h);
        h.get_by_label("Close the sandbox").click();
        h.run_steps(2);
        assert_eq!(h.state().1, [Out::StopAndClose { force: false }]);
    }

    #[test]
    fn host_mode_is_shown_as_a_warning() {
        let mut h = harness(running(Role::Viewer, NetworkMode::Host));
        h.ctx.all_styles_mut(|s| s.interaction.tooltip_delay = 0.0);
        h.get_by_label("Host & LAN").hover();
        h.run_steps(3);
        h.get_by_label("This sandbox can reach this PC and your local network");
        let h = harness(running(Role::Viewer, NetworkMode::Internet));
        h.get_by_label("Internet only");
    }

    #[test]
    fn fullscreen_toggle_emits_fullscreen_command() {
        let mut h = harness(running(Role::Owner { keep: false }, NetworkMode::Internet));
        h.get_by_label_contains("Fullscreen").click();
        h.run_steps(2);
        assert_eq!(h.state().1, [Out::Fullscreen(true)]);
        h.get_by_label_contains("Exit fullscreen").click();
        h.run_steps(2);
        assert_eq!(h.state().1, [Out::Fullscreen(true), Out::Fullscreen(false)]);
    }

    #[test]
    fn no_repaint_without_a_screen_change() {
        let ctx = egui::Context::default();
        let (mut display, _more, _) = still_screen(&ctx);
        wait_for_screen(&mut display, &ctx);
        let mut s = running(Role::Owner { keep: false }, NetworkMode::Internet);
        s.display = Some(display);
        s.usage = Some(Usage {
            cpu_percent: 3,
            mem_used_mb: 690,
            mem_total_mb: 4096,
            disk_free_tenths_gb: Some(150),
        });
        let mut h = harness(s);
        h.run();
        let mut repaints = 0;
        let began = Instant::now();
        while began.elapsed() < Duration::from_secs(2) {
            std::thread::sleep(Duration::from_millis(100));
            h.step();
            let delay = h.output().viewport_output[&ViewportId::ROOT].repaint_delay;
            if delay != Duration::MAX {
                repaints += 1;
            }
        }
        assert_eq!(repaints, 0);
    }

    mod drops {
        use super::*;
        use crate::copy::Copier;
        use petribox_core::dropplan::{CopyReport, SkipReason, Skipped};
        use std::path::{Path, PathBuf};
        use std::sync::mpsc::{Receiver, Sender, channel};
        use std::sync::{Arc, Mutex};

        #[derive(Debug)]
        struct Dropped(PathBuf);

        impl egui::DroppedFile for Dropped {
            fn path(&self) -> &Path {
                &self.0
            }
            fn bytes(&self) -> Result<Vec<u8>, String> {
                Err("not read".into())
            }
        }

        fn drop_files(h: &mut Harness<'static, State>, names: &[&str]) {
            for name in names {
                h.input_mut()
                    .dropped_files
                    .push(Arc::new(Dropped(PathBuf::from(name))));
            }
        }

        /// A copier the test drives: it reports what the test sends, and
        /// stops when the window says to.
        type Script = Sender<Result<(u64, u64), CopyReport>>;

        fn fake() -> (Copier, Script, Arc<Mutex<Vec<PathBuf>>>) {
            let (tx, rx) = channel::<Result<(u64, u64), CopyReport>>();
            let rx = Arc::new(Mutex::new(rx));
            let asked = Arc::new(Mutex::new(Vec::new()));
            let seen = asked.clone();
            let copier: Copier = Arc::new(move |paths, progress| {
                seen.lock().unwrap().extend_from_slice(paths);
                let rx: std::sync::MutexGuard<'_, Receiver<_>> = rx.lock().unwrap();
                let mut last = (0, 100);
                loop {
                    match rx.recv_timeout(Duration::from_millis(20)) {
                        Ok(Ok(now)) => last = now,
                        Ok(Err(report)) => return Ok(report),
                        // Quiet: say the same again, as the real copy does.
                        Err(_) => {}
                    }
                    if !progress(last.0, last.1) {
                        return Err(petribox_core::Error::Cancelled);
                    }
                }
            });
            (copier, tx, asked)
        }

        fn wait_for(h: &mut Harness<'static, State>, label: &str) {
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            loop {
                h.step();
                if h.query_by_label(label).is_some() {
                    return;
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "never showed {label:?}"
                );
                std::thread::sleep(Duration::from_millis(10));
            }
        }

        fn with_copier(copier: Copier) -> Sandbox {
            let mut s = running(Role::Owner { keep: false }, NetworkMode::Internet);
            s.copier = Some(copier);
            s
        }

        #[test]
        fn a_drop_starts_a_copy_and_shows_progress() {
            let (copier, tx, asked) = fake();
            let mut h = harness(with_copier(copier));
            drop_files(&mut h, &["a.txt", "b.txt", "photos"]);
            h.step();
            tx.send(Ok((45, 100))).unwrap();
            wait_for(&mut h, "Copying 3 items, 45%");
            h.get_by_label("Cancel");
            assert_eq!(
                *asked.lock().unwrap(),
                [
                    PathBuf::from("a.txt"),
                    PathBuf::from("b.txt"),
                    PathBuf::from("photos")
                ]
            );
            tx.send(Err(CopyReport::default())).unwrap();
            wait_for(&mut h, "Copied to the Desktop");
        }

        #[test]
        fn cancel_stops_the_copy() {
            let (copier, tx, _) = fake();
            let mut h = harness(with_copier(copier));
            drop_files(&mut h, &["big.iso"]);
            h.step();
            tx.send(Ok((10, 100))).unwrap();
            wait_for(&mut h, "Copying 1 item, 10%");
            h.get_by_label("Cancel").click();
            h.step();
            tx.send(Ok((20, 100))).unwrap();
            wait_for(&mut h, "Copy cancelled");
        }

        #[test]
        fn skipped_items_are_listed() {
            let (copier, tx, _) = fake();
            let mut h = harness(with_copier(copier));
            drop_files(&mut h, &["project"]);
            h.step();
            tx.send(Err(CopyReport {
                names: vec!["project".into()],
                bytes: 10,
                skipped: vec![
                    Skipped {
                        host: PathBuf::from("project").join("shortcut"),
                        why: SkipReason::Link,
                    },
                    Skipped {
                        host: PathBuf::from("project").join("locked"),
                        why: SkipReason::Unreadable,
                    },
                ],
            }))
            .unwrap();
            wait_for(&mut h, "Copied to the Desktop, 2 skipped");
            // A new list measures itself in its first frame.
            h.run_steps(2);
            h.get_by_label("shortcut: a link, not followed");
            h.get_by_label("locked: could not be read");
            // The list stays after the toolbar line goes, until it is closed.
            h.get_by_label("Close").click();
            h.run_steps(2);
            assert!(h.query_by_label("locked: could not be read").is_none());
        }

        #[test]
        fn a_drop_without_an_agent_explains_the_rebuild() {
            let mut h = harness(running(Role::Owner { keep: false }, NetworkMode::Internet));
            drop_files(&mut h, &["a.txt"]);
            h.run_steps(2);
            h.get_by_label("Rebuild the Ubuntu image to copy files in");
        }

        #[test]
        fn hovering_files_shows_the_drop_overlay() {
            let (copier, _tx, _) = fake();
            let mut h = harness(with_copier(copier));
            h.input_mut().hovered_files.push(egui::HoveredFile {
                path: Some(PathBuf::from("a.txt")),
                ..Default::default()
            });
            h.run_steps(2);
            h.get_by_label("Drop to copy into the sandbox");
        }
    }

    #[test]
    fn actual_size_toggle_and_starting_with_live_frame_render_cleanly() {
        let mut s = Sandbox::new("ubuntu", Role::Owner { keep: false }, NetworkMode::Internet);
        let ctx = egui::Context::default();
        let (mut display, _keep, _) = still_screen(&ctx);
        wait_for_screen(&mut display, &ctx);
        s.display = Some(display);
        s.phase = Phase::Starting {
            since: Instant::now() - Duration::from_secs(3),
        };
        let mut h = harness(s);
        h.get_by_label("Starting, 3 s");
        h.get_by_label_contains("Actual size").click();
        h.run_steps(2);
        assert!(h.state().0.actual_size);
    }

    #[test]
    fn saved_sandbox_title_and_toolbar_show_its_name() {
        let mut s = running(Role::Owner { keep: true }, NetworkMode::Internet);
        s.id = Some("ab12cd34".into());
        assert_eq!(s.title(), "Petribox - Ubuntu 26.04 (ab12cd34)");
        s.name = Some("dev-box".into());
        assert_eq!(s.title(), "Petribox - Ubuntu 26.04 (dev-box)");
        let h = harness(s);
        h.get_by_label("Saved: dev-box");
    }

    #[test]
    fn tools_and_copy_out_buttons_open_devtools_drawer() {
        let mut s = running(Role::Owner { keep: false }, NetworkMode::Internet);
        s.devtools.runner = Some(std::sync::Arc::new(|_, _| {
            Err(petribox_core::Error::Cancelled)
        }));
        let mut h = harness(s);
        assert!(!h.state().0.devtools.open);
        h.get_by_label_contains("Tools").click();
        h.run_steps(2);
        assert!(h.state().0.devtools.open);
        assert_eq!(h.state().0.devtools.tab, Tab::Run);
        h.query_all_by_label("Copy out").next().unwrap().click();
        h.run_steps(2);
        assert_eq!(h.state().0.devtools.tab, Tab::CopyOut);
        h.get_by_label("Browse...").click();
        h.run_steps(2);
        assert!(h.state().1.contains(&Out::PickCopyOutFolder));
    }

    #[test]
    fn custom_sandbox_hides_agent_tools_and_shows_installing_line() {
        let mut s = Sandbox::new("custom", Role::Viewer, NetworkMode::Internet);
        s.id = Some("ab12cd34".into());
        s.phase = Phase::Running;
        s.installing = true;
        assert!(!s.has_agent);
        assert_eq!(s.title(), "Petribox - Installing your own system");

        let h = harness(s);
        h.get_by_label(INSTALLING_NOTICE);
        assert!(h.query_by_label_contains("Copy in").is_none());
        assert!(h.query_by_label_contains("Copy out").is_none());
        assert!(h.query_by_label_contains("Tools").is_none());
        // Screenshot and Keys still work for custom sandboxes.
        h.get_by_label_contains("Screenshot");
        h.get_by_label_contains("Keys");
    }
}
