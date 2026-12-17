//! M2 条带构建：去重 → 分句 → 排版 → strips.json（FR-M2-01~04）。
//! 输入为彩色原帧 ROI + 前景掩码：去重按前景加权 pHash/SSIM；
//! 主路径支持流式构建（内存模式不落盘）与磁盘构建（调试模式/旧接口）。

use std::collections::HashMap;
use std::path::Path;

use hse_core::config::StripConfig;
use hse_core::contract::{FrameRecord, StripEntry, StripSet};
use hse_core::error::{HseError, Result};
use hse_core::workdir::WorkDir;
use image::{GrayImage, RgbImage};

use crate::dedup;

/// 短闪判定阈值（秒）：短于该值的句子在 adaptive 模式下逐帧识别。
const SHORT_FLASH_S: f64 = 0.5;
/// 单句最多保留的逐帧图像数（dense 模式内存上限）。
const MAX_SPLIT_FRAMES: usize = 64;

pub struct StripBuildStats {
    pub input_frames: usize,
    pub kept_frames: usize,
    pub sentences: usize,
}

/// 句内保留的代表帧（时间戳 + 彩色原帧）。
struct Sentence {
    start_t: f64,
    end_t: f64,
    frames: Vec<(f64, RgbImage)>,
    watermark: bool,
}

/// 去重用的帧视图：灰度原帧 + 前景掩码（同尺寸）。
struct DedupView {
    gray: GrayImage,
    mask: GrayImage,
}

/// 流式条带构建器：M1 每产出一帧有字幕的彩色原帧就 `push` 一帧，
/// 句结束时在 `finish` 统一排版、落盘 strips.json 并返回内存条带图。
pub struct StripBuilder<'a> {
    cfg: &'a StripConfig,
    density: &'a str,
    sample_interval: f64,
    sentences: Vec<Sentence>,
    cur: Option<Sentence>,
    last_kept: Option<DedupView>,
    last_kept_hash: u64,
    last_kept_t: f64,
    kept_count: usize,
    input_frames: usize,
}

impl<'a> StripBuilder<'a> {
    pub fn new(cfg: &'a StripConfig, sample_interval: f64, density: &'a str) -> Self {
        let density = match density {
            "adaptive" | "dense" => density,
            _ => "default",
        };
        Self {
            cfg,
            density,
            sample_interval: sample_interval.max(1e-6),
            sentences: Vec::new(),
            cur: None,
            last_kept: None,
            last_kept_hash: 0,
            last_kept_t: 0.0,
            kept_count: 0,
            input_frames: 0,
        }
    }

    /// 输入一帧字幕帧（彩色原帧 + 前景掩码）。非字幕帧直接忽略。
    pub fn push(&mut self, rec: &FrameRecord, rgb: RgbImage, mask: GrayImage) -> Result<()> {
        if !rec.has_subtitle {
            return Ok(());
        }
        self.input_frames += 1;
        let rgb = downscale_rgb(rgb, self.cfg.max_ocr_image_width);
        let gray = hse_video::rgb_to_gray(&rgb);
        let mask = if mask.dimensions() == rgb.dimensions() {
            mask
        } else {
            align_mask(&mask, rgb.width(), rgb.height())
        };

        let gap_break = self.last_kept.is_some()
            && (rec.t - self.last_kept_t) > self.sample_interval * 2.0;
        let cur_hash = dedup::phash_masked(&gray, &mask);
        let same = !gap_break
            && self
                .last_kept
                .as_ref()
                .map(|prev| {
                    dedup::is_same_subtitle_masked(
                        self.last_kept_hash, cur_hash, &prev.gray, &gray, &prev.mask, &mask,
                        self.cfg.phash_threshold, self.cfg.ssim_threshold,
                    )
                })
                .unwrap_or(false);

        if same {
            if let Some(s) = self.cur.as_mut() {
                s.end_t = rec.t;
                let dur = s.end_t - s.start_t + self.sample_interval;
                match self.density {
                    "dense" => {
                        if s.frames.len() < MAX_SPLIT_FRAMES {
                            s.frames.push((rec.t, rgb));
                        }
                    }
                    "adaptive" => {
                        if dur >= SHORT_FLASH_S {
                            s.frames.truncate(1);
                        } else if s.frames.len() < MAX_SPLIT_FRAMES {
                            s.frames.push((rec.t, rgb));
                        }
                    }
                    _ => {
                        if (s.frames.len() as u32) < self.cfg.max_frames_per_strip.max(1) {
                            s.frames.push((rec.t, rgb));
                        }
                    }
                }
            }
        } else {
            if let Some(s) = self.cur.take() {
                self.sentences.push(s);
            }
            self.cur = Some(Sentence {
                start_t: rec.t,
                end_t: rec.t,
                frames: vec![(rec.t, rgb)],
                watermark: rec.watermark_overlap,
            });
            self.last_kept = Some(DedupView { gray, mask });
            self.last_kept_hash = cur_hash;
            self.kept_count += 1;
        }
        self.last_kept_t = rec.t;
        Ok(())
    }

