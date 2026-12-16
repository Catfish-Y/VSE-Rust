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
/// 水印启发：边缘列前景占全帧前景的比例下限（FR-M1-05 v1 沿用）。
const EDGE_FG_RATIO: f64 = 0.6;
/// N1 修复：边缘前景中位于「字幕主体行带之外」的比例下限。
/// 长句字幕铺满全宽时边缘前景几乎全部落在字幕行内，此条件不成立 → 不误判。
const EDGE_OUTSIDE_RATIO: f64 = 0.5;
/// 主体行带的最短区间需覆盖的前景比例（N1 修复，双指针滑窗）。
const BAND_COVERAGE: f64 = 0.8;

pub fn detect_native(
    video: &Path,
    meta: &VideoMeta,
    roi: Roi,
    cfg: &DetectionConfig,
    wd: &WorkDir,
    mut progress: impl FnMut(f64),
) -> Result<DetectionOutput> {
    // BUG-01/07：这里是所有解码路径的最后一道关口。上游（CLI resolve_roi /
    // GUI RoiArg::from）已对齐，但本函数是 pub API，仍需自守：
    // 先 clamp 到帧内，再色度对齐（只缩不涨，不会越界）。
    let roi = roi.clamp_to(meta.width, meta.height)
        .and_then(|r| r.align_chroma())
        .ok_or_else(|| HseError::ConfigInvalid("ROI 越界、面积为 0 或对齐后过小(<2px)".into()))?;
    let roi_tuple = (roi.x, roi.y, roi.width, roi.height);
    let mut warnings = Vec::new();

    // ---- Pass 1: 背景建模（均匀采样 BG_SAMPLES 帧，逐像素中值） ----
    // BUG-06 修复：去掉下限 clamp。旧实现 `.clamp(0.05, 2.0)` 在
    // duration > BG_SAMPLES/0.05 = 620s 时把 bg_fps 钉在 0.05，
    // 于是 fps 滤镜只输出 duration*0.05 帧；若该值 < 31，背景模型
    // 就只由视频**前段**的样本构成（如 1200s 视频只取到前 620s），
    // 后段场景的背景差分全部失真 → 误判有无字幕。
    // 现在只保留上限（防长视频采样过密），下限由采样数自然决定：
    // bg_fps = 31/duration 恰好让全片均匀产出 31 帧。
    //
    // 触发条件（精确）：旧值 max(31/duration, 0.05)，样本上限 31 帧。
    //   · duration ≤ 620s：旧值 = 31/duration，31 帧铺满全片，无缺陷；
    //   · duration > 620s：旧值钉在 0.05（20s 一帧），第 31 帧只到
    //     30×20 = 600s。即 **任何超过 620s 的视频，背景模型都只由前
    //     600s 构成**，后段场景（换背景/换镜头）差分全部失真。
    //     例：1200s 视频后 600s 完全无背景样本；3600s 视频只覆盖 1/6。
    let bg_fps = background_sample_fps(meta.duration);
    let mut bg_reader = FrameReader::spawn(FrameReaderSpec {
        video, sample_fps: bg_fps, out_width: 0, roi: Some(roi_tuple),
        start_t: 0.0, duration_limit: None,
        expected_duration: Some(meta.duration), // N5：帧数自洽告警基准，不下发 -t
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
        expected_duration: Some(meta.duration), // N5：帧数自洽告警基准，不下发 -t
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
    // N1/N2：逐行统计前景与边缘前景，用于分辨「长句铺满全宽」与「角标台标」
    let mut row_hist = vec![0usize; rh as usize];
    let mut edge_by_row = vec![0usize; rh as usize];
    while let Some(f) = reader.next_rgb_frame_recycle(prev_img.take())? {
        // 彩色原帧 → 灰度视图（BT.601 limited，与 ffmpeg format=gray ±1 级一致）
        hse_video::rgb_to_gray_into(&f.img, &mut gray_view);

        let mut fg_count = 0usize;
        let mut edge_fg = 0usize;
        row_hist.fill(0);
        edge_by_row.fill(0);
        // 切片遍历（免逐像素 get/put_pixel 边界检查），行主序与图像一致
        let mask_raw = mask.as_mut();
        let ew = edge_w as usize;
        for (y, (row, brow)) in gray_view.as_raw().chunks(rw as usize).zip(bg_raw.chunks(rw as usize)).enumerate() {
            let mrow = &mut mask_raw[y * rw as usize..(y + 1) * rw as usize];
            let (mut row_fg, mut row_edge) = (0usize, 0usize);
            for (x, (&v, &b)) in row.iter().zip(brow.iter()).enumerate() {
                if v.abs_diff(b) > DIFF_THRESH {
                    fg_count += 1;
                    row_fg += 1;
                    mrow[x] = 255;
                    if x < ew || x >= (rw as usize - ew) {
                        edge_fg += 1;
                        row_edge += 1;
                    }
                } else {
                    mrow[x] = 0; // 缓冲复用：必须显式清零，否则残留上一帧前景
                }
            }
            row_hist[y] = row_fg;
            edge_by_row[y] = row_edge;
        }
        let has_sub = fg_count >= min_fg && fg_count <= max_fg;
        // N1 修复：定位字幕主体行带，只有带外的边缘前景占多数才判水印。
        let band = subtitle_row_band(&row_hist, BAND_COVERAGE);
        let edge_outside = edge_outside_band(&edge_by_row, band);
        let watermark = has_sub && is_watermark_overlap(fg_count, edge_fg, edge_outside);
        let fg_ratio = if total_px > 0 { fg_count as f64 / total_px as f64 } else { 0.0 };
        let mut image_name = None;
        if has_sub {
            if watermark {
                // N2 修复：只清**带外行**的边缘列；字幕带内首尾字完整保留，
                // 让 M2 去重与 OCR 关注区既不含台标、也不丢文字。
                for (y, row) in mask.as_mut().chunks_mut(rw as usize).enumerate() {
                    if y >= band.0 && y < band.1 { continue; }
                    for v in &mut row[..ew] { *v = 0; }
                    for v in &mut row[(rw as usize - ew)..] { *v = 0; }
                }
                watermark_frames += 1;
            }
            let cleaned = imgproc::median3(&mask);
            let name = format!("frame_{:06}.png", f.frame_index);

            // ① 彩色原帧：M2 去重（前景加权）与 M4 OCR 的保真输入。
            //    水印帧把边缘列填为背景色，避免台标文字进入 OCR。
            let mut source = f.img.clone();
            if watermark {
                suppress_edges(&mut source, &background, edge_w, band);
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

/// N1 修复：求「字幕主体行带」——覆盖 ≥ coverage 比例前景的**最短连续行区间**
/// `[y0, y1)`（半开）。row_hist 非负，用双指针滑窗 O(h)。
/// 全零输入返回全区间（无字幕带可保护，边缘抑制按全帧处理）。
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

/// N1 修复：边缘列前景中落在主体行带**之外**的数量（角标/台标的典型位置）。
fn edge_outside_band(edge_by_row: &[usize], band: (usize, usize)) -> usize {
    edge_by_row.iter().enumerate()
        .filter(|(y, _)| *y < band.0 || *y >= band.1)
        .map(|(_, &v)| v)
        .sum()
}

/// N1/N2 修复：水印判定必须同时满足「边缘前景占比高」与「多数边缘前景
/// 落在字幕带之外」。旧实现只看前者，长句字幕铺满全宽时会被误判为水印，
/// 随后 suppress_edges 把首尾字抹成背景灰（个别长句缺头尾字）。
fn is_watermark_overlap(fg_count: usize, edge_fg: usize, edge_outside: usize) -> bool {
    if fg_count == 0 || edge_fg == 0 { return false; }
    (edge_fg as f64 / fg_count as f64) > EDGE_FG_RATIO
        && (edge_outside as f64 / edge_fg as f64) > EDGE_OUTSIDE_RATIO
}

/// 水印抑制：把原帧左右边缘列替换为**时域背景中值**对应的灰度色。
/// 背景模型是灰度，故填充为中性灰 (g,g,g)——台标/水印被抹平为平坦背景，
/// 既不会被 det 检出文字框，也不引入高对比假边界（相比填白/填黑更安全）。
///
/// N2 修复：`protect` 是字幕主体行带 `[y0,y1)`，**带内行的边缘像素一律不动**，
/// 只清理带外（角标区）行。即使启发式误判，也不会抹掉字幕首尾字。
/// 传 `(0,0)` 表示不保护任何行（等价于旧的整列清理行为）。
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

/// 背景建模采样帧率（BUG-06）。
///
/// 目标：全片均匀取 BG_SAMPLES 帧 → `fps = BG_SAMPLES / duration`。
/// 只保留**上限** 2.0（短视频防采样过密），**不设下限**：
/// 旧实现 `.clamp(0.05, 2.0)` 在 duration > 620s 时把 fps 钉死 0.05，
/// 全片只能产出 duration×0.05 帧；不足 31 帧时背景模型仅由前段样本构成，
/// 后段场景差分失真。1e-6 只是防 duration 异常大时 fps 落到 0。
fn background_sample_fps(duration: f64) -> f64 {
    if duration <= 0.0 { return 2.0; }
    (BG_SAMPLES as f64 / duration).min(2.0).max(1e-6)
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

    /// N1 回归：主体行带是最短连续区间，覆盖 ≥80% 前景。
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

    /// N1 回归：长句字幕铺满全宽（边缘前景占比高但都在字幕行内）
    /// 不能再被判为水印；台标落在角落（带外）仍应判出。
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

    /// N1 回归辅助：带外计数必须排除保护带内的行。
    #[test]
    fn edge_outside_band_excludes_protected_rows() {
        let by_row = [10usize, 0, 0, 0, 20];
        assert_eq!(edge_outside_band(&by_row, (1, 4)), 30);
        assert_eq!(edge_outside_band(&by_row, (0, 5)), 0);
        assert_eq!(edge_outside_band(&by_row, (0, 0)), 30);
    }

    /// N2 回归：即使误判水印，字幕主体行带内的首尾字也绝不被抹掉。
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

    /// BUG-06 回归：长视频（>620s）的背景采样必须覆盖全片 31 帧，
    /// 不能被 0.05 的下限钉住导致只取前段。
    #[test]
    fn background_fps_covers_whole_video() {
        // 短视频：上限 2.0 生效
        assert_eq!(background_sample_fps(10.0), 2.0);
        // 恰好 31/2 = 15.5s 是上限临界点
        assert!((background_sample_fps(15.5) - 2.0).abs() < 1e-9);
        // 事故任务时长 320.24s：31/320.24 ≈ 0.0968（旧实现同值，未触发）
        let f = background_sample_fps(320.24);
        assert!((f - 31.0 / 320.24).abs() < 1e-9);
        assert!((f * 320.24 - 31.0).abs() < 1e-6);
        // 1200s 长视频：旧实现 clamp 到 0.05 → fps 滤镜按 20s 间隔取帧，
        // 虽然总帧数 60 ≥ 31，但样本上限 31 帧 → 只覆盖前 600s（半片）。
        // 新实现 31/1200 ≈ 0.02583，31 帧均匀铺满 1200s。
        let f2 = background_sample_fps(1200.0);
        assert!(f2 < 0.05, "长视频 fps 必须低于旧下限，f2={f2}");
        assert!((f2 * 1200.0 - 31.0).abs() < 1e-6);
        // 第 31 帧的时间应接近片尾而非中点
        let last_t = 30.0 / f2;
        assert!(last_t > 1100.0, "last_t={last_t}");
        // 旧实现下第 31 帧只到 600s
        assert!(30.0 / 0.05 < 700.0);
        // 极端时长不返回 0
        assert!(background_sample_fps(1e9) > 0.0);
        assert_eq!(background_sample_fps(0.0), 2.0);
    }
}
