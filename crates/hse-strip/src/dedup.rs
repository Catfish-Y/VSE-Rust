//! pHash（DCT 64bit）与简化 SSIM（全局统计版），FR-M2-01 / 设计文档 §5.2。

use image::GrayImage;

/// 缩放到 32x32（最近邻，确定性），用于 DCT。
fn resize32(gray: &GrayImage) -> [[f64; 32]; 32] {
    let w = gray.width() as f64;
    let h = gray.height() as f64;
    let mut out = [[0f64; 32]; 32];
    for (y, row) in out.iter_mut().enumerate() {
        let sy = ((y as f64 + 0.5) * h / 32.0).floor().min(h - 1.0) as u32;
        for (x, v) in row.iter_mut().enumerate() {
            let sx = ((x as f64 + 0.5) * w / 32.0).floor().min(w - 1.0) as u32;
            *v = gray.get_pixel(sx, sy).0[0] as f64;
        }
    }
    out
}

/// DCT-II 低频 8x8（不含 DC）中位数哈希 → 64bit。
pub fn phash(gray: &GrayImage) -> u64 {
    let px = resize32(gray);
    // 预计算 cos 表
    let mut cos = [[0f64; 32]; 8];
    for u in 0..8 {
        for x in 0..32 {
            cos[u][x] = ((2 * x + 1) as f64 * u as f64 * std::f64::consts::PI / 64.0).cos();
        }
    }
    let mut dct = [[0f64; 8]; 8];
    for u in 0..8 {
        for v in 0..8 {
            let mut sum = 0f64;
            for y in 0..32 {
                for x in 0..32 {
                    sum += px[y][x] * cos[u][x] * cos[v][y];
                }
            }
            dct[u][v] = sum;
        }
    }
    // 排除 DC (0,0)，取中位数
    let mut vals: Vec<f64> = Vec::with_capacity(63);
    for u in 0..8 {
        for v in 0..8 {
            if u == 0 && v == 0 { continue; }
            vals.push(dct[u][v]);
        }
    }
    vals.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let median = vals[vals.len() / 2];
    let mut hash = 0u64;
    let mut bit = 0;
    for u in 0..8 {
        for v in 0..8 {
            if u == 0 && v == 0 { continue; }
            if dct[u][v] > median { hash |= 1 << bit; }
            bit += 1;
        }
    }
    hash
}

pub fn hamming(a: u64, b: u64) -> u32 { (a ^ b).count_ones() }

/// 全局统计 SSIM（非窗口版，对二值字幕图足够区分；阈值语义与文档一致）。
/// 尺寸不一致时先最近邻对齐到较小尺寸。
pub fn ssim(a: &GrayImage, b: &GrayImage) -> f64 {
    let (w, h) = (a.width().min(b.width()), a.height().min(b.height()));
    if w == 0 || h == 0 { return 0.0; }
    let n = (w as f64) * (h as f64);
    let mut sa = 0f64; let mut sb = 0f64;
    let mut saa = 0f64; let mut sbb = 0f64; let mut sab = 0f64;
    for y in 0..h {
        for x in 0..w {
            let va = a.get_pixel(x, y).0[0] as f64;
            let vb = b.get_pixel(x, y).0[0] as f64;
            sa += va; sb += vb;
            saa += va * va; sbb += vb * vb; sab += va * vb;
        }
    }
    let ma = sa / n; let mb = sb / n;
    let va = (saa / n - ma * ma).max(0.0);
    let vb = (sbb / n - mb * mb).max(0.0);
    let cov = sab / n - ma * mb;
    let c1 = (0.01 * 255.0_f64).powi(2);
    let c2 = (0.03 * 255.0_f64).powi(2);
    ((2.0 * ma * mb + c1) * (2.0 * cov + c2)) / ((ma * ma + mb * mb + c1) * (va + vb + c2))
}

/// 同一句判定（§5.2）：汉明距离 ≤ 阈值 或 SSIM ≥ 阈值。
pub fn is_same_subtitle(prev: &GrayImage, cur: &GrayImage, phash_threshold: u32, ssim_threshold: f64) -> bool {
    is_same_subtitle_hashed(phash(prev), phash(cur), prev, cur, phash_threshold, ssim_threshold)
}

/// 同 is_same_subtitle，但接受已缓存的哈希：句内 prev 不变，
/// 调用方缓存 prev_hash 可省去每帧一次 32×32 DCT（约 65k 次乘法）。
pub fn is_same_subtitle_hashed(
    prev_hash: u64,
    cur_hash: u64,
    prev: &GrayImage,
    cur: &GrayImage,
    phash_threshold: u32,
    ssim_threshold: f64,
) -> bool {
    hamming(prev_hash, cur_hash) <= phash_threshold || ssim(prev, cur) >= ssim_threshold
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Luma;

    fn pattern(shift: u32) -> GrayImage {
        let mut img = GrayImage::new(64, 32);
        for y in 0..32 {
            for x in 0..64 {
                let v = if ((x + shift) / 8) % 2 == 0 { 255 } else { 0 };
                img.put_pixel(x, y, Luma([v]));
            }
        }
        img
    }

    #[test]
    fn identical_hash() {
        let a = pattern(0);
        assert_eq!(hamming(phash(&a), phash(&a)), 0);
        assert!(ssim(&a, &a) > 0.99);
    }

    #[test]
    fn different_patterns() {
        let a = pattern(0);
        let b = pattern(4);
        assert!(hamming(phash(&a), phash(&b)) > 10);
        assert!(ssim(&a, &b) < 0.88);
        assert!(!is_same_subtitle(&a, &b, 10, 0.88));
        assert!(is_same_subtitle(&a, &a, 10, 0.88));
    }

    #[test]
    fn empty_image_safe() {
        let e = GrayImage::new(0, 0);
        assert_eq!(ssim(&e, &e), 0.0);
    }
}
