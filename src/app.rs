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
    window_sized: bool,
    window_size_attempts: u8,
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
            window_sized: false,
            window_size_attempts: 0,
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

/// 主モニタ 1920x1080（作業領域の高さ 1032）に収まる、横並びプレビュー用の初期サイズ。
pub const INITIAL_INNER_SIZE: [f32; 2] = [1680.0, 920.0];
pub const MIN_INNER_SIZE: [f32; 2] = [1400.0, 800.0];
const LOG_PANEL_H: f32 = 88.0;

/// 左のファイル一覧に幅を残した、右プレビューペインの幅。
fn preview_panel_width(screen_w: f32) -> f32 {
    let wanted = screen_w - 380.0;
    wanted
        .clamp(520.0, 1240.0)
        .min((screen_w - 260.0).max(1.0))
}

impl AspectRatioApp {
    fn preview_before_caption(&self) -> Option<String> {
        let item = self.selected_idx.and_then(|i| self.items.get(i))?;
        let fname = item
            .path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("");
        let size_str = match (item.width, item.height) {
            (Some(w), Some(h)) => format!("{w}x{h}"),
            _ => "サイズ不明".to_string(),
        };
        Some(format!(
            "{fname}\n{size_str}  {}",
            ratio_text(item.width, item.height)
        ))
    }

    fn preview_after_caption(&self) -> Option<String> {
        let item = self.selected_idx.and_then(|i| self.items.get(i))?;
        let (tw, th) = self.target_ratio();
        if let (Some(w), Some(h)) = (item.width, item.height) {
            let (new_w, new_h) = target_dimensions(w, h, tw, th, item.kind);
            let out_name = output_path(&item.path, tw, th, item.kind)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_string();
            Some(format!(
                "変換後: {new_w}x{new_h}  約 {tw}:{th} ({:.3})\n出力名: {out_name}",
                tw as f64 / th as f64
            ))
        } else if !item.loading {
            Some("サイズ不明のため変換後サイズを表示できません".to_string())
        } else {
            None
        }
    }

    fn ensure_initial_window(&mut self, ctx: &egui::Context) {
        if self.window_sized {
            return;
        }
        // screen_rect は最初のフレームで実ウィンドウより大きいことがある。
        // 実際の inner_rect が目標に届くまで、起動時だけ送り直す。
        let size = ctx.input(|i| i.viewport().inner_rect).map(|rect| rect.size());
        let Some(size) = size else {
            ctx.request_repaint();
            return;
        };
        if size.x < 8.0 || size.y < 8.0 {
            ctx.request_repaint();
            return;
        }
        let target = egui::vec2(INITIAL_INNER_SIZE[0], INITIAL_INNER_SIZE[1]);
        if size.x + 24.0 >= target.x && size.y + 24.0 >= target.y {
            self.window_sized = true;
            return;
        }
        self.window_size_attempts = self.window_size_attempts.saturating_add(1);
        ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(target));
        if self.window_size_attempts >= 12 {
            self.window_sized = true;
        } else {
            ctx.request_repaint();
        }
    }
}

