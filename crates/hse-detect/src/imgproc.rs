//! 纯 Rust 图像算法：Otsu、积分图自适应阈值、3x3 中值、CLAHE、轻锐化。
//!
//! ## v0.3.0 定位澄清（重要）
//! 主路径**不做二值化**：M1 落盘彩色原帧供 OCR，掩码仅用于检测判定与去重加权。
//! 此前的 `clean_text_image`（CLAHE→自适应二值化→中值→锐化）从未被任何
//! 主路径调用，且其第二步就把图二值化 —— 接入它只会继续丢失笔画灰度信息，
//! 故**删除该函数**，避免误导后续维护者以为"清理链没生效"是缺陷。
//!
//! 保留并新增的是**保灰度增强** `enhance_text_image`（CLAHE + 轻锐化，不二值化），
//! 作为可选增强供低对比度字幕场景使用；`otsu` / `adaptive_threshold` 保留为
//! 通用工具与单测基准（掩码生成用的是背景差分，不是它们）。

use image::GrayImage;

/// Otsu 全局阈值。输入为空返回 128。
pub fn otsu(gray: &GrayImage) -> u8 {
    let mut hist = [0u64; 256];
    for p in gray.pixels() { hist[p.0[0] as usize] += 1; }
    let total: u64 = hist.iter().sum();
    if total == 0 { return 128; }
    let mut sum = 0u64;
    for (i, &h) in hist.iter().enumerate() { sum += i as u64 * h; }
    let mut sum_b = 0u64;
    let mut w_b = 0u64;
    let mut best_t = 0usize;
    let mut best_var = -1f64;
    for (t, &h) in hist.iter().enumerate() {
        w_b += h;
        if w_b == 0 { continue; }
        let w_f = total - w_b;
        if w_f == 0 { break; }
        sum_b += t as u64 * h;
        let m_b = sum_b as f64 / w_b as f64;
        let m_f = (sum - sum_b) as f64 / w_f as f64;
        let var = w_b as f64 * w_f as f64 * (m_b - m_f) * (m_b - m_f);
        if var > best_var { best_var = var; best_t = t; }
    }
    best_t as u8
}

/// 积分图（(w+1)*(h+1)，u64 防溢出）。
fn integral(gray: &GrayImage) -> (Vec<u64>, usize) {
    let w = gray.width() as usize;
    let h = gray.height() as usize;
    let stride = w + 1;
    let mut it = vec![0u64; stride * (h + 1)];
    for y in 0..h {
        let mut row_sum = 0u64;
        for x in 0..w {
            row_sum += gray.get_pixel(x as u32, y as u32).0[0] as u64;
            it[(y + 1) * stride + (x + 1)] = it[y * stride + (x + 1)] + row_sum;
        }
    }
    (it, stride)
}

/// 自适应均值二值化：窗口 win（奇数），像素比局部均值**亮** offset 以上
/// （v > mean + offset）判为前景(255)，返回白字黑底掩码。
/// 注意：针对「亮字暗底」字幕，用 +offset 才能把均匀暗背景判为 0；
/// 若用 -offset，均匀背景因 v==mean>mean-offset 会被整片点亮（错误）。
pub fn adaptive_threshold(gray: &GrayImage, win: u32, offset: i32) -> GrayImage {
    let w = gray.width();
    let h = gray.height();
    let (it, stride) = integral(gray);
    let r = (win / 2) as i64;
    let mut out = GrayImage::new(w, h);
    for y in 0..h as i64 {
        for x in 0..w as i64 {
            let x0 = (x - r).max(0) as usize;
            let y0 = (y - r).max(0) as usize;
            let x1 = (x + r + 1).min(w as i64) as usize;
            let y1 = (y + r + 1).min(h as i64) as usize;
            let area = ((x1 - x0) * (y1 - y0)) as u64;
            // 先加后减：数学上等价于 I(y1,x1)-I(y0,x1)-I(y1,x0)+I(y0,x0)，
            // 但顺序减法会产生负中间值（左上块累积和 > 窗口和时），
            // u64 下溢在 debug 构建直接 panic。分组后两括号均 ≥ 真实和，安全。
            let sum = (it[y1 * stride + x1] + it[y0 * stride + x0])
                - (it[y0 * stride + x1] + it[y1 * stride + x0]);
            let mean = sum as f64 / area as f64;
            let v = gray.get_pixel(x as u32, y as u32).0[0] as f64;
            out.put_pixel(x as u32, y as u32, image::Luma([if v > mean + offset as f64 { 255 } else { 0 }]));
        }
    }
    out
}

