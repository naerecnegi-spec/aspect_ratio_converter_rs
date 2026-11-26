use std::collections::hash_map::DefaultHasher;
use std::fs;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::process::Command;

use image::imageops::FilterType;
use image::{DynamicImage, GenericImageView, Rgb, RgbImage};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub const VIDEO_EXTS: &[&str] = &["mp4", "mov", "mkv", "avi", "webm", "m4v", "wmv", "flv", "ts"];
pub const IMAGE_EXTS: &[&str] = &["png", "jpg", "jpeg", "bmp", "webp", "tiff", "tif"];

pub const THUMB_W: u32 = 96;
pub const THUMB_H: u32 = 54;
pub const PREVIEW_W: u32 = 380;
pub const PREVIEW_H: u32 = 240;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaKind {
    Video,
    Image,
}

impl MediaKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Video => "動画",
            Self::Image => "画像",
        }
    }
}

pub fn classify_path(path: &Path) -> Option<MediaKind> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    if VIDEO_EXTS.contains(&ext.as_str()) {
        Some(MediaKind::Video)
    } else if IMAGE_EXTS.contains(&ext.as_str()) {
        Some(MediaKind::Image)
    } else {
        None
    }
}

/// Python `fractions.Fraction(w, h).limit_denominator(max_den)` と同等の近似分数
pub fn limit_denominator(num: u32, den: u32, max_den: u32) -> (u32, u32) {
    if den == 0 || max_den == 0 {
        return (0, 1);
    }
    let g = gcd(num, den);
    let n0 = (num / g) as i64;
    let d0 = (den / g) as i64;
    if d0 <= max_den as i64 {
        return (n0 as u32, d0 as u32);
    }

    let (mut p0, mut q0, mut p1, mut q1) = (0_i64, 1_i64, 1_i64, 0_i64);
    let (mut n, mut d) = (n0, d0);
    let max_d = max_den as i64;

    loop {
        let a = n / d;
        let q2 = q0 + a * q1;
        if q2 > max_d {
            break;
        }
        let p2 = p0 + a * p1;
        p0 = p1;
        q0 = q1;
        p1 = p2;
        q1 = q2;
        let rem = n - a * d;
        if rem == 0 {
            break;
        }
        n = d;
        d = rem;
    }

    let k = (max_d - q0) / q1;
    let bound_p = p0 + k * p1;
    let bound_q = q0 + k * q1;

    // d0 * bound_q で比較してより近い方を採用
    let err1 = (n0 * q1 - p1 * d0).abs() * bound_q;
    let err2 = (n0 * bound_q - bound_p * d0).abs() * q1;
    if err2 <= err1 {
        (bound_p as u32, bound_q as u32)
    } else {
        (p1 as u32, q1 as u32)
    }
}

fn gcd(mut a: u32, mut b: u32) -> u32 {
    while b != 0 {
        let t = b;
        b = a % b;
        a = t;
    }
    a.max(1)
}

pub fn ratio_text(w: Option<u32>, h: Option<u32>) -> String {
    match (w, h) {
        (Some(w), Some(h)) if w > 0 && h > 0 => {
            let (rn, rd) = limit_denominator(w, h, 30);
            format!("約 {}:{} ({:.3})", rn, rd, w as f64 / h as f64)
        }
        _ => "不明".to_string(),
    }
}

pub fn target_dimensions(w: u32, h: u32, tw: u32, th: u32, kind: MediaKind) -> (u32, u32) {
    let _ = w;
    if h == 0 || tw == 0 || th == 0 {
        return (0, 0);
    }
    match kind {
        MediaKind::Video => {
            let raw_w = (h as u64 * tw as u64) / th as u64;
            let even_w = ((raw_w / 2) * 2).max(2) as u32;
            let even_h = ((h / 2) * 2).max(2);
            (even_w, even_h)
        }
        MediaKind::Image => {
            let new_w = ((h as f64 * tw as f64 / th as f64) as u32).max(1);
            (new_w, h)
        }
    }
}

pub fn output_path(input: &Path, tw: u32, th: u32, kind: MediaKind) -> PathBuf {
    let dir = input.parent().unwrap_or_else(|| Path::new("."));
    let stem = input
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("output");
    let ext = match kind {
        MediaKind::Video => "mp4".to_string(),
        MediaKind::Image => input
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("png")
            .to_string(),
    };
    dir.join(format!("{}_{}_{}.{}", stem, tw, th, ext))
}

