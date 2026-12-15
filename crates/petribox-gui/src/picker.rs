//! The home page: pick a system, tune its hardware and network, set it up
//! when needed, manage running and saved sandboxes, and start it. Drawing
//! returns what the user asked for; the window does the work.

use crate::settings::{Settings, Theme};
use crate::setup::{CustomInstallOptions, JobKind, elapsed_text};
use crate::systems::{CardState, SystemCard};
use crate::theme::{self, Palette};
use eframe::egui::{self, CornerRadius, Margin, RichText, Stroke};
use petribox_core::config::MAX_CPU_NAME;
use petribox_core::control::{State, Status};
use petribox_core::images::KeptSandbox;
use petribox_core::paths::scrub;
use petribox_core::spec::{GuestOs, NetworkMode, SystemKind};
use petribox_engine_qemu::host_check::QEMU_DOWNLOAD_MB;
use petribox_engine_qemu::image_custom::check_iso;
use petribox_engine_qemu::image_windows::{Answer, Edition, LICENSE_NOTICE, Trim};
use std::path::PathBuf;

const CARD_WIDTH: f32 = 216.0;
const CARD_HEIGHT: f32 = 128.0;
/// The inner margin and the border around a card's content.
const CARD_FRAME: f32 = 2.0 * (14.0 + 2.0);
const CARD_GAP: f32 = 12.0;
/// A long installer line is cut to this many characters on a card.
const DETAIL_CHARS: usize = 60;

const MEMORY_OPTIONS: [&str; 5] = ["1G", "2G", "4G", "8G", "16G"];
const DISPLAY_OPTIONS: [&str; 4] = ["1280x720", "1600x900", "1920x1080", "2560x1440"];
const CPU_PRESETS: [(&str, Option<&str>); 3] = [
    ("Host CPU", None),
    (
        "Intel Core i5-8250U",
        Some("Intel(R) Core(TM) i5-8250U CPU @ 1.60GHz"),
    ),
    (
        "Intel Core i7-10700",
        Some("Intel(R) Core(TM) i7-10700 CPU @ 2.90GHz"),
    ),
];

/// How many cards fit side by side in `width`; at least one.
fn cards_per_row(width: f32) -> usize {
    let card = CARD_WIDTH + CARD_FRAME;
    (((width + CARD_GAP) / (card + CARD_GAP)).floor() as usize).max(1)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    /// Start a throwaway sandbox of the system with this key.
    Start(String),
    /// Start a saved sandbox of `os` keeping its disk under `name`.
    StartKept { os: String, name: String },
    /// Open a `.toml` config file to launch a custom or persistent sandbox.
    OpenConfig,
    /// Pack the saved sandbox with this name into a `.petribox` file.
    ShareSandbox(String),
    /// Open a `.petribox` file as a saved sandbox.
    OpenShared,
    /// Open Windows' file picker to choose an `.iso` file for "Your own system".
    PickCustomIso,
    /// Open a window on the running sandbox with this id.
    OpenWindow(String),
    /// Stop the running sandbox with this id.
    StopSandbox { id: String, force: bool },
    /// Stop every running sandbox.
    StopAllSandboxes,
    /// Re-run the host QEMU and hypervisor check.
    RecheckHost,
    /// Run a setup, build, rebuild, remove, or reset job.
    Setup(JobKind),
    /// Cancel the running setup job.
    Cancel,
    /// Load and show the full build log for a system.
    ViewBuildLog(String),
    /// Open a GitHub issue in the browser.
    OpenIssue(u32),
    /// A release page from the update notice.
    OpenRelease(String),
    /// Theme changed in Settings; apply immediately and save.
    ApplyTheme(Theme),
    /// Settings or per-system hardware/network choice changed; save now.
    SaveSettings,
    /// Manually check GitHub for a newer release.
    CheckUpdateNow,
    /// Install the newer release via `petri update --yes --json`.
    InstallUpdate,
    /// Close the app and open the newly installed one.
    RestartApp,
    /// User confirmed closing Petribox while a hand install is running.
    ConfirmCloseDuringInstall,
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

/// Confirmation dialog for destructive or license-gated actions in the picker.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Confirm {
    RemoveImage { key: String, title: String },
    RebuildImage { key: String, title: String },
    AcceptLicense { kind: JobKind, title: String },
    ResetSandbox { name: String },
    StopAll { count: usize },
    CloseDuringInstall,
}

fn requires_license(key: &str) -> bool {
    key == "windows11"
}

const ONE_WINDOWS11_HINT: &str =
    "One Windows 11 sandbox runs at a time (evaluation license). Close the running one first.";

const CUSTOM_DISK_OPTIONS: [&str; 4] = ["32G", "64G", "100G", "200G"];

/// Text that is never printed, such as a product key.
#[derive(Clone, Default, PartialEq, Eq)]
struct HiddenText(String);

impl std::fmt::Debug for HiddenText {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(if self.0.is_empty() {
            "(empty)"
        } else {
            "(hidden)"
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct CustomInstallDialog {
    iso: Option<PathBuf>,
    kind: SystemKind,
    firmware: String,
    disk_size: String,
    network: NetworkMode,
    /// For Windows 8 or later: `None` installs by hand, as for any system.
    trim: Option<Trim>,
    edition: Edition,
    key: HiddenText,
    language: String,
    error: Option<String>,
}

impl CustomInstallDialog {
    /// A trimmed Windows install: Windows 8 or later with a trim level.
    fn trimmed(&self) -> Option<Trim> {
        self.trim.filter(|_| self.kind == SystemKind::Windows)
    }

    /// What goes into the answer file, checked.
    fn answer(&self) -> petribox_core::Result<Option<Answer>> {
        let Some(trim) = self.trimmed() else {
            return Ok(None);
        };
        let key = Some(self.key.0.trim().to_string()).filter(|k| !k.is_empty());
        Answer::new(self.edition, key, self.language.trim(), trim).map(Some)
    }
}

impl Default for CustomInstallDialog {
    fn default() -> CustomInstallDialog {
        CustomInstallDialog {
            iso: None,
            kind: SystemKind::Other,
            firmware: "uefi".into(),
            disk_size: "64G".into(),
            network: NetworkMode::Internet,
            trim: Some(Trim::Super),
            edition: Edition::Pro,
            key: HiddenText::default(),
            language: "en-US".into(),
            error: None,
        }
    }
}

pub struct Picker {
    pub cards: Vec<SystemCard>,
    pub selected: usize,
    pub running: Vec<Status>,
    pub kept: Vec<KeptSandbox>,
    pub host: Host,
    pub host_cpus: u32,
    /// A setup job is running, so no other may start.
    pub busy: bool,
    /// A line about QEMU's, the hypervisor's, or a sandbox action's status.
    pub notice: Option<String>,
    /// A newer release than this build.
    pub update: Option<crate::update::Release>,
    /// True while `petri update --yes --json` is running in the background.
    pub installing_update: bool,
    /// The release installed while the app runs; it shows until a restart.
    pub update_installed: Option<String>,
    /// That release was checked against the checksums only.
    pub update_unattested: bool,
    /// Redacted data folder path shown in Settings.
    pub data_folder: String,
    /// Whether the Settings modal is open.
    pub show_settings: bool,
    /// Full build log modal: (system title, log text).
    pub build_log: Option<(String, String)>,
    show_hardware: bool,
    show_network: bool,
    show_storage: bool,
    keep_files: bool,
    keep_name: String,
    confirm: Option<Confirm>,
    custom_install: Option<CustomInstallDialog>,
    /// Remembers the last custom ISO choices so "Try again" restores them.
    last_custom_install: Option<CustomInstallDialog>,
}

impl Picker {
    /// `last` is the system chosen last time, which starts selected.
    pub fn new(cards: Vec<SystemCard>, last: Option<&str>) -> Picker {
        let selected = last
            .and_then(|key| {
                cards
                    .iter()
                    .position(|card| card.key == key && card.state != CardState::ComingSoon)
            })
            .unwrap_or(0);
        Picker {
            cards,
            selected,
            running: Vec::new(),
            kept: Vec::new(),
            host: Host::Checking,
            host_cpus: petribox_core::os::host_cpus(),
            busy: false,
            notice: None,
            update: None,
            installing_update: false,
            update_installed: None,
            update_unattested: false,
            data_folder: String::new(),
            show_settings: false,
            build_log: None,
            show_hardware: false,
            show_network: false,
            show_storage: false,
            keep_files: false,
            keep_name: String::new(),
            confirm: None,
            custom_install: None,
            last_custom_install: None,
        }
    }

    /// Asks the user before closing Petribox while a hand ISO install is running.
    pub fn ask_close_install(&mut self) {
        self.confirm = Some(Confirm::CloseDuringInstall);
    }

    /// Sets the `.iso` file chosen in Windows' file dialog for the custom install modal.
    pub fn set_custom_iso(&mut self, path: PathBuf) {
        let dialog = self.custom_install.get_or_insert_with(Default::default);
        match check_iso(&path) {
            Ok(()) => {
                dialog.iso = Some(path);
                dialog.error = None;
            }
            Err(e) => {
                dialog.iso = None;
                dialog.error = Some(scrub(&e.to_string()));
            }
        }
    }

    pub fn selected_key(&self) -> &'static str {
        self.cards[self.selected].key
    }

    fn valid_keep_name(&self) -> Option<&str> {
        let trimmed = self.keep_name.trim();
        (self.keep_files && petribox_core::config::check_sandbox_name(trimmed).is_ok())
            .then_some(trimmed)
    }

    fn windows11_running(&self) -> bool {
        self.running.iter().any(|s| s.os == GuestOs::Windows11)
    }

    fn blocked_by_single_copy(&self, key: &str) -> bool {
        key == "windows11" && self.windows11_running()
    }

    fn can_start(&self) -> bool {
        self.host == Host::Ready
            && matches!(self.cards[self.selected].state, CardState::Ready { .. })
            && !self.blocked_by_single_copy(self.cards[self.selected].key)
            && (!self.keep_files || self.valid_keep_name().is_some())
    }

    fn is_image_ready(&self, key: &str) -> bool {
        self.cards
            .iter()
            .any(|c| c.key == key && matches!(c.state, CardState::Ready { .. }))
    }

    /// What to start when `key`'s first setup has ended, with the same rules
    /// as the Start button: a ready PC and image, the one-copy rule, and a
    /// valid name when Keep my files is on. None starts nothing.
    pub fn auto_start_action(&self, key: &str) -> Option<Action> {
        let ready = self.host == Host::Ready && self.is_image_ready(key);
        let named = !self.keep_files || self.valid_keep_name().is_some();
        (ready && named && !self.blocked_by_single_copy(key)).then(|| self.start_action_for(key))
    }

    fn start_action_for(&self, key: &str) -> Action {
        match self.valid_keep_name() {
            Some(name) => Action::StartKept {
                os: key.to_string(),
                name: name.to_string(),
            },
            None => Action::Start(key.to_string()),
        }
    }

    fn modal_open(&self) -> bool {
        self.show_settings
            || self.build_log.is_some()
            || self.confirm.is_some()
            || self.custom_install.is_some()
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, settings: &mut Settings) -> Option<Action> {
        let p = Palette::of(ui);
        let mut action = None;

        // Keyboard navigation when no modal or text input is active.
        let editing_text = ui.ctx().egui_wants_keyboard_input();
        if !self.modal_open() && !editing_text {
            let step = if ui.input(|i| i.key_pressed(egui::Key::ArrowRight)) {
                1
            } else if ui.input(|i| i.key_pressed(egui::Key::ArrowLeft)) {
                self.cards.len().saturating_sub(1)
            } else {
                0
            };
            if step > 0 {
                // Systems that are not there yet have no card to land on.
                let mut next = self.selected;
                for _ in 0..self.cards.len() {
                    next = (next + step) % self.cards.len();
                    if self.cards[next].state != CardState::ComingSoon {
                        self.selected = next;
                        break;
                    }
                }
            }
        }
        if self.modal_open() && ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.show_settings = false;
            self.build_log = None;
            self.confirm = None;
            self.custom_install = None;
        }

        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                egui::Frame::NONE
                    .inner_margin(Margin::symmetric(24, 18))
                    .show(ui, |ui| {
                        self.update_banner(ui, p, &mut action);
                        self.host_banner(ui, p, &mut action);

                        ui.label(RichText::new("Pick a system").size(22.0).strong());
                        ui.add_space(2.0);
                        let lifetime = if self.keep_files {
                            "This sandbox keeps its files when you close it."
                        } else {
                            "Each sandbox starts clean and is deleted when you close it."
                        };
                        ui.label(RichText::new(lifetime).size(13.0).color(p.text_muted));
                        ui.add_space(14.0);

                        // Responsive card grid.
                        let per_row = cards_per_row(ui.available_width());
                        let (shown, later): (Vec<usize>, Vec<usize>) = (0..self.cards.len())
                            .partition(|&i| self.cards[i].state != CardState::ComingSoon);
                        ui.scope(|ui| {
                            ui.spacing_mut().item_spacing = egui::vec2(CARD_GAP, CARD_GAP);
                            for row in shown.chunks(per_row) {
                                ui.horizontal(|ui| {
                                    for &index in row {
                                        self.card(ui, index, p, &mut action);
                                    }
                                });
                            }
                        });

                        if !later.is_empty() {
                            ui.add_space(10.0);
                            ui.horizontal_wrapped(|ui| {
                                ui.label(
                                    RichText::new("Coming later:")
                                        .size(12.5)
                                        .color(p.text_muted),
                                );
                                for &i in &later {
                                    let card = &self.cards[i];
                                    let hint = card
                                        .issue
                                        .map(|n| format!("Follow issue #{n}."))
                                        .unwrap_or_default();
                                    let name = match card.note {
                                        Some(note) => {
                                            format!("{} ({})", card.title, note.to_lowercase())
                                        }
                                        None => card.title.to_string(),
                                    };
                                    let link =
                                        ui.link(RichText::new(name).size(12.5).color(p.accent));
                                    let link = if hint.is_empty() {
                                        link
                                    } else {
                                        link.on_hover_text(hint)
                                    };
                                    if link.clicked()
                                        && let Some(n) = card.issue
                                    {
                                        action = Some(Action::OpenIssue(n));
                                    }
                                }
                            });
                        }

                        ui.add_space(16.0);
                        self.config_panel(ui, settings, p, &mut action);

                        ui.add_space(16.0);
                        self.action_footer(ui, p, editing_text, &mut action);

                        self.running_list(ui, p, &mut action);
                        self.kept_list(ui, p, &mut action);
                    });
            });

