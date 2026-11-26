use std::collections::HashSet;
use std::fs;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;

use eframe::egui::{self, Color32, ColorImage, RichText, TextureHandle, TextureOptions};
use image::imageops::FilterType;
use image::{DynamicImage, RgbImage};

use crate::media::{
    self, classify_path, convert_image, convert_video, find_ffmpeg, load_media_info,
    output_path, ratio_text, target_dimensions, LoadedMedia, MediaKind, PREVIEW_H, PREVIEW_W,
    THUMB_H, THUMB_W,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RatioPreset {
    R16_9,
    R4_3,
    Custom,
}

struct MediaEntry {
    path: PathBuf,
    kind: MediaKind,
    width: Option<u32>,
    height: Option<u32>,
    preview_img: Option<RgbImage>,
    thumb_tex: Option<TextureHandle>,
    status: String,
    loading: bool,
}

enum WorkerEvent {
    Loaded(LoadedMedia),
    Log(String),
    Progress(usize, usize),
    Finished,
}

pub struct AspectRatioApp {
    items: Vec<MediaEntry>,
    seen_paths: HashSet<PathBuf>,
    selected_idx: Option<usize>,

    ratio_preset: RatioPreset,
    custom_w: String,
    custom_h: String,

    ffmpeg_path: Option<PathBuf>,
    converting: bool,
    progress: (usize, usize),
    logs: Vec<String>,

    // プレビューキャッシュ
    cached_preview_key: Option<(usize, u32, u32)>,
    before_tex: Option<TextureHandle>,
    after_tex: Option<TextureHandle>,

    event_tx: Sender<WorkerEvent>,
    event_rx: Receiver<WorkerEvent>,
}

impl AspectRatioApp {
    pub fn new(cc: &eframe::CreationContext<'_>, initial_files: Vec<PathBuf>) -> Self {
        setup_japanese_font(&cc.egui_ctx);

        let (event_tx, event_rx) = mpsc::channel();
        let ffmpeg_path = find_ffmpeg();

        let mut initial_logs = Vec::new();
        if let Some(ref ff) = ffmpeg_path {
            initial_logs.push(format!("FFmpeg 検出: {}", ff.display()));
        } else {
            initial_logs.push("警告: ffmpeg.exe が見つかりません。動画変換には ffmpeg.exe が必要です。".to_string());
        }

        let mut app = Self {
            items: Vec::new(),
            seen_paths: HashSet::new(),
            selected_idx: None,
            ratio_preset: RatioPreset::R16_9,
            custom_w: "21".to_string(),
            custom_h: "9".to_string(),
            ffmpeg_path,
            converting: false,
            progress: (0, 0),
            logs: initial_logs,
            cached_preview_key: None,
            before_tex: None,
            after_tex: None,
            event_tx,
            event_rx,
        };

        for p in initial_files {
            app.enqueue_path(p, &cc.egui_ctx);
        }

        app
    }

    fn target_ratio(&self) -> (u32, u32) {
        match self.ratio_preset {
            RatioPreset::R16_9 => (16, 9),
            RatioPreset::R4_3 => (4, 3),
            RatioPreset::Custom => {
                let w = self.custom_w.trim().parse::<u32>().unwrap_or(0);
                let h = self.custom_h.trim().parse::<u32>().unwrap_or(0);
                if w > 0 && h > 0 {
                    (w, h)
                } else {
                    (16, 9)
                }
            }
        }
    }

    fn enqueue_path(&mut self, path: PathBuf, ctx: &egui::Context) {
        if path.is_dir() {
            if let Ok(entries) = fs::read_dir(&path) {
                let mut children: Vec<PathBuf> =
                    entries.filter_map(|e| e.ok().map(|x| x.path())).collect();
                children.sort();
                for child in children {
                    if child.is_file() {
                        self.enqueue_file(child, ctx);
                    }
                }
            }
        } else if path.is_file() {
            self.enqueue_file(path, ctx);
        }
    }

    fn enqueue_file(&mut self, path: PathBuf, ctx: &egui::Context) {
        let Some(kind) = classify_path(&path) else {
            return;
        };
        if !self.seen_paths.insert(path.clone()) {
            return;
        }

        let idx = self.items.len();
        self.items.push(MediaEntry {
            path: path.clone(),
            kind,
            width: None,
            height: None,
            preview_img: None,
            thumb_tex: None,
            status: "読込中...".to_string(),
            loading: true,
        });
        if self.selected_idx.is_none() {
            self.selected_idx = Some(idx);
        }

        let tx = self.event_tx.clone();
        let ff = self.ffmpeg_path.clone();
        let ctx_clone = ctx.clone();
        thread::spawn(move || {
            let loaded = load_media_info(&path, ff.as_deref());
            let _ = tx.send(WorkerEvent::Loaded(loaded));
            ctx_clone.request_repaint();
        });
    }

    fn drain_events(&mut self, ctx: &egui::Context) {
        while let Ok(ev) = self.event_rx.try_recv() {
            match ev {
                WorkerEvent::Loaded(loaded) => {
                    if let Some((idx, item)) = self
                        .items
                        .iter_mut()
                        .enumerate()
                        .find(|(_, it)| it.path == loaded.path)
                    {
                        item.kind = loaded.kind;
                        item.width = loaded.width;
                        item.height = loaded.height;
                        item.preview_img = loaded.preview_img;
                        item.status = loaded.status;
                        item.loading = false;
                        if let Some(ref thumb) = loaded.thumb_img {
                            let tex = rgb_to_texture(
                                ctx,
                                &format!("thumb_{}", item.path.display()),
                                thumb,
                            );
                            item.thumb_tex = Some(tex);
                        }
                        if self.selected_idx == Some(idx) {
                            self.cached_preview_key = None;
                        }
                    }
                }
                WorkerEvent::Log(msg) => {
                    self.logs.push(msg);
                }
                WorkerEvent::Progress(done, total) => {
                    self.progress = (done, total);
                }
                WorkerEvent::Finished => {
                    self.converting = false;
                }
            }
        }
    }

    fn ensure_preview_textures(&mut self, ctx: &egui::Context) {
        let Some(idx) = self.selected_idx else {
            self.before_tex = None;
            self.after_tex = None;
            self.cached_preview_key = None;
            return;
        };
        let (tw, th) = self.target_ratio();
        let key = (idx, tw, th);
        if self.cached_preview_key == Some(key) {
            return;
        }
        let Some(item) = self.items.get(idx) else {
            return;
        };
        let Some(ref src) = item.preview_img else {
            self.before_tex = None;
            self.after_tex = None;
            return;
        };

        let dyn_src = DynamicImage::ImageRgb8(src.clone());
        let before_rgb = dyn_src.thumbnail(PREVIEW_W, PREVIEW_H).to_rgb8();

        let mut disp_h = before_rgb.height().max(1);
        let mut disp_w = ((disp_h as f64 * tw as f64 / th as f64) as u32).max(1);
        if disp_w > PREVIEW_W {
            disp_w = PREVIEW_W;
            disp_h = ((disp_w as f64 * th as f64 / tw as f64) as u32).max(1);
        }
        let after_rgb = dyn_src
            .resize_exact(disp_w, disp_h, FilterType::Lanczos3)
            .to_rgb8();

        self.before_tex = Some(rgb_to_texture(ctx, "preview_before", &before_rgb));
        self.after_tex = Some(rgb_to_texture(ctx, "preview_after", &after_rgb));
        self.cached_preview_key = Some(key);
    }

    fn start_convert(&mut self, selected_only: bool, ctx: &egui::Context) {
        if self.converting {
            return;
        }
        let targets: Vec<(PathBuf, MediaKind)> = if selected_only {
            self.selected_idx
                .and_then(|i| self.items.get(i))
                .map(|it| vec![(it.path.clone(), it.kind)])
                .unwrap_or_default()
        } else {
            self.items
                .iter()
                .map(|it| (it.path.clone(), it.kind))
                .collect()
        };

        if targets.is_empty() {
            self.logs.push("変換するファイルがありません。".to_string());
            return;
        }

        let (tw, th) = self.target_ratio();
        let total = targets.len();
        self.converting = true;
        self.progress = (0, total);

        let tx = self.event_tx.clone();
        let ff = self.ffmpeg_path.clone();
        let ctx_clone = ctx.clone();

        thread::spawn(move || {
            for (i, (path, kind)) in targets.into_iter().enumerate() {
                let name = path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("unknown")
                    .to_string();
                let out_name = output_path(&path, tw, th, kind)
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("out")
                    .to_string();

                let _ = tx.send(WorkerEvent::Log(format!(
                    "処理開始（{}）: {} -> {}",
                    kind.label(),
                    name,
                    out_name
                )));

                let res = match kind {
                    MediaKind::Image => convert_image(&path, tw, th).map(|_| ()),
                    MediaKind::Video => match ff.as_deref() {
                        Some(ff_path) => convert_video(ff_path, &path, tw, th).map(|_| ()),
                        None => Err("ffmpeg.exe が見つかりません".to_string()),
                    },
                };

                match res {
                    Ok(()) => {
                        let _ = tx.send(WorkerEvent::Log(format!("■ 完了: {}", name)));
                    }
                    Err(err) => {
                        let _ = tx.send(WorkerEvent::Log(format!("■ 失敗: {} / {}", name, err)));
                    }
                }
                let _ = tx.send(WorkerEvent::Progress(i + 1, total));
                ctx_clone.request_repaint();
            }
            let _ = tx.send(WorkerEvent::Log("すべての処理が完了しました。".to_string()));
            let _ = tx.send(WorkerEvent::Finished);
            ctx_clone.request_repaint();
        });
    }
}

impl eframe::App for AspectRatioApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.drain_events(ctx);

        // ドラッグ＆ドロップ受付
        let dropped: Vec<PathBuf> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .filter_map(|f| f.path.clone())
                .collect()
        });
        for p in dropped {
            self.enqueue_path(p, ctx);
        }

        // 上部ツールバー
        egui::TopBottomPanel::top("toolbar").show(ctx, |ui| {
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                if ui.button("ファイルを追加").clicked() {
                    let mut all_exts: Vec<&str> = Vec::new();
                    all_exts.extend_from_slice(media::VIDEO_EXTS);
                    all_exts.extend_from_slice(media::IMAGE_EXTS);
                    if let Some(paths) = rfd::FileDialog::new()
                        .set_title("変換したいファイルを選んでください")
                        .add_filter("動画・画像", &all_exts)
                        .pick_files()
                    {
                        for p in paths {
                            self.enqueue_path(p, ctx);
                        }
                    }
                }
                if ui.button("フォルダから追加").clicked() {
                    if let Some(folder) = rfd::FileDialog::new()
                        .set_title("フォルダを選んでください（中の動画・画像を全部追加）")
                        .pick_folder()
                    {
                        self.enqueue_path(folder, ctx);
                    }
                }
                if ui
                    .add_enabled(!self.converting, egui::Button::new("一覧をクリア"))
                    .clicked()
                {
                    self.items.clear();
                    self.seen_paths.clear();
                    self.selected_idx = None;
                    self.cached_preview_key = None;
                    self.before_tex = None;
                    self.after_tex = None;
                }

                ui.separator();
                ui.label("目標比率:");
                ui.radio_value(&mut self.ratio_preset, RatioPreset::R16_9, "16:9");
                ui.radio_value(&mut self.ratio_preset, RatioPreset::R4_3, "4:3");
                ui.radio_value(&mut self.ratio_preset, RatioPreset::Custom, "任意");

                ui.add(
                    egui::TextEdit::singleline(&mut self.custom_w)
                        .desired_width(36.0)
                        .hint_text("W"),
                );
                ui.label(":");
                ui.add(
                    egui::TextEdit::singleline(&mut self.custom_h)
                        .desired_width(36.0)
                        .hint_text("H"),
                );

                ui.separator();
                let can_convert_sel = !self.converting && self.selected_idx.is_some();
                let can_convert_all = !self.converting && !self.items.is_empty();

                if ui
                    .add_enabled(can_convert_sel, egui::Button::new("選択中を変換"))
                    .clicked()
                {
                    self.start_convert(true, ctx);
                }
                if ui
                    .add_enabled(can_convert_all, egui::Button::new("全部変換"))
                    .clicked()
                {
                    self.start_convert(false, ctx);
                }
            });
            ui.add_space(4.0);
        });

        // 下部進捗・ログ
        egui::TopBottomPanel::bottom("logs_panel")
            .resizable(true)
            .min_height(120.0)
            .default_height(150.0)
            .show(ctx, |ui| {
                ui.add_space(4.0);
                let frac = if self.progress.1 > 0 {
                    self.progress.0 as f32 / self.progress.1 as f32
                } else {
                    0.0
                };
                let bar = egui::ProgressBar::new(frac).text(if self.progress.1 > 0 {
                    format!("{} / {}", self.progress.0, self.progress.1)
                } else {
                    "待機中".to_string()
                });
                ui.add(bar);
                ui.add_space(4.0);

                egui::ScrollArea::vertical()
                    .stick_to_bottom(true)
                    .show(ui, |ui| {
                        for line in &self.logs {
                            ui.label(RichText::new(line).monospace().size(12.0));
                        }
                    });
            });

        // 右ペイン: プレビュー
        self.ensure_preview_textures(ctx);
        egui::SidePanel::right("preview_panel")
            .resizable(false)
            .exact_width(410.0)
            .show(ctx, |ui| {
                ui.add_space(4.0);
                ui.heading("変換前");
                if let Some(ref tex) = self.before_tex {
                    let size = tex.size_vec2();
                    ui.image((tex.id(), size));
                } else {
                    ui.label("ファイルを選んでください（D&D対応）");
                }

                if let Some(item) = self.selected_idx.and_then(|i| self.items.get(i)) {
                    let fname = item
                        .path
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or("");
                    let size_str = match (item.width, item.height) {
                        (Some(w), Some(h)) => format!("{}x{}", w, h),
                        _ => "サイズ不明".to_string(),
                    };
                    ui.label(
                        RichText::new(format!(
                            "{}\n{}  {}",
                            fname,
                            size_str,
                            ratio_text(item.width, item.height)
                        ))
                        .color(Color32::GRAY),
                    );
                }

                ui.add_space(10.0);
                ui.heading("変換後イメージ（引き延ばし／圧縮）");
                if let Some(ref tex) = self.after_tex {
                    let size = tex.size_vec2();
                    ui.image((tex.id(), size));
                }

                if let Some(item) = self.selected_idx.and_then(|i| self.items.get(i)) {
                    let (tw, th) = self.target_ratio();
                    if let (Some(w), Some(h)) = (item.width, item.height) {
                        let (new_w, new_h) = target_dimensions(w, h, tw, th, item.kind);
                        let out_name = output_path(&item.path, tw, th, item.kind)
                            .file_name()
                            .and_then(|s| s.to_str())
                            .unwrap_or("")
                            .to_string();
                        ui.label(
                            RichText::new(format!(
                                "変換後: {}x{}  約 {}:{} ({:.3})\n出力名: {}",
                                new_w,
                                new_h,
                                tw,
                                th,
                                tw as f64 / th as f64,
                                out_name
                            ))
                            .color(Color32::GRAY),
                        );
                    } else if !item.loading {
                        ui.label(
                            RichText::new("サイズ不明のため変換後サイズを表示できません")
                                .color(Color32::GRAY),
                        );
                    }
                }
            });

        // 中央（左）: ファイル一覧
        egui::CentralPanel::default().show(ctx, |ui| {
            ui.label("ファイル一覧（クリックでプレビュー / ウィンドウへD&D可）");
            ui.separator();

            if self.items.is_empty() {
                ui.centered_and_justified(|ui| {
                    ui.label("動画または画像ファイルをここにドラッグ＆ドロップするか、\n上の「ファイルを追加」から選択してください。");
                });
                return;
            }

            let mut clicked_idx = None;
            egui::ScrollArea::vertical().show(ui, |ui| {
                for (idx, item) in self.items.iter().enumerate() {
                    let is_selected = self.selected_idx == Some(idx);
                    let frame = egui::Frame::default()
                        .inner_margin(6.0)
                        .corner_radius(4.0)
                        .fill(if is_selected {
                            Color32::from_rgb(38, 79, 120)
                        } else {
                            Color32::TRANSPARENT
                        });

                    let resp = frame
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                if let Some(ref tex) = item.thumb_tex {
                                    ui.image((
                                        tex.id(),
                                        egui::vec2(THUMB_W as f32, THUMB_H as f32),
                                    ));
                                } else {
                                    ui.allocate_ui(
                                        egui::vec2(THUMB_W as f32, THUMB_H as f32),
                                        |ui| {
                                            ui.centered_and_justified(|ui| {
                                                ui.label(if item.loading { "..." } else { "[no img]" });
                                            });
                                        },
                                    );
                                }

                                let fname = item
                                    .path
                                    .file_name()
                                    .and_then(|s| s.to_str())
                                    .unwrap_or("");
                                let size_str = match (item.width, item.height) {
                                    (Some(w), Some(h)) => format!("{}x{}", w, h),
                                    _ => "サイズ不明".to_string(),
                                };
                                let mut text = format!(
                                    "{}\n{}  {}  {}",
                                    fname,
                                    item.kind.label(),
                                    size_str,
                                    ratio_text(item.width, item.height)
                                );
                                if !item.status.is_empty() {
                                    text.push_str(&format!("  {}", item.status));
                                }
                                ui.label(text);
                            });
                        })
                        .response
                        .interact(egui::Sense::click());

                    if resp.clicked() {
                        clicked_idx = Some(idx);
                    }
                }
            });

            if let Some(idx) = clicked_idx {
                self.selected_idx = Some(idx);
                self.cached_preview_key = None;
            }
        });

        // D&D ホバー時のオーバーレイ表示
        if ctx.input(|i| !i.raw.hovered_files.is_empty()) {
            let painter = ctx.layer_painter(egui::LayerId::new(
                egui::Order::Foreground,
                egui::Id::new("dnd_overlay"),
            ));
            let screen_rect = ctx.screen_rect();
            painter.rect_filled(
                screen_rect,
                0.0,
                Color32::from_rgba_unmultiplied(0, 120, 215, 60),
            );
            painter.text(
                screen_rect.center(),
                egui::Align2::CENTER_CENTER,
                "ドロップしてファイルを追加",
                egui::FontId::proportional(24.0),
                Color32::WHITE,
            );
        }
    }
}

fn rgb_to_texture(ctx: &egui::Context, name: &str, rgb: &RgbImage) -> TextureHandle {
    let size = [rgb.width() as usize, rgb.height() as usize];
    let color_img = ColorImage::from_rgb(size, rgb.as_raw());
    ctx.load_texture(name, color_img, TextureOptions::LINEAR)
}

fn setup_japanese_font(ctx: &egui::Context) {
    let font_candidates = [
        r"C:\Windows\Fonts\meiryo.ttc",
        r"C:\Windows\Fonts\YuGothR.ttc",
        r"C:\Windows\Fonts\msgothic.ttc",
    ];
    for path in font_candidates {
        if let Ok(bytes) = fs::read(path) {
            let mut fonts = egui::FontDefinitions::default();
            fonts.font_data.insert(
                "jp_font".to_owned(),
                std::sync::Arc::new(egui::FontData::from_owned(bytes)),
            );
            fonts
                .families
                .entry(egui::FontFamily::Proportional)
                .or_default()
                .insert(0, "jp_font".to_owned());
            fonts
                .families
                .entry(egui::FontFamily::Monospace)
                .or_default()
                .push("jp_font".to_owned());
            ctx.set_fonts(fonts);
            break;
        }
    }
}
