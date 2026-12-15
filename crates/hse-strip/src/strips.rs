//! M2 条带构建：去重 → 分句 → 6 格/行排版 → strips.json（FR-M2-01~04）。
//!
//! v0.3.0：输入改为 **彩色原帧 ROI 图**（`detection/source_frames/`）+
//! 同名前景掩码（`detection/cleared_text_images/`）。
//! - 去重：前景加权 pHash/SSIM，背景纹理不干扰同句判定（阈值语义不变）；
//! - 送 OCR：彩色原帧，保留笔画灰度/抗锯齿/字幕颜色。
//! 此前两者都用二值掩码，是识别错误的主因。

use std::collections::HashMap;
use std::path::Path;

use hse_core::config::StripConfig;
use hse_core::contract::{FrameRecord, StripEntry, StripSet};
use hse_core::error::{HseError, Result};
use hse_core::workdir::WorkDir;
use image::{GrayImage, RgbImage};

use crate::dedup;

pub struct StripBuildStats {
    pub input_frames: usize,
    pub kept_frames: usize,
    pub sentences: usize,
}

/// 句内保留的代表帧（彩色原帧，直送 OCR）。
struct Sentence {
    start_t: f64,
    end_t: f64,
    frames: Vec<RgbImage>,
    watermark: bool,
}

/// 去重用的帧视图：灰度原帧 + 前景掩码（同尺寸）。
struct DedupView {
    gray: GrayImage,
    mask: GrayImage,
}

