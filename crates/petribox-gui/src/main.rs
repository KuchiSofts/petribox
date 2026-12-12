//! The Petribox app.
#![windows_subsystem = "windows"]

mod app;
mod copy;
mod devtools;
mod display;
mod mode;
mod picker;
mod sandbox;
mod screen;
mod session;
mod settings;
mod setup;
mod systems;
mod theme;
mod toolbar;
mod update;
mod vnc;

use eframe::egui;
use petribox_core::paths::DataPaths;
use std::sync::Arc;

const ICON: &[u8] = include_bytes!("../../../assets/brand/petribox-256.png");

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mode = mode::parse(&args);
    let paths = DataPaths::resolve(&|key| std::env::var(key).ok()).ok();
    let settings_path = paths
        .as_ref()
        .map(|paths| paths.root.join(settings::FILE))
        .unwrap_or_else(|| settings::FILE.into());
    let mut viewport = egui::ViewportBuilder::default()
        .with_title("Petribox")
        .with_inner_size([1024.0, 700.0])
        .with_min_inner_size([640.0, 420.0]);
    if let Ok(icon) = eframe::icon_data::from_png_bytes(ICON) {
        viewport = viewport.with_icon(Arc::new(icon));
    }
    // OpenGL first: it needs a third of wgpu's memory (130 MB against
    // 427 MB measured). A PC without a working OpenGL driver gets wgpu.
    let mut mode = Some(mode);
    for renderer in [eframe::Renderer::Glow, eframe::Renderer::Wgpu] {
        let options = eframe::NativeOptions {
            viewport: viewport.clone(),
            renderer,
            ..Default::default()
        };
        let (mode_once, path, paths) = (mode.take(), settings_path.clone(), paths.clone());
        let started = eframe::run_native(
            "Petribox",
            options,
            Box::new(move |cc| {
                let mode = mode_once.unwrap_or(Ok(mode::Mode::Picker));
                Ok(Box::new(app::App::new(cc, mode, paths, path)))
            }),
        );
        if started.is_ok() {
            return;
        }
        // The mode went into the failed attempt; start the second from the picker.
        mode = Some(mode::parse(&args));
    }
}
