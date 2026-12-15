//! M2 条带构建：去重 → 分句 → 6 格/行排版 → strips.json（FR-M2-01~04）。

use std::collections::HashMap;
use std::path::Path;

use hse_core::config::StripConfig;
use hse_core::contract::{FrameRecord, StripEntry, StripSet};
use hse_core::error::{HseError, Result};
use hse_core::workdir::WorkDir;
use image::{GrayImage, Luma};

use crate::dedup;

pub struct StripBuildStats {
    pub input_frames: usize,
    pub kept_frames: usize,
    pub sentences: usize,
}

/// 句内保留的代表帧。
struct Sentence {
    start_t: f64,
    end_t: f64,
    frames: Vec<GrayImage>,
    watermark: bool,
}

pub fn build_strips(
    frames: &[FrameRecord],
    cleared_dir: &Path,
    cfg: &StripConfig,
    wd: &WorkDir,
    mut progress: impl FnMut(f64),
) -> Result<(StripSet, StripBuildStats)> {
    let sample_interval = 1.0 / cfg.fps;
    let mut sentences: Vec<Sentence> = Vec::new();
    let mut cur: Option<Sentence> = None;
    let mut last_kept: Option<GrayImage> = None;
    let mut last_kept_hash = 0u64; // 缓存代表帧 phash，句内不重算
    let mut last_kept_t = 0.0f64;
    let mut kept_count = 0usize;
    let sub_frames: Vec<&FrameRecord> = frames.iter().filter(|f| f.has_subtitle && f.image.is_some()).collect();
    let total = sub_frames.len().max(1);

    for (i, fr) in sub_frames.iter().enumerate() {
        let path = cleared_dir.join(fr.image.as_ref().unwrap());
        let img = image::open(&path)
            .map_err(|e| HseError::Image(format!("清理图读取失败 {}: {e}", path.display())))?
            .to_luma8();
        // 缩放到 max_ocr_image_width（保纵横比）
        let img = downscale(img, cfg.max_ocr_image_width);

        // 字幕消失（空白间隔 > 2 个采样周期）强制断句，即使画面相同（FR-M2-02）
        let gap_break = last_kept.is_some() && (fr.t - last_kept_t) > sample_interval * 2.0;
        let cur_hash = dedup::phash(&img); // 每帧只算一次；新句时直接缓存为 prev_hash
        let same = !gap_break && last_kept.as_ref().map(|prev| {
            dedup::is_same_subtitle_hashed(last_kept_hash, cur_hash, prev, &img, cfg.phash_threshold, cfg.ssim_threshold)
        }).unwrap_or(false);

        if same {
            if let Some(s) = cur.as_mut() {
                s.end_t = fr.t;
                // 代表帧上限：超限只延长时间轴，不再往条带里塞帧。
                // onnx 档强制 1（流水线设置），避免多帧文字混入同一条字幕。
                if (s.frames.len() as u32) < cfg.max_frames_per_strip.max(1) {
                    s.frames.push(img.clone());
                }
            }
        } else {
            // 新句：结束旧句
            if let Some(s) = cur.take() { sentences.push(s); }
            cur = Some(Sentence { start_t: fr.t, end_t: fr.t, frames: vec![img.clone()], watermark: fr.watermark_overlap });
            last_kept = Some(img);
            last_kept_hash = cur_hash;
            kept_count += 1;
        }
        last_kept_t = fr.t;
        if i % 20 == 0 { progress(i as f64 / total as f64); }
    }
    if let Some(s) = cur.take() { sentences.push(s); }

    // 排版 + 落盘
    let mut strips = Vec::with_capacity(sentences.len());
    for (idx, s) in sentences.iter().enumerate() {
        let strip_id = format!("s{:04}", idx + 1);
        let (canvas, rows, cols) = compose_grid(&s.frames, cfg.cells_per_row);
        let name = format!("strip_{:04}.png", idx + 1);
        canvas.save(wd.strips().join(&name))
            .map_err(|e| HseError::Image(format!("条带保存失败: {e}")))?;
        let duration = s.end_t - s.start_t + sample_interval;
        strips.push(StripEntry {
            strip_id,
            image: format!("strips/{name}"),
            t: round3(s.start_t),
            end_t: round3(s.end_t + sample_interval),
            frame_count: s.frames.len() as u32,
            rows,
            cols,
            watermark_overlap: s.watermark,
            short_flash: duration < 0.5,
            confidence_hint: None,
        });
    }
    let set = StripSet { strips };
    wd.save_json(&wd.strips_json(), &set)?;
    progress(1.0);

    let stats = StripBuildStats { input_frames: sub_frames.len(), kept_frames: kept_count, sentences: sentences.len() };
    tracing::info!(input = stats.input_frames, kept = stats.kept_frames, sentences = stats.sentences, "M2 条带构建完成");
    Ok((set, stats))
}