    /// 完成构建：排版条带、保存 strips.json；`save_pngs` 为 true 时同时保存条带 PNG。
    pub fn finish(
        mut self,
        wd: &WorkDir,
        save_pngs: bool,
    ) -> Result<(StripSet, HashMap<String, RgbImage>, StripBuildStats)> {
        if let Some(s) = self.cur.take() {
            self.sentences.push(s);
        }
        let mut strips = Vec::new();
        let mut images: HashMap<String, RgbImage> = HashMap::new();
        let total_sentences = self.sentences.len();

        for (idx, s) in self.sentences.into_iter().enumerate() {
            let seq = idx + 1;
            let sentence_id = format!("s{seq:04}");
            let duration = s.end_t - s.start_t + self.sample_interval;
            let short_flash = duration < SHORT_FLASH_S;
            let split = self.density == "dense"
                || (self.density == "adaptive" && short_flash && s.frames.len() > 1);

            if split {
                for (k, (ft, img)) in s.frames.iter().enumerate() {
                    let sid = format!("{sentence_id}.{k:02}");
                    let (canvas, rows, cols) =
                        compose_grid(std::slice::from_ref(img), self.cfg.cells_per_row);
                    let name = format!("strip_{seq:04}_{k:02}.png");
                    if save_pngs {
                        canvas.save(wd.strips().join(&name))
                            .map_err(|e| HseError::Image(format!("条带保存失败: {e}")))?;
                    }
                    images.insert(sid.clone(), canvas);
                    strips.push(StripEntry {
                        strip_id: sid,
                        image: if save_pngs { format!("strips/{name}") } else { format!("mem://{name}") },
                        t: round3(*ft),
                        end_t: round3(*ft + self.sample_interval),
                        frame_count: 1,
                        rows,
                        cols,
                        watermark_overlap: s.watermark,
                        short_flash,
                        confidence_hint: None,
                        group: Some(sentence_id.clone()),
                    });
                }
            } else {
                let frame_count = s.frames.len() as u32;
                let imgs: Vec<RgbImage> = s.frames.into_iter().map(|(_, i)| i).collect();
                let (canvas, rows, cols) = compose_grid(&imgs, self.cfg.cells_per_row);
                let name = format!("strip_{seq:04}.png");
                if save_pngs {
                    canvas.save(wd.strips().join(&name))
                        .map_err(|e| HseError::Image(format!("条带保存失败: {e}")))?;
                }
                images.insert(sentence_id.clone(), canvas);
                strips.push(StripEntry {
                    strip_id: sentence_id.clone(),
                    image: if save_pngs { format!("strips/{name}") } else { format!("mem://{name}") },
                    t: round3(s.start_t),
                    end_t: round3(s.end_t + self.sample_interval),
                    frame_count,
                    rows,
                    cols,
                    watermark_overlap: s.watermark,
                    short_flash,
                    confidence_hint: None,
                    group: None,
                });
            }
        }

        let set = StripSet { strips };
        wd.save_json(&wd.strips_json(), &set)?;
        let stats = StripBuildStats {
            input_frames: self.input_frames,
            kept_frames: self.kept_count,
            sentences: total_sentences,
        };
        tracing::info!(input = stats.input_frames, kept = stats.kept_frames, sentences = stats.sentences, "M2 条带构建完成");
        Ok((set, images, stats))
    }
}