impl eframe::App for AspectRatioApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.ensure_initial_window(ctx);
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

        // 待機バーは高さ固定。伸ばしてもプレビューは広がらない。
        egui::TopBottomPanel::bottom("logs_panel_fixed")
            .resizable(false)
            .exact_height(LOG_PANEL_H)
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
                    .max_height(ui.available_height())
                    .stick_to_bottom(true)
                    .show(ui, |ui| {
                        for line in &self.logs {
                            ui.label(RichText::new(line).monospace().size(12.0));
                        }
                    });
            });

        // 右ペイン: プレビュー
        self.ensure_preview_textures(ctx);
        let screen_w = ctx.screen_rect().width();
        let preview_w = preview_panel_width(screen_w);
        egui::SidePanel::right("preview_panel_v4")
            .resizable(false)
            .exact_width(preview_w)
            .show(ctx, |ui| {
                ui.add_space(4.0);
                let before_caption = self.preview_before_caption();
                let after_caption = self.preview_after_caption();
                show_preview_column(
                    ui,
                    self.before_tex.as_ref(),
                    self.after_tex.as_ref(),
                    before_caption.as_deref(),
                    after_caption.as_deref(),
                );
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

/// 縦横比を保ったまま bounds いっぱいに収める。はみ出しはしない。
fn fit_preview_size(image: egui::Vec2, bounds: egui::Vec2) -> egui::Vec2 {
    if image.x <= 0.0 || image.y <= 0.0 || bounds.x <= 0.0 || bounds.y <= 0.0 {
        return egui::Vec2::ZERO;
    }
    let scale = (bounds.x / image.x).min(bounds.y / image.y);
    image * scale
}

fn show_fitted_preview(
    ui: &mut egui::Ui,
    tex: &TextureHandle,
    max_size: egui::Vec2,
) -> Option<egui::Rect> {
    let size = fit_preview_size(tex.size_vec2(), max_size);
    if size.x >= 1.0 && size.y >= 1.0 {
        Some(ui.image((tex.id(), size)).rect)
    } else {
        None
    }
}

fn wrapped_text_height(ui: &egui::Ui, text: &str, heading: bool, width: f32) -> f32 {
    let rich = if heading {
        RichText::new(text).heading()
    } else {
        RichText::new(text)
    };
    let style = if heading {
        egui::TextStyle::Heading
    } else {
        egui::TextStyle::Body
    };
    egui::WidgetText::from(rich)
        .into_galley(ui, Some(egui::TextWrapMode::Wrap), width.max(1.0), style)
        .size()
        .y
}

/// 変換前と変換後を、パネルの見える範囲を半分にした矩形へそれぞれ収める。
fn show_preview_column(
    ui: &mut egui::Ui,
    before: Option<&TextureHandle>,
    after: Option<&TextureHandle>,
    before_caption: Option<&str>,
    after_caption: Option<&str>,
) -> (Option<egui::Rect>, Option<egui::Rect>) {
    let gap = 10.0;
    let right_edge = ui.max_rect().right().min(ui.clip_rect().right());
    let bottom_edge = ui.max_rect().bottom().min(ui.clip_rect().bottom());
    let bounds = egui::Rect::from_min_max(ui.cursor().min, egui::pos2(right_edge, bottom_edge));
    if bounds.width() < 2.0 || bounds.height() < 2.0 {
        return (None, None);
    }

    let col_w = ((bounds.width() - gap) * 0.5).max(1.0);
    let left = egui::Rect::from_min_size(bounds.min, egui::vec2(col_w, bounds.height()));
    let right = egui::Rect::from_min_size(
        egui::pos2(bounds.min.x + col_w + gap, bounds.min.y),
        egui::vec2(bounds.right() - (bounds.min.x + col_w + gap), bounds.height()),
    );

    let before_rect = show_in_column(
        ui,
        left,
        "変換前",
        before,
        before_caption,
        Some("ファイルを選んでください（D&D対応）"),
    );
    let after_rect = show_in_column(ui, right, "変換後", after, after_caption, None);
    ui.allocate_rect(bounds, egui::Sense::hover());
    (before_rect, after_rect)
}

fn show_in_column(
    ui: &mut egui::Ui,
    rect: egui::Rect,
    title: &str,
    tex: Option<&TextureHandle>,
    caption: Option<&str>,
    empty_label: Option<&str>,
) -> Option<egui::Rect> {
    ui.allocate_new_ui(egui::UiBuilder::new().max_rect(rect), |ui| {
        ui.set_clip_rect(rect);
        show_preview_block(ui, title, tex, caption, empty_label, rect.width())
    })
    .inner
}

fn show_preview_block(
    ui: &mut egui::Ui,
    title: &str,
    tex: Option<&TextureHandle>,
    caption: Option<&str>,
    empty_label: Option<&str>,
    column_width: f32,
) -> Option<egui::Rect> {
    let gap = ui.spacing().item_spacing.y;
    let bottom = ui.max_rect().bottom().min(ui.clip_rect().bottom());
    let budget = (bottom - ui.cursor().min.y).max(0.0);
    let text_width = column_width.min(ui.available_width()).max(1.0);
    let heading_h = wrapped_text_height(ui, title, true, text_width);
    let caption_h = caption
        .map(|text| wrapped_text_height(ui, text, false, text_width))
        .unwrap_or(0.0);
    let gaps = if caption.is_some() { gap * 2.0 } else { gap };
    let image_max_h = (budget - heading_h - caption_h - gaps - 4.0).max(0.0);
    let max_size = egui::vec2(text_width, image_max_h);

    ui.heading(title);
    let image_rect = if let Some(tex) = tex {
        show_fitted_preview(ui, tex, max_size)
    } else {
        if let Some(empty_label) = empty_label {
            ui.label(empty_label);
        }
        None
    };
    if let Some(caption) = caption {
        ui.add(
            egui::Label::new(RichText::new(caption).color(Color32::GRAY))
                .wrap_mode(egui::TextWrapMode::Wrap),
        );
    }
    image_rect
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

#[cfg(test)]
mod tests {
    use super::fit_preview_size;
    use eframe::egui;

    #[test]
    fn preview_shrinks_to_bounds_without_cropping() {
        let fitted = fit_preview_size(egui::vec2(380.0, 240.0), egui::vec2(300.0, 100.0));
        assert!((fitted.y - 100.0).abs() < 0.01);
        assert!(fitted.x <= 300.0);
        assert!((fitted.x / fitted.y - 380.0 / 240.0).abs() < 0.01);
    }

    #[test]
    fn preview_scales_up_to_fill_bounds() {
        let fitted = fit_preview_size(egui::vec2(100.0, 50.0), egui::vec2(400.0, 300.0));
        assert!((fitted.x - 400.0).abs() < 0.01);
        assert!((fitted.y - 200.0).abs() < 0.01);
    }

    #[test]
    fn preview_respects_width_bound() {
        let fitted = fit_preview_size(egui::vec2(380.0, 100.0), egui::vec2(190.0, 240.0));
        assert!((fitted.x - 190.0).abs() < 0.01);
        assert!((fitted.y - 50.0).abs() < 0.01);
    }

    #[test]
    fn previews_stay_above_status_bar_at_initial_window() {
        use eframe::egui::{Color32, ColorImage, Rect, TextureOptions, Vec2};

        let ctx = egui::Context::default();
        let before = ctx.load_texture(
            "before",
            ColorImage::new([380, 240], Color32::WHITE),
            TextureOptions::LINEAR,
        );
        let after = ctx.load_texture(
            "after",
            ColorImage::new([380, 214], Color32::WHITE),
            TextureOptions::LINEAR,
        );
        let mut input = egui::RawInput::default();
        input.screen_rect = Some(Rect::from_min_size(
            egui::Pos2::ZERO,
            Vec2::new(super::INITIAL_INNER_SIZE[0], super::INITIAL_INNER_SIZE[1]),
        ));

        let mut status_top = 0.0;
        let mut before_rect = None;
        let mut after_rect = None;
        let mut panel_rect = egui::Rect::NOTHING;
        let _ = ctx.run(input, |ctx| {
            egui::TopBottomPanel::top("toolbar")
                .exact_height(48.0)
                .show(ctx, |ui| {
                    ui.label("toolbar");
                });
            // 以前の初期値 150px でも、変換後プレビューがバーに隠れないこと。
            let bottom = egui::TopBottomPanel::bottom("logs_panel")
                .exact_height(150.0)
                .show(ctx, |ui| {
                    ui.label("待機中");
                });
            status_top = bottom.response.rect.top();
            egui::SidePanel::right("preview_panel_v4")
                .exact_width(super::preview_panel_width(super::INITIAL_INNER_SIZE[0]))
                .show(ctx, |ui| {
                    ui.add_space(4.0);
                    panel_rect = ui.clip_rect();
                    let (before_image, after_image) = super::show_preview_column(
                        ui,
                        Some(&before),
                        Some(&after),
                        Some("clip.mp4\n1920x1080  約 16:9 (1.778)"),
                        Some("変換後: 1920x1080  約 16:9 (1.778)\n出力名: clip_16_9.mp4"),
                    );
                    before_rect = before_image;
                    after_rect = after_image;
                });
        });

        let before_rect = before_rect.expect("before preview");
        let after_rect = after_rect.expect("after preview");
        assert!(
            before_rect.bottom() <= status_top + 1.0,
            "before bottom {} status {}",
            before_rect.bottom(),
            status_top
        );
        assert!(
            after_rect.bottom() <= status_top + 1.0,
            "after bottom {} status {}",
            after_rect.bottom(),
            status_top
        );
        assert!(before_rect.height() >= 180.0, "before h {}", before_rect.height());
        assert!(after_rect.height() >= 180.0, "after h {}", after_rect.height());
        assert!(before_rect.width() >= 280.0, "before w {}", before_rect.width());
        assert!(after_rect.width() >= 280.0, "after w {}", after_rect.width());
        assert!(
            (before_rect.top() - after_rect.top()).abs() < 8.0,
            "before y {} after y {}",
            before_rect.top(),
            after_rect.top()
        );
        assert!(after_rect.left() >= before_rect.right() - 1.0);
        assert!(
            after_rect.right() <= panel_rect.right() + 1.0,
            "after right {} panel {}",
            after_rect.right(),
            panel_rect.right()
        );
        assert!(before_rect.left() >= panel_rect.left() - 1.0);
    }
}
