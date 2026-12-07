//! The sandbox window: the guest's screen, its toolbar, and what closing the
//! window does.

use crate::display::{self, Display};
use crate::screen::{self, Keyboard, combo};
use crate::theme;
use crate::toolbar::{Bar, Tool};
use eframe::egui::{self, Align2, Color32, RichText, Sense};
use petribox_core::spec::NetworkMode;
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

/// CPU and memory use in the guest, rounded as shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Usage {
    pub cpu_percent: u32,
    pub mem_used_mb: u64,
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
}

pub struct Sandbox {
    pub system: String,
    pub id: Option<String>,
    pub role: Role,
    pub phase: Phase,
    pub network: NetworkMode,
    pub usage: Option<Usage>,
    pub display: Option<Display>,
    keyboard: Keyboard,
    actual_size: bool,
    asking: Option<Ask>,
    /// The window is closing; let the close through.
    closing: bool,
    /// A short message at the bottom of the screen, and when it was set.
    notice: Option<(String, Instant)>,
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
            role,
            phase: Phase::Starting {
                since: Instant::now(),
            },
            network,
            usage: None,
            display: None,
            keyboard: Keyboard::default(),
            actual_size: false,
            asking: None,
            closing: false,
            notice: None,
        }
    }

    /// Shows `text` at the bottom of the screen for a few seconds.
    pub fn notice(&mut self, text: String) {
        self.notice = Some((text, Instant::now()));
    }

    /// The window title: `Petribox - Ubuntu 26.04 (<id>)`.
    pub fn title(&self) -> String {
        let system = crate::systems::title_of(&self.system);
        match &self.id {
            Some(id) => format!("Petribox - {system} ({id})"),
            None => format!("Petribox - {system}"),
        }
    }

    pub fn ui(&mut self, ui: &mut egui::Ui) -> Option<Out> {
        let mut out = None;
        if ui.input(|i| i.viewport().close_requested()) && !self.closing {
            out = self.close_requested(ui.ctx());
        }
        let screen_up = self.display.as_mut().is_some_and(|d| {
            d.update(ui.ctx());
            d.texture().is_some()
        });
        egui::Panel::top("sandbox toolbar")
            .exact_size(theme::TOOLBAR_HEIGHT)
            .show(ui, |ui| {
                let bar = Bar {
                    usage: self.usage,
                    network: self.network,
                    actual_size: &mut self.actual_size,
                    screen: screen_up,
                };
                match bar.ui(ui) {
                    Some(Tool::Screenshot) => out = Some(Out::Screenshot),
                    Some(Tool::Keys(keys)) => {
                        if let Some(d) = &self.display {
                            d.keys(&combo(&keys));
                        }
                    }
                    None => {}
                }
            });
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(Color32::BLACK))
            .show(ui, |ui| {
                self.screen(ui);
                self.overlay(ui);
                self.show_notice(ui);
            });
        if let Some(answer) = self.question(ui.ctx()) {
            out = Some(answer);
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

    fn question(&mut self, ctx: &egui::Context) -> Option<Out> {
        let ask = self.asking?;
        let mut answer = None;
        let mut cancel = false;
        egui::Modal::new(egui::Id::unique("close question")).show(ctx, |ui| {
            ui.set_max_width(380.0);
            match ask {
                Ask::DeleteEverything => {
                    ui.label(
                        RichText::new("Close and delete everything in this sandbox?").strong(),
                    );
                    ui.add_space(12.0);
                    ui.horizontal(|ui| {
                        if ui.button("Delete").clicked() {
                            answer = Some(Out::StopAndClose { force: true });
                        }
                        cancel = ui.button("Cancel").clicked();
                    });
                }
                Ask::WindowOrSandbox => {
                    ui.label(
                        RichText::new("Close the window only, or close the sandbox too?").strong(),
                    );
                    ui.add_space(12.0);
                    ui.horizontal(|ui| {
                        if ui.button("Close the window").clicked() {
                            answer = Some(Out::Close);
                        }
                        if ui.button("Close the sandbox").clicked() {
                            answer = Some(Out::StopAndClose { force: false });
                        }
                        cancel = ui.button("Cancel").clicked();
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
        let Some(display) = &mut self.display else {
            return;
        };
        let (Some(texture), Some(size)) = (display.texture().map(|t| t.id()), display.size())
        else {
            return;
        };
        let space = ui.available_rect_before_wrap();
        let ppp = ui.ctx().pixels_per_point();
        let view = screen::fit(space, size, ppp, self.actual_size);
        let id = ui.scope_id().with("guest screen");
        let response = ui.interact(space, id, Sense::click_and_drag());
        ui.painter_at(space).image(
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
            // Tab, the arrows and Escape belong to the guest.
            ui.memory_mut(|m| {
                m.set_focus_lock_filter(
                    id,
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

    fn show_notice(&mut self, ui: &mut egui::Ui) {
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
            .fixed_pos(ui.max_rect().center_bottom() - egui::vec2(0.0, 16.0))
            .pivot(Align2::CENTER_BOTTOM)
            .interactable(false)
            .show(ui.ctx(), |ui| {
                egui::Frame::popup(ui.style()).show(ui, |ui| ui.label(text.as_str()));
            });
    }

    fn overlay(&self, ui: &mut egui::Ui) {
        let text = match &self.phase {
            Phase::Starting { since } => format!("Starting, {} s", since.elapsed().as_secs()),
            Phase::Failed(why) => why.clone(),
            Phase::Ended => "The sandbox has closed.".to_string(),
            Phase::Running => match self.display.as_ref().and_then(Display::ended) {
                Some(why) => why,
                None if self.display.as_ref().is_some_and(|d| d.texture().is_some()) => return,
                None => "Connecting to the screen".to_string(),
            },
        };
        let colour = match self.phase {
            Phase::Failed(_) => ui.visuals().error_fg_color,
            _ => Color32::from_gray(220),
        };
        let rect = ui.max_rect();
        egui::Area::new(egui::Id::unique("sandbox overlay"))
            .fixed_pos(rect.center())
            .pivot(Align2::CENTER_CENTER)
            .interactable(false)
            .show(ui.ctx(), |ui| {
                ui.label(RichText::new(text).size(18.0).color(colour));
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
            .with_context_setup(crate::theme::install_fonts)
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
        h.get_by_label("Network: host").hover();
        h.run_steps(3);
        h.get_by_label("This sandbox can reach this PC and your local network");
        let h = harness(running(Role::Viewer, NetworkMode::Internet));
        h.get_by_label("Network: internet");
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
}
