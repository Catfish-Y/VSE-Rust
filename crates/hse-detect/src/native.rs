//! M1 自研探测器（FR-M1-02~05）：时域中值背景建模 + 前景差分。
//!
//! 原理：字幕内容高频变化、背景（含静态水印/台标）位置固定。
//! 对 ROI 内采样帧取逐像素时域中值得到背景模型，静态元素（含水印）被自动吸收；
//! 流式帧与背景差分 → 前景掩码 → 有无字幕判定。
//! 全程不加载任何 OCR/VLM 模型。
//!
//! ## v0.3.0 图像链路修正（识别质量主因）
//! 此前落盘的"清理图"是 **前景二值掩码**（0/255），M2 去重与 M4 OCR 直接消费它，
//! 笔画灰度、抗锯齿边缘、字幕颜色全部丢失 —— PP-OCRv6 在自然图像上训练，
//! 纯二值输入属严重域偏移，是识别错误的主因。
//!
//! 现在双路产出：
//! - `detection/source_frames/`：**彩色原帧 ROI 图**，M2/M4 的图像来源（保真）；
//! - `detection/cleared_text_images/`：前景二值掩码，**仅供 M2 定位文字区域**
//!   做前景加权去重（背景纹理不干扰同句判定），不再进 OCR。
//!
//! Pass 1（背景建模）仍走灰度流省 2/3 管道带宽；Pass 2 走 rgb24 彩色流，
//! 灰度视图在内存内由 BT.601 limited-range 定点转换得到，与 ffmpeg `format=gray`
//! 在 ±1 灰度级内一致，差分阈值语义不漂移。

use std::path::Path;

use hse_core::config::{DetectionConfig, Roi};
use hse_core::contract::{FrameRecord, VideoMeta};
use hse_core::error::{HseError, Result};
use hse_core::workdir::WorkDir;
use hse_video::{FrameReader, FrameReaderSpec};
use image::{GrayImage, RgbImage};

use crate::imgproc;

pub struct DetectionOutput {
    pub roi: Roi,
    pub frames: Vec<FrameRecord>,
    pub warnings: Vec<String>,
}

/// 背景建模采样帧数（奇数，逐像素中值）。
const BG_SAMPLES: u32 = 31;
/// 前景差分阈值（灰度级）。
const DIFF_THRESH: u8 = 28;
/// 判定有字幕的最小前景像素占比。
const MIN_FG_RATIO: f64 = 0.004;
/// 前景占比上限（超过视为场景切换/全画面变化，非字幕）。
const MAX_FG_RATIO: f64 = 0.65;

