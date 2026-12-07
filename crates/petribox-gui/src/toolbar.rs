//! The sandbox window's toolbar.

use crate::copy::CopyState;
use crate::sandbox::Usage;
use crate::screen::{ALT, CTRL, DELETE, GuestKey, SUPER, TAB};
use crate::theme;
use eframe::egui::{self, Color32, RichText};
use petribox_core::spec::NetworkMode;

/// The warning colour for a sandbox that can reach this PC.
pub const AMBER: Color32 = Color32::from_rgb(0xf5, 0x9e, 0x0b);
pub const HOST_WARNING: &str = "This sandbox can reach this PC and your local network";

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
}

pub struct Bar<'a> {
    pub usage: Option<Usage>,
    pub network: NetworkMode,
    pub actual_size: &'a mut bool,
    /// The screen is up, so its tools work.
    pub screen: bool,
    /// The sandbox can take files.
    pub can_copy: bool,
    /// A copy under way or just finished.
    pub copy: Option<&'a CopyState>,
}

impl Bar<'_> {
    pub fn ui(self, ui: &mut egui::Ui) -> Option<Tool> {
        let mut tool = None;
        ui.horizontal_centered(|ui| {
            let copying = matches!(self.copy, Some(CopyState::Copying { .. }));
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
                })
                .response
                .on_hover_text("Or drag files and folders onto the screen.");
            });
            if ui
                .add_enabled(self.screen, egui::Button::new("Screenshot"))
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
                    ] {
                        if ui.button(label).clicked() {
                            tool = Some(Tool::Keys(keys));
                            ui.close();
                        }
                    }
                });
            });
            ui.toggle_value(self.actual_size, "Actual size");
            match self.copy {
                Some(CopyState::Copying { items, percent }) => {
                    ui.separator();
                    let s = if *items == 1 { "" } else { "s" };
                    ui.label(format!("Copying {items} item{s}, {percent}%"));
                    if ui.button("Cancel").clicked() {
                        tool = Some(Tool::CancelCopy);
                    }
                }
                Some(CopyState::Done { skipped, .. }) => {
                    ui.separator();
                    let text = match skipped.len() {
                        0 => "Copied to the Desktop".to_string(),
                        n => format!("Copied to the Desktop, {n} skipped"),
                    };
                    ui.label(RichText::new(text).color(theme::ACCENT));
                }
                Some(CopyState::Cancelled { .. }) => {
                    ui.separator();
                    ui.label("Copy cancelled");
                }
                Some(CopyState::Failed(_)) | None => {}
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let network = format!("Network: {}", self.network.as_str());
                if self.network == NetworkMode::Host {
                    ui.label(RichText::new(network).color(AMBER).strong())
                        .on_hover_text(HOST_WARNING);
                } else {
                    ui.label(RichText::new(network).color(theme::ACCENT));
                }
                if let Some(usage) = self.usage {
                    ui.separator();
                    ui.label(format!(
                        "CPU {}%   RAM {} MB",
                        usage.cpu_percent, usage.mem_used_mb
                    ));
                }
            });
        });
        tool
    }
}