        self.settings_modal(ui.ctx(), settings, p, &mut action);
        self.confirm_modal(ui.ctx(), p, &mut action);
        self.custom_install_modal(ui.ctx(), p, &mut action);
        self.build_log_modal(ui.ctx(), p);

        action
    }

    fn update_banner(&mut self, ui: &mut egui::Ui, p: Palette, action: &mut Option<Action>) {
        if let Some(tag) = &self.update_installed {
            egui::Frame::NONE
                .fill(p.accent_bg)
                .stroke(Stroke::new(1.0, p.accent))
                .corner_radius(CornerRadius::same(8))
                .inner_margin(Margin::symmetric(14, 8))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(format!("Petribox {tag} is installed."))
                                .strong()
                                .color(p.text),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .add_enabled(
                                    !self.busy,
                                    theme::primary_button("Restart now", egui::vec2(0.0, 24.0), p),
                                )
                                .on_disabled_hover_text("Wait for the setup to finish")
                                .clicked()
                            {
                                *action = Some(Action::RestartApp);
                            }
                        });
                    });
                    if self.update_unattested {
                        ui.label(
                            RichText::new(
                                "It was checked against the release checksums only. Install the GitHub CLI to also check that Petribox's release workflow built it.",
                            )
                            .small()
                            .color(p.text_muted),
                        );
                    }
                });
            ui.add_space(10.0);
            return;
        }
        let Some(release) = self.update.clone() else {
            return;
        };
        let mut dismiss = false;
        let can_install = !self.busy && !self.installing_update;
        egui::Frame::NONE
            .fill(p.accent_bg)
            .stroke(Stroke::new(1.0, p.accent))
            .corner_radius(CornerRadius::same(8))
            .inner_margin(Margin::symmetric(14, 8))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format!("Petribox {} is out.", release.tag))
                            .strong()
                            .color(p.text),
                    );
                    if ui.link("See what changed").clicked() {
                        *action = Some(Action::OpenRelease(release.url.clone()));
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .add_enabled(
                                !self.installing_update,
                                egui::Button::new("Dismiss").small(),
                            )
                            .clicked()
                        {
                            dismiss = true;
                        }
                        let label = if self.installing_update {
                            "Installing..."
                        } else {
                            "Install"
                        };
                        if ui
                            .add_enabled(
                                can_install,
                                theme::primary_button(label, egui::vec2(0.0, 24.0), p),
                            )
                            .clicked()
                        {
                            *action = Some(Action::InstallUpdate);
                        }
                    });
                });
            });
        if dismiss {
            self.update = None;
        }
        ui.add_space(10.0);
    }

    fn host_banner(&mut self, ui: &mut egui::Ui, p: Palette, action: &mut Option<Action>) {
        let (title, text, offer, is_warning) = match &self.host {
            Host::Checking | Host::Ready => (None, None, None, false),
            Host::NoQemu => (
                Some("Engine required"),
                Some(
                    "Petribox runs each sandbox in QEMU, a free machine emulator. \
                     It is not on this PC yet (197 MB download, about 1.2 GB on disk once installed)."
                        .to_string(),
                ),
                Some((
                    format!("Download and install QEMU ({QEMU_DOWNLOAD_MB} MB)"),
                    JobKind::Qemu,
                )),
                true,
            ),
            Host::HypervisorOff => (
                Some("Hypervisor required"),
                Some(
                    "Sandboxes need the Windows Hypervisor Platform, a built-in Windows feature \
                     that lets QEMU run virtual machines at full speed. Windows asks for \
                     administrator permission, then needs a restart."
                        .to_string(),
                ),
                Some((
                    "Turn on Windows Hypervisor Platform".to_string(),
                    JobKind::Whp,
                )),
                true,
            ),
            Host::RestartNeeded => (
                Some("Restart required"),
                Some(
                    "Restart Windows to finish turning on the Windows Hypervisor Platform."
                        .to_string(),
                ),
                None,
                true,
            ),
            Host::Problem(said) => (
                Some("Hypervisor problem"),
                Some(format!("QEMU cannot use the Windows hypervisor: {said}")),
                None,
                true,
            ),
        };
        if text.is_none() && self.notice.is_none() {
            return;
        }
        let (fill, stroke) = if is_warning {
            (p.amber_bg, Stroke::new(1.0, p.amber))
        } else {
            (p.surface, Stroke::new(1.0, p.border))
        };
        egui::Frame::NONE
            .fill(fill)
            .stroke(stroke)
            .corner_radius(CornerRadius::same(8))
            .inner_margin(Margin::symmetric(14, 10))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                if let Some(title) = title {
                    ui.label(RichText::new(title).strong().color(p.amber));
                }
                if let Some(text) = text {
                    ui.label(text);
                }
                if let Some((label, kind)) = offer {
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        if ui
                            .add_enabled(
                                !self.busy,
                                theme::primary_button(label, egui::vec2(0.0, 30.0), p),
                            )
                            .clicked()
                        {
                            *action = Some(Action::Setup(kind));
                        }
                        if self.busy && ui.button("Cancel").clicked() {
                            *action = Some(Action::Cancel);
                        }
                        if !self.busy && ui.button("Re-check").clicked() {
                            *action = Some(Action::RecheckHost);
                        }
                    });
                } else if is_warning && !self.busy {
                    ui.add_space(6.0);
                    if ui.button("Re-check").clicked() {
                        *action = Some(Action::RecheckHost);
                    }
                }
                if let Some(notice) = self.notice.clone() {
                    let mut clear = false;
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
                        if !self.busy && ui.small_button("Dismiss").clicked() {
                            clear = true;
                        }
                        ui.with_layout(egui::Layout::top_down(egui::Align::LEFT), |ui| {
                            ui.add(
                                egui::Label::new(RichText::new(&notice).color(p.text_muted)).wrap(),
                            );
                        });
                    });
                    if clear {
                        self.notice = None;
                    }
                }
            });
        ui.add_space(12.0);
    }

    fn card(&mut self, ui: &mut egui::Ui, index: usize, p: Palette, action: &mut Option<Action>) {
        let selected = index == self.selected;
        let coming_soon = matches!(self.cards[index].state, CardState::ComingSoon);
        let approx_rect = egui::Rect::from_min_size(
            ui.cursor().min,
            egui::vec2(CARD_WIDTH + CARD_FRAME, CARD_HEIGHT + CARD_FRAME),
        );
        let hovered = !selected
            && !coming_soon
            && !self.modal_open()
            && ui.rect_contains_pointer(approx_rect);
        let fill = if selected {
            p.surface_hover
        } else if coming_soon {
            p.surface_alt
        } else {
            p.surface
        };
        let stroke = if selected {
            Stroke::new(2.0, p.accent)
        } else if hovered {
            Stroke::new(1.5, p.text_muted)
        } else {
            Stroke::new(1.0, p.border)
        };
        let (busy, host_ready) = (self.busy, self.host == Host::Ready);
        let card = &self.cards[index];
        let mut picked = false;
        let mut confirm = None;
        let mut open_custom_iso = false;

        let frame_resp = egui::Frame::NONE
            .fill(fill)
            .stroke(stroke)
            .corner_radius(CornerRadius::same(10))
            .inner_margin(Margin::same(14))
            .show(ui, |ui| {
                ui.set_width(CARD_WIDTH);
                ui.set_min_height(CARD_HEIGHT);
                ui.vertical(|ui| {
                    ui.horizontal(|ui| {
                        theme::dish(ui, card.key, dish_mark(card), coming_soon, p);
                        ui.add_space(4.0);
                        let title = RichText::new(card.title)
                            .strong()
                            .size(16.0)
                            .color(if coming_soon { p.text_muted } else { p.text });
                        let title_resp =
                            ui.add(egui::Label::new(title).sense(egui::Sense::click()));
                        // Read out as a choice with its selected state.
                        title_resp.widget_info(|| {
                            egui::WidgetInfo::selected(
                                egui::Role::Button,
                                true,
                                selected,
                                card.title,
                            )
                        });
                        if title_resp.clicked() {
                            picked = true;
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if matches!(card.state, CardState::Ready { .. }) {
                                // A quiet button: the card is the thing to look at.
                                let quiet = &mut ui.visuals_mut().widgets.inactive;
                                quiet.weak_bg_fill = egui::Color32::TRANSPARENT;
                                quiet.bg_stroke = Stroke::NONE;
                                ui.menu_button(
                                    RichText::new("...").strong().size(15.0).color(p.text),
                                    |ui| {
                                        if card.key != "custom" {
                                            if ui
                                                .add_enabled(
                                                    !busy,
                                                    egui::Button::new("Rebuild image"),
                                                )
                                                .clicked()
                                            {
                                                confirm = Some(Confirm::RebuildImage {
                                                    key: card.key.to_string(),
                                                    title: card.title.to_string(),
                                                });
                                                ui.close();
                                            }
                                            if ui.button("View build log").clicked() {
                                                *action = Some(Action::ViewBuildLog(
                                                    card.key.to_string(),
                                                ));
                                                ui.close();
                                            }
                                            ui.separator();
                                        }
                                        if ui
                                            .add_enabled(
                                                !busy,
                                                egui::Button::new(
                                                    RichText::new("Remove image").color(p.danger),
                                                ),
                                            )
                                            .clicked()
                                        {
                                            confirm = Some(Confirm::RemoveImage {
                                                key: card.key.to_string(),
                                                title: card.title.to_string(),
                                            });
                                            ui.close();
                                        }
                                    },
                                );
                            }
                        });
                    });
                    ui.add_space(8.0);
                    if let Some(note) = card.note {
                        ui.label(RichText::new(note).size(12.0).color(p.text_muted));
                    }
                    card_body(
                        ui,
                        card,
                        busy,
                        host_ready,
                        p,
                        action,
                        &mut confirm,
                        &mut open_custom_iso,
                    );
                });
            })
            .response;

        // Clicking empty space on the card selects it without stealing clicks from
        // buttons, links, or menus inside the card. Double-clicking a ready card starts it.
        if !picked
            && confirm.is_none()
            && !open_custom_iso
            && action.is_none()
            && !self.modal_open()
            && frame_resp.contains_pointer()
        {
            if ui.input(|i| {
                i.pointer
                    .button_double_clicked(egui::PointerButton::Primary)
            }) && host_ready
                && matches!(self.cards[index].state, CardState::Ready { .. })
                && !self.blocked_by_single_copy(self.cards[index].key)
                && (!self.keep_files || self.valid_keep_name().is_some())
            {
                picked = true;
                *action = Some(self.start_action_for(self.cards[index].key));
            } else if ui.input(|i| i.pointer.primary_clicked()) {
                picked = true;
            }
        }
        let started_license = matches!(confirm, Some(Confirm::AcceptLicense { .. }));
        if let Some(c) = confirm {
            self.confirm = Some(c);
        }
        if open_custom_iso {
            self.custom_install = Some(self.last_custom_install.clone().unwrap_or_default());
        }
        if picked
            || (!selected
                && (started_license
                    || open_custom_iso
                    || matches!(
                        action,
                        Some(Action::Setup(JobKind::Image(_) | JobKind::RebuildImage(_)))
                    )))
        {
            self.selected = index;
        }
    }

    fn config_panel(
        &mut self,
        ui: &mut egui::Ui,
        settings: &mut Settings,
        p: Palette,
        action: &mut Option<Action>,
    ) {
        let key = self.cards[self.selected].key;
        if matches!(self.cards[self.selected].state, CardState::ComingSoon) {
            return;
        }
        let mut choice = settings.per_system.get(key).cloned().unwrap_or_default();
        let mut changed = false;

        let default_cpus = 4u32.min(self.host_cpus.max(1));
        let cpus = choice
            .cpus
            .unwrap_or(default_cpus)
            .clamp(1, self.host_cpus.max(1));
        let memory = choice.memory.as_deref().unwrap_or("4G").to_string();
        let display = choice.display.as_deref().unwrap_or("1920x1080").to_string();
        let cpu_summary = match choice.cpu_name.as_deref().filter(|s| !s.is_empty()) {
            Some(name) => name.to_string(),
            None => "Host CPU".to_string(),
        };
        let net_mode = match choice.network.as_deref() {
            Some("none") => NetworkMode::None,
            Some("host") => NetworkMode::Host,
            _ => NetworkMode::Internet,
        };

        egui::Frame::NONE
            .fill(p.surface)
            .stroke(Stroke::new(1.0, p.border))
            .corner_radius(CornerRadius::same(10))
            .inner_margin(Margin::symmetric(16, 12))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());

                // Hardware summary row
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Hardware").strong());
                    ui.label(
                        RichText::new(format!(
                            "{cpus} CPUs  ·  {memory}  ·  {display}  ·  {cpu_summary}"
                        ))
                        .color(p.text_muted),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let label = if self.show_hardware {
                            "Hide"
                        } else {
                            "Customize"
                        };
                        if ui.small_button(label).clicked() {
                            self.show_hardware = !self.show_hardware;
                            if self.show_hardware {
                                self.show_network = false;
                                self.show_storage = false;
                            }
                        }
                    });
                });

                if self.show_hardware {
                    ui.add_space(8.0);
                    ui.separator();
                    ui.add_space(6.0);

                    // Smart presets
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new("Presets:").color(p.text_muted).size(12.5));
                        if ui.small_button("Default (4c / 4G)").clicked() {
                            choice.cpus = Some(4u32.min(self.host_cpus.max(1)));
                            choice.memory = Some("4G".into());
                            choice.display = Some("1920x1080".into());
                            choice.cpu_name = None;
                            changed = true;
                        }
                        if ui.small_button("Light laptop (2c / 2G)").clicked() {
                            choice.cpus = Some(2u32.min(self.host_cpus.max(1)));
                            choice.memory = Some("2G".into());
                            choice.display = Some("1280x720".into());
                            choice.cpu_name =
                                Some("Intel(R) Core(TM) i5-8250U CPU @ 1.60GHz".into());
                            changed = true;
                        }
                        if ui.small_button("Workstation (6c / 8G)").clicked() {
                            choice.cpus = Some(6u32.min(self.host_cpus.max(1)));
                            choice.memory = Some("8G".into());
                            choice.display = Some("1920x1080".into());
                            choice.cpu_name = None;
                            changed = true;
                        }
                        let customized = choice.cpus.is_some()
                            || choice.memory.is_some()
                            || choice.display.is_some()
                            || choice.cpu_name.is_some();
                        if customized && ui.small_button("Reset to defaults").clicked() {
                            choice.cpus = None;
                            choice.memory = None;
                            choice.display = None;
                            choice.cpu_name = None;
                            changed = true;
                        }
                    });

                    ui.add_space(6.0);
                    egui::Grid::new("hardware_grid")
                        .num_columns(2)
                        .spacing([16.0, 8.0])
                        .show(ui, |ui| {
                            // CPUs
                            ui.label(RichText::new("CPUs").color(p.text_muted));
                            ui.horizontal(|ui| {
                                let max_cpus = self.host_cpus.max(1);
                                let mut opts: Vec<u32> = [1, 2, 4, 6, 8, 12, 16]
                                    .into_iter()
                                    .filter(|&n| n <= max_cpus)
                                    .collect();
                                if !opts.contains(&max_cpus) && max_cpus <= 32 {
                                    opts.push(max_cpus);
                                }
                                for n in opts {
                                    if ui.selectable_label(cpus == n, format!("{n}")).clicked() {
                                        choice.cpus = Some(n);
                                        changed = true;
                                    }
                                }
                            });
                            ui.end_row();

                            // Memory
                            ui.label(RichText::new("Memory").color(p.text_muted));
                            ui.vertical(|ui| {
                                ui.horizontal(|ui| {
                                    for opt in MEMORY_OPTIONS {
                                        if ui.selectable_label(memory == opt, opt).clicked() {
                                            choice.memory = Some(opt.to_string());
                                            changed = true;
                                        }
                                    }
                                });
                                if memory == "16G" {
                                    ui.label(
                                        RichText::new(
                                            "High memory - make sure this PC has enough free RAM.",
                                        )
                                        .size(11.5)
                                        .color(p.amber),
                                    );
                                }
                            });
                            ui.end_row();

                            // Display
                            ui.label(RichText::new("Screen").color(p.text_muted));
                            ui.horizontal(|ui| {
                                for opt in DISPLAY_OPTIONS {
                                    if ui.selectable_label(display == opt, opt).clicked() {
                                        choice.display = Some(opt.to_string());
                                        changed = true;
                                    }
                                }
                            });
                            ui.end_row();

                            // CPU Name
                            ui.label(RichText::new("CPU name").color(p.text_muted));
                            ui.vertical(|ui| {
                                ui.horizontal_wrapped(|ui| {
                                    for (label, value) in CPU_PRESETS {
                                        let active = choice.cpu_name.as_deref() == value;
                                        if ui.selectable_label(active, label).clicked() {
                                            choice.cpu_name = value.map(str::to_string);
                                            changed = true;
                                        }
                                    }
                                });
                                let mut custom = choice.cpu_name.clone().unwrap_or_default();
                                let resp = ui.add(
                                    egui::TextEdit::singleline(&mut custom)
                                        .hint_text("Leave blank to use this PC's CPU name")
                                        .desired_width(320.0)
                                        .char_limit(MAX_CPU_NAME),
                                );
                                if resp.changed() {
                                    let cleaned: String = custom
                                        .chars()
                                        .filter(|c| (' '..='~').contains(c))
                                        .take(MAX_CPU_NAME)
                                        .collect();
                                    choice.cpu_name = (!cleaned.is_empty()).then_some(cleaned);
                                    changed = true;
                                }
                            });
                            ui.end_row();
                        });
                }

                ui.add_space(6.0);
                ui.separator();
                ui.add_space(6.0);

                // Network summary row
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Network").strong());
                    match net_mode {
                        NetworkMode::Internet => {
                            theme::pill(
                                ui,
                                "Internet only",
                                p.accent,
                                p.accent_bg,
                                Some(p.accent),
                            );
                        }
                        NetworkMode::None => {
                            theme::pill(ui, "No network", p.text_muted, p.pill_bg, None);
                        }
                        NetworkMode::Host => {
                            theme::pill(
                                ui,
                                "Host & LAN (can reach this PC)",
                                p.amber,
                                p.amber_bg,
                                Some(p.amber),
                            );
                        }
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let label = if self.show_network { "Hide" } else { "Change" };
                        if ui.small_button(label).clicked() {
                            self.show_network = !self.show_network;
                            if self.show_network {
                                self.show_hardware = false;
                                self.show_storage = false;
                            }
                        }
                    });
                });

                if self.show_network {
                    ui.add_space(8.0);
                    let options = [
                        (
                            NetworkMode::Internet,
                            "Internet only (recommended)",
                            "Public internet addresses only. Blocks this PC, localhost, and your local network.",
                            false,
                        ),
                        (
                            NetworkMode::None,
                            "No network",
                            "The guest has no network card and cannot connect anywhere.",
                            false,
                        ),
                        (
                            NetworkMode::Host,
                            "Host & LAN",
                            "Reaches the internet, this PC (including localhost) and your local network. Use only for trusted software.",
                            true,
                        ),
                    ];
                    for (mode, title, desc, warn) in options {
                        let active = net_mode == mode;
                        let (fill, stroke) = if active && warn {
                            (p.amber_bg, Stroke::new(1.5, p.amber))
                        } else if active {
                            (p.accent_bg, Stroke::new(1.5, p.accent))
                        } else {
                            (p.surface_alt, Stroke::new(1.0, p.border_subtle))
                        };
                        let mut radio_clicked = false;
                        let resp = egui::Frame::NONE
                            .fill(fill)
                            .stroke(stroke)
                            .corner_radius(CornerRadius::same(7))
                            .inner_margin(Margin::symmetric(12, 8))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.vertical(|ui| {
                                    let title_color = if warn && active { p.amber } else { p.text };
                                    if ui
                                        .radio(
                                            active,
                                            RichText::new(title).strong().color(title_color),
                                        )
                                        .clicked()
                                    {
                                        radio_clicked = true;
                                    }
                                    ui.label(
                                        RichText::new(desc).size(12.0).color(p.text_muted),
                                    );
                                });
                            })
                            .response;
                        let card_clicked = radio_clicked
                            || (!self.modal_open()
                                && resp.contains_pointer()
                                && ui.input(|i| i.pointer.primary_clicked()));
                        if card_clicked && !active {
                            choice.network = Some(mode.as_str().to_string());
                            changed = true;
                        }
                        ui.add_space(4.0);
                    }
                }

                ui.add_space(6.0);
                ui.separator();
                ui.add_space(6.0);

                // Storage summary row
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Storage").strong());
                    if !self.keep_files {
                        theme::pill(ui, "Throwaway", p.text_muted, p.pill_bg, None);
                    } else if let Some(name) = self.valid_keep_name() {
                        theme::pill(
                            ui,
                            &format!("Keep: {name}"),
                            p.accent,
                            p.accent_bg,
                            Some(p.accent),
                        );
                    } else {
                        theme::pill(
                            ui,
                            "Keep: enter a name",
                            p.amber,
                            p.amber_bg,
                            Some(p.amber),
                        );
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let label = if self.show_storage {
                            "Hide"
                        } else {
                            "Configure"
                        };
                        if ui.small_button(label).clicked() {
                            self.show_storage = !self.show_storage;
                            if self.show_storage {
                                self.show_hardware = false;
                                self.show_network = false;
                            }
                        }
                    });
                });

                if self.show_storage {
                    ui.add_space(8.0);
                    if ui
                        .radio(
                            !self.keep_files,
                            "Throwaway (everything is erased when you close the sandbox)",
                        )
                        .clicked()
                    {
                        self.keep_files = false;
                    }
                    if ui
                        .radio(self.keep_files, "Keep my files as a saved sandbox")
                        .clicked()
                    {
                        self.keep_files = true;
                    }
                    if self.keep_files {
                        ui.add_space(4.0);
                        let matching_kept: Vec<String> = self
                            .kept
                            .iter()
                            .filter(|k| k.os.is_none_or(|os| os.as_str() == key))
                            .map(|k| k.name.clone())
                            .collect();
                        ui.horizontal_wrapped(|ui| {
                            ui.label(RichText::new("Name").color(p.text_muted));
                            ui.add(
                                egui::TextEdit::singleline(&mut self.keep_name)
                                    .hint_text("e.g. dev-box or work")
                                    .desired_width(200.0)
                                    .char_limit(64),
                            );
                            if !matching_kept.is_empty() {
                                ui.add_space(6.0);
                                ui.label(
                                    RichText::new("Existing:").size(11.5).color(p.text_muted),
                                );
                                for name in matching_kept {
                                    let active = self.keep_name.trim() == name;
                                    if ui.selectable_label(active, &name).clicked() {
                                        self.keep_name = name;
                                    }
                                }
                            }
                        });
                        let trimmed = self.keep_name.trim();
                        if !trimmed.is_empty()
                            && let Err(e) = petribox_core::config::check_sandbox_name(trimmed)
                        {
                            ui.label(RichText::new(e.to_string()).size(11.5).color(p.danger));
                        } else if trimmed.is_empty() {
                            ui.label(
                                RichText::new("Use letters, numbers, hyphens, or underscores.")
                                    .size(11.5)
                                    .color(p.text_muted),
                            );
                        }
                    }
                }
            });

        if changed {
            settings.per_system.insert(key.to_string(), choice);
            *action = Some(Action::SaveSettings);
        }
    }

    fn action_footer(
        &mut self,
        ui: &mut egui::Ui,
        p: Palette,
        editing_text: bool,
        action: &mut Option<Action>,
    ) {
        let card = self.cards[self.selected].clone();
        // A system that is not there yet is set up, then started by the app.
        let set_up = self.host == Host::Ready
            && !self.busy
            && card.key != "custom"
            && matches!(
                card.state,
                CardState::NotSetUp { .. } | CardState::Failed { .. }
            );
        let start_label = match self.valid_keep_name() {
            Some(name) if set_up => format!("Set up and start {} ({name})", card.title),
            None if set_up => format!("Set up and start {}", card.title),
            Some(name) => format!("Start {} ({name})", card.title),
            None => format!("Start {}", card.title),
        };
        ui.horizontal(|ui| {
            let start = theme::primary_button(start_label, egui::vec2(200.0, 38.0), p);
            let enabled = self.can_start() || set_up;
            let clicked = ui.add_enabled(enabled, start).clicked();
            // Enter never starts a download; that takes a click.
            let enter = self.can_start()
                && !self.modal_open()
                && !editing_text
                && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if (clicked || enter) && set_up {
                request_setup(&card, action, &mut self.confirm);
            } else if clicked || enter {
                *action = Some(self.start_action_for(card.key));
            }
            ui.add_space(8.0);
            if ui
                .add_enabled(
                    self.host == Host::Ready,
                    egui::Button::new("Open config...").min_size(egui::vec2(0.0, 38.0)),
                )
                .on_hover_text(
                    "Start a sandbox from a .toml config file (including kept sandboxes)",
                )
                .clicked()
            {
                *action = Some(Action::OpenConfig);
            }
            if ui
                .add_enabled(
                    self.host == Host::Ready && !self.busy,
                    egui::Button::new("Open shared...").min_size(egui::vec2(0.0, 38.0)),
                )
                .on_hover_text("Open a .petribox file someone shared, as a saved sandbox")
                .clicked()
            {
                *action = Some(Action::OpenShared);
            }
            if !self.can_start() && !set_up {
                let hint = if self.host == Host::Checking {
                    Some("Checking this PC...")
                } else if self.host != Host::Ready {
                    Some("Finish PC setup above first")
                } else {
                    match &card.state {
                        CardState::NotSetUp { .. } | CardState::Failed { .. } => {
                            Some("Download and set up this system above first")
                        }
                        CardState::NeedsIso => Some("Install this system from an ISO above first"),
                        CardState::SettingUp(_) => Some("Wait for setup to finish"),
                        CardState::ComingSoon => Some("Not available yet"),
                        CardState::Ready { .. } if self.blocked_by_single_copy(card.key) => {
                            Some(ONE_WINDOWS11_HINT)
                        }
                        CardState::Ready { .. } if self.keep_files => {
                            Some("Enter a valid saved sandbox name above")
                        }
                        CardState::Ready { .. } => None,
                    }
                };
                if let Some(hint) = hint {
                    ui.add_space(8.0);
                    ui.label(RichText::new(hint).size(12.0).color(p.text_muted));
                }
            }
        });
    }

    fn running_list(&mut self, ui: &mut egui::Ui, p: Palette, action: &mut Option<Action>) {
        if self.running.is_empty() {
            return;
        }
        ui.add_space(20.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new("Running").strong().size(15.0));
            if self.running.len() >= 2 {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .small_button(RichText::new("Stop all").color(p.danger))
                        .clicked()
                    {
                        self.confirm = Some(Confirm::StopAll {
                            count: self.running.len(),
                        });
                    }
                });
            }
        });
        ui.add_space(6.0);
        egui::Frame::NONE
            .fill(p.surface)
            .stroke(Stroke::new(1.0, p.border))
            .corner_radius(CornerRadius::same(10))
            .inner_margin(Margin::symmetric(14, 10))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                for (idx, status) in self.running.iter().enumerate() {
                    if idx > 0 {
                        ui.separator();
                    }
                    ui.push_id(&status.id, |ui| {
                        ui.horizontal(|ui| {
                            let name = status.persist.as_deref().unwrap_or(&status.id);
                            ui.label(RichText::new(format!("{} {name}", status.os)).strong());
                            let (dot, fg, bg) = match status.state {
                                State::Ready => (p.accent, p.accent, p.accent_bg),
                                State::Starting | State::Unresponsive => {
                                    (p.amber, p.amber, p.amber_bg)
                                }
                                State::Closing => (p.text_muted, p.text_muted, p.pill_bg),
                            };
                            theme::pill(ui, status.state.as_str(), fg, bg, Some(dot));
                            if status.persist.is_some() {
                                theme::pill(ui, "saved", p.text_muted, p.pill_bg, None);
                            }
                            if status.network == NetworkMode::Host {
                                theme::pill(ui, "host", p.amber, p.amber_bg, Some(p.amber));
                            }
                            ui.label(
                                RichText::new(format!("up {}", elapsed_text(status.uptime_s)))
                                    .color(p.text_muted),
                            );
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    let (stop_label, force) = if status.state == State::Closing {
                                        ("Force stop", true)
                                    } else {
                                        ("Stop", status.persist.is_none())
                                    };
                                    if ui
                                        .button(RichText::new(stop_label).color(p.danger))
                                        .clicked()
                                    {
                                        *action = Some(Action::StopSandbox {
                                            id: status.id.clone(),
                                            force,
                                        });
                                    }
                                    if ui.button("Open window").clicked() {
                                        *action = Some(Action::OpenWindow(status.id.clone()));
                                    }
                                },
                            );
                        });
                    });
                }
            });
    }

    fn kept_list(&mut self, ui: &mut egui::Ui, p: Palette, action: &mut Option<Action>) {
        if self.kept.is_empty() {
            return;
        }
        ui.add_space(16.0);
        ui.label(RichText::new("Saved sandboxes").strong().size(15.0));
        ui.add_space(6.0);
        egui::Frame::NONE
            .fill(p.surface)
            .stroke(Stroke::new(1.0, p.border))
            .corner_radius(CornerRadius::same(10))
            .inner_margin(Margin::symmetric(14, 10))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                let mut reset_name = None;
                let host_ready = self.host == Host::Ready;
                for (idx, kept) in self.kept.iter().enumerate() {
                    if idx > 0 {
                        ui.separator();
                    }
                    ui.push_id(&kept.name, |ui| {
                        let running_id = self
                            .running
                            .iter()
                            .find(|s| s.persist.as_deref() == Some(kept.name.as_str()))
                            .map(|s| s.id.clone());
                        let is_running = running_id.is_some();
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(&kept.name).strong());
                            if let Some(os) = kept.os {
                                theme::pill(ui, os.as_str(), p.text_muted, p.pill_bg, None);
                            }
                            if is_running {
                                theme::pill(ui, "Running", p.accent, p.accent_bg, Some(p.accent));
                            }
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    let reset = ui.add_enabled(
                                        !self.busy && !is_running,
                                        egui::Button::new(RichText::new("Reset").color(p.danger)),
                                    );
                                    let reset = if is_running {
                                        reset.on_disabled_hover_text(
                                            "Stop this sandbox before resetting it",
                                        )
                                    } else {
                                        reset
                                    };
                                    if reset.clicked() {
                                        reset_name = Some(kept.name.clone());
                                    }
                                    if kept.os.is_some_and(petribox_core::share::shareable) {
                                        let share = ui
                                            .add_enabled(
                                                !self.busy && !is_running,
                                                egui::Button::new("Share..."),
                                            )
                                            .on_hover_text(
                                                "Save this sandbox as one .petribox file that \
                                                 another PC with Petribox can open",
                                            );
                                        if share.clicked() {
                                            *action = Some(Action::ShareSandbox(kept.name.clone()));
                                        }
                                    }
                                    if let Some(id) = running_id {
                                        if ui.button("Open window").clicked() {
                                            *action = Some(Action::OpenWindow(id));
                                        }
                                    } else if let Some(os) = kept.os {
                                        let blocked = self.blocked_by_single_copy(os.as_str());
                                        let can_run = host_ready
                                            && !self.busy
                                            && self.is_image_ready(os.as_str())
                                            && !blocked;
                                        let start =
                                            ui.add_enabled(can_run, egui::Button::new("Start"));
                                        let start = if blocked {
                                            start.on_disabled_hover_text(ONE_WINDOWS11_HINT)
                                        } else {
                                            start
                                        };
                                        if start.clicked() {
                                            *action = Some(Action::StartKept {
                                                os: os.as_str().to_string(),
                                                name: kept.name.clone(),
                                            });
                                        }
                                    }
                                },
                            );
                        });
                    });
                }
                if let Some(name) = reset_name {
                    self.confirm = Some(Confirm::ResetSandbox { name });
                }
            });
    }

    fn settings_modal(
        &mut self,
        ctx: &egui::Context,
        settings: &mut Settings,
        p: Palette,
        action: &mut Option<Action>,
    ) {
        if !self.show_settings {
            return;
        }
        let mut close = false;
        egui::Modal::new(egui::Id::unique("petribox settings")).show(ctx, |ui| {
            ui.set_width(420.0);
            ui.horizontal(|ui| {
                ui.label(RichText::new("Settings").size(18.0).strong());
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Close").clicked() {
                        close = true;
                    }
                });
            });
            ui.add_space(10.0);
            ui.separator();
            ui.add_space(10.0);

            // Theme
            ui.label(RichText::new("Appearance").strong());
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                for (theme, label) in [
                    (Theme::System, "Follow Windows"),
                    (Theme::Light, "Light"),
                    (Theme::Dark, "Dark"),
                ] {
                    if ui
                        .selectable_label(settings.theme == theme, label)
                        .clicked()
                    {
                        settings.theme = theme;
                        *action = Some(Action::ApplyTheme(theme));
                    }
                }
            });

            ui.add_space(14.0);
            ui.label(RichText::new("Default system").strong());
            ui.add_space(4.0);
            let active_default = settings.default_system.clone();
            ui.horizontal_wrapped(|ui| {
                if ui
                    .selectable_label(active_default.is_none(), "Last used")
                    .clicked()
                {
                    settings.default_system = None;
                    *action = Some(Action::SaveSettings);
                }
                for (key, label) in [
                    ("ubuntu", "Ubuntu 26.04"),
                    ("windows11", "Windows 11"),
                    ("custom", "Your own system"),
                ] {
                    let ready = self.is_image_ready(key);
                    let selected = active_default.as_deref() == Some(key);
                    let btn = ui.add_enabled(
                        ready || selected,
                        egui::Button::selectable(selected, label),
                    );
                    let btn = if !ready && !selected {
                        btn.on_disabled_hover_text("Set up this system first")
                    } else {
                        btn
                    };
                    if btn.clicked() {
                        settings.default_system = Some(key.to_string());
                        *action = Some(Action::SaveSettings);
                    }
                }
            });
            ui.label(
                RichText::new(
                    "Started by `petri run` with no system name and preselected when the app opens.",
                )
                .size(11.5)
                .color(p.text_muted),
            );

            ui.add_space(14.0);
            ui.label(RichText::new("Startup").strong());
            ui.add_space(4.0);
            if ui
                .checkbox(
                    &mut settings.open_last_right_away,
                    "Open my last system right away",
                )
                .changed()
            {
                *action = Some(Action::SaveSettings);
            }

            ui.add_space(14.0);
            ui.label(RichText::new("Updates").strong());
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                if ui
                    .checkbox(&mut settings.check_updates, "Check for updates once a day")
                    .changed()
                {
                    *action = Some(Action::SaveSettings);
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Check now").clicked() {
                        *action = Some(Action::CheckUpdateNow);
                    }
                });
            });
            ui.label(
                RichText::new(
                    "Asks GitHub for the latest release tag only. Nothing is downloaded.",
                )
                .size(11.5)
                .color(p.text_muted),
            );

            ui.add_space(14.0);
            ui.label(RichText::new("This PC").strong());
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                let host_text = match &self.host {
                    Host::Ready => "Engine ready",
                    Host::Checking => "Checking PC...",
                    Host::NoQemu => "QEMU not installed",
                    Host::HypervisorOff => "Hypervisor turned off",
                    Host::RestartNeeded => "Restart required",
                    Host::Problem(_) => "Hypervisor problem",
                };
                ui.label(
                    RichText::new(format!("{} CPUs  ·  {host_text}", self.host_cpus))
                        .color(p.text_muted),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .add_enabled(!self.busy, egui::Button::new("Re-check PC"))
                        .clicked()
                    {
                        *action = Some(Action::RecheckHost);
                    }
                });
            });

            if !self.data_folder.is_empty() {
                ui.add_space(10.0);
                ui.label(RichText::new("Data folder").strong());
                ui.add_space(2.0);
                ui.label(
                    RichText::new(&self.data_folder)
                        .monospace()
                        .color(p.text_muted),
                );
            }
        });
        if close {
            self.show_settings = false;
        }
    }

    fn confirm_modal(&mut self, ctx: &egui::Context, p: Palette, action: &mut Option<Action>) {
        let Some(confirm) = self.confirm.clone() else {
            return;
        };
        let mut next: Option<Option<Confirm>> = None;
        let modal_id = if matches!(confirm, Confirm::AcceptLicense { .. }) {
            egui::Id::unique("picker license")
        } else {
            egui::Id::unique("picker confirm")
        };
        egui::Modal::new(modal_id).show(ctx, |ui| {
            let max_w = if matches!(confirm, Confirm::AcceptLicense { .. }) {
                540.0
            } else {
                380.0
            };
            ui.set_max_width(max_w);
            match &confirm {
                Confirm::RemoveImage { key, title } => {
                    ui.label(RichText::new(format!("Remove {title}?")).strong().size(15.0));
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new("Deletes the built image and its cached download. You can set it up again anytime.")
                            .color(p.text_muted),
                    );
                    ui.add_space(14.0);
                    ui.horizontal(|ui| {
                        if ui.add(theme::danger_button("Remove", p)).clicked() {
                            *action = Some(Action::Setup(JobKind::RemoveImage(key.clone())));
                            next = Some(None);
                        }
                        if ui.button("Cancel").clicked() {
                            next = Some(None);
                        }
                    });
                }
                Confirm::RebuildImage { key, title } => {
                    ui.label(
                        RichText::new(format!("Rebuild {title}?"))
                            .strong()
                            .size(15.0),
                    );
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new("Removes the current image and builds a fresh one from the official source.")
                            .color(p.text_muted),
                    );
                    ui.add_space(14.0);
                    ui.horizontal(|ui| {
                        if ui
                            .add(theme::primary_button("Rebuild", egui::vec2(0.0, 30.0), p))
                            .clicked()
                        {
                            let kind = JobKind::RebuildImage(key.clone());
                            if requires_license(key) {
                                // Clear focus so a second Enter cannot accept the license unread.
                                if let Some(focused) = ctx.memory(|m| m.focused()) {
                                    ctx.memory_mut(|m| m.surrender_focus(focused));
                                }
                                next = Some(Some(Confirm::AcceptLicense {
                                    kind,
                                    title: title.clone(),
                                }));
                            } else {
                                *action = Some(Action::Setup(kind));
                                next = Some(None);
                            }
                        }
                        if ui.button("Cancel").clicked() {
                            next = Some(None);
                        }
                    });
                }
                Confirm::AcceptLicense { kind, title } => {
                    ui.label(
                        RichText::new(format!("{title} license terms"))
                            .strong()
                            .size(15.0),
                    );
                    ui.add_space(8.0);
                    let notice_max_h = (ctx.content_rect().height() - 160.0).clamp(100.0, 260.0);
                    egui::Frame::NONE
                        .fill(p.surface_alt)
                        .stroke(Stroke::new(1.0, p.border))
                        .corner_radius(CornerRadius::same(6))
                        .inner_margin(Margin::same(10))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            egui::ScrollArea::vertical()
                                .id_salt("license_notice_scroll")
                                .max_height(notice_max_h)
                                .auto_shrink([false, true])
                                .scroll_bar_visibility(
                                    egui::scroll_area::ScrollBarVisibility::VisibleWhenNeeded,
                                )
                                .show(ui, |ui| {
                                    ui.label(RichText::new(LICENSE_NOTICE).size(12.5));
                                });
                        });
                    ui.add_space(14.0);
                    ui.horizontal(|ui| {
                        ui.push_id("accept_license_build", |ui| {
                            if ui
                                .add(theme::primary_button(
                                    "Accept and build",
                                    egui::vec2(0.0, 32.0),
                                    p,
                                ))
                                .clicked()
                            {
                                *action = Some(Action::Setup(kind.clone()));
                                next = Some(None);
                            }
                        });
                        if ui.button("Cancel").clicked() {
                            next = Some(None);
                        }
                    });
                }
                Confirm::ResetSandbox { name } => {
                    ui.label(
                        RichText::new(format!("Delete saved sandbox '{name}'?"))
                            .strong()
                            .size(15.0),
                    );
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new("Deletes its saved disk permanently.")
                            .color(p.text_muted),
                    );
                    ui.add_space(14.0);
                    ui.horizontal(|ui| {
                        if ui.add(theme::danger_button("Delete", p)).clicked() {
                            *action = Some(Action::Setup(JobKind::ResetSandbox(name.clone())));
                            next = Some(None);
                        }
                        if ui.button("Cancel").clicked() {
                            next = Some(None);
                        }
                    });
                }
                Confirm::StopAll { count } => {
                    ui.label(
                        RichText::new(format!("Stop all {count} running sandboxes?"))
                            .strong()
                            .size(15.0),
                    );
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(
                            "Throwaway sandboxes lose unsaved files. Saved sandboxes shut down cleanly.",
                        )
                        .color(p.text_muted),
                    );
                    ui.add_space(14.0);
                    ui.horizontal(|ui| {
                        if ui.add(theme::danger_button("Stop all", p)).clicked() {
                            *action = Some(Action::StopAllSandboxes);
                            next = Some(None);
                        }
                        if ui.button("Cancel").clicked() {
                            next = Some(None);
                        }
                    });
                }
                Confirm::CloseDuringInstall => {
                    ui.label(
                        RichText::new("Discard the running install?")
                            .strong()
                            .size(15.0),
                    );
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(
                            "An install is running in its window. Closing Petribox discards it. Close anyway?",
                        )
                        .color(p.text_muted),
                    );
                    ui.add_space(14.0);
                    ui.horizontal(|ui| {
                        if ui.add(theme::danger_button("Close anyway", p)).clicked() {
                            *action = Some(Action::ConfirmCloseDuringInstall);
                            next = Some(None);
                        }
                        if ui.button("Keep running").clicked() {
                            next = Some(None);
                        }
                    });
                }
            }
        });
        if let Some(updated) = next {
            self.confirm = updated;
        }
    }

    fn custom_install_modal(
        &mut self,
        ctx: &egui::Context,
        p: Palette,
        action: &mut Option<Action>,
    ) {
        let Some(mut dialog) = self.custom_install.clone() else {
            return;
        };
        let mut close = false;
        let modal = egui::Modal::new(egui::Id::unique("custom install")).show(ctx, |ui| {
            ui.set_width(480.0);
            ui.label(
                RichText::new("Install your own system")
                    .size(17.0)
                    .strong(),
            );
            ui.add_space(4.0);
            let intro = if dialog.trimmed().is_some() {
                "Choose your Windows 10 or 11 ISO (x64). Petribox installs it by itself, trims it and keeps it."
            } else {
                "Choose an installer ISO. It opens in a sandbox window; shut it down from inside when it is set up and Petribox keeps it."
            };
            ui.label(RichText::new(intro).size(12.0).color(p.text_muted));
            ui.add_space(12.0);

            // The options scroll in a short window; the title and the
            // buttons stay put (issue #56).
            let options_max_h = (ctx.content_rect().height() - 200.0).max(64.0);
            // Its own space: the dialog's height comes from the last frame,
            // which would let the area grow only a little each frame.
            let space = egui::Rect::from_min_size(
                ui.cursor().min,
                egui::vec2(ui.available_width(), options_max_h),
            );
            ui.scope_builder(egui::UiBuilder::new().max_rect(space), |ui| {
                egui::ScrollArea::vertical()
                    .id_salt("custom_install_scroll")
                    .max_height(options_max_h)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                egui::Grid::new("custom_install_grid")
                    .num_columns(2)
                    .spacing([14.0, 10.0])
                    .show(ui, |ui| {
                        ui.label(RichText::new("ISO file").color(p.text_muted));
                        ui.horizontal(|ui| {
                            let shown = match &dialog.iso {
                                Some(path) => path
                                    .file_name()
                                    .map(|n| n.to_string_lossy().into_owned())
                                    .unwrap_or_else(|| scrub(&path.display().to_string())),
                                None => "No .iso file chosen".into(),
                            };
                            ui.label(RichText::new(shown).monospace().size(12.0));
                            if ui.button("Choose .iso...").clicked() {
                                *action = Some(Action::PickCustomIso);
                            }
                        });
                        ui.end_row();

                        ui.label(RichText::new("Kind").color(p.text_muted));
                        // Two fixed rows: a wrapped row inside the grid would
                        // overlap the row under it.
                        ui.vertical(|ui| {
                            for pair in [
                                [
                                    (SystemKind::Other, "Other (Linux, BSD, ...)"),
                                    (SystemKind::Windows, "Windows 8 or later"),
                                ],
                                [
                                    (SystemKind::Windows7, "Windows 7 or Vista"),
                                    (SystemKind::WindowsXp, "Windows XP or older"),
                                ],
                            ] {
                                ui.horizontal(|ui| {
                                    for (kind, label) in pair {
                                        if ui.selectable_label(dialog.kind == kind, label).clicked() {
                                            dialog.kind = kind;
                                            if kind.old_pc() {
                                                dialog.firmware = "bios".into();
                                            }
                                            if dialog.trimmed().is_some() {
                                                dialog.firmware = "uefi".into();
                                            }
                                        }
                                    }
                                });
                            }
                        });
                        ui.end_row();

                        if dialog.kind == SystemKind::Windows {
                            ui.label(RichText::new("Trim").color(p.text_muted));
                            ui.horizontal_wrapped(|ui| {
                                for (trim, label) in [
                                    (Some(Trim::Super), "Super"),
                                    (Some(Trim::Standard), "Standard"),
                                    (None, "Off"),
                                ] {
                                    if ui.selectable_label(dialog.trim == trim, label).clicked() {
                                        dialog.trim = trim;
                                        if trim.is_some() {
                                            dialog.firmware = "uefi".into();
                                        }
                                    }
                                }
                            });
                            ui.end_row();
                        }
                        if dialog.trimmed().is_some() {
                            let key_label = ui.label(RichText::new("Product key").color(p.text_muted));
                            ui.add(
                                egui::TextEdit::singleline(&mut dialog.key.0)
                                    .password(true)
                                    .hint_text("Optional: your own key")
                                    .desired_width(260.0)
                                    .char_limit(29),
                            )
                            .labelled_by(key_label.id);
                            ui.end_row();

                            if dialog.key.0.trim().is_empty() {
                                ui.label(RichText::new("Edition").color(p.text_muted));
                                ui.horizontal_wrapped(|ui| {
                                    for (edition, label) in [
                                        (Edition::Pro, "Pro"),
                                        (Edition::Education, "Education"),
                                        (Edition::Enterprise, "Enterprise"),
                                        (Edition::First, "First on the ISO"),
                                    ] {
                                        if ui
                                            .selectable_label(dialog.edition == edition, label)
                                            .clicked()
                                        {
                                            dialog.edition = edition;
                                        }
                                    }
                                });
                                ui.end_row();
                            }

                            let language_label =
                                ui.label(RichText::new("Language").color(p.text_muted));
                            ui.add(
                                egui::TextEdit::singleline(&mut dialog.language)
                                    .hint_text("en-US")
                                    .desired_width(90.0)
                                    .char_limit(12),
                            )
                            .labelled_by(language_label.id);
                            ui.end_row();
                        }

                        ui.label(RichText::new("Firmware").color(p.text_muted));
                        ui.horizontal(|ui| {
                            for (fw, label) in [("uefi", "UEFI"), ("bios", "BIOS")] {
                                // Windows 7 and XP start only from BIOS, a
                                // trimmed Windows only from UEFI.
                                let allowed = !(dialog.kind.old_pc() && fw == "uefi")
                                    && !(dialog.trimmed().is_some() && fw == "bios");
                                if ui
                                    .add_enabled(
                                        allowed,
                                        egui::Button::selectable(dialog.firmware == fw, label),
                                    )
                                    .clicked()
                                {
                                    dialog.firmware = fw.to_string();
                                }
                            }
                        });
                        ui.end_row();

                        ui.label(RichText::new("Disk size").color(p.text_muted));
                        ui.horizontal(|ui| {
                            for size in CUSTOM_DISK_OPTIONS {
                                if ui
                                    .selectable_label(dialog.disk_size == size, size)
                                    .clicked()
                                {
                                    dialog.disk_size = size.to_string();
                                }
                            }
                        });
                        ui.end_row();

                        ui.label(RichText::new("Network").color(p.text_muted));
                        ui.horizontal(|ui| {
                            for (mode, label) in [
                                (NetworkMode::Internet, "Internet only"),
                                (NetworkMode::None, "No network"),
                                (NetworkMode::Host, "Host & LAN"),
                            ] {
                                // A trimmed Windows installs with no network.
                                if ui
                                    .add_enabled(
                                        dialog.trimmed().is_none(),
                                        egui::Button::selectable(dialog.network == mode, label),
                                    )
                                    .clicked()
                                {
                                    dialog.network = mode;
                                }
                            }
                        });
                        ui.end_row();
                    });

                if dialog.trimmed().is_some() {
                    ui.add_space(8.0);
                    ui.label(
                        RichText::new(
                            "It installs with no network and takes about an hour. Without your key, Windows stays unactivated: activate it with your own license. LTSC, Server and single-edition ISOs need your key or \"First on the ISO\". The language must be the ISO's. Defender stays on.",
                        )
                        .size(12.0)
                        .color(p.text_muted),
                    );
                }

                if let Some(err) = &dialog.error {
                    ui.add_space(8.0);
                    theme::pill(ui, err, p.danger, p.danger_bg, Some(p.danger));
                }
            });
            });
            ui.add_space(14.0);
            ui.horizontal(|ui| {
                let ready = dialog.iso.is_some() && !self.busy && self.host == Host::Ready;
                if ui
                    .add_enabled(
                        ready,
                        theme::primary_button("Start install", egui::vec2(0.0, 32.0), p),
                    )
                    .clicked()
                    && let Some(iso) = dialog.iso.clone()
                {
                    match dialog.answer() {
                        Ok(trim) => {
                            dialog.error = None;
                            self.last_custom_install = Some(dialog.clone());
                            *action = Some(Action::Setup(JobKind::InstallCustom(
                                CustomInstallOptions {
                                    iso,
                                    kind: dialog.kind,
                                    firmware: dialog.firmware.clone(),
                                    disk_size: dialog.disk_size.clone(),
                                    network: dialog.network,
                                    trim,
                                },
                            )));
                            close = true;
                        }
                        Err(e) => dialog.error = Some(scrub(&e.to_string())),
                    }
                }
                if ui.button("Cancel").clicked() {
                    close = true;
                }
            });
        });
        // The dialog is centered by its size in the last frame, and egui
        // draws no new frame when that size changes: after rows come or go
        // it would stay off center, with clicks landing a row away, until
        // the next input.
        let size = modal.response.rect.size();
        let last_size: Option<egui::Vec2> = ctx.data_mut(|d| {
            let last = d.get_temp(modal.response.id);
            d.insert_temp(modal.response.id, size);
            last
        });
        if last_size.is_some_and(|last| (last - size).length() > 0.5) {
            ctx.request_repaint();
        }
        self.custom_install = if close { None } else { Some(dialog) };
    }

    fn build_log_modal(&mut self, ctx: &egui::Context, p: Palette) {
        let Some((title, log)) = self.build_log.as_ref() else {
            return;
        };
        let title = title.clone();
        let log = log.clone();
        let mut close = false;
        egui::Modal::new(egui::Id::unique("build log")).show(ctx, |ui| {
            ui.set_width(680.0);
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(format!("{title} build log"))
                        .size(16.0)
                        .strong(),
                );
                let line_count = log.lines().count();
                if line_count > 0 {
                    let word = if line_count == 1 { "line" } else { "lines" };
                    theme::pill(
                        ui,
                        &format!("{line_count} {word}"),
                        p.text_muted,
                        p.pill_bg,
                        None,
                    );
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Close").clicked() {
                        close = true;
                    }
                    if !log.trim().is_empty() && ui.button("Copy log").clicked() {
                        ui.ctx().copy_text(log.clone());
                    }
                });
            });
            ui.add_space(8.0);
            egui::Frame::NONE
                .fill(p.surface_alt)
                .stroke(Stroke::new(1.0, p.border))
                .corner_radius(CornerRadius::same(6))
                .inner_margin(Margin::same(10))
                .show(ui, |ui| {
                    egui::ScrollArea::vertical()
                        .max_height(380.0)
                        .stick_to_bottom(true)
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            let shown = if log.trim().is_empty() {
                                "No build log is on disk yet."
                            } else {
                                log.as_str()
                            };
                            ui.label(RichText::new(shown).monospace().size(11.5));
                        });
                });
        });
        if close {
            self.build_log = None;
        }
    }
}

