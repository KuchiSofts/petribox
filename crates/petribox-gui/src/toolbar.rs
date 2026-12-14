//! The sandbox window's toolbar.

use crate::copy::CopyState;
use crate::sandbox::Usage;
use crate::screen::{ALT, CTRL, DELETE, GuestKey, SUPER, TAB};
use crate::theme::{self, Palette, icon, with_icon};
use eframe::egui::{self, Color32, RichText};
use petribox_core::spec::NetworkMode;

/// The warning colour for a sandbox that can reach this PC.
pub const AMBER: Color32 = theme::AMBER;
pub const HOST_WARNING: &str = "This sandbox can reach this PC and your local network";

/// Below this width the tools show their icons alone, their names in tips.
const FULL_LABELS_WIDTH: f32 = 1100.0;
/// The room a copy's progress takes, beside the tools.
const COPY_PROGRESS_WIDTH: f32 = 280.0;

/// A tool's text: its icon, and its name when there is room.
fn tool_text(compact: bool, icon: char, name: &str) -> String {
    if compact {
        icon.to_string()
    } else {
        with_icon(icon, name)
    }
}

/// Gives a tool its plain name for screen readers (never the icon glyph),
/// and whether it is on when it turns on and off. Shown as an icon alone,
/// the tool also gets its name at the top of its tip.
fn named(
    response: egui::Response,
    compact: bool,
    name: &str,
    tip: &str,
    on: Option<bool>,
) -> egui::Response {
    let enabled = response.enabled();
    response.widget_info(|| match on {
        Some(on) => egui::WidgetInfo::selected(egui::Role::Button, enabled, on, name),
        None => egui::WidgetInfo::labeled(egui::Role::Button, enabled, name),
    });
    if compact {
        response.on_hover_text(format!("{name}\n{tip}"))
    } else {
        response.on_hover_text(tip)
    }
}

const PRINT_SCREEN: GuestKey = GuestKey {
    keysym: 0xff61,
    scancode: 0xb7,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Tool {
    Screenshot,
    /// Pick files (or, with `folder`, a folder) to copy in.
    CopyIn {
        folder: bool,
    },
    CancelCopy,
    /// Press these keys together in the guest.
    Keys(Vec<GuestKey>),
    /// Switch fullscreen on or off.
    ToggleFullscreen,
    /// Toggle the bottom Run / Monitor / Copy-out drawer.
    ToggleTools,
    /// Open the Copy-out tab directly.
    OpenCopyOut,
}

pub struct Bar<'a> {
    pub usage: Option<Usage>,
    pub network: NetworkMode,
    pub actual_size: &'a mut bool,
    pub fullscreen: bool,
    /// Whether this sandbox runs the Petribox guest agent (false for custom ISOs).
    pub has_agent: bool,
    /// Whether the bottom DevTools drawer is open.
    pub tools_open: bool,
    /// Whether the guest agent supports Run / Monitor / Copy out.
    pub can_tools: bool,
    /// The screen is up, so its tools work.
    pub screen: bool,
    /// Current guest screen resolution, when known.
    pub resolution: Option<(u16, u16)>,
    /// Name of this saved sandbox, or `None` when throwaway.
    pub saved_name: Option<&'a str>,
    /// The sandbox can take files.
    pub can_copy: bool,
    /// A copy under way or just finished.
    pub copy: Option<&'a CopyState>,
}