/// M2 主入口。`source_dir` = 彩色原帧目录，`mask_dir` = 前景掩码目录。
/// 掩码缺失时（旧工作目录/异常）退化为全图去重，仅告警不失败。
pub fn build_strips(
    frames: &[FrameRecord],
    source_dir: &Path,
    mask_dir: &Path,
    cfg: &StripConfig,
    wd: &WorkDir,
    mut progress: impl FnMut(f64),
) -> Result<(StripSet, StripBuildStats)> {
    let sample_interval = 1.0 / cfg.fps;
    let mut sentences: Vec<Sentence> = Vec::new();
    let mut cur: Option<Sentence> = None;
    let mut last_kept: Option<DedupView> = None;
    let mut last_kept_hash = 0u64; // 缓存代表帧 phash，句内不重算
    let mut last_kept_t = 0.0f64;
    let mut kept_count = 0usize;
    let mut mask_missing = 0usize;
    let sub_frames: Vec<&FrameRecord> = frames.iter().filter(|f| f.has_subtitle && f.image.is_some()).collect();
    let total = sub_frames.len().max(1);

    for (i, fr) in sub_frames.iter().enumerate() {
        let name = fr.image.as_ref().unwrap();
        let path = source_dir.join(name);
        let rgb = image::open(&path)
            .map_err(|e| HseError::Image(format!("原帧读取失败 {}: {e}", path.display())))?
            .to_rgb8();
        // 缩放到 max_ocr_image_width（保纵横比）；掩码同步缩放保持对齐
        let rgb = downscale_rgb(rgb, cfg.max_ocr_image_width);
        let gray = hse_video::rgb_to_gray(&rgb);

        let mask_path = mask_dir.join(name);
        let mask = match image::open(&mask_path) {
            Ok(m) => {
                let m = m.to_luma8();
                if m.dimensions() == rgb.dimensions() { m } else { align_mask(&m, rgb.width(), rgb.height()) }
            }
            Err(_) => {
                // 掩码缺失：全 255 掩码 → 加权退化为全图统计（行为等价旧版）
                mask_missing += 1;
                GrayImage::from_pixel(rgb.width(), rgb.height(), image::Luma([255]))
            }
        };

        // 字幕消失（空白间隔 > 2 个采样周期）强制断句，即使画面相同（FR-M2-02）
        let gap_break = last_kept.is_some() && (fr.t - last_kept_t) > sample_interval * 2.0;
        let cur_hash = dedup::phash_masked(&gray, &mask); // 每帧只算一次
        let same = !gap_break && last_kept.as_ref().map(|prev| {
            dedup::is_same_subtitle_masked(
                last_kept_hash, cur_hash, &prev.gray, &gray, &prev.mask, &mask,
                cfg.phash_threshold, cfg.ssim_threshold,
            )
        }).unwrap_or(false);

        if same {
            if let Some(s) = cur.as_mut() {
                s.end_t = fr.t;
                // 代表帧上限：超限只延长时间轴，不再往条带里塞帧。
                // onnx 档强制 1（流水线设置），避免多帧文字混入同一条字幕。
                if (s.frames.len() as u32) < cfg.max_frames_per_strip.max(1) {
                    s.frames.push(rgb.clone());
                }
            }
        } else {
            // 新句：结束旧句
            if let Some(s) = cur.take() { sentences.push(s); }
            cur = Some(Sentence { start_t: fr.t, end_t: fr.t, frames: vec![rgb.clone()], watermark: fr.watermark_overlap });
            last_kept = Some(DedupView { gray, mask });
            last_kept_hash = cur_hash;
            kept_count += 1;
        }
        last_kept_t = fr.t;
        if i % 20 == 0 { progress(i as f64 / total as f64); }
    }
    if let Some(s) = cur.take() { sentences.push(s); }
    if mask_missing > 0 {
        tracing::warn!(count = mask_missing, "前景掩码缺失，已退化为全图去重（建议重跑 M1）");
    }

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

/// 等比缩小到 max_w（放大不做，避免模糊）。彩色版。
fn downscale_rgb(img: RgbImage, max_w: u32) -> RgbImage {
    if max_w == 0 || img.width() <= max_w { return img; }
    let h = ((img.height() as f64) * (max_w as f64) / (img.width() as f64)).round().max(1.0) as u32;
    image::imageops::resize(&img, max_w, h, image::imageops::FilterType::Triangle)
}

/// 掩码最近邻对齐到目标尺寸（保持二值语义，不用插值以免产生中间灰度）。
fn align_mask(mask: &GrayImage, w: u32, h: u32) -> GrayImage {
    image::imageops::resize(mask, w, h, image::imageops::FilterType::Nearest)
}

/// 按 cells_per_row 排版，格间 4px 分隔；统一格尺寸 = 最大帧尺寸。
///
/// v0.3.0：画布底色改为**中性灰 128**（此前为白 255）。
/// 原帧是自然画面，白底会在格子边缘制造高对比假边界，可能被 det 误检为文字框；
/// 中性灰与多数画面亮度接近，边界对比最弱。格内不足部分用该帧边缘像素延展填充。
fn compose_grid(frames: &[RgbImage], cells_per_row: u32) -> (RgbImage, u32, u32) {
    let cols = cells_per_row.max(1).min(frames.len() as u32).max(1);
    let rows = ((frames.len() as u32) + cols - 1) / cols;
    let cw = frames.iter().map(|f| f.width()).max().unwrap_or(1);
    let ch = frames.iter().map(|f| f.height()).max().unwrap_or(1);
    let gap = 4u32;
    let width = cols * cw + (cols + 1) * gap;
    let height = rows * ch + (rows + 1) * gap;
    let mut canvas = RgbImage::from_pixel(width, height, image::Rgb([128, 128, 128]));
    for (i, f) in frames.iter().enumerate() {
        let r = i as u32 / cols;
        let c = i as u32 % cols;
        let ox = gap + c * (cw + gap);
        let oy = gap + r * (ch + gap);
        // 帧小于格尺寸时左上对齐，右侧/下侧用边缘像素延展（避免突兀色块）
        for y in 0..ch {
            let sy = y.min(f.height().saturating_sub(1));
            for x in 0..cw {
                let sx = x.min(f.width().saturating_sub(1));
                canvas.put_pixel(ox + x, oy + y, *f.get_pixel(sx, sy));
            }
        }
    }
    (canvas, rows, cols)
}

/// 供 M3 使用：strip_id → 彩色画布缓存（避免重复解码）。
pub fn load_strip_images(set: &StripSet, root: &Path) -> Result<HashMap<String, RgbImage>> {
    let mut map = HashMap::with_capacity(set.strips.len());
    for s in &set.strips {
        let img = image::open(root.join(&s.image))
            .map_err(|e| HseError::Image(format!("条带读取失败 {}: {e}", s.image)))?
            .to_rgb8();
        map.insert(s.strip_id.clone(), img);
    }
    Ok(map)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grid_layout_math() {
        let f = RgbImage::from_pixel(100, 20, image::Rgb([0, 0, 0]));
        let frames = vec![f.clone(); 7];
        let (canvas, rows, cols) = compose_grid(&frames, 6);
        assert_eq!((rows, cols), (2, 6));
        assert_eq!(canvas.width(), 6 * 100 + 7 * 4);
        assert_eq!(canvas.height(), 2 * 20 + 3 * 4);
        // 分隔区为中性灰，不再是白底（避免 det 误检假边界）
        assert_eq!(canvas.get_pixel(0, 0).0, [128, 128, 128]);
    }

    #[test]
    fn single_frame() {
        let f = RgbImage::from_pixel(50, 10, image::Rgb([0, 0, 0]));
        let (_, rows, cols) = compose_grid(&[f], 6);
        assert_eq!((rows, cols), (1, 1));
    }

    #[test]
    fn downscale_keeps_ratio() {
        let img = RgbImage::from_pixel(1440, 180, image::Rgb([0, 0, 0]));
        let out = downscale_rgb(img, 720);
        assert_eq!(out.dimensions(), (720, 90));
        // 不放大
        let small = RgbImage::from_pixel(320, 40, image::Rgb([1, 2, 3]));
        assert_eq!(downscale_rgb(small, 960).dimensions(), (320, 40));
    }

    #[test]
    fn grid_edge_extend_no_hard_block() {
        // 两帧尺寸不同：小帧右侧应由其边缘像素延展，而非中性灰色块
        let big = RgbImage::from_pixel(60, 20, image::Rgb([10, 20, 30]));
        let small = RgbImage::from_pixel(40, 20, image::Rgb([200, 100, 50]));
        let (canvas, _, cols) = compose_grid(&[big, small], 6);
        assert_eq!(cols, 2);
        // 第二格起点 ox = 4 + 1*(60+4) = 68；小帧宽 40 → x=68+45 属延展区
        assert_eq!(canvas.get_pixel(68 + 45, 4 + 10).0, [200, 100, 50]);
    }

    #[test]
    fn align_mask_keeps_binary() {
        let mut m = GrayImage::new(8, 4);
        for y in 0..4 { for x in 4..8 { m.put_pixel(x, y, image::Luma([255])); } }
        let up = align_mask(&m, 16, 8);
        assert_eq!(up.dimensions(), (16, 8));
        assert!(up.pixels().all(|p| p.0[0] == 0 || p.0[0] == 255), "最近邻应保持二值");
        assert_eq!(up.get_pixel(12, 4).0[0], 255);
        assert_eq!(up.get_pixel(2, 4).0[0], 0);
    }
}
