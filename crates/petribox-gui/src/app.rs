//! The app's window.

use crate::mode::Mode;
use crate::settings::Settings;
use crate::theme;
use eframe::egui;
use std::path::PathBuf;

pub struct App {
    mode: Mode,
    settings: Settings,
    settings_path: PathBuf,
    /// A problem to show instead of the normal page, such as a bad command line.
    problem: Option<String>,
}

impl App {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        mode: Result<Mode, String>,
        settings_path: PathBuf,
    ) -> App {
        let settings = Settings::load(&settings_path);
        theme::install_fonts(&cc.egui_ctx);
        theme::apply(&cc.egui_ctx, settings.theme);
        let (mode, problem) = match mode {
            Ok(mode) => (mode, None),
            Err(text) => (Mode::Picker, Some(text)),
        };
        App {
            mode,
            settings,
            settings_path,
            problem,
        }
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        // Nothing here asks for another frame: egui draws again only when
        // something happens, so an idle window costs no CPU.
        egui::Panel::top("toolbar")
            .exact_size(theme::TOOLBAR_HEIGHT)
            .show(ui, |ui| {
                ui.horizontal_centered(|ui| ui.strong("Petribox"));
            });
        egui::Frame::central_panel(ui.style()).show(ui, |ui| {
            ui.set_min_size(ui.available_size());
            if let Some(problem) = &self.problem {
                ui.colored_label(ui.visuals().error_fg_color, problem);
                return;
            }
            let _ = (&self.mode, &self.settings, &self.settings_path);
            ui.vertical_centered(|ui| {
                ui.add_space(ui.available_height() / 3.0);
                ui.heading("Petribox");
            });
        });
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        // A settings file that cannot be written loses this run's choices only.
        let _ = self.settings.save(&self.settings_path);
    }
}
