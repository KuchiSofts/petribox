//! The home page: pick a system, set it up when it is not, and start it.
//! Drawing returns what the user asked for; the window does the work.

use crate::setup::{JobKind, elapsed_text};
use crate::systems::{CardState, SystemCard};
use eframe::egui::{self, RichText};
use petribox_core::control::Status;
use petribox_engine_qemu::host_check::QEMU_DOWNLOAD_MB;

const CARD_WIDTH: f32 = 210.0;
const CARD_HEIGHT: f32 = 120.0;
/// The inner margin and the border around a card's content.
const CARD_FRAME: f32 = 2.0 * (12.0 + 2.0);
const CARD_GAP: f32 = 12.0;

/// How many cards fit side by side in `width`; at least one.
fn cards_per_row(width: f32) -> usize {
    let card = CARD_WIDTH + CARD_FRAME;
    (((width + CARD_GAP) / (card + CARD_GAP)).floor() as usize).max(1)
}
/// A long installer line is cut to this many characters on a card.
const DETAIL_CHARS: usize = 60;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    /// Start a sandbox of the system with this key.
    Start(String),
    /// Open a window on the running sandbox with this id.
    OpenWindow(String),
    Setup(JobKind),
    Cancel,
    OpenIssue(u32),
    /// A release page from the update notice.
    OpenRelease(String),
}

/// What the PC still needs before a sandbox can start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Host {
    Checking,
    Ready,
    NoQemu,
    HypervisorOff,
    RestartNeeded,
    /// QEMU cannot use the hypervisor for another reason; its words.
    Problem(String),
}

pub struct Picker {
    pub cards: Vec<SystemCard>,
    pub selected: usize,
    pub running: Vec<Status>,
    pub host: Host,
    /// A setup job is running, so no other may start.
    pub busy: bool,
    /// A line about QEMU's or the hypervisor's setup, while or after it runs.
    pub notice: Option<String>,
    /// A newer release than this build.
    pub update: Option<crate::update::Release>,
}

impl Picker {
    /// `last` is the system chosen last time, which starts selected.
    pub fn new(cards: Vec<SystemCard>, last: Option<&str>) -> Picker {
        let selected = last
            .and_then(|key| cards.iter().position(|card| card.key == key))
            .unwrap_or(0);
        Picker {
            cards,
            selected,
            running: Vec::new(),
            host: Host::Checking,
            busy: false,
            notice: None,
            update: None,
        }
    }