pub fn find_ffmpeg() -> Option<PathBuf> {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let candidate = dir.join("ffmpeg.exe");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        let candidate = cwd.join("ffmpeg.exe");
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            for name in ["ffmpeg.exe", "ffmpeg"] {
                let candidate = dir.join(name);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }
    None
}

fn new_command(program: &Path) -> Command {
    let mut cmd = Command::new(program);
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd
}

pub fn probe_video(ffmpeg: &Path, path: &Path) -> Option<(u32, u32)> {
    let output = new_command(ffmpeg).arg("-i").arg(path).output().ok()?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    for line in stderr.lines() {
        if !line.contains("Video:") {
            continue;
        }
        // 例: "1920x1080" または "640x480," のような WxH を抽出
        for token in line.split(|c: char| c.is_whitespace() || c == ',') {
            let token = token.trim();
            if let Some((w_str, h_str)) = token.split_once('x') {
                if (2..=5).contains(&w_str.len())
                    && (2..=5).contains(&h_str.len())
                    && w_str.chars().all(|c| c.is_ascii_digit())
                    && h_str.chars().all(|c| c.is_ascii_digit())
                {
                    if let (Ok(w), Ok(h)) = (w_str.parse::<u32>(), h_str.parse::<u32>()) {
                        if w > 0 && h > 0 {
                            return Some((w, h));
                        }
                    }
                }
            }
        }
    }
    None
}

pub fn extract_video_thumb(ffmpeg: &Path, path: &Path, out_jpg: &Path) -> bool {
    for ss in ["1", "0"] {
        let res = new_command(ffmpeg)
            .args(["-y", "-ss", ss, "-i"])
            .arg(path)
            .args(["-frames:v", "1", "-q:v", "3"])
            .arg(out_jpg)
            .output();
        if let Ok(out) = res {
            if out.status.success()
                && out_jpg
                    .metadata()
                    .map(|m| m.is_file() && m.len() > 0)
                    .unwrap_or(false)
            {
                return true;
            }
        }
    }
    false
}

pub struct LoadedMedia {
    pub path: PathBuf,
    pub kind: MediaKind,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub preview_img: Option<RgbImage>,
    pub thumb_img: Option<RgbImage>,
    pub status: String,
}

pub fn load_media_info(path: &Path, ffmpeg: Option<&Path>) -> LoadedMedia {
    let kind = classify_path(path).unwrap_or(MediaKind::Image);
    match kind {
        MediaKind::Image => match image::open(path) {
            Ok(img) => {
                let (w, h) = img.dimensions();
                let preview = img.thumbnail(PREVIEW_W, PREVIEW_H * 2).to_rgb8();
                let thumb = make_letterbox_thumb(&preview);
                LoadedMedia {
                    path: path.to_path_buf(),
                    kind,
                    width: Some(w),
                    height: Some(h),
                    preview_img: Some(preview),
                    thumb_img: Some(thumb),
                    status: String::new(),
                }
            }
            Err(_) => LoadedMedia {
                path: path.to_path_buf(),
                kind,
                width: None,
                height: None,
                preview_img: None,
                thumb_img: None,
                status: "読み込み失敗".to_string(),
            },
        },
        MediaKind::Video => {
            let mut dims = ffmpeg.and_then(|ff| probe_video(ff, path));
            let mut preview_img = None;
            let mut thumb_img = None;
            let mut status = String::new();

            if let Some(ff) = ffmpeg {
                let mut hasher = DefaultHasher::new();
                path.hash(&mut hasher);
                let tmp = std::env::temp_dir()
                    .join(format!("arc_thumb_{:016x}.jpg", hasher.finish()));
                if extract_video_thumb(ff, path, &tmp) {
                    if let Ok(img) = image::open(&tmp) {
                        if dims.is_none() {
                            dims = Some(img.dimensions());
                        }
                        let preview = img.thumbnail(PREVIEW_W, PREVIEW_H * 2).to_rgb8();
                        thumb_img = Some(make_letterbox_thumb(&preview));
                        preview_img = Some(preview);
                    }
                    let _ = fs::remove_file(&tmp);
                }
            } else {
                status = "ffmpeg未検出".to_string();
            }

            LoadedMedia {
                path: path.to_path_buf(),
                kind,
                width: dims.map(|d| d.0),
                height: dims.map(|d| d.1),
                preview_img,
                thumb_img,
                status,
            }
        }
    }
}

