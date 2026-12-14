//! How the app looks: Windows' own font when it is there, a teal accent,
//! refined Fluent-inspired light and dark surfaces, and zero idle overhead.

use crate::settings::Theme;
use eframe::egui::{
    self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Margin, Shadow,
    Stroke, TextStyle, ThemePreference, Visuals,
};
use std::path::Path;
use std::sync::Arc;

pub const ACCENT: Color32 = Color32::from_rgb(0x14, 0xb8, 0xa6);
pub const ACCENT_DARK: Color32 = Color32::from_rgb(0x0d, 0x94, 0x88);
pub const AMBER: Color32 = Color32::from_rgb(0xf5, 0x9e, 0x0b);
pub const DANGER: Color32 = Color32::from_rgb(0xef, 0x44, 0x44);

pub const TOOLBAR_HEIGHT: f32 = 40.0;
pub const HEADER_HEIGHT: f32 = 46.0;

/// Semantic colors derived from the active dark or light mode.
#[derive(Clone, Copy, Debug)]
pub struct Palette {
    pub dark: bool,
    pub canvas: Color32,
    pub surface: Color32,
    pub surface_alt: Color32,
    pub surface_hover: Color32,
    pub border: Color32,
    pub border_subtle: Color32,
    pub text: Color32,
    pub text_muted: Color32,
    pub accent: Color32,
    pub accent_bg: Color32,
    pub accent_fg: Color32,
    pub amber: Color32,
    pub amber_bg: Color32,
    pub danger: Color32,
    pub danger_bg: Color32,
    pub pill_bg: Color32,
}

impl Palette {
    pub fn of(ui: &egui::Ui) -> Palette {
        Self::for_mode(ui.visuals().dark_mode)
    }

    pub fn for_mode(dark: bool) -> Palette {
        if dark {
            Palette {
                dark: true,
                canvas: Color32::from_rgb(0x11, 0x13, 0x18),
                surface: Color32::from_rgb(0x18, 0x1c, 0x24),
                surface_alt: Color32::from_rgb(0x1e, 0x23, 0x2d),
                surface_hover: Color32::from_rgb(0x23, 0x29, 0x36),
                border: Color32::from_rgb(0x2c, 0x33, 0x42),
                border_subtle: Color32::from_rgb(0x22, 0x27, 0x33),
                text: Color32::from_rgb(0xf1, 0xf5, 0xf9),
                text_muted: Color32::from_rgb(0x94, 0xa3, 0xb8),
                accent: ACCENT,
                accent_bg: Color32::from_rgba_unmultiplied(0x14, 0xb8, 0xa6, 0x22),
                accent_fg: Color32::from_rgb(0x04, 0x20, 0x1e),
                amber: AMBER,
                amber_bg: Color32::from_rgba_unmultiplied(0xf5, 0x9e, 0x0b, 0x24),
                danger: Color32::from_rgb(0xf8, 0x71, 0x71),
                danger_bg: Color32::from_rgba_unmultiplied(0xef, 0x44, 0x44, 0x22),
                pill_bg: Color32::from_rgb(0x21, 0x26, 0x32),
            }
        } else {
            Palette {
                dark: false,
                canvas: Color32::from_rgb(0xf4, 0xf6, 0xf9),
                surface: Color32::from_rgb(0xff, 0xff, 0xff),
                surface_alt: Color32::from_rgb(0xf8, 0xfa, 0xfc),
                surface_hover: Color32::from_rgb(0xf1, 0xf5, 0xf9),
                border: Color32::from_rgb(0xd8, 0xe0, 0xea),
                border_subtle: Color32::from_rgb(0xe5, 0xeb, 0xf2),
                text: Color32::from_rgb(0x0f, 0x17, 0x2a),
                text_muted: Color32::from_rgb(0x64, 0x74, 0x8b),
                accent: ACCENT_DARK,
                accent_bg: Color32::from_rgba_unmultiplied(0x0d, 0x94, 0x88, 0x18),
                accent_fg: Color32::WHITE,
                amber: Color32::from_rgb(0xb4, 0x53, 0x09),
                amber_bg: Color32::from_rgba_unmultiplied(0xf5, 0x9e, 0x0b, 0x22),
                danger: Color32::from_rgb(0xdc, 0x26, 0x26),
                danger_bg: Color32::from_rgba_unmultiplied(0xef, 0x44, 0x44, 0x18),
                pill_bg: Color32::from_rgb(0xe9, 0xee, 0xf5),
            }
        }
    }
}