    pub fn selected_key(&self) -> &'static str {
        self.cards[self.selected].key
    }

    fn can_start(&self) -> bool {
        self.host == Host::Ready
            && matches!(self.cards[self.selected].state, CardState::Ready { .. })
    }

    pub fn ui(&mut self, ui: &mut egui::Ui) -> Option<Action> {
        let mut action = None;
        ui.heading("Pick a system");
        ui.add_space(8.0);
        if let Some(release) = &self.update {
            ui.horizontal(|ui| {
                ui.label(format!("Petribox {} is out.", release.tag));
                if ui.link("See what changed").clicked() {
                    action = Some(Action::OpenRelease(release.url.clone()));
                }
            });
            ui.add_space(8.0);
        }
        self.host_banner(ui, &mut action);
        // As many cards in a row as the window has room for. egui's own
        // wrapping cannot see a card's width before placing it.
        let per_row = cards_per_row(ui.available_width());
        ui.spacing_mut().item_spacing = egui::vec2(CARD_GAP, CARD_GAP);
        for row in (0..self.cards.len()).collect::<Vec<_>>().chunks(per_row) {
            ui.horizontal(|ui| {
                for &index in row {
                    self.card(ui, index, &mut action);
                }
            });
        }
        ui.add_space(16.0);
        let card = &self.cards[self.selected];
        let start = egui::Button::new(RichText::new(format!("Start {}", card.title)).strong())
            .min_size(egui::vec2(180.0, 36.0));
        let clicked = ui.add_enabled(self.can_start(), start).clicked();
        let enter = self.can_start() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        if clicked || enter {
            action = Some(Action::Start(card.key.to_string()));
        }
        self.running_list(ui, &mut action);
        action
    }

    fn host_banner(&self, ui: &mut egui::Ui, action: &mut Option<Action>) {
        let (text, offer) = match &self.host {
            Host::Checking | Host::Ready => (None, None),
            Host::NoQemu => (
                Some(
                    "Petribox runs each sandbox in QEMU, a free machine emulator. \
                     It is not on this PC yet."
                        .to_string(),
                ),
                Some((
                    format!("Download and install QEMU ({QEMU_DOWNLOAD_MB} MB)"),
                    JobKind::Qemu,
                )),
            ),
            Host::HypervisorOff => (
                Some(
                    "Sandboxes need the Windows Hypervisor Platform, a Windows feature that \
                     is turned off. Windows asks for permission, then needs a restart."
                        .to_string(),
                ),
                Some((
                    "Turn on Windows Hypervisor Platform".to_string(),
                    JobKind::Whp,
                )),
            ),
            Host::RestartNeeded => (
                Some(
                    "Restart Windows to finish turning on the Windows Hypervisor Platform."
                        .to_string(),
                ),
                None,
            ),
            Host::Problem(said) => (
                Some(format!("QEMU cannot use the Windows hypervisor: {said}")),
                None,
            ),
        };
        if text.is_none() && self.notice.is_none() {
            return;
        }
        egui::Frame::group(ui.style()).show(ui, |ui| {
            if let Some(text) = text {
                ui.label(text);
            }
            if let Some((label, kind)) = offer
                && ui
                    .add_enabled(!self.busy, egui::Button::new(label))
                    .clicked()
            {
                *action = Some(Action::Setup(kind));
            }
            if let Some(notice) = &self.notice {
                ui.label(RichText::new(notice).weak());
            }
        });
        ui.add_space(8.0);
    }

    fn card(&mut self, ui: &mut egui::Ui, index: usize, action: &mut Option<Action>) {
        let selected = index == self.selected;
        let stroke = if selected {
            egui::Stroke::new(2.0, ui.visuals().selection.stroke.color)
        } else {
            ui.visuals().widgets.noninteractive.bg_stroke
        };
        let (busy, host_ready) = (self.busy, self.host == Host::Ready);
        let card = &self.cards[index];
        let mut picked = false;
        egui::Frame::group(ui.style())
            .stroke(stroke)
            .inner_margin(12.0)
            .show(ui, |ui| {
                ui.set_width(CARD_WIDTH);
                ui.set_min_height(CARD_HEIGHT);
                ui.vertical(|ui| {
                    let title = RichText::new(card.title).strong().size(16.0);
                    picked = ui.selectable_label(selected, title).clicked();
                    if let Some(note) = card.note {
                        ui.label(RichText::new(note).weak());
                    }
                    ui.add_space(4.0);
                    card_body(ui, card, busy, host_ready, action);
                });
            });
        if picked
            || action.is_some()
                && !selected
                && matches!(action, Some(Action::Setup(JobKind::Image(_))))
        {
            self.selected = index;
        }
    }

    fn running_list(&self, ui: &mut egui::Ui, action: &mut Option<Action>) {
        if self.running.is_empty() {
            return;
        }
        ui.add_space(16.0);
        ui.label(RichText::new("Running").strong());
        for status in &self.running {
            ui.push_id(&status.id, |ui| {
                ui.horizontal(|ui| {
                    let name = status.persist.as_deref().unwrap_or(&status.id);
                    ui.label(format!("{} {name}", status.os));
                    ui.label(RichText::new(format!("up {}", elapsed_text(status.uptime_s))).weak());
                    if ui.button("Open window").clicked() {
                        *action = Some(Action::OpenWindow(status.id.clone()));
                    }
                });
            });
        }
    }
}

