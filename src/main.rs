#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod media;

use std::path::PathBuf;

fn main() -> eframe::Result<()> {
    let initial_files: Vec<PathBuf> = std::env::args_os()
        .skip(1)
        .map(PathBuf::from)
        .filter(|p| p.exists())
        .collect();

    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_inner_size([1080.0, 640.0])
            .with_min_inner_size([900.0, 540.0])
            .with_drag_and_drop(true),
        ..Default::default()
    };

    eframe::run_native(
        "比率変換ツール Rust版（16:9 / 4:3）",
        options,
        Box::new(|cc| Ok(Box::new(app::AspectRatioApp::new(cc, initial_files)))),
    )
}
