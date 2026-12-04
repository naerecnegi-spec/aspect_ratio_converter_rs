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
            // 以前の保存先（ウィンドウタイトル名）には約1080pxの幅が残っている。
            // app_id を変えないと、with_inner_size より保存サイズが優先される。
            .with_app_id("aspect_ratio_converter_rs")
            .with_inner_size(app::INITIAL_INNER_SIZE)
            .with_min_inner_size(app::MIN_INNER_SIZE)
            .with_drag_and_drop(true),
        centered: true,
        ..Default::default()
    };

    eframe::run_native(
        "比率変換ツール Rust版（16:9 / 4:3）",
        options,
        Box::new(|cc| Ok(Box::new(app::AspectRatioApp::new(cc, initial_files)))),
    )
}