pub fn detect_native(
    video: &Path,
    meta: &VideoMeta,
    roi: Roi,
    cfg: &DetectionConfig,
    wd: &WorkDir,
    mut progress: impl FnMut(f64),
) -> Result<DetectionOutput> {
    let roi = roi.clamp_to(meta.width, meta.height)
        .ok_or_else(|| HseError::ConfigInvalid("ROI 越界或面积为 0".into()))?;
    let roi_tuple = (roi.x, roi.y, roi.width, roi.height);
    let mut warnings = Vec::new();

    // ---- Pass 1: 背景建模（均匀采样 BG_SAMPLES 帧，逐像素中值） ----
    let bg_fps = (BG_SAMPLES as f64 / meta.duration).clamp(0.05, 2.0);
    let mut bg_reader = FrameReader::spawn(FrameReaderSpec {
        video, sample_fps: bg_fps, out_width: 0, roi: Some(roi_tuple),
        start_t: 0.0, duration_limit: None,
        src_size: Some((roi.width, roi.height)), // ROI 即裁剪后尺寸，免 ffprobe
        color: false, // 背景建模只需灰度
    })?;
    let mut samples: Vec<GrayImage> = Vec::new();
    while let Some(f) = bg_reader.next_frame()? {
        samples.push(f.img);
        if samples.len() >= BG_SAMPLES as usize { break; }
    }
    drop(bg_reader);
    if samples.is_empty() {
        return Err(HseError::UnsupportedVideo { path: video.display().to_string(), reason: "ROI 内无法解码任何帧".into() });
    }
    let background = temporal_median(&samples);
    drop(samples);
    progress(0.1);

    // ---- Pass 2: 流式差分 + 彩色原帧落盘（v0.3.0） ----
    let mut reader = FrameReader::spawn(FrameReaderSpec {
        video, sample_fps: cfg.search_fps, out_width: 0, roi: Some(roi_tuple),
        start_t: 0.0, duration_limit: None,
        src_size: Some((roi.width, roi.height)),
        color: true, // 原帧保真：供 M2 去重与 M4 OCR
    })?;
    let (rw, rh) = reader.size();
    let total_px = (rw as usize) * (rh as usize);
    let min_fg = ((total_px as f64) * MIN_FG_RATIO).ceil() as usize;
    let max_fg = ((total_px as f64) * MAX_FG_RATIO) as usize;
    let expected_frames = (meta.duration * cfg.search_fps).ceil().max(1.0);

    let mut frames: Vec<FrameRecord> = Vec::new();
    let mut subtitle_count = 0u64;
    let mut watermark_frames = 0u64;
    // 边缘列宽（左右各 5%）：水印/台标常见位置
    let edge_w = ((rw as f64 * 0.05).ceil() as u32).min(rw / 3);

    let bg_raw = background.as_raw();
    let mut prev_img: Option<RgbImage> = None; // 回收上一帧彩色缓冲，热循环零再分配
    let mut gray_view = GrayImage::new(rw, rh); // 灰度视图缓冲复用（差分用）
    let mut mask = GrayImage::new(rw, rh);      // 前景掩码缓冲复用
    while let Some(f) = reader.next_rgb_frame_recycle(prev_img.take())? {
        // 彩色原帧 → 灰度视图（BT.601 limited，与 ffmpeg format=gray ±1 级一致）
        hse_video::rgb_to_gray_into(&f.img, &mut gray_view);

        let mut fg_count = 0usize;
        let mut edge_fg = 0usize;
        // 切片遍历（免逐像素 get/put_pixel 边界检查），行主序与图像一致
        let mask_raw = mask.as_mut();
        for (y, (row, brow)) in gray_view.as_raw().chunks(rw as usize).zip(bg_raw.chunks(rw as usize)).enumerate() {
            let mrow = &mut mask_raw[y * rw as usize..(y + 1) * rw as usize];
            for (x, (&v, &b)) in row.iter().zip(brow.iter()).enumerate() {
                if v.abs_diff(b) > DIFF_THRESH {
                    fg_count += 1;
                    mrow[x] = 255;
                    if x < edge_w as usize || x >= (rw - edge_w) as usize { edge_fg += 1; }
                } else {
                    mrow[x] = 0; // 缓冲复用：必须显式清零，否则残留上一帧前景
                }
            }
        }
        let has_sub = fg_count >= min_fg && fg_count <= max_fg;
        // 水印重叠启发：前景大量集中在左右边缘列（FR-M1-05 v1 策略）
        let watermark = has_sub && fg_count > 0 && (edge_fg as f64 / fg_count as f64) > 0.6;
        let fg_ratio = if total_px > 0 { fg_count as f64 / total_px as f64 } else { 0.0 };
        let mut image_name = None;
        if has_sub {
            if watermark {
                // 边缘列掩码清零：让 M2 去重与 OCR 关注区都不含水印列
                for row in mask.as_mut().chunks_mut(rw as usize) {
                    for v in &mut row[..edge_w as usize] { *v = 0; }
                    for v in &mut row[(rw - edge_w) as usize..] { *v = 0; }
                }
                watermark_frames += 1;
            }
            let cleaned = imgproc::median3(&mask);
            let name = format!("frame_{:06}.png", f.frame_index);

            // ① 彩色原帧：M2 去重（前景加权）与 M4 OCR 的保真输入。
            //    水印帧把边缘列填为背景色，避免台标文字进入 OCR。
            let mut source = f.img.clone();
            if watermark {
                suppress_edges(&mut source, &background, edge_w);
            }
            source.save(wd.source_frames().join(&name))
                .map_err(|e| HseError::Image(format!("原帧保存失败: {e}")))?;

            // ② 前景掩码：仅供 M2 定位文字区域做前景加权去重，不进 OCR。
            cleaned.save(wd.cleared_images().join(&name))
                .map_err(|e| HseError::Image(format!("前景掩码保存失败: {e}")))?;

            image_name = Some(name);
            subtitle_count += 1;
        }
        frames.push(FrameRecord {
            frame_index: f.frame_index,
            t: f.t,
            has_subtitle: has_sub,
            watermark_overlap: watermark,
            image: image_name,
            fg_ratio,
        });
        let p = 0.1 + 0.9 * (f.frame_index as f64 / expected_frames).min(1.0);
        if f.frame_index % 30 == 0 { progress(p); }
        prev_img = Some(f.img); // 本帧已消费完，下轮交还缓冲
    }
    drop(reader);
    progress(1.0);

    if subtitle_count == 0 {
        warnings.push("ROI 内未检测到任何字幕帧".into());
    }
    if watermark_frames > 0 {
        warnings.push(format!("{watermark_frames} frames marked watermark_overlap"));
    }

    // 落盘 roi.json / frames.json
    wd.save_json(&wd.roi_json(), &roi)?;
    wd.save_json(&wd.frames_json(), &frames)?;

    Ok(DetectionOutput { roi, frames, warnings })
}