pub fn make_letterbox_thumb(src: &RgbImage) -> RgbImage {
    let dyn_src = DynamicImage::ImageRgb8(src.clone());
    let fitted = dyn_src.thumbnail(THUMB_W, THUMB_H).to_rgb8();
    let mut canvas = RgbImage::from_pixel(THUMB_W, THUMB_H, Rgb([32, 32, 32]));
    let x_off = (THUMB_W.saturating_sub(fitted.width())) / 2;
    let y_off = (THUMB_H.saturating_sub(fitted.height())) / 2;
    image::imageops::overlay(&mut canvas, &fitted, x_off as i64, y_off as i64);
    canvas
}

pub fn convert_image(path: &Path, tw: u32, th: u32) -> Result<PathBuf, String> {
    if tw == 0 || th == 0 {
        return Err("目標比率は1以上の整数を指定してください".to_string());
    }
    let out_path = output_path(path, tw, th, MediaKind::Image);
    let img = image::open(path).map_err(|e| format!("画像読み込みエラー: {e}"))?;
    let (w, h) = img.dimensions();
    let (new_w, _) = target_dimensions(w, h, tw, th, MediaKind::Image);
    let resized = img.resize_exact(new_w, h, FilterType::Lanczos3);

    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if ext == "jpg" || ext == "jpeg" {
        DynamicImage::ImageRgb8(resized.to_rgb8())
            .save(&out_path)
            .map_err(|e| format!("画像保存エラー: {e}"))?;
    } else {
        resized
            .save(&out_path)
            .map_err(|e| format!("画像保存エラー: {e}"))?;
    }
    Ok(out_path)
}

pub fn convert_video(ffmpeg: &Path, path: &Path, tw: u32, th: u32) -> Result<PathBuf, String> {
    if tw == 0 || th == 0 {
        return Err("目標比率は1以上の整数を指定してください".to_string());
    }
    let out_path = output_path(path, tw, th, MediaKind::Video);
    let vf = format!("scale=trunc(ih*{tw}/{th}/2)*2:trunc(ih/2)*2,setsar=1");

    let out = new_command(ffmpeg)
        .args(["-y", "-i"])
        .arg(path)
        .args([
            "-vf",
            &vf,
            "-c:v",
            "libx264",
            "-preset",
            "fast",
            "-crf",
            "23",
            "-c:a",
            "aac",
            "-b:a",
            "192k",
        ])
        .arg(&out_path)
        .output()
        .map_err(|e| format!("ffmpeg 起動失敗: {e}"))?;

    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let tail: Vec<&str> = stderr.lines().rev().take(5).collect();
        let msg: Vec<&str> = tail.into_iter().rev().collect();
        return Err(msg.join("\n"));
    }

    Ok(out_path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_ratio_text() {
        assert_eq!(ratio_text(Some(640), Some(480)), "約 4:3 (1.333)");
        assert_eq!(ratio_text(Some(1920), Some(1080)), "約 16:9 (1.778)");
        assert_eq!(ratio_text(None, None), "不明");
    }

    #[test]
    fn test_target_dimensions() {
        assert_eq!(
            target_dimensions(640, 480, 16, 9, MediaKind::Image),
            (853, 480)
        );
        assert_eq!(
            target_dimensions(640, 480, 16, 9, MediaKind::Video),
            (852, 480)
        );
        assert_eq!(
            target_dimensions(1920, 1080, 4, 3, MediaKind::Image),
            (1440, 1080)
        );
    }

    #[test]
    fn test_output_path() {
        let p = Path::new("C:/tmp/sample.mov");
        assert_eq!(
            output_path(p, 16, 9, MediaKind::Video),
            PathBuf::from("C:/tmp/sample_16_9.mp4")
        );
        let img = Path::new("C:/tmp/photo.png");
        assert_eq!(
            output_path(img, 4, 3, MediaKind::Image),
            PathBuf::from("C:/tmp/photo_4_3.png")
        );
    }

    #[test]
    fn test_convert_image_roundtrip() {
        let tmp_dir = std::env::temp_dir().join("arc_rs_test");
        let _ = fs::create_dir_all(&tmp_dir);
        let in_path = tmp_dir.join("test_src.png");
        let img = RgbImage::from_pixel(64, 48, Rgb([120, 180, 240]));
        img.save(&in_path).expect("save test png");

        let out_path = convert_image(&in_path, 16, 9).expect("convert_image");
        assert!(out_path.exists());
        let out_img = image::open(&out_path).expect("open output");
        assert_eq!(out_img.dimensions(), (85, 48));

        let _ = fs::remove_file(&in_path);
        let _ = fs::remove_file(&out_path);
        let _ = fs::remove_dir(&tmp_dir);
    }
}
