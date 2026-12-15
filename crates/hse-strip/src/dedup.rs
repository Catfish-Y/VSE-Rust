//! pHash（DCT 64bit）与简化 SSIM（全局统计版），FR-M2-01 / 设计文档 §5.2。
//!
//! v0.3.0：新增**前景加权**变体（`phash_masked` / `ssim_masked`）。
//! M2 的输入已由二值掩码改为彩色原帧，若直接对全图算相似度，
//! 背景纹理/运动会拉高帧间差异，导致同一句被反复判为新句（碎片化）。
//! 加权版只在前景掩码覆盖的像素上统计，背景不参与 —— 既让 OCR 拿到保真原帧，
//! 又让同句判定仍聚焦文字变化，阈值语义与 v0.2.0 保持一致。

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

/// 把前景掩码外的像素置为中性灰 128，使背景在统计上"恒定"。
/// 用于 pHash：DCT 需要完整矩形输入，无法直接跳过像素，
/// 故以常量抹平背景（常量只影响 DC 分量，而 phash 已排除 DC）。
/// 掩码尺寸不一致时按最近邻对齐（掩码与原帧同源，正常应完全一致）。
pub fn neutralize_background(gray: &GrayImage, mask: &GrayImage) -> GrayImage {
    let (w, h) = gray.dimensions();
    let mut out = GrayImage::new(w, h);
    let (mw, mh) = mask.dimensions();
    if mw == 0 || mh == 0 { return gray.clone(); }
    for y in 0..h {
        for x in 0..w {
            let mx = ((x as u64 * mw as u64) / w as u64).min(mw as u64 - 1) as u32;
            let my = ((y as u64 * mh as u64) / h as u64).min(mh as u64 - 1) as u32;
            let fg = mask.get_pixel(mx, my).0[0] != 0;
            out.put_pixel(x, y, image::Luma([if fg { gray.get_pixel(x, y).0[0] } else { 128 }]));
        }
    }
    out
}

/// 前景加权 pHash：背景抹平为常量后再算 DCT 哈希。
pub fn phash_masked(gray: &GrayImage, mask: &GrayImage) -> u64 {
    phash(&neutralize_background(gray, mask))
}

/// 前景加权 SSIM：只统计掩码并集覆盖的像素（任一帧为前景即计入）。
/// 用并集而非交集：字幕增删字时新出现/消失的笔画必须参与比较，
/// 否则"你好"→"你好吗"会因交集恒定而被误判为同句。
/// 前景像素过少（< 32）时回退全图 SSIM，避免除零与统计噪声。
pub fn ssim_masked(a: &GrayImage, b: &GrayImage, ma: &GrayImage, mb: &GrayImage) -> f64 {
    let (w, h) = (a.width().min(b.width()), a.height().min(b.height()));
    if w == 0 || h == 0 { return 0.0; }
    let (aw, ah) = a.dimensions();
    let (bw, bh) = b.dimensions();
    let (maw, mah) = ma.dimensions();
    let (mbw, mbh) = mb.dimensions();
    if maw == 0 || mah == 0 || mbw == 0 || mbh == 0 { return ssim(a, b); }

    let mut n = 0f64;
    let mut sa = 0f64; let mut sb = 0f64;
    let mut saa = 0f64; let mut sbb = 0f64; let mut sab = 0f64;
    for y in 0..h {
        for x in 0..w {
            // 掩码按各自原尺寸最近邻对齐到公共尺寸
            let ax = ((x as u64 * maw as u64) / w as u64).min(maw as u64 - 1) as u32;
            let ay = ((y as u64 * mah as u64) / h as u64).min(mah as u64 - 1) as u32;
            let bx = ((x as u64 * mbw as u64) / w as u64).min(mbw as u64 - 1) as u32;
            let by = ((y as u64 * mbh as u64) / h as u64).min(mbh as u64 - 1) as u32;
            if ma.get_pixel(ax, ay).0[0] == 0 && mb.get_pixel(bx, by).0[0] == 0 { continue; }
            let va = a.get_pixel(x.min(aw - 1), y.min(ah - 1)).0[0] as f64;
            let vb = b.get_pixel(x.min(bw - 1), y.min(bh - 1)).0[0] as f64;
            n += 1.0;
            sa += va; sb += vb;
            saa += va * va; sbb += vb * vb; sab += va * vb;
        }
    }
    if n < 32.0 { return ssim(a, b); }
    let ma_v = sa / n; let mb_v = sb / n;
    let va = (saa / n - ma_v * ma_v).max(0.0);
    let vb = (sbb / n - mb_v * mb_v).max(0.0);
    let cov = sab / n - ma_v * mb_v;
    let c1 = (0.01 * 255.0_f64).powi(2);
    let c2 = (0.03 * 255.0_f64).powi(2);
    ((2.0 * ma_v * mb_v + c1) * (2.0 * cov + c2)) / ((ma_v * ma_v + mb_v * mb_v + c1) * (va + vb + c2))
}

/// 同一句判定（§5.2）：汉明距离 ≤ 阈值 或 SSIM ≥ 阈值。
pub fn is_same_subtitle(prev: &GrayImage, cur: &GrayImage, phash_threshold: u32, ssim_threshold: f64) -> bool {
    is_same_subtitle_hashed(phash(prev), phash(cur), prev, cur, phash_threshold, ssim_threshold)
}