impl Bar<'_> {
    pub fn ui(self, ui: &mut egui::Ui) -> Option<Tool> {
        let p = Palette::of(ui);
        let mut tool = None;
        ui.horizontal_centered(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            // One look for every tool: no fill or border until hovered or
            // turned on, with the usual padding.
            let quiet = &mut ui.visuals_mut().widgets.inactive;
            quiet.weak_bg_fill = Color32::TRANSPARENT;
            quiet.bg_stroke = egui::Stroke::NONE;
            let copying = matches!(self.copy, Some(CopyState::Copying { .. }));
            let copy_shown = self
                .copy
                .is_some_and(|c| !matches!(c, CopyState::Failed(_)));
            let room = FULL_LABELS_WIDTH + if copy_shown { COPY_PROGRESS_WIDTH } else { 0.0 };
            let compact = ui.available_width() < room;
            if self.has_agent {
                ui.add_enabled_ui(self.screen && self.can_copy && !copying, |ui| {
                    let menu = ui.menu_button(tool_text(compact, icon::COPY_IN, "Copy in"), |ui| {
                        if ui.button("Files").clicked() {
                            tool = Some(Tool::CopyIn { folder: false });
                            ui.close();
                        }
                        if ui.button("A folder").clicked() {
                            tool = Some(Tool::CopyIn { folder: true });
                            ui.close();
                        }
                        ui.separator();
                        ui.label(
                            RichText::new("One-way copy to guest Desktop")
                                .size(11.0)
                                .color(p.text_muted),
                        );
                    });
                    named(
                        menu.response,
                        compact,
                        "Copy in",
                        "Or drag files and folders onto the screen.",
                        None,
                    );
                });
                let button = ui.add_enabled(
                    self.can_tools,
                    egui::Button::new(tool_text(compact, icon::COPY_OUT, "Copy out")),
                );
                if named(
                    button,
                    compact,
                    "Copy out",
                    "Safely copy a file or folder out of the sandbox into a new folder",
                    None,
                )
                .clicked()
                {
                    tool = Some(Tool::OpenCopyOut);
                }
                let button = ui.add_enabled(
                    self.can_tools,
                    egui::Button::selectable(
                        self.tools_open,
                        tool_text(compact, icon::TOOLS, "Tools"),
                    ),
                );
                if named(
                    button,
                    compact,
                    "Tools",
                    "Run guest commands, monitor CPU/RAM sparklines, or copy files out",
                    Some(self.tools_open),
                )
                .clicked()
                {
                    tool = Some(Tool::ToggleTools);
                }
            }
            let button = ui.add_enabled(
                self.screen,
                egui::Button::new(tool_text(compact, icon::CAMERA, "Screenshot")),
            );
            if named(
                button,
                compact,
                "Screenshot",
                "Save a PNG picture of the guest screen",
                None,
            )
            .clicked()
            {
                tool = Some(Tool::Screenshot);
            }
            ui.add_enabled_ui(self.screen, |ui| {
                let menu = ui.menu_button(tool_text(compact, icon::KEYBOARD, "Keys"), |ui| {
                    for (label, keys) in [
                        ("Ctrl+Alt+Del", vec![CTRL, ALT, DELETE]),
                        ("Windows key", vec![SUPER]),
                        ("Alt+Tab", vec![ALT, TAB]),
                        ("Print Screen", vec![PRINT_SCREEN]),
                    ] {
                        if ui.button(label).clicked() {
                            tool = Some(Tool::Keys(keys));
                            ui.close();
                        }
                    }
                });
                named(
                    menu.response,
                    compact,
                    "Keys",
                    "Send system key combinations to the guest",
                    None,
                );
            });
            ui.separator();
            let actual_tip = match self.resolution {
                Some((w, h)) => {
                    format!("Show 1:1 guest pixels ({w}x{h}) instead of scaling to fit")
                }
                None => "Show 1:1 guest pixels instead of scaling to fit".to_string(),
            };
            let toggle = ui.toggle_value(
                self.actual_size,
                tool_text(compact, icon::ACTUAL_SIZE, "Actual size"),
            );
            let on = Some(*self.actual_size);
            named(toggle, compact, "Actual size", &actual_tip, on);
            let (fs_icon, fs_name) = if self.fullscreen {
                (icon::BACK_TO_WINDOW, "Exit fullscreen")
            } else {
                (icon::FULLSCREEN, "Fullscreen")
            };
            let button = ui.selectable_label(self.fullscreen, tool_text(compact, fs_icon, fs_name));
            if named(
                button,
                compact,
                fs_name,
                "Toggle fullscreen window",
                Some(self.fullscreen),
            )
            .clicked()
            {
                tool = Some(Tool::ToggleFullscreen);
            }
            match self.copy {
                Some(CopyState::Copying { items, percent }) => {
                    ui.separator();
                    let s = if *items == 1 { "" } else { "s" };
                    ui.label(format!("Copying {items} item{s}, {percent}%"));
                    ui.add(
                        egui::ProgressBar::new(*percent as f32 / 100.0)
                            .desired_width(84.0)
                            .desired_height(8.0),
                    );
                    if ui.small_button("Cancel").clicked() {
                        tool = Some(Tool::CancelCopy);
                    }
                }
                Some(CopyState::Done { skipped, .. }) => {
                    ui.separator();
                    let text = match skipped.len() {
                        0 => "Copied to the Desktop".to_string(),
                        n => format!("Copied to the Desktop, {n} skipped"),
                    };
                    theme::pill(ui, &text, p.accent, p.accent_bg, Some(p.accent));
                }
                Some(CopyState::Cancelled { .. }) => {
                    ui.separator();
                    theme::pill(ui, "Copy cancelled", p.text_muted, p.pill_bg, None);
                }
                Some(CopyState::Failed(_)) | None => {}
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                // The names the picker gives the same choices.
                let network = match self.network {
                    NetworkMode::Internet => "Internet only",
                    NetworkMode::None => "No network",
                    NetworkMode::Host => "Host & LAN",
                };
                match self.network {
                    NetworkMode::Host => {
                        theme::pill(ui, network, AMBER, p.amber_bg, Some(AMBER))
                            .on_hover_text(HOST_WARNING);
                    }
                    NetworkMode::Internet => {
                        theme::pill(ui, network, p.accent, p.accent_bg, Some(p.accent))
                            .on_hover_text(
                                "Public internet only; blocks this PC and local network",
                            );
                    }
                    NetworkMode::None => {
                        theme::pill(ui, network, p.text_muted, p.pill_bg, None)
                            .on_hover_text("No network card in the guest");
                    }
                }
                if let Some(usage) = self.usage {
                    let low_disk = usage.disk_free_tenths_gb.is_some_and(|t| t < 10);
                    let (fg, bg, dot) = if low_disk {
                        (AMBER, p.amber_bg, Some(AMBER))
                    } else {
                        (p.text, p.pill_bg, None)
                    };
                    let mut tip = if usage.mem_total_mb > 0 {
                        format!(
                            "CPU: {}%  |  RAM: {} / {} MB",
                            usage.cpu_percent, usage.mem_used_mb, usage.mem_total_mb
                        )
                    } else {
                        format!(
                            "CPU: {}%  |  RAM: {} MB",
                            usage.cpu_percent, usage.mem_used_mb
                        )
                    };
                    if let Some(tenths) = usage.disk_free_tenths_gb {
                        let gb = tenths as f32 / 10.0;
                        if low_disk {
                            tip.push_str(&format!("  |  Low guest disk: {gb:.1} GB free"));
                        } else {
                            tip.push_str(&format!("  |  Guest disk free: {gb:.1} GB"));
                        }
                    }
                    theme::pill(
                        ui,
                        &format!("CPU {}%   RAM {} MB", usage.cpu_percent, usage.mem_used_mb),
                        fg,
                        bg,
                        dot,
                    )
                    .on_hover_text(tip);
                }
                if let Some(name) = self.saved_name {
                    theme::pill(
                        ui,
                        &format!("Saved: {name}"),
                        p.accent,
                        p.accent_bg,
                        Some(p.accent),
                    )
                    .on_hover_text("Files in this sandbox are saved when you close it");
                }
            });
        });
        tool
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui_kittest::Harness;
    use egui_kittest::kittest::{NodeT, Queryable};

    fn bar_harness(clicked: &'static str) -> Option<Tool> {
        bar_harness_at(1280.0, clicked)
    }

    fn bar_harness_at(width: f32, clicked: &'static str) -> Option<Tool> {
        let out;
        {
            let mut h = Harness::builder()
                .with_size([width, 48.0])
                .with_context_setup(crate::theme::install_fonts)
                .build_ui_state(
                    |ui, out: &mut Option<Tool>| {
                        let mut actual = false;
                        let got = Bar {
                            usage: None,
                            network: NetworkMode::Internet,
                            actual_size: &mut actual,
                            fullscreen: false,
                            has_agent: true,
                            tools_open: false,
                            can_tools: true,
                            screen: true,
                            resolution: None,
                            saved_name: None,
                            can_copy: true,
                            copy: None,
                        }
                        .ui(ui);
                        if got.is_some() {
                            *out = got;
                        }
                    },
                    None,
                );
            h.run();
            h.get_by_label_contains(clicked).click();
            h.run();
            out = h.state().clone();
        }
        out
    }

    #[test]
    fn each_tool_answers_its_button() {
        assert_eq!(bar_harness("Screenshot"), Some(Tool::Screenshot));
        assert_eq!(bar_harness("Copy out"), Some(Tool::OpenCopyOut));
        assert_eq!(bar_harness("Tools"), Some(Tool::ToggleTools));
        assert_eq!(bar_harness("Fullscreen"), Some(Tool::ToggleFullscreen));
    }

    /// A narrow window shows the tools as icons alone; each keeps its name.
    #[test]
    fn a_narrow_toolbar_keeps_every_tool_by_name() {
        assert_eq!(bar_harness_at(900.0, "Screenshot"), Some(Tool::Screenshot));
        assert_eq!(bar_harness_at(900.0, "Copy out"), Some(Tool::OpenCopyOut));
        assert_eq!(bar_harness_at(900.0, "Tools"), Some(Tool::ToggleTools));
        assert_eq!(
            bar_harness_at(900.0, "Fullscreen"),
            Some(Tool::ToggleFullscreen)
        );
    }

    fn bar_at(width: f32, tools_open: bool) -> Harness<'static> {
        let mut h = Harness::builder()
            .with_size([width, 48.0])
            .with_context_setup(crate::theme::install_fonts)
            .build_ui(move |ui| {
                let mut actual = false;
                let _ = Bar {
                    usage: None,
                    network: NetworkMode::Internet,
                    actual_size: &mut actual,
                    fullscreen: false,
                    has_agent: true,
                    tools_open,
                    can_tools: true,
                    screen: true,
                    resolution: None,
                    saved_name: None,
                    can_copy: true,
                    copy: None,
                }
                .ui(ui);
            });
        h.run();
        h
    }

    /// A screen reader hears each tool's plain name, never its icon glyph.
    #[test]
    fn each_tool_is_named_without_its_icon() {
        for width in [1280.0, 900.0] {
            let h = bar_at(width, false);
            for name in [
                "Copy in",
                "Copy out",
                "Tools",
                "Screenshot",
                "Keys",
                "Actual size",
                "Fullscreen",
            ] {
                h.get_by_label(name);
            }
        }
    }

    /// Only the tools that turn on and off say whether they are on.
    #[test]
    fn only_switches_say_whether_they_are_on() {
        use egui::accesskit::Toggled;
        for width in [1280.0, 900.0] {
            let h = bar_at(width, true);
            let toggled = |name: &str| h.get_by_label(name).accesskit_node().toggled();
            assert_eq!(toggled("Tools"), Some(Toggled::True), "{width}");
            assert_eq!(toggled("Fullscreen"), Some(Toggled::False), "{width}");
            assert_eq!(toggled("Screenshot"), None, "{width}");
            assert_eq!(toggled("Copy out"), None, "{width}");
        }
    }
}