/// M2 主入口（磁盘输入，默认密度）：读彩色原帧与同名掩码。
pub fn build_strips(
    frames: &[FrameRecord],
    source_dir: &Path,
    mask_dir: &Path,
    cfg: &StripConfig,
    wd: &WorkDir,
    progress: impl FnMut(f64),
) -> Result<(StripSet, StripBuildStats)> {
    build_strips_with_density(frames, source_dir, mask_dir, cfg, "default", wd, progress)
}

/// 同 build_strips，可指定识别密度模式（磁盘输入路径，用于调试模式续跑）。
pub fn build_strips_with_density(
    frames: &[FrameRecord],
    source_dir: &Path,
    mask_dir: &Path,
    cfg: &StripConfig,
    density: &str,
    wd: &WorkDir,
    mut progress: impl FnMut(f64),
) -> Result<(StripSet, StripBuildStats)> {
    let sample_interval = measured_sample_interval(frames).unwrap_or(1.0 / cfg.fps);
    let mut builder = StripBuilder::new(cfg, sample_interval, density);
    let sub_frames: Vec<&FrameRecord> = frames
        .iter()
        .filter(|f| f.has_subtitle && f.image.is_some())
        .collect();
    let total = sub_frames.len().max(1);
    let mut mask_missing = 0usize;

    for (i, fr) in sub_frames.iter().enumerate() {
        let name = fr.image.as_ref().unwrap();
        let path = source_dir.join(name);
        let rgb = image::open(&path)
            .map_err(|e| HseError::Image(format!("原帧读取失败 {}: {e}", path.display())))?
            .to_rgb8();
        let mask_path = mask_dir.join(name);
        let mask = match image::open(&mask_path) {
            Ok(m) => m.to_luma8(),
            Err(_) => {
                mask_missing += 1;
                GrayImage::from_pixel(rgb.width(), rgb.height(), image::Luma([255]))
            }
        };
        builder.push(fr, rgb, mask)?;
        if i % 20 == 0 {
            progress(i as f64 / total as f64);
        }
    }
    if mask_missing > 0 {
        tracing::warn!(count = mask_missing, "前景掩码缺失，已退化为全图去重（建议重跑 M1）");
    }
    let (set, _imgs, stats) = builder.finish(wd, true)?;
    progress(1.0);
    Ok((set, stats))
}

fn round3(v: f64) -> f64 { (v * 1000.0).round() / 1000.0 }