/// The color that marks a system on its card: a tint the system is known
/// by, never its logo.
pub fn system_color(key: &str) -> Color32 {
    match key {
        "ubuntu" => Color32::from_rgb(0xe9, 0x6a, 0x3c),
        "windows11" => Color32::from_rgb(0x3b, 0x8e, 0xea),
        "custom" => ACCENT,
        _ => Color32::from_rgb(0x8a, 0x94, 0xa6),
    }
}

/// A round "dish" with the system's first letter: a tinted disc in a ring
/// of the system's color. Systems that are not there yet are drawn faded.
pub fn dish(ui: &mut egui::Ui, key: &str, mark: &str, faded: bool, p: Palette) {
    let size = 38.0;
    let (rect, _) = ui.allocate_exact_size(egui::vec2(size, size), egui::Sense::hover());
    let color = system_color(key);
    let color = if faded {
        color.gamma_multiply(0.45)
    } else {
        color
    };
    let center = rect.center();
    let painter = ui.painter();
    painter.circle_filled(
        center,
        size / 2.0,
        color.gamma_multiply(if p.dark { 0.18 } else { 0.14 }),
    );
    painter.circle_stroke(center, size / 2.0 - 1.0, Stroke::new(2.0, color));
    painter.text(
        center,
        egui::Align2::CENTER_CENTER,
        mark,
        FontId::proportional(17.0),
        color,
    );
}

/// A subtle rounded pill badge with optional colored status dot.
pub fn pill(
    ui: &mut egui::Ui,
    text: &str,
    fg: Color32,
    bg: Color32,
    dot: Option<Color32>,
) -> egui::Response {
    egui::Frame::NONE
        .fill(bg)
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(8, 2))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 5.0;
                let add_dot = |ui: &mut egui::Ui| {
                    if let Some(color) = dot {
                        let (rect, _) =
                            ui.allocate_exact_size(egui::vec2(6.0, 6.0), egui::Sense::hover());
                        ui.painter().circle_filled(rect.center(), 3.0, color);
                    }
                };
                let label = egui::RichText::new(text).size(11.5).color(fg).strong();
                // The dot always reads first, also in a row laid out from the right.
                if ui.layout().prefer_right_to_left() {
                    ui.label(label);
                    add_dot(ui);
                } else {
                    add_dot(ui);
                    ui.label(label);
                }
            });
        })
        .response
}

/// Primary teal action button with clean contrast in both light and dark modes.
pub fn primary_button(
    label: impl Into<String>,
    min_size: egui::Vec2,
    p: Palette,
) -> egui::Button<'static> {
    egui::Button::new(
        egui::RichText::new(label.into())
            .color(p.accent_fg)
            .strong()
            .size(13.5),
    )
    .fill(p.accent)
    .stroke(Stroke::NONE)
    .corner_radius(CornerRadius::same(7))
    .min_size(min_size)
}

/// Destructive button (Delete / Remove / Reset).
pub fn danger_button(label: impl Into<String>, p: Palette) -> egui::Button<'static> {
    egui::Button::new(
        egui::RichText::new(label.into())
            .color(Color32::WHITE)
            .strong(),
    )
    .fill(if p.dark { DANGER } else { p.danger })
    .stroke(Stroke::NONE)
    .corner_radius(CornerRadius::same(6))
}

/// Fonts are read from Windows and never shipped with Petribox. The first
/// one found in each list is used first; the others fill in missing letters.
/// Last come Windows' icon fonts (Windows 11's, then Windows 10's), for the
/// `icon` glyphs.
const TEXT_FONTS: [&str; 6] = [
    "SegUIVar.ttf",
    "segoeui.ttf",
    "seguisym.ttf",
    "arial.ttf",
    "SegoeIcons.ttf",
    "segmdl2.ttf",
];

/// Glyphs of Windows' icon fonts (Segoe Fluent Icons and Segoe MDL2 Assets
/// share these code points).
pub mod icon {
    pub const COPY_IN: char = '\u{E8B5}';
    pub const COPY_OUT: char = '\u{EDE1}';
    pub const TOOLS: char = '\u{EC7A}';
    pub const CAMERA: char = '\u{E722}';
    pub const KEYBOARD: char = '\u{E765}';
    pub const ACTUAL_SIZE: char = '\u{E799}';
    pub const FULLSCREEN: char = '\u{E740}';
    pub const BACK_TO_WINDOW: char = '\u{E73F}';
}

/// A label with an icon in front.
pub fn with_icon(icon: char, label: &str) -> String {
    format!("{icon}  {label}")
}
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

