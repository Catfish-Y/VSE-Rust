//! 字幕带定位（FR-M0-04，设计文档 §5.1）：逐行差分。
//! 判据：字幕 = 位置固定 + 内容高频变化。禁用 edgeDensity/strongContrast。

use hse_core::config::Roi;
use image::GrayImage;

#[derive(Debug, Clone)]
pub struct RoiCandidate {
    pub roi: Roi,
    /// 稳定性得分：区间内平均行变化量 × 高度权重
    pub score: f64,
}

/// 从灰度探测帧序列定位候选字幕带。
/// frames 须已缩放到同尺寸（probe_frame_width）。返回按 score 降序的候选。
/// min_height 以探测帧像素计；调用方需换算回原始分辨率。
pub fn probe_band(frames: &[GrayImage], min_height: u32) -> Vec<RoiCandidate> {
    if frames.len() < 2 { return Vec::new(); }
    let w = frames[0].width();
    let h = frames[0].height();
    if frames.iter().any(|f| f.width() != w || f.height() != h) {
        tracing::warn!("探测帧尺寸不一致，跳过定位");
        return Vec::new();
    }

    // 逐行平均变化量（相邻帧同行像素差绝对值的行均值，累加后归一）
    let mut row_diff = vec![0f64; h as usize];
    for pair in frames.windows(2) {
        let (a, b) = (&pair[0], &pair[1]);
        for y in 0..h {
            let mut sum = 0u64;
            for x in 0..w {
                let av = a.get_pixel(x, y).0[0] as i32;
                let bv = b.get_pixel(x, y).0[0] as i32;
                sum += (av - bv).unsigned_abs() as u64;
            }
            row_diff[y as usize] += sum as f64 / w as f64;
        }
    }
    let n_pairs = (frames.len() - 1) as f64;
    for v in row_diff.iter_mut() { *v /= n_pairs; }

    // 75 分位阈值；p75=0 时退化为「任何变化即候选」，由 min_height 过滤噪声
    let mut sorted = row_diff.clone();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let p75 = percentile(&sorted, 75.0);

    // 连续高于阈值的行区间，最小高度过滤
    let mut candidates = Vec::new();
    let mut seg_start: Option<u32> = None;
    for y in 0..=h {
        let above = y < h && row_diff[y as usize] > p75;
        if above && seg_start.is_none() {
            seg_start = Some(y);
        } else if !above {
            if let Some(s) = seg_start.take() {
                let height = y - s;
                if height >= min_height {
                    let avg: f64 = row_diff[s as usize..y as usize].iter().sum::<f64>() / height as f64;
                    // 位置稳定性：区间越靠近画面下部越可能是字幕（先验加权，弱）
                    let pos_weight = 0.5 + 0.5 * (s as f64 + height as f64 / 2.0) / h as f64;
                    candidates.push(RoiCandidate {
                        roi: Roi { x: 0, y: s, width: w, height },
                        score: avg * pos_weight * (height as f64).ln().max(1.0),
                    });
                }
            }
        }
    }
    candidates.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal));
    candidates
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() { return 0.0; }
    let idx = ((sorted.len() - 1) as f64 * p / 100.0).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Luma;

    /// 构造 4 帧：底部固定行区间内容高频变化，其余区域静止。
    fn frames_with_band() -> Vec<GrayImage> {
        (0..4).map(|i| {
            let mut img = GrayImage::new(96, 64);
            for y in 0..64 {
                for x in 0..96 {
                    let v = if (44..60).contains(&y) {
                        // 字幕带：帧间交替图案
                        if (x / 4 + i) % 2 == 0 { 230 } else { 20 }
                    } else {
                        90 // 静止背景
                    };
                    img.put_pixel(x, y, Luma([v]));
                }
            }
            img
        }).collect()
    }

    #[test]
    fn finds_band() {
        let frames = frames_with_band();
        let c = probe_band(&frames, 8);
        assert!(!c.is_empty());
        let best = &c[0].roi;
        assert!(best.y <= 44 && best.bottom() >= 60, "best={best:?}");
    }

    #[test]
    fn static_frames_no_candidates() {
        let img = GrayImage::from_pixel(96, 64, Luma([90]));
        let frames = vec![img.clone(), img.clone(), img];
        assert!(probe_band(&frames, 8).is_empty());
    }

    #[test]
    fn too_few_frames() {
        let img = GrayImage::from_pixel(96, 64, Luma([90]));
        assert!(probe_band(&[img], 8).is_empty());
    }
}