/// 3x3 中值滤波（去孤立噪点，保笔画）。
pub fn median3(gray: &GrayImage) -> GrayImage {
    let w = gray.width();
    let h = gray.height();
    let mut out = GrayImage::new(w, h);
    let mut win = [0u8; 9];
    for y in 0..h {
        for x in 0..w {
            let mut n = 0;
            for dy in -1i32..=1 {
                for dx in -1i32..=1 {
                    let xx = (x as i32 + dx).clamp(0, w as i32 - 1) as u32;
                    let yy = (y as i32 + dy).clamp(0, h as i32 - 1) as u32;
                    win[n] = gray.get_pixel(xx, yy).0[0];
                    n += 1;
                }
            }
            win.sort_unstable();
            out.put_pixel(x, y, image::Luma([win[4]]));
        }
    }
    out
}

/// 简化 CLAHE：tiles×tiles 分块直方图均衡 + 双线性插值，clip_limit 限制对比度放大。
pub fn clahe(gray: &GrayImage, tiles: u32, clip_limit: f64) -> GrayImage {
    let w = gray.width();
    let h = gray.height();
    let tiles = tiles.max(1).min(w.max(1)).min(h.max(1));
    let tw = (w + tiles - 1) / tiles;
    let th = (h + tiles - 1) / tiles;
    // 每块 LUT
    let mut luts: Vec<[u8; 256]> = Vec::with_capacity((tiles * tiles) as usize);
    for ty in 0..tiles {
        for tx in 0..tiles {
            let mut hist = [0u64; 256];
            let x0 = tx * tw; let y0 = ty * th;
            let x1 = (x0 + tw).min(w); let y1 = (y0 + th).min(h);
            let mut count = 0u64;
            for y in y0..y1 {
                for x in x0..x1 {
                    hist[gray.get_pixel(x, y).0[0] as usize] += 1;
                    count += 1;
                }
            }
            let clip = ((clip_limit * count as f64 / 256.0).ceil() as u64).max(1);
            let mut excess = 0u64;
            for hv in hist.iter_mut() {
                if *hv > clip { excess += *hv - clip; *hv = clip; }
            }
            let bonus = excess / 256;
            for hv in hist.iter_mut() { *hv += bonus; }
            let mut lut = [0u8; 256];
            let mut cdf = 0u64;
            let total: u64 = hist.iter().sum();
            let scale = if total > 0 { 255.0 / total as f64 } else { 0.0 };
            for i in 0..256 {
                cdf += hist[i];
                lut[i] = (cdf as f64 * scale).round().min(255.0) as u8;
            }
            luts.push(lut);
        }
    }
    let mut out = GrayImage::new(w, h);
    for y in 0..h {
        for x in 0..w {
            let fx = (x as f64 / tw as f64 - 0.5).clamp(0.0, (tiles - 1) as f64);
            let fy = (y as f64 / th as f64 - 0.5).clamp(0.0, (tiles - 1) as f64);
            let x0 = fx.floor() as u32; let y0 = fy.floor() as u32;
            let x1 = (x0 + 1).min(tiles - 1); let y1 = (y0 + 1).min(tiles - 1);
            let ax = fx - x0 as f64; let ay = fy - y0 as f64;
            let v = gray.get_pixel(x, y).0[0] as usize;
            let idx = |tx: u32, ty: u32| luts[(ty * tiles + tx) as usize][v] as f64;
            let top = idx(x0, y0) * (1.0 - ax) + idx(x1, y0) * ax;
            let bot = idx(x0, y1) * (1.0 - ax) + idx(x1, y1) * ax;
            let val = (top * (1.0 - ay) + bot * ay).round().clamp(0.0, 255.0) as u8;
            out.put_pixel(x, y, image::Luma([val]));
        }
    }
    out
}