fn setup_size_and_time(download_mb: u64, minutes: u64) -> String {
    let size = if download_mb >= 1000 {
        format!("{} GB", (download_mb + 500) / 1000)
    } else {
        format!("{download_mb} MB")
    };
    let time = if minutes >= 60 {
        "about an hour".to_string()
    } else {
        format!("about {minutes} minutes")
    };
    format!("Download and set up ({size}, {time})")
}

fn request_setup(card: &SystemCard, action: &mut Option<Action>, confirm: &mut Option<Confirm>) {
    let kind = JobKind::Image(card.key.to_string());
    if requires_license(card.key) {
        *confirm = Some(Confirm::AcceptLicense {
            kind,
            title: card.title.to_string(),
        });
    } else {
        *action = Some(Action::Setup(kind));
    }
}

/// The letter in a card's dish.
fn dish_mark(card: &SystemCard) -> &'static str {
    match card.key {
        "custom" => "+",
        _ => card.title.get(..1).unwrap_or("?"),
    }
}

#[allow(clippy::too_many_arguments)]
fn card_body(
    ui: &mut egui::Ui,
    card: &SystemCard,
    busy: bool,
    host_ready: bool,
    p: Palette,
    action: &mut Option<Action>,
    confirm: &mut Option<Confirm>,
    open_custom_iso: &mut bool,
) {
    match &card.state {
        CardState::Ready { disk_gb, idle_mb } => {
            ui.horizontal(|ui| {
                theme::pill(ui, "Ready", p.accent, p.accent_bg, Some(p.accent));
                if requires_license(card.key) {
                    theme::pill(ui, "Evaluation", p.text_muted, p.pill_bg, None);
                }
            });
            ui.add_space(6.0);
            let detail = if *idle_mb > 0 {
                format!("{disk_gb:.1} GB, {idle_mb} MB when idle")
            } else {
                format!("{disk_gb:.1} GB")
            };
            ui.label(RichText::new(detail).size(12.0).color(p.text_muted));
        }
        CardState::NotSetUp {
            download_mb,
            minutes,
        } => {
            ui.horizontal(|ui| {
                theme::pill(ui, "Not set up", p.text_muted, p.pill_bg, None);
                if requires_license(card.key) {
                    theme::pill(ui, "Evaluation", p.text_muted, p.pill_bg, None);
                }
            });
            ui.add_space(6.0);
            let text = setup_size_and_time(*download_mb, *minutes);
            let button = egui::Button::new(text).wrap();
            if ui.add_enabled(!busy && host_ready, button).clicked() {
                request_setup(card, action, confirm);
            }
        }
        CardState::NeedsIso => {
            theme::pill(ui, "Not set up", p.text_muted, p.pill_bg, None);
            ui.add_space(6.0);
            let button = egui::Button::new("Install from ISO...").wrap();
            if ui.add_enabled(!busy && host_ready, button).clicked() {
                *open_custom_iso = true;
            }
        }
        CardState::SettingUp(progress) => {
            ui.label(RichText::new(&progress.stage).strong().size(12.5));
            if let Some(fraction) = progress.fraction {
                ui.add(egui::ProgressBar::new(fraction).show_percentage());
            }
            if !progress.detail.is_empty() {
                let detail: String = progress.detail.chars().take(DETAIL_CHARS).collect();
                ui.add(
                    egui::Label::new(RichText::new(detail).size(11.5).color(p.text_muted))
                        .truncate(),
                );
            }
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(elapsed_text(progress.started.elapsed().as_secs()))
                        .size(12.0)
                        .color(p.text_muted),
                );
                if let Some((fast, slow)) = progress.expected {
                    ui.label(
                        RichText::new(format!("· usually {}-{} min", fast / 60, slow / 60))
                            .size(11.5)
                            .color(p.text_muted),
                    );
                }
            });
            ui.add_space(4.0);
            if ui.button("Cancel").clicked() {
                *action = Some(Action::Cancel);
            }
        }
        CardState::Failed { message, log_tail } => {
            theme::pill(ui, "Setup failed", p.danger, p.danger_bg, Some(p.danger));
            ui.add_space(4.0);
            ui.label(RichText::new(message).size(12.0));
            for line in log_tail {
                ui.add(
                    egui::Label::new(
                        RichText::new(line)
                            .monospace()
                            .size(11.0)
                            .color(p.text_muted),
                    )
                    .truncate(),
                );
            }
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(!busy && host_ready, egui::Button::new("Try again"))
                    .clicked()
                {
                    if card.key == "custom" {
                        *open_custom_iso = true;
                    } else {
                        request_setup(card, action, confirm);
                    }
                }
                if card.key != "custom" && ui.small_button("Log").clicked() {
                    *action = Some(Action::ViewBuildLog(card.key.to_string()));
                }
            });
        }
        CardState::ComingSoon => {
            theme::pill(ui, "Coming soon", p.text_muted, p.pill_bg, None);
            ui.add_space(6.0);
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

    type TestState = (Picker, Settings, Option<Action>);

    fn harness(picker: Picker) -> Harness<'static, TestState> {
        let mut harness = Harness::builder()
            .with_size([1024.0, 760.0])
            .with_context_setup(|ctx| {
                crate::theme::install_fonts(ctx);
                crate::theme::apply(ctx, Theme::Dark);
            })
            .build_ui_state(
                |ui, state: &mut TestState| {
                    if let Some(action) = state.0.ui(ui, &mut state.1) {
                        state.2 = Some(action);
                    }
                },
                (picker, Settings::default(), None),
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
        picker.host_cpus = 8;
        picker
    }

    #[test]
    fn cards_wrap_to_the_window_width() {
        assert_eq!(cards_per_row(1000.0), 3);
        assert_eq!(cards_per_row(1100.0), 4);
        assert_eq!(cards_per_row(1350.0), 5);
        assert_eq!(cards_per_row(100.0), 1, "a narrow window still shows one");
    }

    #[test]
    fn the_last_system_is_selected() {
        let p = Picker::new(catalog(&[]), Some("windows11"));
        assert_eq!(p.selected_key(), "windows11");
        let p = Picker::new(catalog(&[]), Some("android"));
        assert_eq!(
            p.selected_key(),
            "ubuntu",
            "a system that is not there yet is not picked"
        );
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
            h.state().2,
            Some(Action::Setup(JobKind::Image("ubuntu".into())))
        );
    }

    /// One click from choosing a system to using it: the main button sets
    /// it up, and the app starts it when setup ends.
    #[test]
    fn the_start_button_sets_up_a_system_that_is_not_there_yet() {
        let mut h = harness(picker(catalog(&[])));
        h.get_by_label("Set up and start Ubuntu 26.04").click();
        h.run();
        assert_eq!(
            h.state().2,
            Some(Action::Setup(JobKind::Image("ubuntu".into())))
        );
    }

    #[test]
    fn after_setup_the_system_starts_as_the_user_chose() {
        let mut p = picker(ready_ubuntu());
        assert_eq!(
            p.auto_start_action("ubuntu"),
            Some(Action::Start("ubuntu".into()))
        );
        p.keep_files = true;
        assert_eq!(
            p.auto_start_action("ubuntu"),
            None,
            "no name, no throwaway start"
        );
        p.keep_name = "dev-box".into();
        assert_eq!(
            p.auto_start_action("ubuntu"),
            Some(Action::StartKept {
                os: "ubuntu".into(),
                name: "dev-box".into()
            })
        );
        p.host = Host::NoQemu;
        assert_eq!(p.auto_start_action("ubuntu"), None);
        let p = picker(catalog(&[]));
        assert_eq!(
            p.auto_start_action("ubuntu"),
            None,
            "an image that is not ready"
        );
    }

    #[test]
    fn a_failed_own_system_is_not_set_up_as_an_image() {
        let mut cards = catalog(&[]);
        let custom = cards.iter().position(|c| c.key == "custom").unwrap();
        cards[custom].state = CardState::Failed {
            log_tail: Vec::new(),
            message: "the install failed".into(),
        };
        let mut p = picker(cards);
        p.selected = custom;
        let h = harness(p);
        assert!(h.query_by_label_contains("Set up and start").is_none());
    }

    #[test]
    fn set_up_and_start_still_asks_for_the_windows_license() {
        let mut cards = catalog(&[]);
        let windows = cards.iter().position(|c| c.key == "windows11").unwrap();
        let mut p = picker(std::mem::take(&mut cards));
        p.selected = windows;
        let mut h = harness(p);
        h.get_by_label("Set up and start Windows 11").click();
        h.run();
        assert_eq!(h.state().2, None);
        h.get_by_label(LICENSE_NOTICE);
    }

    #[test]
    fn setting_up_shows_stage_progress_elapsed_and_cancel() {
        let mut cards = catalog(&[]);
        cards[0].state = CardState::SettingUp(Progress {
            stage: "Downloading Ubuntu".into(),
            detail: "420 MB".into(),
            fraction: Some(0.5),
            expected: None,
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
        assert_eq!(h.state().2, Some(Action::Cancel));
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
            h.state().2,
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
        assert_eq!(h.state().2, Some(Action::OpenRelease(url.into())));
    }

    #[test]
    fn coming_soon_cards_link_their_issue() {
        let mut h = harness(picker(ready_ubuntu()));
        // One quiet line, not cards.
        h.get_by_label("Coming later:");
        h.get_by_label("Windows XP (your own media)").click();
        h.run();
        assert_eq!(h.state().2, Some(Action::OpenIssue(5)));
        h.get_by_label("Android").click();
        h.run();
        assert_eq!(h.state().2, Some(Action::OpenIssue(7)));
    }

    #[test]
    fn a_screen_reader_hears_which_system_is_selected() {
        use egui::accesskit::Toggled;
        // egui reports a chosen item as toggled, as for selectable labels.
        let h = harness(picker(ready_ubuntu()));
        assert_eq!(
            h.get_by_label("Ubuntu 26.04").accesskit_node().toggled(),
            Some(Toggled::True)
        );
        assert_eq!(
            h.get_by_label("Windows 11").accesskit_node().toggled(),
            Some(Toggled::False)
        );
    }

    #[test]
    fn the_heading_does_not_promise_a_deletion_when_files_are_kept() {
        harness(picker(ready_ubuntu()))
            .get_by_label("Each sandbox starts clean and is deleted when you close it.");
        let mut p = picker(ready_ubuntu());
        p.keep_files = true;
        harness(p).get_by_label("This sandbox keeps its files when you close it.");
    }

    #[test]
    fn the_arrow_keys_skip_systems_that_are_not_there_yet() {
        let mut h = harness(picker(ready_ubuntu()));
        for _ in 0..3 {
            h.key_press(egui::Key::ArrowRight);
            h.run();
        }
        // ubuntu -> windows11 -> custom -> ubuntu again
        assert_eq!(h.state().0.selected_key(), "ubuntu");
        h.key_press(egui::Key::ArrowLeft);
        h.run();
        assert_eq!(h.state().0.selected_key(), "custom");
    }

    #[test]
    fn enter_starts_the_selected_system() {
        let mut h = harness(picker(ready_ubuntu()));
        h.key_press(egui::Key::Enter);
        h.run();
        assert_eq!(h.state().2, Some(Action::Start("ubuntu".into())));

        // A system that is not ready does not start, and Enter downloads
        // nothing.
        let mut h = harness(picker(catalog(&[])));
        h.key_press(egui::Key::Enter);
        h.run();
        assert_eq!(h.state().2, None);
    }

    #[test]
    fn a_missing_qemu_asks_before_downloading() {
        let mut p = picker(ready_ubuntu());
        p.host = Host::NoQemu;
        let mut h = harness(p);
        assert_eq!(h.state().2, None, "nothing is downloaded without a click");
        h.get_by_label_contains("It is not on this PC yet");
        let start = h.get_by_label("Start Ubuntu 26.04");
        assert!(
            start.accesskit_node().is_disabled(),
            "no start without QEMU"
        );
        h.get_by_label("Download and install QEMU (197 MB)").click();
        h.run();
        assert_eq!(h.state().2, Some(Action::Setup(JobKind::Qemu)));
    }

    #[test]
    fn the_hypervisor_can_be_turned_on_and_then_needs_a_restart() {
        let mut p = picker(ready_ubuntu());
        p.host = Host::HypervisorOff;
        let mut h = harness(p);
        h.get_by_label("Turn on Windows Hypervisor Platform")
            .click();
        h.run();
        assert_eq!(h.state().2, Some(Action::Setup(JobKind::Whp)));
        let mut p = picker(ready_ubuntu());
        p.host = Host::RestartNeeded;
        let h = harness(p);
        h.get_by_label_contains("Restart Windows to finish");
    }

    #[test]
    fn running_sandboxes_are_listed_with_open_window_and_stop() {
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
        assert_eq!(h.state().2, Some(Action::OpenWindow("ab12cd34".into())));
        h.get_by_label("Stop").click();
        h.run();
        assert_eq!(
            h.state().2,
            Some(Action::StopSandbox {
                id: "ab12cd34".into(),
                force: true
            })
        );
    }

    #[test]
    fn hardware_presets_and_network_choice_update_settings() {
        let mut h = harness(picker(ready_ubuntu()));
        h.get_by_label("Customize").click();
        h.run();
        h.get_by_label("Light laptop (2c / 2G)").click();
        h.run();
        assert_eq!(h.state().2, Some(Action::SaveSettings));
        let choice = &h.state().1.per_system["ubuntu"];
        assert_eq!(choice.cpus, Some(2));
        assert_eq!(choice.memory.as_deref(), Some("2G"));
        assert_eq!(choice.display.as_deref(), Some("1280x720"));
        assert!(choice.cpu_name.as_deref().unwrap().contains("i5-8250U"));

        h.get_by_label("Change").click();
        h.run();
        h.get_by_label("No network").click();
        h.run();
        assert_eq!(
            h.state().1.per_system["ubuntu"].network.as_deref(),
            Some("none")
        );
    }

    #[test]
    fn settings_modal_switches_theme_and_toggles_startup() {
        let mut p = picker(ready_ubuntu());
        p.show_settings = true;
        let mut h = harness(p);
        h.get_by_label("Light").click();
        h.run();
        assert_eq!(h.state().1.theme, Theme::Light);
        assert_eq!(h.state().2, Some(Action::ApplyTheme(Theme::Light)));
        h.get_by_label("Open my last system right away").click();
        h.run();
        assert!(h.state().1.open_last_right_away);
        assert_eq!(h.state().2, Some(Action::SaveSettings));
    }

    #[test]
    fn saved_sandboxes_can_be_reset_with_confirmation() {
        let mut p = picker(ready_ubuntu());
        p.kept = vec![KeptSandbox {
            name: "dev-box".into(),
            os: Some(petribox_core::spec::GuestOs::Ubuntu),
        }];
        let mut h = harness(p);
        h.get_by_label("dev-box");
        h.get_by_label("Reset").click();
        h.run();
        h.get_by_label("Delete saved sandbox 'dev-box'?");
        h.get_by_label("Delete").click();
        h.run();
        assert_eq!(
            h.state().2,
            Some(Action::Setup(JobKind::ResetSandbox("dev-box".into())))
        );
    }

    #[test]
    fn a_saved_sandbox_can_be_shared_when_it_is_not_running() {
        let mut p = picker(ready_ubuntu());
        p.kept = vec![KeptSandbox {
            name: "dev-box".into(),
            os: Some(petribox_core::spec::GuestOs::Ubuntu),
        }];
        let mut h = harness(p);
        h.get_by_label("Share...").click();
        h.run();
        assert_eq!(h.state().2, Some(Action::ShareSandbox("dev-box".into())));
    }

    #[test]
    fn a_shared_sandbox_can_be_opened() {
        let mut h = harness(picker(ready_ubuntu()));
        h.get_by_label("Open shared...").click();
        h.run();
        assert_eq!(h.state().2, Some(Action::OpenShared));
    }

    #[test]
    fn keyboard_arrows_card_menu_build_log_and_open_config() {
        let mut h = harness(picker(ready_ubuntu()));
        assert_eq!(h.state().0.selected_key(), "ubuntu");

        // Arrow keys cycle across system cards.
        h.key_press(egui::Key::ArrowRight);
        h.run();
        assert_ne!(h.state().0.selected_key(), "ubuntu");
        h.key_press(egui::Key::ArrowLeft);
        h.run();
        assert_eq!(h.state().0.selected_key(), "ubuntu");

        // Open config button emits Action::OpenConfig.
        h.get_by_label("Open config...").click();
        h.run();
        assert_eq!(h.state().2, Some(Action::OpenConfig));

        // Ready card "..." menu offers View build log and Remove image (with confirmation).
        h.get_by_label("...").click();
        h.run();
        h.get_by_label("View build log").click();
        h.run();
        assert_eq!(h.state().2, Some(Action::ViewBuildLog("ubuntu".into())));

        // Showing a build log opens the viewer modal, and Close dismisses it.
        h.state_mut().0.build_log = Some(("Ubuntu 26.04".into(), "line 1\nline 2".into()));
        h.run();
        h.get_by_label("Ubuntu 26.04 build log");
        h.get_by_label("Close").click();
        h.run();
        assert!(h.state().0.build_log.is_none());

        // Remove image asks for confirmation first.
        h.get_by_label("...").click();
        h.run();
        h.get_by_label("Remove image").click();
        h.run();
        h.get_by_label("Remove Ubuntu 26.04?");
        h.get_by_label("Remove").click();
        h.run();
        assert_eq!(
            h.state().2,
            Some(Action::Setup(JobKind::RemoveImage("ubuntu".into())))
        );
    }

    #[test]
    fn saved_sandbox_start_storage_keep_and_hardware_reset() {
        let mut p = picker(ready_ubuntu());
        p.kept = vec![KeptSandbox {
            name: "dev-box".into(),
            os: Some(petribox_core::spec::GuestOs::Ubuntu),
        }];
        let mut h = harness(p);

        // One-click Start on a saved sandbox emits StartKept.
        h.get_by_label("Start").click();
        h.run();
        assert_eq!(
            h.state().2,
            Some(Action::StartKept {
                os: "ubuntu".into(),
                name: "dev-box".into(),
            })
        );

        // Hardware preset + Reset to defaults clears overrides.
        h.get_by_label("Customize").click();
        h.run();
        h.get_by_label("Workstation (6c / 8G)").click();
        h.run();
        assert_eq!(
            h.state().1.per_system["ubuntu"].memory.as_deref(),
            Some("8G")
        );
        h.get_by_label("Reset to defaults").click();
        h.run();
        assert_eq!(h.state().1.per_system["ubuntu"].cpus, None);
        assert_eq!(h.state().1.per_system["ubuntu"].memory, None);
        h.get_by_label("Hide").click();
        h.run();

        // Storage panel lets user start a new named saved sandbox.
        h.get_by_label("Configure").click();
        h.run();
        h.get_by_label("Keep my files as a saved sandbox").click();
        h.run();
        // Empty name disables Start.
        assert!(
            h.get_by_label("Start Ubuntu 26.04")
                .accesskit_node()
                .is_disabled()
        );
        // Valid name enables Start with the sandbox name in the button label.
        h.state_mut().0.keep_name = "work-env".into();
        h.run();
        h.get_by_label("Start Ubuntu 26.04 (work-env)").click();
        h.run();
        assert_eq!(
            h.state().2,
            Some(Action::StartKept {
                os: "ubuntu".into(),
                name: "work-env".into(),
            })
        );
    }

    #[test]
    fn running_saved_sandbox_shows_open_window_and_disables_reset() {
        let mut p = picker(ready_ubuntu());
        p.kept = vec![KeptSandbox {
            name: "dev-box".into(),
            os: Some(petribox_core::spec::GuestOs::Ubuntu),
        }];
        p.running = vec![
            serde_json::from_value(serde_json::json!({
                "id": "aa11bb22",
                "os": "ubuntu",
                "state": "ready",
                "persist": "dev-box",
                "pid": 1,
                "supervisor_pid": 2,
                "headless": false,
                "start_ms": 12000,
                "facts": null,
                "uptime_s": 60
            }))
            .unwrap(),
        ];
        let h = harness(p);
        assert!(
            h.get_by_label("Reset").accesskit_node().is_disabled(),
            "a running saved sandbox cannot be reset"
        );
        // Saved row shows Open window instead of a duplicate Start button.
        assert!(h.query_by_label("Start").is_none());
        assert_eq!(h.query_all_by_label("Open window").count(), 2);
    }

    #[test]
    fn stop_all_confirms_and_recheck_host_emits_action() {
        let mut p = picker(ready_ubuntu());
        p.host = Host::NoQemu;
        let mut h = harness(p);
        h.get_by_label("Re-check").click();
        h.run();
        assert_eq!(h.state().2, Some(Action::RecheckHost));

        let mut p = picker(ready_ubuntu());
        p.running = ["aa11bb22", "cc33dd44"]
            .into_iter()
            .map(|id| {
                serde_json::from_value(serde_json::json!({
                    "id": id,
                    "os": "ubuntu",
                    "state": "ready",
                    "persist": null,
                    "pid": 1,
                    "supervisor_pid": 2,
                    "headless": false,
                    "start_ms": 12000,
                    "facts": null,
                    "uptime_s": 30
                }))
                .unwrap()
            })
            .collect();
        let mut h = harness(p);
        h.get_by_label("Stop all").click();
        h.run();
        h.get_by_label("Stop all 2 running sandboxes?");
        h.query_all_by_label("Stop all").last().unwrap().click();
        h.run();
        assert_eq!(h.state().2, Some(Action::StopAllSandboxes));
    }

    #[test]
    fn disabled_start_hints_quick_pick_and_build_log_copy() {
        // A card that is not set up offers to set it up and start it, with
        // no hint that says otherwise.
        let h = harness(picker(catalog(&[])));
        h.get_by_label("Set up and start Ubuntu 26.04");
        assert!(
            h.query_by_label("Download and set up this system above first")
                .is_none()
        );

        // Build log modal displays line count and Copy log button.
        let mut p = picker(ready_ubuntu());
        p.build_log = Some(("Ubuntu 26.04".into(), "first line\nsecond line\n".into()));
        let h = harness(p);
        h.get_by_label("2 lines");
        h.get_by_label("Copy log");

        // Storage quick-pick chip populates the saved sandbox name in one click.
        let mut p = picker(ready_ubuntu());
        p.kept = vec![KeptSandbox {
            name: "my-lab".into(),
            os: Some(petribox_core::spec::GuestOs::Ubuntu),
        }];
        let mut h = harness(p);
        h.get_by_label("Configure").click();
        h.run();
        h.get_by_label("Keep my files as a saved sandbox").click();
        h.run();
        h.get_by_label("Existing:");
        h.query_all_by_label("my-lab").next().unwrap().click();
        h.run();
        h.get_by_label("Start Ubuntu 26.04 (my-lab)");

        // A closing saved sandbox offers Force stop (force: true).
        let mut p = picker(ready_ubuntu());
        p.running = vec![
            serde_json::from_value(serde_json::json!({
                "id": "ee55ff66",
                "os": "ubuntu",
                "state": "closing",
                "persist": "my-lab",
                "pid": 1,
                "supervisor_pid": 2,
                "headless": false,
                "start_ms": 12000,
                "facts": null,
                "uptime_s": 90
            }))
            .unwrap(),
        ];
        let mut h = harness(p);
        h.get_by_label("Force stop").click();
        h.run();
        assert_eq!(
            h.state().2,
            Some(Action::StopSandbox {
                id: "ee55ff66".into(),
                force: true,
            })
        );
    }

    #[test]
    fn windows11_setup_requires_explicit_license_acceptance_each_time() {
        use petribox_engine_qemu::image_windows::LICENSE_NOTICE;

        let mut h = harness(picker(catalog(&[])));
        h.get_by_label("Download and set up (9 GB, about an hour)")
            .click();
        h.run();
        assert_eq!(
            h.state().2,
            None,
            "nothing downloads before the license is accepted"
        );
        h.get_by_label(LICENSE_NOTICE);

        // Cancel downloads nothing.
        h.get_by_label("Cancel").click();
        h.run();
        assert_eq!(h.state().2, None);
        assert!(h.query_by_label(LICENSE_NOTICE).is_none());

        // Clicking again asks again; acceptance is never remembered.
        h.get_by_label("Download and set up (9 GB, about an hour)")
            .click();
        h.run();
        h.get_by_label(LICENSE_NOTICE);
        h.get_by_label("Accept and build").click();
        h.run();
        assert_eq!(
            h.state().2,
            Some(Action::Setup(JobKind::Image("windows11".into())))
        );

        // Retrying a failed Windows 11 build also requires explicit acceptance.
        let mut cards = catalog(&[]);
        cards[1].state = CardState::Failed {
            message: "timed out".into(),
            log_tail: vec![],
        };
        let mut h = harness(picker(cards));
        h.get_by_label("Try again").click();
        h.run();
        assert_eq!(h.state().2, None);
        h.get_by_label(LICENSE_NOTICE);
        h.get_by_label("Accept and build").click();
        h.run();
        assert_eq!(
            h.state().2,
            Some(Action::Setup(JobKind::Image("windows11".into())))
        );

        // Rebuilding a ready Windows 11 image also requires explicit license acceptance.
        let mut cards = catalog(&[]);
        cards[1].state = CardState::Ready {
            disk_gb: 10.0,
            idle_mb: 2700,
        };
        let mut h = harness(picker(cards));
        h.get_by_label("...").click();
        h.run();
        h.get_by_label("Rebuild image").click();
        h.run();
        h.get_by_label("Rebuild Windows 11?");
        h.get_by_label("Rebuild").click();
        h.run();
        assert_eq!(h.state().2, None, "rebuild waits for license acceptance");
        h.get_by_label(LICENSE_NOTICE);
        h.get_by_label("Accept and build").click();
        h.run();
        assert_eq!(
            h.state().2,
            Some(Action::Setup(JobKind::RebuildImage("windows11".into())))
        );
    }

    #[test]
    fn windows11_allows_only_one_running_sandbox_at_a_time() {
        let mut cards = ready_ubuntu();
        cards[1].state = CardState::Ready {
            disk_gb: 10.0,
            idle_mb: 2700,
        };
        let mut p = Picker::new(cards, Some("windows11"));
        p.host = Host::Ready;
        p.host_cpus = 8;
        p.kept = vec![KeptSandbox {
            name: "win-lab".into(),
            os: Some(petribox_core::spec::GuestOs::Windows11),
        }];
        p.running = vec![
            serde_json::from_value(serde_json::json!({
                "id": "aa11bb22",
                "os": "windows11",
                "state": "ready",
                "persist": null,
                "pid": 1,
                "supervisor_pid": 2,
                "headless": false,
                "start_ms": 30000,
                "facts": null,
                "uptime_s": 90
            }))
            .unwrap(),
        ];

        let mut h = harness(p);
        assert!(
            h.get_by_label("Start Windows 11")
                .accesskit_node()
                .is_disabled(),
            "cannot start a second Windows 11 sandbox"
        );
        h.get_by_label_contains("One Windows 11 sandbox runs at a time");
        assert!(
            h.get_by_label("Start").accesskit_node().is_disabled(),
            "a saved Windows 11 sandbox cannot start while another runs"
        );
        h.key_press(egui::Key::Enter);
        h.run();
        assert_eq!(h.state().2, None);

        // Ubuntu can still start while Windows 11 is running.
        h.state_mut().0.selected = 0;
        h.run();
        assert!(
            !h.get_by_label("Start Ubuntu 26.04")
                .accesskit_node()
                .is_disabled()
        );
    }

    #[test]
    fn rebuild_to_license_modal_does_not_carry_focus_to_accept() {
        let mut cards = catalog(&[]);
        cards[1].state = CardState::Ready {
            disk_gb: 10.0,
            idle_mb: 2700,
        };
        let mut h = harness(picker(cards));
        h.get_by_label("...").click();
        h.run();
        h.get_by_label("Rebuild image").click();
        h.run();
        h.get_by_label("Rebuild Windows 11?");
        // Move keyboard focus onto "Rebuild", press Enter to advance to the license
        // modal, then press Enter a second time: focus must not carry onto "Accept and build".
        h.get_by_label("Rebuild").focus();
        h.run();
        h.key_press(egui::Key::Enter);
        h.run_steps(4);
        h.get_by_label(LICENSE_NOTICE);
        assert_eq!(h.state().2, None);

        h.key_press(egui::Key::Enter);
        h.run_steps(4);
        assert_eq!(
            h.state().2,
            None,
            "a second Enter must not accept the license unread"
        );
        h.get_by_label(LICENSE_NOTICE);
    }

    #[test]
    fn license_modal_keeps_buttons_on_screen_in_a_short_window() {
        let mut h = Harness::builder()
            .with_size([800.0, 320.0])
            .with_context_setup(|ctx| {
                crate::theme::install_fonts(ctx);
                crate::theme::apply(ctx, Theme::Dark);
            })
            .build_ui_state(
                |ui, state: &mut TestState| {
                    if let Some(action) = state.0.ui(ui, &mut state.1) {
                        state.2 = Some(action);
                    }
                },
                (picker(catalog(&[])), Settings::default(), None),
            );
        h.run();
        h.get_by_label("Download and set up (9 GB, about an hour)")
            .click();
        h.run_steps(6);
        let accept = h.get_by_label("Accept and build");
        let bounds = accept.accesskit_node().raw_bounds().unwrap();
        assert!(
            bounds.y1 <= 320.0,
            "Accept and build fell off the short window: {bounds:?}"
        );
    }

    /// Issue #56: at the app's smallest size the dialog scrolls and its
    /// buttons stay on screen.
    #[test]
    fn custom_iso_modal_keeps_start_install_on_screen_in_a_short_window() {
        let dir = tempfile::tempdir().unwrap();
        let iso = dir.path().join("win11.iso");
        std::fs::write(&iso, b"iso").unwrap();
        let mut h = Harness::builder()
            .with_size([640.0, 420.0])
            .with_context_setup(|ctx| {
                crate::theme::install_fonts(ctx);
                crate::theme::apply(ctx, Theme::Dark);
            })
            .build_ui_state(
                |ui, state: &mut TestState| {
                    if let Some(action) = state.0.ui(ui, &mut state.1) {
                        state.2 = Some(action);
                    }
                },
                (picker(catalog(&[])), Settings::default(), None),
            );
        h.run();
        h.get_by_label("Install from ISO...").click();
        h.run();
        h.state_mut().0.set_custom_iso(iso);
        h.run();
        h.get_by_label("Windows 8 or later").click();
        h.run_steps(6);
        for button in ["Start install", "Cancel"] {
            let bounds = h
                .get_by_label(button)
                .accesskit_node()
                .raw_bounds()
                .unwrap();
            assert!(
                bounds.y1 <= 420.0,
                "{button} fell off the short window: {bounds:?}"
            );
        }
        // The rows that scroll still take clicks, the last one too.
        h.get_by_label("Off").click();
        h.run();
        let last = h.get_by_label("No network");
        last.scroll_to_me();
        h.run();
        h.get_by_label("No network").click();
        h.run();
        h.get_by_label("Start install").click();
        h.run();
        match &h.state().2 {
            Some(Action::Setup(JobKind::InstallCustom(o))) => {
                assert_eq!(o.trim, None);
                assert_eq!(o.network, NetworkMode::None);
            }
            other => panic!("nothing started: {other:?}"),
        }
    }

    fn trimmed_dialog() -> Harness<'static, TestState> {
        let dir = tempfile::tempdir().unwrap();
        let iso = dir.path().join("win11.iso");
        std::fs::write(&iso, b"iso").unwrap();
        let mut h = harness(picker(catalog(&[])));
        h.get_by_label("Install from ISO...").click();
        h.run();
        h.state_mut().0.set_custom_iso(iso);
        // The file only has to exist while it is checked.
        std::mem::forget(dir);
        h.run();
        h.get_by_label("Windows 8 or later").click();
        h.run();
        h
    }

    fn started_trim(h: &Harness<'static, TestState>) -> Option<Option<Answer>> {
        match &h.state().2 {
            Some(Action::Setup(JobKind::InstallCustom(o))) => Some(o.trim.clone()),
            _ => None,
        }
    }

    #[test]
    fn your_windows_is_trimmed_super_by_default() {
        let mut h = trimmed_dialog();
        assert!(
            h.get_by_label("BIOS").accesskit_node().is_disabled(),
            "a trimmed Windows starts from UEFI"
        );
        h.get_by_label("Start install").click();
        h.run();
        let expected = Answer::new(Edition::Pro, None, "en-US", Trim::Super).unwrap();
        assert_eq!(started_trim(&h), Some(Some(expected)));
    }

    #[test]
    fn off_installs_by_hand_as_before() {
        let mut h = trimmed_dialog();
        h.get_by_label("Off").click();
        h.run();
        h.get_by_label("Start install").click();
        h.run();
        assert_eq!(started_trim(&h), Some(None));
    }

    #[test]
    fn a_bad_product_key_is_shown_and_nothing_starts() {
        let mut h = trimmed_dialog();
        h.state_mut().0.custom_install.as_mut().unwrap().key = HiddenText("not a key".into());
        h.run();
        h.get_by_label("Start install").click();
        h.run();
        assert_eq!(started_trim(&h), None);
        h.get_by_label_contains("product key");
        let dialog = h.state().0.custom_install.as_ref().unwrap();
        assert!(
            !format!("{dialog:?}").contains("not a key"),
            "the key is never printed"
        );
    }

    #[test]
    fn windows_7_installs_from_bios() {
        let dir = tempfile::tempdir().unwrap();
        let iso = dir.path().join("win7.iso");
        std::fs::write(&iso, b"iso").unwrap();

        let mut h = harness(picker(catalog(&[])));
        h.get_by_label("Install from ISO...").click();
        h.run();
        h.state_mut().0.set_custom_iso(iso.clone());
        h.run();
        h.get_by_label("Windows 7 or Vista").click();
        h.run();
        assert!(h.get_by_label("UEFI").accesskit_node().is_disabled());
        h.get_by_label("Start install").click();
        h.run();
        assert!(matches!(
            &h.state().2,
            Some(Action::Setup(JobKind::InstallCustom(o)))
                if o.kind == SystemKind::Windows7 && o.firmware == "bios"
        ));
    }

    #[test]
    fn windows_xp_installs_from_bios() {
        let dir = tempfile::tempdir().unwrap();
        let iso = dir.path().join("xp.iso");
        std::fs::write(&iso, b"iso").unwrap();

        let mut h = harness(picker(catalog(&[])));
        h.get_by_label("Install from ISO...").click();
        h.run();
        h.state_mut().0.set_custom_iso(iso.clone());
        h.run();
        h.get_by_label("Windows XP or older").click();
        h.run();
        assert!(
            h.get_by_label("UEFI").accesskit_node().is_disabled(),
            "Windows XP has no UEFI support"
        );
        h.get_by_label("Start install").click();
        h.run();
        assert_eq!(
            h.state().2,
            Some(Action::Setup(JobKind::InstallCustom(
                CustomInstallOptions {
                    iso,
                    kind: SystemKind::WindowsXp,
                    firmware: "bios".into(),
                    disk_size: "64G".into(),
                    network: NetworkMode::Internet,
                    trim: None,
                }
            )))
        );
    }

    #[test]
    fn custom_iso_modal_picks_options_and_starts_install() {
        let dir = tempfile::tempdir().unwrap();
        let iso = dir.path().join("alpine-3.21.iso");
        std::fs::write(&iso, b"iso").unwrap();
        let bad = dir.path().join("not-an-iso.txt");
        std::fs::write(&bad, b"txt").unwrap();

        let mut h = harness(picker(catalog(&[])));
        h.get_by_label("Install from ISO...").click();
        h.run();
        h.get_by_label("Install your own system");
        assert!(
            h.get_by_label("Start install")
                .accesskit_node()
                .is_disabled(),
            "Start install stays disabled until an ISO is picked"
        );
        h.get_by_label("Choose .iso...").click();
        h.run();
        assert_eq!(h.state().2, Some(Action::PickCustomIso));

        // Non-.iso file is rejected cleanly.
        h.state_mut().0.set_custom_iso(bad);
        h.run();
        h.get_by_label_contains("ends in .iso");
        assert!(
            h.get_by_label("Start install")
                .accesskit_node()
                .is_disabled()
        );

        // Valid .iso file enables Start install and passes all chosen options.
        h.state_mut().0.set_custom_iso(iso.clone());
        h.run();
        h.get_by_label("Windows 8 or later").click();
        h.run();
        // Installed by hand, as for any system.
        h.get_by_label("Off").click();
        h.run();
        h.get_by_label("BIOS").click();
        h.run();
        h.get_by_label("100G").click();
        h.run();
        h.get_by_label("No network").click();
        h.run();
        h.get_by_label("Start install").click();
        h.run();
        assert_eq!(
            h.state().2,
            Some(Action::Setup(JobKind::InstallCustom(
                CustomInstallOptions {
                    iso: iso.clone(),
                    kind: SystemKind::Windows,
                    firmware: "bios".into(),
                    disk_size: "100G".into(),
                    network: NetworkMode::None,
                    trim: None,
                }
            )))
        );

        // After a failed custom install, "Log" is hidden and "Try again" restores previous choices.
        h.state_mut().0.cards[2].state = CardState::Failed {
            message: "the install ended".into(),
            log_tail: vec![],
        };
        h.state_mut().2 = None;
        h.run();
        assert!(h.query_by_label("Log").is_none());
        h.get_by_label("Try again").click();
        h.run();
        h.get_by_label("alpine-3.21.iso");
        assert!(
            !h.get_by_label("Start install")
                .accesskit_node()
                .is_disabled(),
            "previous ISO choice should be restored on Try again"
        );
    }

    #[test]
    fn settings_modal_sets_default_system() {
        let mut cards = ready_ubuntu();
        cards[2].state = CardState::Ready {
            disk_gb: 4.0,
            idle_mb: 0,
        };
        let mut p = picker(cards);
        p.show_settings = true;
        let mut h = harness(p);
        h.get_by_label("Default system");
        // Unbuilt Windows 11 is disabled as a default system.
        assert!(
            h.query_all_by_label("Windows 11")
                .last()
                .unwrap()
                .accesskit_node()
                .is_disabled()
        );
        // Ready custom system can be selected.
        h.query_all_by_label("Your own system")
            .last()
            .unwrap()
            .click();
        h.run();
        assert_eq!(h.state().1.default_system.as_deref(), Some("custom"));
        assert_eq!(h.state().2, Some(Action::SaveSettings));
        // "Last used" resets default_system back to None.
        h.get_by_label("Last used").click();
        h.run();
        assert_eq!(h.state().1.default_system, None);
    }

    #[test]
    fn close_during_install_asks_before_discarding() {
        let mut p = picker(catalog(&[]));
        p.ask_close_install();
        let mut h = harness(p);
        h.get_by_label(
            "An install is running in its window. Closing Petribox discards it. Close anyway?",
        );
        h.get_by_label("Keep running").click();
        h.run();
        assert_eq!(h.state().2, None);

        h.state_mut().0.ask_close_install();
        h.run();
        h.get_by_label("Close anyway").click();
        h.run();
        assert_eq!(h.state().2, Some(Action::ConfirmCloseDuringInstall));
    }

    #[test]
    fn update_banner_has_install_button_and_disables_while_installing() {
        let mut p = picker(ready_ubuntu());
        p.update = Some(crate::update::Release {
            tag: "v0.2.0".into(),
            url: "https://github.com/KuchiSofts/petribox/releases/tag/v0.2.0".into(),
        });
        let mut h = harness(p);
        h.get_by_label("Petribox v0.2.0 is out.");
        h.get_by_label("Install").click();
        h.run();
        assert_eq!(h.state().2, Some(Action::InstallUpdate));

        // While installing, the button shows "Installing..." and is disabled,
        // and Dismiss is also disabled.
        h.state_mut().0.installing_update = true;
        h.state_mut().2 = None;
        h.run();
        assert!(
            h.get_by_label("Installing...")
                .accesskit_node()
                .is_disabled()
        );
        assert!(h.get_by_label("Dismiss").accesskit_node().is_disabled());

        // While another setup job is busy, Install is disabled.
        h.state_mut().0.installing_update = false;
        h.state_mut().0.busy = true;
        h.run();
        assert!(h.get_by_label("Install").accesskit_node().is_disabled());
    }

    #[test]
    fn after_an_update_the_app_offers_to_restart() {
        let mut p = picker(ready_ubuntu());
        p.update_installed = Some("v0.2.0".into());
        let mut h = harness(p);
        h.get_by_label("Petribox v0.2.0 is installed.");
        h.get_by_label("Restart now").click();
        h.run();
        assert_eq!(h.state().2, Some(Action::RestartApp));

        // A running setup would be cut off by the restart.
        h.state_mut().0.busy = true;
        h.run();
        assert!(h.get_by_label("Restart now").accesskit_node().is_disabled());
    }

    #[test]
    fn an_update_without_the_attestation_says_so() {
        let mut p = picker(ready_ubuntu());
        p.update_installed = Some("v0.2.0".into());
        p.update_unattested = true;
        let h = harness(p);
        h.get_by_label_contains("checked against the release checksums only");
    }
}
