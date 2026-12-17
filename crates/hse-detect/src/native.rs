//! M1 自研探测器（FR-M1-02~05）：时域中值背景建模 + 前景差分。
//! 字幕高频变化、背景（含静态水印）位置固定；取采样帧逐像素中值作背景，
//! 差分得前景掩码用于有无字幕判定。全程不加载 OCR/VLM 模型。
//!
//! 双路产出：`detection/source_frames/` 为彩色原帧 ROI 图（M2/M4 的图像来源）；
//! `detection/cleared_text_images/` 为前景掩码，仅供 M2 前景加权去重，不进 OCR。
//! Pass 1 背景建模走灰度流省带宽；Pass 2 走 rgb24，灰度视图由 BT.601 limited-range
//! 定点转换得到，与 ffmpeg `format=gray` 在 ±1 级内一致。

use std::path::Path;

use hse_core::cancel::CancelToken;
use hse_core::config::{DecodeConfig, DetectionConfig, Roi};
use hse_core::contract::{FrameRecord, VideoMeta};
use hse_core::error::{HseError, Result};
use hse_core::workdir::WorkDir;
use hse_video::{FrameReader, FrameReaderSpec};
use image::{GrayImage, RgbImage};
use rayon::prelude::*;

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
/// 判定有字幕的最小前景像素占比（短字幕 1~3 字需要更低阈值）。
const MIN_FG_RATIO: f64 = 0.0012;
/// 最小前景像素数兜底（防极小 ROI 下噪声触发）。
const MIN_FG_PIXELS: usize = 64;
/// 前景占比上限（超过视为场景切换/全画面变化，非字幕）。
const MAX_FG_RATIO: f64 = 0.65;
/// 字幕主体行带的最小高度（像素）。
const MIN_BAND_HEIGHT: usize = 6;
/// 单行至少需要的连续前景像素峰值（滤掉纯散点噪声）。
const MIN_ROW_PEAK: usize = 4;
/// 水印启发：边缘列前景占全帧前景的比例下限。
const EDGE_FG_RATIO: f64 = 0.6;
/// 边缘前景中位于「字幕主体行带之外」的比例下限。
/// 长句铺满全宽时边缘前景落在行内，此条件不成立 → 不误判。
const EDGE_OUTSIDE_RATIO: f64 = 0.5;
/// 主体行带的最短区间需覆盖的前景比例（双指针滑窗）。
const BAND_COVERAGE: f64 = 0.8;

pub fn detect_native(
    video: &Path,
    meta: &VideoMeta,
    roi: Roi,
    cfg: &DetectionConfig,
    decode: &DecodeConfig,
    wd: &WorkDir,
    progress: impl FnMut(f64),
) -> Result<DetectionOutput> {
    let cancel = CancelToken::new();
    detect_native_stream(video, meta, roi, cfg, decode, &cancel, wd, true, |_, _, _| Ok(()), progress)
}