fn round3(v: f64) -> f64 { (v * 1000.0).round() / 1000.0 }

/// 等比缩小到 max_w（放大不做，避免模糊）。
fn downscale(img: GrayImage, max_w: u32) -> GrayImage {
    if max_w == 0 || img.width() <= max_w { return img; }
    let h = ((img.height() as f64) * (max_w as f64) / (img.width() as f64)).round().max(1.0) as u32;
    image::imageops::resize(&img, max_w, h, image::imageops::FilterType::Triangle)
}

/// 按 cells_per_row 排版，格间 4px 白色分隔；统一格尺寸 = 最大帧尺寸。
fn compose_grid(frames: &[GrayImage], cells_per_row: u32) -> (GrayImage, u32, u32) {
    let cols = cells_per_row.max(1).min(frames.len() as u32).max(1);
    let rows = ((frames.len() as u32) + cols - 1) / cols;
    let cw = frames.iter().map(|f| f.width()).max().unwrap_or(1);
    let ch = frames.iter().map(|f| f.height()).max().unwrap_or(1);
    let gap = 4u32;
    let width = cols * cw + (cols + 1) * gap;
    let height = rows * ch + (rows + 1) * gap;
    let mut canvas = GrayImage::from_pixel(width, height, Luma([255]));
    for (i, f) in frames.iter().enumerate() {
        let r = i as u32 / cols;
        let c = i as u32 % cols;
        let ox = gap + c * (cw + gap);
        let oy = gap + r * (ch + gap);
        // 帧小于格尺寸时左上对齐（黑底填充保持白字黑底语义）
        for y in 0..f.height() {
            for x in 0..f.width() {
                canvas.put_pixel(ox + x, oy + y, f.get_pixel(x, y).to_owned());
            }
        }
    }
    (canvas, rows, cols)
}

/// 供 M3 使用：strip_id → 画布尺寸缓存（避免重复解码）。
pub fn load_strip_images(set: &StripSet, root: &Path) -> Result<HashMap<String, GrayImage>> {
    let mut map = HashMap::with_capacity(set.strips.len());
    for s in &set.strips {
        let img = image::open(root.join(&s.image))
            .map_err(|e| HseError::Image(format!("条带读取失败 {}: {e}", s.image)))?
            .to_luma8();
        map.insert(s.strip_id.clone(), img);
    }
    Ok(map)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grid_layout_math() {
        let f = GrayImage::from_pixel(100, 20, Luma([0]));
        let frames = vec![f.clone(); 7];
        let (canvas, rows, cols) = compose_grid(&frames, 6);
        assert_eq!((rows, cols), (2, 6));
        assert_eq!(canvas.width(), 6 * 100 + 7 * 4);
        assert_eq!(canvas.height(), 2 * 20 + 3 * 4);
    }

    #[test]
    fn single_frame() {
        let f = GrayImage::from_pixel(50, 10, Luma([0]));
        let (_, rows, cols) = compose_grid(&[f], 6);
        assert_eq!((rows, cols), (1, 1));
    }

    #[test]
    fn downscale_keeps_ratio() {
        let img = GrayImage::from_pixel(1440, 180, Luma([0]));
        let out = downscale(img, 720);
        assert_eq!(out.dimensions(), (720, 90));
    }
}