fn build_visuals(dark: bool) -> Visuals {
    let p = Palette::for_mode(dark);
    let mut v = if dark {
        Visuals::dark()
    } else {
        Visuals::light()
    };
    v.panel_fill = p.canvas;
    v.window_fill = p.surface;
    v.faint_bg_color = p.surface_alt;
    v.extreme_bg_color = if dark {
        Color32::from_rgb(0x0b, 0x0d, 0x11)
    } else {
        Color32::from_rgb(0xee, 0xf2, 0xf6)
    };
    v.override_text_color = Some(p.text);
    v.hyperlink_color = p.accent;
    v.warn_fg_color = p.amber;
    v.error_fg_color = p.danger;

    v.selection.bg_fill = p.accent;
    v.selection.stroke = Stroke::new(1.5, p.accent);

    v.window_corner_radius = CornerRadius::same(10);
    v.menu_corner_radius = CornerRadius::same(8);
    v.window_stroke = Stroke::new(1.0, p.border);
    v.window_shadow = Shadow {
        offset: [0, 8],
        blur: 24,
        spread: 0,
        color: Color32::from_black_alpha(if dark { 110 } else { 36 }),
    };

    let radius = CornerRadius::same(6);
    v.widgets.noninteractive.bg_fill = p.surface;
    v.widgets.noninteractive.weak_bg_fill = p.surface_alt;
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, p.border_subtle);
    v.widgets.noninteractive.fg_stroke = Stroke::new(1.0, p.text);
    v.widgets.noninteractive.corner_radius = radius;

    v.widgets.inactive.bg_fill = p.surface_alt;
    v.widgets.inactive.weak_bg_fill = p.surface_alt;
    v.widgets.inactive.bg_stroke = Stroke::new(1.0, p.border);
    v.widgets.inactive.fg_stroke = Stroke::new(1.0, p.text);
    v.widgets.inactive.corner_radius = radius;

    v.widgets.hovered.bg_fill = p.surface_hover;
    v.widgets.hovered.weak_bg_fill = p.surface_hover;
    v.widgets.hovered.bg_stroke = Stroke::new(1.0, p.accent);
    v.widgets.hovered.fg_stroke = Stroke::new(1.0, p.text);
    v.widgets.hovered.corner_radius = radius;
    v.widgets.hovered.expansion = 0.0;

    v.widgets.active.bg_fill = p.accent_bg;
    v.widgets.active.weak_bg_fill = p.accent_bg;
    v.widgets.active.bg_stroke = Stroke::new(1.5, p.accent);
    v.widgets.active.fg_stroke = Stroke::new(1.0, p.text);
    v.widgets.active.corner_radius = radius;
    v.widgets.active.expansion = 0.0;

    v.widgets.open.bg_fill = p.surface_hover;
    v.widgets.open.weak_bg_fill = p.surface_hover;
    v.widgets.open.bg_stroke = Stroke::new(1.0, p.accent);
    v.widgets.open.fg_stroke = Stroke::new(1.0, p.text);
    v.widgets.open.corner_radius = radius;
    v
}

/// Sets the theme, typography scale, spacing and accent colour in both light and dark looks.
pub fn apply(ctx: &egui::Context, theme: Theme) {
    ctx.set_visuals_of(egui::Theme::Light, build_visuals(false));
    ctx.set_visuals_of(egui::Theme::Dark, build_visuals(true));
    ctx.all_styles_mut(|style| {
        style.spacing.item_spacing = egui::vec2(8.0, 6.0);
        style.spacing.button_padding = egui::vec2(12.0, 5.0);
        style.spacing.menu_margin = Margin::same(6);
        style.spacing.window_margin = Margin::same(16);
        style.text_styles.insert(
            TextStyle::Heading,
            FontId::new(20.0, FontFamily::Proportional),
        );
        style
            .text_styles
            .insert(TextStyle::Body, FontId::new(13.5, FontFamily::Proportional));
        style.text_styles.insert(
            TextStyle::Button,
            FontId::new(13.0, FontFamily::Proportional),
        );
        style.text_styles.insert(
            TextStyle::Small,
            FontId::new(11.5, FontFamily::Proportional),
        );
        style.text_styles.insert(
            TextStyle::Monospace,
            FontId::new(12.0, FontFamily::Monospace),
        );
    });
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

    #[test]
    fn palettes_have_distinct_light_and_dark_surfaces() {
        let dark = Palette::for_mode(true);
        let light = Palette::for_mode(false);
        assert_ne!(dark.canvas, light.canvas);
        assert_ne!(dark.surface, light.surface);
        assert_ne!(dark.text, light.text);
        assert_ne!(dark.accent, light.accent);
    }
}