/// 流式检测：每帧有字幕时把（记录, 彩色原帧, 前景掩码）交给回调；
/// `save_pngs` 为 true 时同时落盘 PNG（调试模式），false 时零图像落盘（内存模式）。
/// `decode` 覆盖本阶段两次 FrameReader 全部解码（CPU / GPU：D3D12VA 默认，D3D11VA 回退）。
pub fn detect_native_stream(
    video: &Path,
    meta: &VideoMeta,
    roi: Roi,
    cfg: &DetectionConfig,
    decode: &DecodeConfig,
    cancel: &CancelToken,
    wd: &WorkDir,
    save_pngs: bool,
    mut on_frame: impl FnMut(&FrameRecord, RgbImage, GrayImage) -> Result<()>,
    mut progress: impl FnMut(f64),
) -> Result<DetectionOutput> {
    cancel.check()?;
    // pub API 自守：先 clamp 到帧内，再色度对齐（只缩不涨，不会越界）。
    let roi = roi.clamp_to(meta.width, meta.height)
        .and_then(|r| r.align_chroma())
        .ok_or_else(|| HseError::ConfigInvalid("ROI 越界、面积为 0 或对齐后过小(<2px)".into()))?;
    let roi_tuple = (roi.x, roi.y, roi.width, roi.height);
    let mut warnings = Vec::new();

    // ---- Pass 1: 背景建模（均匀采样 BG_SAMPLES 帧，逐像素中值） ----
    // 背景采样率 = 31/duration（只设上限 2.0），保证全片均匀取满 BG_SAMPLES 帧；
    // 不设下限，否则长视频会被钉在低频、样本只覆盖前段。
    let bg_fps = background_sample_fps(meta.duration);
    let mut bg_reader = FrameReader::spawn(FrameReaderSpec {
        video, sample_fps: bg_fps, out_width: 0, roi: Some(roi_tuple),
        start_t: 0.0, duration_limit: None,
        expected_duration: Some(meta.duration), // 帧数自洽告警基准，不下发 -t
        src_size: Some((roi.width, roi.height)), // ROI 即裁剪后尺寸，免 ffprobe
        color: false, // 背景建模只需灰度
        decode: decode.clone(),
    })?;
    let mut samples: Vec<GrayImage> = Vec::new();
    while let Some(f) = bg_reader.next_frame()? {
        cancel.check()?;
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

    // ---- Pass 2: 流式差分 + 彩色原帧落盘 ----
    let mut reader = FrameReader::spawn(FrameReaderSpec {
        video, sample_fps: cfg.search_fps, out_width: 0, roi: Some(roi_tuple),
        start_t: 0.0, duration_limit: None,
        expected_duration: Some(meta.duration), // 帧数自洽告警基准，不下发 -t
        src_size: Some((roi.width, roi.height)),
        color: true, // 原帧保真：供 M2 去重与 M4 OCR
        decode: decode.clone(),
    })?;
    let (rw, rh) = reader.size();
    let total_px = (rw as usize) * (rh as usize);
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
    // 逐行统计前景与边缘前景，用于分辨「长句铺满全宽」与「角标台标」
    let mut row_hist = vec![0usize; rh as usize];
    let mut edge_by_row = vec![0usize; rh as usize];
    while let Some(f) = reader.next_rgb_frame_recycle(prev_img.take())? {
        cancel.check()?;
        // 彩色原帧 → 灰度视图（BT.601 limited，与 ffmpeg format=gray ±1 级一致）
        hse_video::rgb_to_gray_into(&f.img, &mut gray_view);

        row_hist.fill(0);
        edge_by_row.fill(0);
        let stride = rw as usize;
        let ew = edge_w as usize;
        let gray_raw = gray_view.as_raw();
        let mask_raw = mask.as_mut();
        row_hist.par_iter_mut().zip(edge_by_row.par_iter_mut())
            .zip(mask_raw.par_chunks_mut(stride))
            .enumerate()
            .for_each(|(y, ((row_fg, row_edge), mrow))| {
                let row = &gray_raw[y * stride..(y + 1) * stride];
                let brow = &bg_raw[y * stride..(y + 1) * stride];
                let (mut rf, mut re) = (0usize, 0usize);
                for x in 0..stride {
                    if row[x].abs_diff(brow[x]) > DIFF_THRESH {
                        mrow[x] = 255;
                        rf += 1;
                        if x < ew || x >= stride - ew { re += 1; }
                    } else {
                        mrow[x] = 0; // 缓冲复用：必须显式清零
                    }
                }
                *row_fg = rf;
                *row_edge = re;
            });
        let fg_count: usize = row_hist.iter().sum();
        let edge_fg: usize = edge_by_row.iter().sum();

        let (has_sub, band) = classify_candidate(fg_count, total_px, &row_hist, rh);
        let edge_outside = edge_outside_band(&edge_by_row, band);
        let watermark = has_sub && is_watermark_overlap(fg_count, edge_fg, edge_outside);
        let fg_ratio = if total_px > 0 { fg_count as f64 / total_px as f64 } else { 0.0 };
        let mut record = FrameRecord {
            frame_index: f.frame_index,
            t: f.t,
            has_subtitle: has_sub,
            watermark_overlap: watermark,
            image: None,
            fg_ratio,
        };
        if has_sub {
            if watermark {
                // 只清带外行的边缘列；字幕带内首尾字完整保留。
                for (y, row) in mask.as_mut().chunks_mut(stride).enumerate() {
                    if y >= band.0 && y < band.1 { continue; }
                    for v in &mut row[..ew] { *v = 0; }
                    for v in &mut row[(stride - ew)..] { *v = 0; }
                }
                watermark_frames += 1;
            }
            let cleaned = imgproc::median3(&mask);
            let mut source = f.img.clone();
            if watermark {
                suppress_edges(&mut source, &background, edge_w, band);
            }
            if save_pngs {
                let name = format!("frame_{:06}.png", f.frame_index);
                source.save(wd.source_frames().join(&name))
                    .map_err(|e| HseError::Image(format!("原帧保存失败: {e}")))?;
                cleaned.save(wd.cleared_images().join(&name))
                    .map_err(|e| HseError::Image(format!("前景掩码保存失败: {e}")))?;
                record.image = Some(name);
            }
            on_frame(&record, source, cleaned)?;
            subtitle_count += 1;
        }
        frames.push(record);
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

/// 判定该帧是否为字幕候选：低全局占比阈值 + 主体行带高度合理 + 单行前景峰值，
/// 兼顾 1~3 字短字幕并过滤分散噪点。返回 (是否候选, 主体行带)。
fn classify_candidate(fg_count: usize, total_px: usize, row_hist: &[usize], _rh: u32) -> (bool, (usize, usize)) {
    let band = subtitle_row_band(row_hist, BAND_COVERAGE);
    let band_h = band.1.saturating_sub(band.0);
    let min_fg = (((total_px as f64) * MIN_FG_RATIO).ceil() as usize).max(MIN_FG_PIXELS);
    let max_fg = ((total_px as f64) * MAX_FG_RATIO) as usize;
    let band_ok = band_h >= MIN_BAND_HEIGHT;
    let row_peak = row_hist.iter().copied().max().unwrap_or(0);
    (fg_count >= min_fg && fg_count <= max_fg && band_ok && row_peak >= MIN_ROW_PEAK, band)
}

/// 求「字幕主体行带」：覆盖 ≥ coverage 比例前景的最短连续行区间 `[y0, y1)`。
/// row_hist 非负，双指针滑窗 O(h)；全零输入返回全区间。
fn subtitle_row_band(row_hist: &[usize], coverage: f64) -> (usize, usize) {
    let n = row_hist.len();
    let total: usize = row_hist.iter().sum();
    if n == 0 || total == 0 { return (0, n); }
    let target = (total as f64 * coverage.clamp(0.0, 1.0)).ceil() as usize;
    let mut best = (0usize, n);
    let (mut sum, mut lo) = (0usize, 0usize);
    for hi in 0..n {
        sum += row_hist[hi];
        // 尽量右移 lo 缩短窗口，但不要把 hi 自己减掉
        while lo < hi && sum - row_hist[lo] >= target {
            sum -= row_hist[lo];
            lo += 1;
        }
        if sum >= target && (hi + 1 - lo) < (best.1 - best.0) {
            best = (lo, hi + 1);
        }
    }
    best
}

/// 边缘列前景中落在主体行带之外的数量（角标/台标的典型位置）。
fn edge_outside_band(edge_by_row: &[usize], band: (usize, usize)) -> usize {
    edge_by_row.iter().enumerate()
        .filter(|(y, _)| *y < band.0 || *y >= band.1)
        .map(|(_, &v)| v)
        .sum()
}

/// 水印判定需同时满足「边缘前景占比高」与「多数边缘前景在字幕带之外」；
/// 避免长句铺满全宽时被误判，导致 suppress_edges 抹掉首尾字。
fn is_watermark_overlap(fg_count: usize, edge_fg: usize, edge_outside: usize) -> bool {
    if fg_count == 0 || edge_fg == 0 { return false; }
    (edge_fg as f64 / fg_count as f64) > EDGE_FG_RATIO
        && (edge_outside as f64 / edge_fg as f64) > EDGE_OUTSIDE_RATIO
}

/// 水印抑制：把原帧左右边缘列替换为**时域背景中值**对应的灰度色。
/// 背景模型是灰度，故填充为中性灰 (g,g,g)——台标/水印被抹平为平坦背景，
/// 既不会被 det 检出文字框，也不引入高对比假边界（相比填白/填黑更安全）。
///
/// `protect` 是字幕主体行带 `[y0,y1)`：带内行的边缘像素一律不动，
/// 只清理带外（角标区）行。传 `(0,0)` 表示不保护任何行。
fn suppress_edges(src: &mut RgbImage, background: &GrayImage, edge_w: u32, protect: (usize, usize)) {
    let (w, h) = src.dimensions();
    if edge_w == 0 || w == 0 { return; }
    let ew = (edge_w as usize).min(w as usize / 2);
    let bg = background.as_raw();
    let raw = src.as_mut();
    for y in 0..h as usize {
        if y >= protect.0 && y < protect.1 { continue; }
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

/// 背景建模采样帧率：全片均匀取 BG_SAMPLES 帧 → `fps = BG_SAMPLES / duration`。
/// 只设上限 2.0（短视频防过密），不设下限（长视频需覆盖全片）；
/// 1e-6 只防 duration 异常大时 fps 落到 0。
fn background_sample_fps(duration: f64) -> f64 {
    if duration <= 0.0 { return 2.0; }
    (BG_SAMPLES as f64 / duration).min(2.0).max(1e-6)
}

/// 逐像素时域中值。样本数少（≤31），按行并行、每行排序取中位。
fn temporal_median(samples: &[GrayImage]) -> GrayImage {
    let w = samples[0].width();
    let h = samples[0].height();
    if w == 0 || h == 0 { return GrayImage::new(w, h); }
    let stride = w as usize;
    let len = samples.len();
    let raws: Vec<&[u8]> = samples.iter().map(|s| s.as_raw().as_slice()).collect();
    let mut out = GrayImage::new(w, h);
    out.as_mut().par_chunks_mut(stride).enumerate().for_each(|(y, orow)| {
        let mut col = vec![0u8; len];
        let base = y * stride;
        for x in 0..stride {
            for (k, r) in raws.iter().enumerate() { col[k] = r[base + x]; }
            col.sort_unstable();
            orow[x] = col[len / 2];
        }
    });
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
        suppress_edges(&mut src, &bg, 2, (0, 0)); // (0,0)=不保护任何行，等价旧行为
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
        suppress_edges(&mut src, &bg, 0, (0, 0));
        assert!(src.pixels().all(|p| p.0 == [10, 20, 30]));
    }

    /// 1~3 字短字幕（前景占比低于旧的 0.4% 阈值）仍应判为候选；分散单点噪声不判。
    #[test]
    fn classify_short_subtitle_and_reject_noise() {
        let mut row_hist = vec![0usize; 60];
        for r in 20..30 { row_hist[r] = 10; } // 10×10 = 100 像素，约 1 个字
        let (ok, band) = classify_candidate(100, 60_000, &row_hist, 60);
        assert!(ok, "短字幕应被检出");
        assert_eq!(band, (20, 28));
        // 散布在整帧的单点噪声：每行 1 像素 → 行峰值不足
        let noise = vec![1usize; 60];
        let (ok2, _) = classify_candidate(60, 60_000, &noise, 60);
        assert!(!ok2, "分散噪声不应判为字幕");
    }

    /// 主体行带是最短连续区间，覆盖 ≥80% 前景。
    #[test]
    fn subtitle_row_band_finds_shortest_window() {
        // [0,0,5,10,5,0,0] 共 20，目标 16 → 最短 [2,5)
        assert_eq!(subtitle_row_band(&[0, 0, 5, 10, 5, 0, 0], 0.8), (2, 5));
        // 单行密集文字 → 单行带
        assert_eq!(subtitle_row_band(&[0, 0, 0, 20, 0, 0], 0.8), (3, 4));
        // 全零 → 全区间（无带可保护）
        assert_eq!(subtitle_row_band(&[0, 0, 0, 0], 0.8), (0, 4));
        assert_eq!(subtitle_row_band(&[], 0.8), (0, 0));
        // 两端各一块分散前景 → 只能是全长
        assert_eq!(subtitle_row_band(&[3, 0, 0, 0, 3], 0.8), (0, 5));
    }

    /// 长句铺满全宽不判为水印；角落台标（带外）仍应判出。
    #[test]
    fn watermark_requires_out_of_band_foreground() {
        // 长句：100 前景、70 在边缘列，其中仅 10 在字幕带外（86% 在带内）
        assert!(!is_watermark_overlap(100, 70, 10), "长句字幕不得误判为水印");
        // 台标：边缘前景多数来自字幕带之外
        assert!(is_watermark_overlap(100, 70, 40));
        // 边缘前景占比不达标 → 不判
        assert!(!is_watermark_overlap(100, 50, 40));
        // 退化输入不 panic
        assert!(!is_watermark_overlap(0, 0, 0));
        assert!(!is_watermark_overlap(100, 0, 0));
        // 恰好等于阈值不算（严格大于）
        assert!(!is_watermark_overlap(100, 60, 35));
        assert!(!is_watermark_overlap(100, 70, 35));
    }

    /// 带外计数必须排除保护带内的行。
    #[test]
    fn edge_outside_band_excludes_protected_rows() {
        let by_row = [10usize, 0, 0, 0, 20];
        assert_eq!(edge_outside_band(&by_row, (1, 4)), 30);
        assert_eq!(edge_outside_band(&by_row, (0, 5)), 0);
        assert_eq!(edge_outside_band(&by_row, (0, 0)), 30);
    }

    /// 即使误判水印，字幕主体行带内的首尾字也绝不被抹掉。
    #[test]
    fn suppress_edges_protects_subtitle_band() {
        // 20x4 全白原帧，背景灰统一 77；字幕带设为 [1,3)
        let mut src = RgbImage::from_pixel(20, 4, image::Rgb([255, 255, 255]));
        let bg = GrayImage::from_pixel(20, 4, Luma([77]));
        suppress_edges(&mut src, &bg, 2, (1, 3));
        // 带外行（y=0、y=3）边缘列被抹成背景灰
        assert_eq!(src.get_pixel(0, 0).0, [77, 77, 77]);
        assert_eq!(src.get_pixel(19, 3).0, [77, 77, 77]);
        // 带内行（y=1、y=2）边缘列保持原字（不被抹）
        assert_eq!(src.get_pixel(0, 1).0, [255, 255, 255]);
        assert_eq!(src.get_pixel(1, 2).0, [255, 255, 255]);
        assert_eq!(src.get_pixel(19, 2).0, [255, 255, 255]);
        // 中间列任何行都不动
        assert_eq!(src.get_pixel(10, 0).0, [255, 255, 255]);
    }

    /// 长视频背景采样必须覆盖全片 31 帧，不能只取前段。
    #[test]
    fn background_fps_covers_whole_video() {
        // 短视频：上限 2.0 生效
        assert_eq!(background_sample_fps(10.0), 2.0);
        // 恰好 31/2 = 15.5s 是上限临界点
        assert!((background_sample_fps(15.5) - 2.0).abs() < 1e-9);
        // 320.24s：31/320.24 ≈ 0.0968
        let f = background_sample_fps(320.24);
        assert!((f - 31.0 / 320.24).abs() < 1e-9);
        assert!((f * 320.24 - 31.0).abs() < 1e-6);
        // 1200s：31/1200 ≈ 0.02583，31 帧均匀铺满全片。
        let f2 = background_sample_fps(1200.0);
        assert!(f2 < 0.05, "长视频 fps 必须低于旧下限，f2={f2}");
        assert!((f2 * 1200.0 - 31.0).abs() < 1e-6);
        // 第 31 帧的时间应接近片尾而非中点
        let last_t = 30.0 / f2;
        assert!(last_t > 1100.0, "last_t={last_t}");
        // 反证：若下限为 0.05，第 31 帧只到 600s
        assert!(30.0 / 0.05 < 700.0);
        // 极端时长不返回 0
        assert!(background_sample_fps(1e9) > 0.0);
        assert_eq!(background_sample_fps(0.0), 2.0);
    }
}