/// 从 M1 帧记录实测采样间隔：取全部相邻帧（不只字幕帧）正间隔的中位数，
/// 避免字幕间空白把间隔高估，对个别丢帧/抖动稳健。
/// 帧数不足或间隔非正返回 None，由调用方回退配置值。
pub fn measured_sample_interval(frames: &[FrameRecord]) -> Option<f64> {
    if frames.len() < 2 { return None; }
    let mut gaps: Vec<f64> = frames.windows(2)
        .map(|w| w[1].t - w[0].t)
        .filter(|d| *d > 1e-6)
        .collect();
    if gaps.is_empty() { return None; }
    gaps.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let mid = gaps[gaps.len() / 2];
    if mid > 1e-6 { Some(mid) } else { None }
}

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
/// 画布底色中性灰 128：与自然画面亮度接近，避免白底在格边制造假边界。
/// 小帧不足部分保持底色，不延展边缘像素（否则竖条纹会被 VLM 误当笔画）。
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
        // 左上对齐拷贝真实内容；右侧/下侧留底色，不延展边缘像素。
        for y in 0..f.height() {
            for x in 0..f.width() {
                canvas.put_pixel(ox + x, oy + y, *f.get_pixel(x, y));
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

    /// 不同尺寸帧混排时，不足部分为中性灰而非复制边缘像素形成的竖条纹。
    #[test]
    fn grid_undersized_frame_padded_with_gray() {
        let big = RgbImage::from_pixel(60, 20, image::Rgb([10, 20, 30]));
        let small = RgbImage::from_pixel(40, 12, image::Rgb([200, 100, 50]));
        let (canvas, _, cols) = compose_grid(&[big, small], 6);
        assert_eq!(cols, 2);
        // 第二格起点 ox = 4 + 1*(60+4) = 68，oy = 4
        let (ox, oy) = (68u32, 4u32);
        // 真实内容逐像素保留
        assert_eq!(canvas.get_pixel(ox, oy).0, [200, 100, 50]);
        assert_eq!(canvas.get_pixel(ox + 39, oy + 11).0, [200, 100, 50]);
        // 右侧 padding（x≥40）为中性灰，不再是最后一列的复制条纹
        assert_eq!(canvas.get_pixel(ox + 45, oy + 10).0, [128, 128, 128]);
        assert_eq!(canvas.get_pixel(ox + 59, oy + 5).0, [128, 128, 128]);
        // 下侧 padding（y≥12）同样为中性灰
        assert_eq!(canvas.get_pixel(ox + 20, oy + 15).0, [128, 128, 128]);
        // 第一格满尺寸，不留 padding
        assert_eq!(canvas.get_pixel(4 + 59, 4 + 19).0, [10, 20, 30]);
        // 分隔区仍是中性灰
        assert_eq!(canvas.get_pixel(0, 0).0, [128, 128, 128]);
    }

    /// 采样间隔取自 frames 实测（3fps → 0.333s），不受 strip.fps 影响。
    #[test]
    fn sample_interval_from_frames_not_cfg() {
        let mk = |i: u64, t: f64| FrameRecord {
            frame_index: i, t, has_subtitle: true, watermark_overlap: false,
            image: Some(format!("frame_{i:06}.png")), fg_ratio: 0.05,
        };
        // 3fps 抽帧，中间有字幕空白（第 3、4 帧缺失）
        let frames: Vec<FrameRecord> = [0u64, 1, 2, 5, 6, 7, 8]
            .iter().map(|&i| mk(i, i as f64 / 3.0)).collect();
        let si = measured_sample_interval(&frames).unwrap();
        assert!((si - 1.0 / 3.0).abs() < 1e-9, "si={si}");
        // 断句阈值 = 2×0.333 = 0.667s
        assert!((si * 2.0 - 2.0 / 3.0).abs() < 1e-9);
        assert!(si * 2.0 < 1.0);
        // 帧数不足 → None（调用方回退 cfg.fps）
        assert!(measured_sample_interval(&[]).is_none());
        assert!(measured_sample_interval(&[mk(0, 0.0)]).is_none());
        // 时间戳全相同（异常）→ None
        assert!(measured_sample_interval(&[mk(0, 1.0), mk(1, 1.0)]).is_none());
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

    /// adaptive：短句保留多帧并逐帧拆条带（同一 group）；默认模式只留 1 帧。
    #[test]
    fn adaptive_splits_short_sentences() {
        let dir = std::env::temp_dir().join(format!("hse_strip_mode_{}", std::process::id()));
        let wd = WorkDir::create(&dir).unwrap();
        let cfg = StripConfig { max_frames_per_strip: 1, ..Default::default() };
        let mkrec = |i: u64, t: f64| FrameRecord {
            frame_index: i, t, has_subtitle: true, watermark_overlap: false,
            image: None, fg_ratio: 0.05,
        };
        let img = || RgbImage::from_pixel(40, 20, image::Rgb([200, 200, 200]));
        let mask = || GrayImage::from_pixel(40, 20, image::Luma([255]));

        let mut b = StripBuilder::new(&cfg, 0.2, "adaptive");
        b.push(&mkrec(0, 0.0), img(), mask()).unwrap();
        b.push(&mkrec(1, 0.2), img(), mask()).unwrap();
        let (set, imgs, stats) = b.finish(&wd, false).unwrap();
        assert_eq!(stats.sentences, 1);
        assert_eq!(set.strips.len(), 2);
        assert_eq!(set.strips[0].group.as_deref(), Some("s0001"));
        assert_eq!(set.strips[1].group.as_deref(), Some("s0001"));
        assert!(imgs.contains_key("s0001.00"));
        assert!(imgs.contains_key("s0001.01"));

        let mut b2 = StripBuilder::new(&cfg, 0.2, "default");
        b2.push(&mkrec(0, 0.0), img(), mask()).unwrap();
        b2.push(&mkrec(1, 0.2), img(), mask()).unwrap();
        let (set2, _, _) = b2.finish(&wd, false).unwrap();
        assert_eq!(set2.strips.len(), 1);
        assert!(set2.strips[0].group.is_none());
        std::fs::remove_dir_all(&dir).ok();
    }
}