/// 前景加权同句判定（v0.3.0，M2 主路径）。
/// 哈希已缓存；SSIM 只在前景并集上统计，背景纹理不干扰。
pub fn is_same_subtitle_masked(
    prev_hash: u64,
    cur_hash: u64,
    prev: &GrayImage,
    cur: &GrayImage,
    prev_mask: &GrayImage,
    cur_mask: &GrayImage,
    phash_threshold: u32,
    ssim_threshold: f64,
) -> bool {
    hamming(prev_hash, cur_hash) <= phash_threshold
        || ssim_masked(prev, cur, prev_mask, cur_mask) >= ssim_threshold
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

    /// 构造：背景纹理不同、文字区完全相同的两帧 + 对应前景掩码。
    fn same_text_diff_bg() -> (GrayImage, GrayImage, GrayImage, GrayImage) {
        let (w, h) = (64u32, 32u32);
        let mut a = GrayImage::new(w, h);
        let mut b = GrayImage::new(w, h);
        let mut m = GrayImage::new(w, h);
        for y in 0..h {
            for x in 0..w {
                // 文字区：x∈[16,48), y∈[12,20) 固定白字
                let text = (16..48).contains(&x) && (12..20).contains(&y);
                let va = if text { 250 } else { ((x * 7 + y * 3) % 90) as u8 };
                let vb = if text { 250 } else { ((x * 13 + y * 29) % 200) as u8 };
                a.put_pixel(x, y, Luma([va]));
                b.put_pixel(x, y, Luma([vb]));
                m.put_pixel(x, y, Luma([if text { 255 } else { 0 }]));
            }
        }
        (a, b, m.clone(), m)
    }

    #[test]
    fn masked_dedup_ignores_background() {
        let (a, b, ma, mb) = same_text_diff_bg();
        // 全图 SSIM 被背景纹理拉低，会误判为不同句
        let full = ssim(&a, &b);
        let masked = ssim_masked(&a, &b, &ma, &mb);
        assert!(masked > full, "masked={masked} full={full}");
        assert!(masked > 0.99, "文字区相同，前景 SSIM 应≈1，实得 {masked}");
        assert!(is_same_subtitle_masked(
            phash_masked(&a, &ma), phash_masked(&b, &mb), &a, &b, &ma, &mb, 10, 0.88
        ), "背景不同但文字相同应判为同句");
    }

    #[test]
    fn masked_dedup_detects_text_change() {
        let (a, mut b, ma, mut mb) = same_text_diff_bg();
        // 文字区改为不同图案（模拟换句）
        for y in 12..20 {
            for x in 16..48 {
                b.put_pixel(x, y, Luma([if (x / 4) % 2 == 0 { 250 } else { 20 }]));
            }
        }
        for p in mb.pixels_mut() { *p = Luma([0]); }
        for y in 12..20 { for x in 16..48 { mb.put_pixel(x, y, Luma([255])); } }
        let masked = ssim_masked(&a, &b, &ma, &mb);
        assert!(masked < 0.88, "文字变化应判为不同句，实得 {masked}");
        assert!(!is_same_subtitle_masked(
            phash_masked(&a, &ma), phash_masked(&b, &mb), &a, &b, &ma, &mb, 10, 0.88
        ));
    }

    #[test]
    fn masked_ssim_union_covers_added_text() {
        // "你好" → "你好吗"：新增字必须参与比较（并集语义）
        let (w, h) = (64u32, 32u32);
        let mut a = GrayImage::from_pixel(w, h, Luma([40]));
        let mut b = GrayImage::from_pixel(w, h, Luma([40]));
        let mut ma = GrayImage::new(w, h);
        let mut mb = GrayImage::new(w, h);
        for y in 12..20 {
            for x in 16..40 { a.put_pixel(x, y, Luma([250])); ma.put_pixel(x, y, Luma([255])); }
            for x in 16..56 { b.put_pixel(x, y, Luma([250])); mb.put_pixel(x, y, Luma([255])); }
        }
        let s = ssim_masked(&a, &b, &ma, &mb);
        assert!(s < 0.95, "新增文字应降低相似度，实得 {s}");
    }

    #[test]
    fn masked_ssim_empty_mask_falls_back() {
        let a = pattern(0);
        let b = pattern(0);
        let empty = GrayImage::new(64, 32);
        // 掩码全零 → 前景像素不足 → 回退全图 SSIM（不应 panic/返回 0）
        let s = ssim_masked(&a, &b, &empty, &empty);
        assert!(s > 0.99, "回退全图应≈1，实得 {s}");
        // 零尺寸掩码同样回退
        let z = GrayImage::new(0, 0);
        assert!(ssim_masked(&a, &b, &z, &z) > 0.99);
    }

    #[test]
    fn neutralize_background_keeps_forecast() {
        let (a, _, ma, _) = same_text_diff_bg();
        let n = neutralize_background(&a, &ma);
        assert_eq!(n.get_pixel(20, 15).0[0], 250); // 前景保留
        assert_eq!(n.get_pixel(0, 0).0[0], 128);   // 背景抹平
        // 背景抹平后两帧哈希应一致（文字相同）
        let (a2, b2, ma2, mb2) = same_text_diff_bg();
        assert_eq!(phash_masked(&a2, &ma2), phash_masked(&b2, &mb2));
    }
}
