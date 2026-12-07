//! How the app looks: Windows' own font when it is there, a teal accent,
//! and light, dark or whatever Windows uses.

use crate::settings::Theme;
use eframe::egui::{self, Color32, FontData, FontDefinitions, FontFamily, ThemePreference};
use std::path::Path;
use std::sync::Arc;

pub const ACCENT: Color32 = Color32::from_rgb(0x14, 0xb8, 0xa6);
pub const TOOLBAR_HEIGHT: f32 = 36.0;
/// Fonts are read from Windows and never shipped with Petribox. The first
/// one found in each list is used first; the others fill in missing letters.
const TEXT_FONTS: [&str; 4] = ["SegUIVar.ttf", "segoeui.ttf", "seguisym.ttf", "arial.ttf"];
const CODE_FONTS: [&str; 3] = ["consola.ttf", "cour.ttf", "seguisym.ttf"];

/// The fonts in `dir` (Windows' font folder) for text and for code.
fn windows_fonts(dir: &Path) -> FontDefinitions {
    let mut fonts = FontDefinitions::empty();
    for (family, files) in [
        (FontFamily::Proportional, &TEXT_FONTS[..]),
        (FontFamily::Monospace, &CODE_FONTS[..]),
    ] {
        let mut names = Vec::new();
        for file in files {
            if !fonts.font_data.contains_key(*file) {
                let Ok(bytes) = std::fs::read(dir.join(file)) else {
                    continue;
                };
                fonts
                    .font_data
                    .insert((*file).into(), Arc::new(FontData::from_owned(bytes)));
            }
            names.push((*file).to_string());
        }
        fonts.families.insert(family, names);
    }
    fonts
}

/// Loads Windows' own fonts. Called once at start.
pub fn install_fonts(ctx: &egui::Context) {
    let windows = std::env::var_os("WINDIR").unwrap_or_else(|| r"C:\Windows".into());
    ctx.set_fonts(windows_fonts(&Path::new(&windows).join("Fonts")));
}

/// Sets the theme and the accent colour in both the light and dark look.
pub fn apply(ctx: &egui::Context, theme: Theme) {
    for (look, mut visuals) in [
        (egui::Theme::Light, egui::Visuals::light()),
        (egui::Theme::Dark, egui::Visuals::dark()),
    ] {
        visuals.selection.bg_fill = ACCENT;
        visuals.hyperlink_color = ACCENT;
        visuals.widgets.hovered.bg_stroke.color = ACCENT;
        ctx.set_visuals_of(look, visuals);
    }
    ctx.set_theme(match theme {
        Theme::System => ThemePreference::System,
        Theme::Light => ThemePreference::Light,
        Theme::Dark => ThemePreference::Dark,
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_and_code_fonts_come_from_windows() {
        let fonts = windows_fonts(Path::new(r"C:\Windows\Fonts"));
        let text = &fonts.families[&FontFamily::Proportional];
        let code = &fonts.families[&FontFamily::Monospace];
        assert!(!text.is_empty() && !code.is_empty(), "{:?}", fonts.families);
        for name in text.iter().chain(code) {
            assert!(fonts.font_data.contains_key(name), "{name} is loaded");
        }
    }

    #[test]
    fn no_windows_fonts_means_no_families() {
        let d = std::env::temp_dir().join("petribox-no-fonts-here");
        let fonts = windows_fonts(&d);
        assert!(fonts.font_data.is_empty());
    }
}