/// 轻锐化（unsharp，amount 0.3–0.6）：out = v + amount*(v - blur3)。
pub fn sharpen(gray: &GrayImage, amount: f64) -> GrayImage {
    let w = gray.width();
    let h = gray.height();
    let mut out = GrayImage::new(w, h);
    for y in 0..h {
        for x in 0..w {
            let mut sum = 0u32;
            let mut n = 0u32;
            for dy in -1i32..=1 {
                for dx in -1i32..=1 {
                    let xx = (x as i32 + dx).clamp(0, w as i32 - 1) as u32;
                    let yy = (y as i32 + dy).clamp(0, h as i32 - 1) as u32;
                    sum += gray.get_pixel(xx, yy).0[0] as u32;
                    n += 1;
                }
            }
            let v = gray.get_pixel(x, y).0[0] as f64;
            let blur = sum as f64 / n as f64;
            let val = (v + amount * (v - blur)).round().clamp(0.0, 255.0) as u8;
            out.put_pixel(x, y, image::Luma([val]));
        }
    }
    out
}

/// 保灰度文字增强（v0.3.0）：CLAHE 局部对比度拉伸 + 轻锐化，**不二值化**。
///
/// 与被删除的 `clean_text_image` 的关键区别：跳过自适应二值化，
/// 保留笔画灰度过渡与抗锯齿边缘 —— 这是 OCR 精度所依赖的信息。
/// 适用于低对比度/淡色字幕；对已经清晰的字幕收益有限，故默认不启用。
///
/// `clip_limit` 建议 1.5~3.0（越大对比越强但噪声放大），
/// `sharp_amount` 建议 0.2~0.5（越大越锐但易产生振铃）。
pub fn enhance_text_image(gray: &GrayImage, clip_limit: f64, sharp_amount: f64) -> GrayImage {
    let enhanced = clahe(gray, 8, clip_limit.clamp(1.0, 8.0));
    sharpen(&enhanced, sharp_amount.clamp(0.0, 1.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synth() -> GrayImage {
        let mut img = GrayImage::new(64, 64);
        for y in 0..64 {
            for x in 0..64 {
                let v = if (20..44).contains(&x) && (28..36).contains(&y) { 240 } else { 30 };
                img.put_pixel(x, y, image::Luma([v]));
            }
        }
        img
    }

    #[test]
    fn otsu_separates() {
        let t = otsu(&synth());
        assert!((30..240).contains(&t));
    }

    #[test]
    fn adaptive_keeps_text() {
        let bin = adaptive_threshold(&synth(), 15, 5);
        assert_eq!(bin.get_pixel(32, 32).0[0], 255);
        assert_eq!(bin.get_pixel(2, 2).0[0], 0);
    }

    #[test]
    fn median_removes_salt() {
        let mut img = GrayImage::new(8, 8);
        for p in img.pixels_mut() { *p = image::Luma([10]); }
        img.put_pixel(4, 4, image::Luma([255]));
        let m = median3(&img);
        assert_eq!(m.get_pixel(4, 4).0[0], 10);
    }

    #[test]
    fn clahe_bounds() {
        let out = clahe(&synth(), 4, 2.0);
        assert_eq!(out.dimensions(), (64, 64));
    }

    #[test]
    fn enhance_preserves_grayscale_not_binary() {
        // 渐变灰阶输入：增强后必须仍是多灰阶（不得被二值化）
        let mut img = GrayImage::new(64, 16);
        for y in 0..16 {
            for x in 0..64 {
                img.put_pixel(x, y, image::Luma([(x * 4) as u8]));
            }
        }
        let out = enhance_text_image(&img, 2.0, 0.4);
        assert_eq!(out.dimensions(), (64, 16));
        let mut distinct = std::collections::HashSet::new();
        for p in out.pixels() { distinct.insert(p.0[0]); }
        // 实测 13 个灰阶（输入 64 阶 → CLAHE 11 阶 → 锐化 13 阶）。
        // 断言取 >8 而非 ==13：CLAHE 分块直方图均衡本身会合并灰阶，
        // 具体阶数随 tiles/clip 实现细节浮动，这里只锁"未被二值化"这一语义。
        assert!(distinct.len() > 8, "增强不应二值化，实得 {} 个灰阶", distinct.len());
        // 二值化只会产生 ≤2 个灰阶，额外锁死上界语义
        assert!(distinct.len() > 2);
    }

    #[test]
    fn enhance_clamps_params() {
        let img = synth();
        // 越界参数应被 clamp 而非 panic
        let a = enhance_text_image(&img, 0.0, -1.0);
        let b = enhance_text_image(&img, 99.0, 99.0);
        assert_eq!(a.dimensions(), (64, 64));
        assert_eq!(b.dimensions(), (64, 64));
    }
}
