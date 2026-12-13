//! The sandbox window's toolbar.

use crate::copy::CopyState;
use crate::sandbox::Usage;
use crate::screen::{ALT, CTRL, DELETE, GuestKey, SUPER, TAB};
use crate::theme::{self, Palette};
use eframe::egui::{self, Color32, RichText};
use petribox_core::spec::NetworkMode;

/// The warning colour for a sandbox that can reach this PC.
pub const AMBER: Color32 = theme::AMBER;
pub const HOST_WARNING: &str = "This sandbox can reach this PC and your local network";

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
            let copying = matches!(self.copy, Some(CopyState::Copying { .. }));
            if self.has_agent {
                ui.add_enabled_ui(self.screen && self.can_copy && !copying, |ui| {
                    ui.menu_button("Copy in", |ui| {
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
                    })
                    .response
                    .on_hover_text("Or drag files and folders onto the screen.");
                });
                if ui
                    .add_enabled(self.can_tools, egui::Button::new("Copy out"))
                    .on_hover_text(
                        "Safely copy a file or folder out of the sandbox into a new folder",
                    )
                    .clicked()
                {
                    tool = Some(Tool::OpenCopyOut);
                }
                if ui
                    .add_enabled(
                        self.can_tools,
                        egui::Button::selectable(self.tools_open, "Tools"),
                    )
                    .on_hover_text(
                        "Run guest commands, monitor CPU/RAM sparklines, or copy files out",
                    )
                    .clicked()
                {
                    tool = Some(Tool::ToggleTools);
                }
            }
            if ui
                .add_enabled(self.screen, egui::Button::new("Screenshot"))
                .on_hover_text("Save a PNG picture of the guest screen")
                .clicked()
            {
                tool = Some(Tool::Screenshot);
            }
            ui.add_enabled_ui(self.screen, |ui| {
                ui.menu_button("Keys", |ui| {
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
                })
                .response
                .on_hover_text("Send system key combinations to the guest");
            });
            ui.separator();
            let actual_tip = match self.resolution {
                Some((w, h)) => {
                    format!("Show 1:1 guest pixels ({w}x{h}) instead of scaling to fit")
                }
                None => "Show 1:1 guest pixels instead of scaling to fit".to_string(),
            };
            ui.toggle_value(self.actual_size, "Actual size")
                .on_hover_text(actual_tip);
            let fs_label = if self.fullscreen {
                "Exit fullscreen"
            } else {
                "Fullscreen"
            };
            if ui
                .selectable_label(self.fullscreen, fs_label)
                .on_hover_text("Toggle fullscreen window")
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
                let network = format!("Network: {}", self.network.as_str());
                match self.network {
                    NetworkMode::Host => {
                        theme::pill(ui, &network, AMBER, p.amber_bg, Some(AMBER))
                            .on_hover_text(HOST_WARNING);
                    }
                    NetworkMode::Internet => {
                        theme::pill(ui, &network, p.accent, p.accent_bg, Some(p.accent))
                            .on_hover_text(
                                "Public internet only; blocks this PC and local network",
                            );
                    }
                    NetworkMode::None => {
                        theme::pill(ui, &network, p.text_muted, p.pill_bg, None)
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