fn card_body(
    ui: &mut egui::Ui,
    card: &SystemCard,
    busy: bool,
    host_ready: bool,
    action: &mut Option<Action>,
) {
    let setup = || Action::Setup(JobKind::Image(card.key.to_string()));
    match &card.state {
        CardState::Ready { disk_gb, idle_mb } => {
            ui.label("Ready");
            ui.label(RichText::new(format!("{disk_gb:.1} GB, {idle_mb} MB when idle")).weak());
        }
        CardState::NotSetUp {
            download_mb,
            minutes,
        } => {
            let text = format!("Download and set up ({download_mb} MB, about {minutes} minutes)");
            let button = egui::Button::new(text).wrap();
            if ui.add_enabled(!busy && host_ready, button).clicked() {
                *action = Some(setup());
            }
        }
        CardState::SettingUp(progress) => {
            ui.label(&progress.stage);
            if let Some(fraction) = progress.fraction {
                ui.add(egui::ProgressBar::new(fraction).show_percentage());
            }
            if !progress.detail.is_empty() {
                let detail: String = progress.detail.chars().take(DETAIL_CHARS).collect();
                ui.add(egui::Label::new(RichText::new(detail).weak()).truncate());
            }
            ui.label(elapsed_text(progress.started.elapsed().as_secs()));
            if ui.button("Cancel").clicked() {
                *action = Some(Action::Cancel);
            }
        }
        CardState::Failed { message, log_tail } => {
            ui.colored_label(ui.visuals().error_fg_color, "Setup failed");
            ui.label(message);
            for line in log_tail {
                ui.add(egui::Label::new(RichText::new(line).monospace().small()).truncate());
            }
            if ui
                .add_enabled(!busy && host_ready, egui::Button::new("Try again"))
                .clicked()
            {
                *action = Some(setup());
            }
        }
        CardState::ComingSoon => {
            ui.label(RichText::new("Coming soon").weak());
            if let Some(issue) = card.issue
                && ui.link(format!("Issue #{issue}")).clicked()
            {
                *action = Some(Action::OpenIssue(issue));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::setup::Progress;
    use crate::systems::catalog;
    use egui_kittest::Harness;
    use egui_kittest::kittest::{NodeT, Queryable};
    use std::time::{Duration, Instant};

    type State = (Picker, Option<Action>);

    fn harness(picker: Picker) -> Harness<'static, State> {
        let mut harness = Harness::builder()
            .with_size([1024.0, 700.0])
            .with_context_setup(crate::theme::install_fonts)
            .build_ui_state(
                |ui, state: &mut State| {
                    if let Some(action) = state.0.ui(ui) {
                        state.1 = Some(action);
                    }
                },
                (picker, None),
            );
        harness.run();
        harness
    }

    fn ready_ubuntu() -> Vec<SystemCard> {
        let mut cards = catalog(&[]);
        cards[0].state = CardState::Ready {
            disk_gb: 2.1,
            idle_mb: 694,
        };
        cards
    }

    fn picker(cards: Vec<SystemCard>) -> Picker {
        let mut picker = Picker::new(cards, Some("ubuntu"));
        picker.host = Host::Ready;
        picker
    }

    #[test]
    fn cards_wrap_to_the_window_width() {
        assert_eq!(cards_per_row(1000.0), 4);
        assert_eq!(cards_per_row(1100.0), 4);
        assert_eq!(cards_per_row(1250.0), 5);
        assert_eq!(cards_per_row(100.0), 1, "a narrow window still shows one");
    }

    #[test]
    fn the_last_system_is_selected() {
        let p = Picker::new(catalog(&[]), Some("android"));
        assert_eq!(p.selected_key(), "android");
        let p = Picker::new(catalog(&[]), Some("gone"));
        assert_eq!(
            p.selected_key(),
            "ubuntu",
            "an unknown last system falls back"
        );
        let h = harness(picker(ready_ubuntu()));
        h.get_by_label("Start Ubuntu 26.04");
    }

    #[test]
    fn a_not_set_up_card_offers_download_and_set_up() {
        let mut h = harness(picker(catalog(&[])));
        h.get_by_label("Download and set up (845 MB, about 7 minutes)")
            .click();
        h.run();
        assert_eq!(
            h.state().1,
            Some(Action::Setup(JobKind::Image("ubuntu".into())))
        );
    }

    #[test]
    fn setting_up_shows_stage_progress_elapsed_and_cancel() {
        let mut cards = catalog(&[]);
        cards[0].state = CardState::SettingUp(Progress {
            stage: "Downloading Ubuntu".into(),
            detail: "420 MB".into(),
            fraction: Some(0.5),
            started: Instant::now().checked_sub(Duration::from_secs(75)).unwrap(),
        });
        let mut h = harness(picker(cards));
        h.get_by_label("Downloading Ubuntu");
        h.get_by_label("420 MB");
        h.get_by_label("1 min 15 s");
        let bar = h.get_by_role(egui::accesskit::Role::ProgressIndicator);
        assert_eq!(bar.accesskit_node().numeric_value(), Some(50.0));
        h.get_by_label("Cancel").click();
        h.run();
        assert_eq!(h.state().1, Some(Action::Cancel));
    }

    #[test]
    fn a_failed_card_shows_the_log_tail_and_try_again() {
        let mut cards = catalog(&[]);
        cards[0].state = CardState::Failed {
            message: "the installer stopped".into(),
            log_tail: vec!["E: Unable to fetch some archives".into()],
        };
        let mut h = harness(picker(cards));
        h.get_by_label("Setup failed");
        h.get_by_label("the installer stopped");
        h.get_by_label("E: Unable to fetch some archives");
        h.get_by_label("Try again").click();
        h.run();
        assert_eq!(
            h.state().1,
            Some(Action::Setup(JobKind::Image("ubuntu".into())))
        );
    }

    #[test]
    fn an_update_notice_links_to_the_release() {
        let url = "https://github.com/KuchiSofts/petribox/releases/tag/v0.2.0";
        let h = harness(picker(catalog(&[])));
        assert!(
            h.query_by_label_contains("is out").is_none(),
            "no notice without a release"
        );
        let mut p = picker(catalog(&[]));
        p.update = Some(crate::update::Release {
            tag: "v0.2.0".into(),
            url: url.into(),
        });
        let mut h = harness(p);
        h.get_by_label("Petribox v0.2.0 is out.");
        h.get_by_label("See what changed").click();
        h.run();
        assert_eq!(h.state().1, Some(Action::OpenRelease(url.into())));
    }

    #[test]
    fn coming_soon_cards_link_their_issue() {
        let mut h = harness(picker(ready_ubuntu()));
        assert_eq!(h.query_all_by_label("Coming soon").count(), 4);
        h.get_by_label("Your own media");
        h.get_by_label("Issue #4").click();
        h.run();
        assert_eq!(h.state().1, Some(Action::OpenIssue(4)));
    }

    #[test]
    fn enter_starts_the_selected_system() {
        let mut h = harness(picker(ready_ubuntu()));
        h.key_press(egui::Key::Enter);
        h.run();
        assert_eq!(h.state().1, Some(Action::Start("ubuntu".into())));

        // A system that is not ready does not start.
        let mut h = harness(picker(catalog(&[])));
        h.key_press(egui::Key::Enter);
        h.run();
        assert_eq!(h.state().1, None);
    }

    #[test]
    fn a_missing_qemu_asks_before_downloading() {
        let mut p = picker(ready_ubuntu());
        p.host = Host::NoQemu;
        let mut h = harness(p);
        assert_eq!(h.state().1, None, "nothing is downloaded without a click");
        h.get_by_label_contains("It is not on this PC yet");
        let start = h.get_by_label("Start Ubuntu 26.04");
        assert!(
            start.accesskit_node().is_disabled(),
            "no start without QEMU"
        );
        h.get_by_label("Download and install QEMU (197 MB)").click();
        h.run();
        assert_eq!(h.state().1, Some(Action::Setup(JobKind::Qemu)));
    }

    #[test]
    fn the_hypervisor_can_be_turned_on_and_then_needs_a_restart() {
        let mut p = picker(ready_ubuntu());
        p.host = Host::HypervisorOff;
        let mut h = harness(p);
        h.get_by_label("Turn on Windows Hypervisor Platform")
            .click();
        h.run();
        assert_eq!(h.state().1, Some(Action::Setup(JobKind::Whp)));
        let mut p = picker(ready_ubuntu());
        p.host = Host::RestartNeeded;
        let h = harness(p);
        h.get_by_label_contains("Restart Windows to finish");
    }

    #[test]
    fn running_sandboxes_are_listed_with_open_window() {
        let mut p = picker(ready_ubuntu());
        p.running = vec![
            serde_json::from_value(serde_json::json!({
                "id": "ab12cd34",
                "os": "ubuntu",
                "state": "ready",
                "persist": null,
                "pid": 1,
                "supervisor_pid": 2,
                "headless": false,
                "start_ms": 15000,
                "facts": null,
                "uptime_s": 180
            }))
            .unwrap(),
        ];
        let mut h = harness(p);
        h.get_by_label("ubuntu ab12cd34");
        h.get_by_label("up 3 min 0 s");
        h.get_by_label("Open window").click();
        h.run();
        assert_eq!(h.state().1, Some(Action::OpenWindow("ab12cd34".into())));
    }
}