/// 水印抑制：把原帧左右边缘列替换为**时域背景中值**对应的灰度色。
/// 背景模型是灰度，故填充为中性灰 (g,g,g)——台标/水印被抹平为平坦背景，
/// 既不会被 det 检出文字框，也不引入高对比假边界（相比填白/填黑更安全）。
fn suppress_edges(src: &mut RgbImage, background: &GrayImage, edge_w: u32) {
    let (w, h) = src.dimensions();
    if edge_w == 0 || w == 0 { return; }
    let ew = (edge_w as usize).min(w as usize / 2);
    let bg = background.as_raw();
    let raw = src.as_mut();
    for y in 0..h as usize {
        let row_bg = &bg[y * w as usize..(y + 1) * w as usize];
        let row = &mut raw[y * w as usize * 3..(y + 1) * w as usize * 3];
        for x in 0..ew {
            let g = row_bg[x];
            row[x * 3] = g; row[x * 3 + 1] = g; row[x * 3 + 2] = g;
            let xr = w as usize - 1 - x;
            let g2 = row_bg[xr];
            row[xr * 3] = g2; row[xr * 3 + 1] = g2; row[xr * 3 + 2] = g2;
        }
    }
}

/// 逐像素时域中值。样本数少（≤31），排序取中位；切片遍历免边界检查。
fn temporal_median(samples: &[GrayImage]) -> GrayImage {
    let w = samples[0].width();
    let h = samples[0].height();
    let n = (w as usize) * (h as usize);
    let raws: Vec<&[u8]> = samples.iter().map(|s| s.as_raw().as_slice()).collect();
    let mut out = GrayImage::new(w, h);
    let mut col = Vec::with_capacity(samples.len());
    for (i, o) in out.as_mut().iter_mut().enumerate().take(n) {
        col.clear();
        for r in &raws { col.push(r[i]); }
        col.sort_unstable();
        *o = col[col.len() / 2];
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Luma;

    #[test]
    fn median_absorbs_static() {
        // 3 帧：背景恒 100，中心块交替 20/240/20 → 中值 20（变化区），背景 100
        let mk = |center: u8| {
            let mut img = GrayImage::from_pixel(8, 8, Luma([100]));
            for y in 2..6 { for x in 2..6 { img.put_pixel(x, y, Luma([center])); } }
            img
        };
        let bg = temporal_median(&[mk(20), mk(240), mk(20)]);
        assert_eq!(bg.get_pixel(0, 0).0[0], 100);
        assert_eq!(bg.get_pixel(3, 3).0[0], 20);
    }

    #[test]
    fn suppress_edges_fills_background_gray() {
        // 20x4 原帧全白，背景左列 30 / 右列 90 → 边缘 2 列应被填为对应中性灰
        let mut src = RgbImage::from_pixel(20, 4, image::Rgb([255, 255, 255]));
        let mut bg = GrayImage::from_pixel(20, 4, Luma([120]));
        for y in 0..4 {
            for x in 0..2 { bg.put_pixel(x, y, Luma([30])); }
            for x in 18..20 { bg.put_pixel(x, y, Luma([90])); }
        }
        suppress_edges(&mut src, &bg, 2);
        assert_eq!(src.get_pixel(0, 0).0, [30, 30, 30]);
        assert_eq!(src.get_pixel(1, 3).0, [30, 30, 30]);
        assert_eq!(src.get_pixel(19, 0).0, [90, 90, 90]);
        assert_eq!(src.get_pixel(18, 2).0, [90, 90, 90]);
        // 中间区域不动
        assert_eq!(src.get_pixel(10, 2).0, [255, 255, 255]);
    }

    #[test]
    fn suppress_edges_zero_width_noop() {
        let mut src = RgbImage::from_pixel(8, 2, image::Rgb([10, 20, 30]));
        let bg = GrayImage::from_pixel(8, 2, Luma([200]));
        suppress_edges(&mut src, &bg, 0);
        assert!(src.pixels().all(|p| p.0 == [10, 20, 30]));
    }
}
