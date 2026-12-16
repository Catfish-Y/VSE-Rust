//! 纯 Rust 图像操作（M-C1）：det/rec 预处理所需的缩放与张量化。
//!
//! v0.3.0：主路径改为**真彩色 RGB**（M1 落盘原帧 → M2 条带 → 此处）。
//! PP-OCRv6 在自然彩色图上训练，真彩色输入比"灰度复制三通道"更贴合训练分布。
//! 灰度版函数保留：VLM 档与单测参照路径仍需要，且作为彩色路径的数值基准。

/// 双线性缩放任意图（通道交错 HWC）。返回新缓冲。
pub fn resize_hwc(src: &[u8], w: usize, h: usize, c: usize, nw: usize, nh: usize) -> Vec<u8> {
    assert!(nw > 0 && nh > 0 && c > 0);
    if w == nw && h == nh { return src.to_vec(); }
    let mut out = vec![0u8; nw * nh * c];
    let sx = w as f64 / nw as f64;
    let sy = h as f64 / nh as f64;
    for y in 0..nh {
        // 像素中心对齐（等效 cv2 INTER_LINEAR 的 half-pixel 映射）
        let fy = ((y as f64 + 0.5) * sy - 0.5).clamp(0.0, h as f64 - 1.0);
        let y0 = fy.floor() as usize;
        let y1 = (y0 + 1).min(h - 1);
        let wy = fy - y0 as f64;
        for x in 0..nw {
            let fx = ((x as f64 + 0.5) * sx - 0.5).clamp(0.0, w as f64 - 1.0);
            let x0 = fx.floor() as usize;
            let x1 = (x0 + 1).min(w - 1);
            let wx = fx - x0 as f64;
            for ch in 0..c {
                let p00 = src[(y0 * w + x0) * c + ch] as f64;
                let p01 = src[(y0 * w + x1) * c + ch] as f64;
                let p10 = src[(y1 * w + x0) * c + ch] as f64;
                let p11 = src[(y1 * w + x1) * c + ch] as f64;
                let v = p00 * (1.0 - wx) * (1.0 - wy)
                    + p01 * wx * (1.0 - wy)
                    + p10 * (1.0 - wx) * wy
                    + p11 * wx * wy;
                out[(y * nw + x) * c + ch] = v.round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    out
}

/// N3 修复：把等比缩放后的 HWC 图像**右/下补零**到目标尺寸
/// （PaddleOCR det 的 resize + pad 语义，替代宽高各自独立取 32 倍数的双轴拉伸）。
/// 要求 nw≥w、nh≥h；尺寸相同时直接复制返回。
pub fn pad_hwc(src: &[u8], w: usize, h: usize, c: usize, nw: usize, nh: usize) -> Vec<u8> {
    assert!(nw >= w && nh >= h && c > 0);
    if nw == w && nh == h { return src.to_vec(); }
    let mut out = vec![0u8; nw * nh * c];
    for y in 0..h {
        let d = y * nw * c;
        let s = y * w * c;
        out[d..d + w * c].copy_from_slice(&src[s..s + w * c]);
    }
    out
}

/// det 预处理：HWC u8 → CHW f32，ImageNet 归一化
/// （scale 1/255, mean=[0.485,0.456,0.406], std=[0.229,0.224,0.225]）。
pub fn det_normalize_chw(rgb: &[u8], w: usize, h: usize) -> Vec<f32> {
    const MEAN: [f32; 3] = [0.485, 0.456, 0.406];
    const STD: [f32; 3] = [0.229, 0.224, 0.225];
    let plane = w * h;
    let mut out = vec![0f32; 3 * plane];
    for y in 0..h {
        for x in 0..w {
            let i = y * w + x;
            for ch in 0..3 {
                let v = rgb[i * 3 + ch] as f32 / 255.0;
                out[ch * plane + i] = (v - MEAN[ch]) / STD[ch];
            }
        }
    }
    out
}

/// det 预处理（灰度直写版）：单通道灰度 → CHW f32 三通道复制 + ImageNet
/// 归一化一步完成，省去 RGB 展开中间缓冲（每帧省 ~2MB 分配与拷贝）。
pub fn det_normalize_chw_gray(gray: &[u8], w: usize, h: usize) -> Vec<f32> {
    const MEAN: [f32; 3] = [0.485, 0.456, 0.406];
    const STD: [f32; 3] = [0.229, 0.224, 0.225];
    let plane = w * h;
    debug_assert_eq!(gray.len(), plane);
    let mut out = vec![0f32; 3 * plane];
    for (i, &g) in gray.iter().enumerate() {
        let v = g as f32 / 255.0;
        out[i] = (v - MEAN[0]) / STD[0];
        out[plane + i] = (v - MEAN[1]) / STD[1];
        out[2 * plane + i] = (v - MEAN[2]) / STD[2];
    }
    out
}

/// rec 预处理：HWC u8 → CHW f32，(v/255 - 0.5)/0.5 归一化，
/// 右侧零填充到 target_w（批内统一宽度由调用方保证）。
pub fn rec_normalize_chw_padded(rgb: &[u8], w: usize, h: usize, target_w: usize) -> Vec<f32> {
    assert!(target_w >= w);
    let plane = h * target_w;
    let mut out = vec![0f32; 3 * plane];
    // PaddleX 用 np.zeros 填充（归一化后 0，而非 -1），保持一致
    for y in 0..h {
        for x in 0..w {
            let i = y * w + x;
            for ch in 0..3 {
                let v = rgb[i * 3 + ch] as f32 / 255.0;
                out[ch * plane + y * target_w + x] = (v - 0.5) / 0.5;
            }
        }
    }
    out
}

/// rec 批量预处理（零中间拷贝版）：灰度裁剪图直接写入统一批张量
/// (N, 3, H, max_w)。每图按纵横比缩放到高 H、宽 resized_w，右侧零填充。
/// 灰度三通道复制在采样时内联完成，省去 RGB 展开与二次补齐两份大缓冲。
pub fn rec_batch_gray_to_chw(
    crops: &[(Vec<u8>, usize, usize)],
    img_h: usize,
    max_w: usize,
    widths: &[(usize, usize)], // 每图 (resized_w, target_w)，target_w ≤ max_w
) -> Vec<f32> {
    let n = crops.len();
    let plane = img_h * max_w;
    let mut batch = vec![0f32; n * 3 * plane];
    for (i, ((img, cw, ch), &(rw, _tw))) in crops.iter().zip(widths).enumerate() {
        let (cw, ch) = ((*cw).max(1), (*ch).max(1));
        let sx = cw as f64 / rw as f64;
        let sy = ch as f64 / img_h as f64;
        for y in 0..img_h {
            let fy = ((y as f64 + 0.5) * sy - 0.5).clamp(0.0, ch as f64 - 1.0);
            let y0 = fy.floor() as usize;
            let y1 = (y0 + 1).min(ch - 1);
            let wy = fy - y0 as f64;
            for x in 0..rw {
                let fx = ((x as f64 + 0.5) * sx - 0.5).clamp(0.0, cw as f64 - 1.0);
                let x0 = fx.floor() as usize;
                let x1 = (x0 + 1).min(cw - 1);
                let wx = fx - x0 as f64;
                let p00 = img[y0 * cw + x0] as f64;
                let p01 = img[y0 * cw + x1] as f64;
                let p10 = img[y1 * cw + x0] as f64;
                let p11 = img[y1 * cw + x1] as f64;
                let g = p00 * (1.0 - wx) * (1.0 - wy) + p01 * wx * (1.0 - wy)
                    + p10 * (1.0 - wx) * wy + p11 * wx * wy;
                let v = ((g / 255.0) - 0.5) / 0.5;
                let off = i * 3 * plane + y * max_w + x;
                batch[off] = v as f32;
                batch[off + plane] = v as f32;
                batch[off + 2 * plane] = v as f32;
            }
        }
    }
    batch
}

/// rec 批量预处理（**真彩色**版，v0.3.0 主路径）：
/// RGB 裁剪图直接写入统一批张量 (N, 3, H, max_w)。
/// 每图按纵横比缩放到高 H、宽 resized_w，右侧零填充（np.zeros 语义）。
/// 三通道各自独立双线性采样，保留字幕颜色与描边对比。
pub fn rec_batch_rgb_to_chw(
    crops: &[(Vec<u8>, usize, usize)], // (RGB HWC 数据, w, h)
    img_h: usize,
    max_w: usize,
    widths: &[(usize, usize)], // 每图 (resized_w, target_w)
) -> Vec<f32> {
    let n = crops.len();
    let plane = img_h * max_w;
    let mut batch = vec![0f32; n * 3 * plane];
    for (i, ((img, cw, ch), &(rw, _tw))) in crops.iter().zip(widths).enumerate() {
        let (cw, ch) = ((*cw).max(1), (*ch).max(1));
        debug_assert_eq!(img.len(), cw * ch * 3);
        let sx = cw as f64 / rw as f64;
        let sy = ch as f64 / img_h as f64;
        for y in 0..img_h {
            let fy = ((y as f64 + 0.5) * sy - 0.5).clamp(0.0, ch as f64 - 1.0);
            let y0 = fy.floor() as usize;
            let y1 = (y0 + 1).min(ch - 1);
            let wy = fy - y0 as f64;
            for x in 0..rw {
                let fx = ((x as f64 + 0.5) * sx - 0.5).clamp(0.0, cw as f64 - 1.0);
                let x0 = fx.floor() as usize;
                let x1 = (x0 + 1).min(cw - 1);
                let wx = fx - x0 as f64;
                let i00 = (y0 * cw + x0) * 3;
                let i01 = (y0 * cw + x1) * 3;
                let i10 = (y1 * cw + x0) * 3;
                let i11 = (y1 * cw + x1) * 3;
                let off = i * 3 * plane + y * max_w + x;
                for c in 0..3 {
                    let v = img[i00 + c] as f64 * (1.0 - wx) * (1.0 - wy)
                        + img[i01 + c] as f64 * wx * (1.0 - wy)
                        + img[i10 + c] as f64 * (1.0 - wx) * wy
                        + img[i11 + c] as f64 * wx * wy;
                    batch[off + c * plane] = (((v / 255.0) - 0.5) / 0.5) as f32;
                }
            }
        }
    }
    batch
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resize_identity_and_half() {
        let img: Vec<u8> = (0..4 * 4 * 3).map(|i| (i % 256) as u8).collect();
        let same = resize_hwc(&img, 4, 4, 3, 4, 4);
        assert_eq!(same, img);
        let small = resize_hwc(&img, 4, 4, 3, 2, 2);
        assert_eq!(small.len(), 2 * 2 * 3);
        // 均值滤波后角落应接近邻域均值而非 0
        assert!(small[0] > 0);
    }

    #[test]
    fn det_normalize_values() {
        // 纯白像素 → (1 - mean)/std
        let rgb = vec![255u8; 3];
        let t = det_normalize_chw(&rgb, 1, 1);
        assert!((t[0] - (1.0 - 0.485) / 0.229).abs() < 1e-5);
        assert!((t[1] - (1.0 - 0.456) / 0.224).abs() < 1e-5);
        assert!((t[2] - (1.0 - 0.406) / 0.225).abs() < 1e-5);
        // 纯黑 → -mean/std
        let t0 = det_normalize_chw(&[0, 0, 0], 1, 1);
        assert!((t0[0] + 0.485 / 0.229).abs() < 1e-5);
    }

    #[test]
    fn rec_batch_matches_single_path() {
        // 批量直写路径与单图 resize+normalize 路径数值一致
        let crop: Vec<u8> = (0..20 * 6).map(|i| (i * 7 % 256) as u8).collect();
        let crops = vec![(crop.clone(), 20usize, 6usize)];
        let rw = 160usize; // 20/6*48=160
        let tw = 320usize;
        let batch = rec_batch_gray_to_chw(&crops, 48, 320, &[(rw, tw)]);
        // 参照：灰度→RGB→resize→normalize padded
        let rgb: Vec<u8> = crop.iter().flat_map(|&g| [g, g, g]).collect();
        let resized = resize_hwc(&rgb, 20, 6, 3, rw, 48);
        let reference = rec_normalize_chw_padded(&resized, rw, 48, tw);
        assert_eq!(batch.len(), reference.len());
        for (a, b) in batch.iter().zip(&reference) {
            assert!((a - b).abs() < 2.0 / 255.0, "a={a} b={b}");
        }
        // 填充区为 0
        assert_eq!(batch[48 * 320 - 1], 0.0);
    }

    #[test]
    fn rec_batch_rgb_matches_single_path() {
        // 彩色批量直写路径与单图 resize+normalize 路径数值一致
        let crop: Vec<u8> = (0..20 * 6 * 3).map(|i| (i * 7 % 256) as u8).collect();
        let crops = vec![(crop.clone(), 20usize, 6usize)];
        let rw = 160usize; // 20/6*48=160
        let tw = 320usize;
        let batch = rec_batch_rgb_to_chw(&crops, 48, 320, &[(rw, tw)]);
        let resized = resize_hwc(&crop, 20, 6, 3, rw, 48);
        let reference = rec_normalize_chw_padded(&resized, rw, 48, tw);
        assert_eq!(batch.len(), reference.len());
        for (a, b) in batch.iter().zip(&reference) {
            assert!((a - b).abs() < 2.0 / 255.0, "a={a} b={b}");
        }
        assert_eq!(batch[48 * 320 - 1], 0.0); // 填充区为 0
    }

    #[test]
    fn rec_batch_rgb_preserves_color_difference() {
        // 纯红 vs 纯绿裁剪：三通道必须不同（灰度复制版会三通道相同）
        let red = vec![255u8, 0, 0];
        let green = vec![0u8, 255, 0];
        let crops = vec![(red, 1usize, 1usize), (green, 1usize, 1usize)];
        let batch = rec_batch_rgb_to_chw(&crops, 1, 1, &[(1, 1), (1, 1)]);
        // n=2, plane=1 → 布局 [img0_ch0, img0_ch1, img0_ch2, img1_ch0, ...]
        assert!((batch[0] - 1.0).abs() < 1e-6);  // red ch0
        assert!((batch[1] + 1.0).abs() < 1e-6);  // red ch1
        assert!((batch[3] + 1.0).abs() < 1e-6);  // green ch0
        assert!((batch[4] - 1.0).abs() < 1e-6);  // green ch1
    }

    #[test]
    fn rec_padding_zero() {
        // 2x2 白图 pad 到宽 4：左半为 1.0，右半为 0.0（np.zeros 语义）
        let rgb = vec![255u8; 2 * 2 * 3];
        let t = rec_normalize_chw_padded(&rgb, 2, 2, 4);
        assert_eq!(t.len(), 3 * 2 * 4);
        assert!((t[0] - 1.0).abs() < 1e-6); // ch0,y0,x0
        assert_eq!(t[2], 0.0); // ch0,y0,x2（填充区）
        assert_eq!(t[3], 0.0);
    }
}