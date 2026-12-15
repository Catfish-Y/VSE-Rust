//! 纯 Rust 几何算法（M-C1）：替代 OpenCV / pyclipper 的最小依赖子集。
//!
//! 移植蓝本：VSE `backend/tools/onnx_ocr.py` 用到的
//! `cv2.findContours / minAreaRect / boxPoints / contourArea / arcLength /
//! fillPoly / getPerspectiveTransform / warpPerspective` 与
//! `pyclipper.PyclipperOffset(JT_ROUND)`。
//!
//! 实现说明：
//! - 轮廓追踪：Suzuki-Abe 简化外轮廓追踪（8 连通），对 DB 二值图
//!   与 cv2.RETR_LIST 外轮廓等效（DB 后处理只用外轮廓做最小外接矩形）；
//! - 最小外接矩形：单调链凸包 + 旋转卡壳（对每条凸包边求支撑极值）；
//! - 多边形扩张：凸多边形逐边外法线偏移 + 相邻偏移线求交（DB 的 mini-box
//!   恒为凸四边形，无需通用 Clipper 圆角库；交点即圆弧近似的圆心极限）；
//! - 透视变换：8x8 高斯消元解单应矩阵 + 逆变换双线性采样。

/// 二维点（浮点，像素坐标系：x 向右，y 向下）。
pub type Pt = (f64, f64);

/// 从二值掩码提取外轮廓（Suzuki-Abe 边界追踪的简化外轮廓版，8 连通）。
/// `mask[y * w + x] != 0` 视为前景。返回若干闭合轮廓（点列，不重复首点）。
/// 与 cv2.findContours(RETR_LIST) 的差异：不输出孔洞内轮廓
/// （DB 后处理只用外轮廓做最小外接矩形，语义等效）。
///
/// 终止条件用标准 (当前点, 下一点) 状态对判据：起点第二次以相同
/// 后继方向被访问时闭合，细颈/单像素宽形状也能正确走完。
pub fn find_contours(mask: &[u8], w: usize, h: usize) -> Vec<Vec<Pt>> {
    let mut visited = vec![false; w * h];
    let mut contours = Vec::new();
    // 8 邻域，从正右方向开始顺时针（y 向下）
    const NB: [(i32, i32); 8] = [(1, 0), (1, 1), (0, 1), (-1, 1), (-1, 0), (-1, -1), (0, -1), (1, -1)];

    let fg = |x: i32, y: i32| -> bool {
        x >= 0 && y >= 0 && (x as usize) < w && (y as usize) < h && mask[y as usize * w + x as usize] != 0
    };
    // 从 (cx,cy) 出发、从方向 start 起顺时针找第一个前景邻格
    let next_fg = |cx: i32, cy: i32, start: usize| -> Option<usize> {
        for k in 0..8 {
            let d = (start + k) % 8;
            if fg(cx + NB[d].0, cy + NB[d].1) { return Some(d); }
        }
        None
    };

    for sy in 0..h {
        for sx in 0..w {
            let si = sy * w + sx;
            if mask[si] == 0 || visited[si] { continue; }
            // 仅从"左邻为背景"的前景像素起追踪 → 每个连通域的外轮廓起点
            if fg(sx as i32 - 1, sy as i32) { continue; }

            // 起点的第一个后继：从左方向（索引4）开始顺时针扫
            let first_dir = match next_fg(sx as i32, sy as i32, 4) {
                Some(d) => d,
                None => {
                    visited[si] = true;
                    contours.push(vec![(sx as f64, sy as f64)]); // 孤立点
                    continue;
                }
            };

            let mut contour: Vec<Pt> = vec![(sx as f64, sy as f64)];
            visited[si] = true;
            let (mut cx, mut cy) = (sx as i32 + NB[first_dir].0, sy as i32 + NB[first_dir].1);
            // back = 从当前点看旧点的方向；扫描从 back 的下一格开始
            //（不含旧点本身——否则 2 像素区域会在两点间无限乒乓）
            let mut back = (first_dir + 4) % 8;
            // 闭合状态对：(起点, 首个后继)。第二次经过起点且下一点
            // 仍是首个后继时轮廓闭合（Suzuki-Abe 终止条件）。
            let (s1x, s1y) = (cx, cy);
            let max_steps = w * h * 8; // 防御性上限
            let mut steps = 0usize;
            loop {
                contour.push((cx as f64, cy as f64));
                visited[cy as usize * w + cx as usize] = true;
                let d = match next_fg(cx, cy, (back + 1) % 8) {
                    Some(d) => d,
                    None => break, // 无其他前景邻格（细长末端）
                };
                let nx = cx + NB[d].0;
                let ny = cy + NB[d].1;
                if cx == sx as i32 && cy == sy as i32 && nx == s1x && ny == s1y {
                    break; // 回到起点且后继一致 → 闭合
                }
                back = (d + 4) % 8;
                cx = nx;
                cy = ny;
                steps += 1;
                if steps > max_steps { break; }
            }
            contours.push(contour); // min_size 过滤交给上层
        }
    }
    contours
}

/// 单调链凸包（Andrew's monotone chain）。返回逆时针凸包（y 向下坐标系中
/// 视觉为顺时针，不影响 min_area_rect / 面积绝对值计算）。
pub fn convex_hull(points: &[Pt]) -> Vec<Pt> {
    if points.len() <= 2 { return points.to_vec(); }
    let mut pts: Vec<Pt> = points.to_vec();
    pts.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap().then(a.1.partial_cmp(&b.1).unwrap()));
    pts.dedup();
    if pts.len() <= 2 { return pts; }

    let cross = |o: Pt, a: Pt, b: Pt| (a.0 - o.0) * (b.1 - o.1) - (a.1 - o.1) * (b.0 - o.0);
    let mut lower: Vec<Pt> = Vec::new();
    for &p in &pts {
        while lower.len() >= 2 && cross(lower[lower.len() - 2], lower[lower.len() - 1], p) <= 0.0 {
            lower.pop();
        }
        lower.push(p);
    }
    let mut upper: Vec<Pt> = Vec::new();
    for &p in pts.iter().rev() {
        while upper.len() >= 2 && cross(upper[upper.len() - 2], upper[upper.len() - 1], p) <= 0.0 {
            upper.pop();
        }
        upper.push(p);
    }
    lower.pop();
    upper.pop();
    lower.extend(upper);
    lower
}

/// 最小外接矩形（旋转卡壳）。返回 (四角点, 短边长)。
/// 四角点顺序与 cv2.boxPoints 一致：沿矩形边界循环。
pub fn min_area_rect(points: &[Pt]) -> (Vec<Pt>, f64) {
    let hull = convex_hull(points);
    if hull.is_empty() { return (vec![], 0.0); }
    if hull.len() <= 2 {
        // 退化为线段：构造零宽矩形
        let a = hull[0];
        let b = *hull.last().unwrap();
        return (vec![a, b, b, a], 0.0);
    }

    let n = hull.len();
    let mut best_area = f64::INFINITY;
    let mut best: (Pt, Pt, f64, f64) = ((0.0, 0.0), (1.0, 0.0), 0.0, 0.0); // 原点, 单位方向, 长, 宽
    let mut best_side = f64::INFINITY;

    for i in 0..n {
        let p = hull[i];
        let q = hull[(i + 1) % n];
        let ex = q.0 - p.0;
        let ey = q.1 - p.1;
        let len = (ex * ex + ey * ey).sqrt();
        if len < 1e-12 { continue; }
        let ux = ex / len;
        let uy = ey / len; // 边方向单位向量
        let vx = -uy;
        let vy = ux; // 法向

        let (mut min_u, mut max_u) = (f64::INFINITY, f64::NEG_INFINITY);
        let (mut min_v, mut max_v) = (f64::INFINITY, f64::NEG_INFINITY);
        for &h in &hull {
            let du = (h.0 - p.0) * ux + (h.1 - p.1) * uy;
            let dv = (h.0 - p.0) * vx + (h.1 - p.1) * vy;
            min_u = min_u.min(du);
            max_u = max_u.max(du);
            min_v = min_v.min(dv);
            max_v = max_v.max(dv);
        }
        let w_u = max_u - min_u;
        let w_v = max_v - min_v;
        let area = w_u * w_v;
        if area < best_area - 1e-9 {
            best_area = area;
            best = ((p.0 + min_u * ux + min_v * vx, p.1 + min_u * uy + min_v * vy), (ux, uy), w_u, w_v);
            best_side = w_u.min(w_v);
        }
    }

    let (origin, (ux, uy), w_u, w_v) = best;
    let vx = -uy;
    let vy = ux;
    let corners = vec![
        origin,
        (origin.0 + w_u * ux, origin.1 + w_u * uy),
        (origin.0 + w_u * ux + w_v * vx, origin.1 + w_u * uy + w_v * vy),
        (origin.0 + w_v * vx, origin.1 + w_v * vy),
    ];
    (corners, best_side)
}

/// DB `_mini_boxes`：最小外接矩形四角按 PaddleOCR 规则排序
/// （先按 x 排序分左右两对，再按 y 定左上/右上/右下/左下）。
/// 返回 (排序后四点, 短边长)。
pub fn mini_boxes(points: &[Pt]) -> (Vec<Pt>, f64) {
    let (rect, sside) = min_area_rect(points);
    if rect.len() != 4 { return (rect, sside); }
    let mut pts = rect;
    pts.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
    let (i1, i4) = if pts[1].1 > pts[0].1 { (0, 1) } else { (1, 0) };
    let (i2, i3) = if pts[3].1 > pts[2].1 { (2, 3) } else { (3, 2) };
    (vec![pts[i1], pts[i2], pts[i3], pts[i4]], sside)
}

/// 多边形有向面积（鞋带公式）的一半绝对值，等效 cv2.contourArea。
pub fn polygon_area(poly: &[Pt]) -> f64 {
    if poly.len() < 3 { return 0.0; }
    let mut s = 0.0;
    for i in 0..poly.len() {
        let (x1, y1) = poly[i];
        let (x2, y2) = poly[(i + 1) % poly.len()];
        s += x1 * y2 - x2 * y1;
    }
    (s / 2.0).abs()
}

/// 闭合多边形周长，等效 cv2.arcLength(closed=true)。
pub fn polygon_perimeter(poly: &[Pt]) -> f64 {
    if poly.len() < 2 { return 0.0; }
    let mut s = 0.0;
    for i in 0..poly.len() {
        let (x1, y1) = poly[i];
        let (x2, y2) = poly[(i + 1) % poly.len()];
        s += ((x2 - x1).powi(2) + (y2 - y1).powi(2)).sqrt();
    }
    s
}

/// DB `_unclip`：把凸多边形向外扩张 `distance`。
/// 逐边沿外法线平移后求相邻偏移线交点（对凸多边形与 Clipper JT_ROUND
/// 的外接极限等价——圆角顶点在最小外接矩形下不影响结果）。
/// 输入须为凸多边形（mini_boxes 输出恒满足）。
pub fn offset_convex_polygon(poly: &[Pt], distance: f64) -> Vec<Pt> {
    let n = poly.len();
    if n < 3 || distance <= 0.0 { return poly.to_vec(); }

    // 判定绕向：鞋带和 > 0 表示（y 向下坐标系）顺时针
    let mut signed = 0.0;
    for i in 0..n {
        let (x1, y1) = poly[i];
        let (x2, y2) = poly[(i + 1) % n];
        signed += x1 * y2 - x2 * y1;
    }
    let sign = if signed >= 0.0 { 1.0 } else { -1.0 };

    // 每条边的外法线偏移线：(点, 方向)
    let mut lines: Vec<(Pt, Pt)> = Vec::with_capacity(n);
    for i in 0..n {
        let a = poly[i];
        let b = poly[(i + 1) % n];
        let dx = b.0 - a.0;
        let dy = b.1 - a.1;
        let len = (dx * dx + dy * dy).sqrt();
        if len < 1e-12 {
            lines.push((a, (1.0, 0.0)));
            continue;
        }
        // 外法线：顺时针多边形（y 向下）外侧在行进方向左侧 → (dy, -dx)
        let nx = sign * dy / len;
        let ny = sign * -dx / len;
        lines.push(((a.0 + nx * distance, a.1 + ny * distance), (dx / len, dy / len)));
    }

    // 相邻偏移线求交
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let (p1, d1) = lines[(i + n - 1) % n];
        let (p2, d2) = lines[i];
        let denom = d1.0 * d2.1 - d1.1 * d2.0;
        if denom.abs() < 1e-12 {
            out.push(p2); // 平行边：直接取偏移点
            continue;
        }
        let t = ((p2.0 - p1.0) * d2.1 - (p2.1 - p1.1) * d2.0) / denom;
        out.push((p1.0 + t * d1.0, p1.1 + t * d1.1));
    }
    out
}

/// 四点单应矩阵（cv2.getPerspectiveTransform）：src[i] → dst[i]。
/// 解 8 元线性方程组，返回行主序 3x3（h22 = 1）。奇异时返回 None。
pub fn perspective_matrix(src: &[Pt; 4], dst: &[Pt; 4]) -> Option<[f64; 9]> {
    let mut a = [[0.0f64; 9]; 8];
    for i in 0..4 {
        let (x, y) = src[i];
        let (u, v) = dst[i];
        a[2 * i] = [x, y, 1.0, 0.0, 0.0, 0.0, -u * x, -u * y, u];
        a[2 * i + 1] = [0.0, 0.0, 0.0, x, y, 1.0, -v * x, -v * y, v];
    }
    // 高斯-约当消元（部分主元）
    for col in 0..8 {
        let mut pivot = col;
        for r in col + 1..8 {
            if a[r][col].abs() > a[pivot][col].abs() { pivot = r; }
        }
        if a[pivot][col].abs() < 1e-12 { return None; }
        a.swap(col, pivot);
        let d = a[col][col];
        for c in col..9 { a[col][c] /= d; }
        for r in 0..8 {
            if r == col { continue; }
            let f = a[r][col];
            if f == 0.0 { continue; }
            for c in col..9 { a[r][c] -= f * a[col][c]; }
        }
    }
    Some([
        a[0][8], a[1][8], a[2][8],
        a[3][8], a[4][8], a[5][8],
        a[6][8], a[7][8], 1.0,
    ])
}

/// 应用单应矩阵：返回 (x', y')；分母近零返回 None。
pub fn apply_perspective(m: &[f64; 9], x: f64, y: f64) -> Option<Pt> {
    let w = m[6] * x + m[7] * y + m[8];
    if w.abs() < 1e-12 { return None; }
    Some(((m[0] * x + m[1] * y + m[2]) / w, (m[3] * x + m[4] * y + m[5]) / w))
}

/// 扫描线多边形填充（等效 cv2.fillPoly 的整数近似）。
/// 在 (w, h) 掩码上把多边形内部（含边界像素中心）置 1。
pub fn fill_polygon(mask: &mut [u8], w: usize, h: usize, poly: &[Pt]) {
    if poly.len() < 3 || w == 0 || h == 0 { return; }
    // 全程 f64 边界再 clamp 转 usize，避免多边形整体在画布上方时负值转型回绕
    let min_y = poly.iter().map(|p| p.1).fold(f64::INFINITY, f64::min).floor().max(0.0);
    let max_y = poly.iter().map(|p| p.1).fold(f64::NEG_INFINITY, f64::max).ceil().min(h as f64 - 1.0);
    if min_y > max_y || min_y >= h as f64 { return; }
    for y in min_y as usize..=max_y as usize {
        let yc = y as f64 + 0.5; // 像素中心
        let mut xs: Vec<f64> = Vec::new();
        for i in 0..poly.len() {
            let (x1, y1) = poly[i];
            let (x2, y2) = poly[(i + 1) % poly.len()];
            if (y1 <= yc && y2 > yc) || (y2 <= yc && y1 > yc) {
                xs.push(x1 + (yc - y1) * (x2 - x1) / (y2 - y1));
            }
        }
        xs.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let mut k = 0;
        while k + 1 < xs.len() {
            // 区间完全在画布左侧外时 floor 可能为负，先 clamp 再转 usize
            let x_start = xs[k].ceil().max(0.0);
            let x_end = xs[k + 1].floor().min(w as f64 - 1.0);
            if x_start <= x_end && x_start < w as f64 {
                for x in x_start as usize..=x_end as usize {
                    mask[y * w + x] = 1;
                }
            }
            k += 2;
        }
    }
}

/// DB `_CropRotate`：四点框透视矫正为水平矩形裁剪图。
/// 输入灰度图 (w, h)；返回矫正后的灰度图；退化框返回 None。
pub fn crop_rotate(img: &[u8], w: usize, h: usize, quad: &[Pt; 4]) -> Option<(Vec<u8>, usize, usize)> {
    let dist = |a: Pt, b: Pt| ((a.0 - b.0).powi(2) + (a.1 - b.1).powi(2)).sqrt();
    let width = dist(quad[0], quad[1]).max(dist(quad[3], quad[2])) as usize;
    let height = dist(quad[0], quad[3]).max(dist(quad[1], quad[2])) as usize;
    if width == 0 || height == 0 { return None; }

    let dst: [Pt; 4] = [
        (0.0, 0.0),
        (width as f64, 0.0),
        (width as f64, height as f64),
        (0.0, height as f64),
    ];
    // 逆映射：dst → src
    let m = perspective_matrix(&dst, quad)?;
    let mut out = vec![0u8; width * height];
    for y in 0..height {
        for x in 0..width {
            let (sx, sy) = apply_perspective(&m, x as f64, y as f64)?;
            out[y * width + x] = sample_bilinear_gray(img, w, h, sx, sy);
        }
    }
    Some((out, width, height))
}

/// DB `_CropRotate` **彩色版**（v0.3.0 主路径）：
/// 四点框透视矫正为水平矩形裁剪图，保留 RGB 三通道。
/// 输入 RGB HWC (w, h)；退化框返回 None。
pub fn crop_rotate_rgb(img: &[u8], w: usize, h: usize, quad: &[Pt; 4]) -> Option<(Vec<u8>, usize, usize)> {
    debug_assert_eq!(img.len(), w * h * 3);
    let dist = |a: Pt, b: Pt| ((a.0 - b.0).powi(2) + (a.1 - b.1).powi(2)).sqrt();
    let width = dist(quad[0], quad[1]).max(dist(quad[3], quad[2])) as usize;
    let height = dist(quad[0], quad[3]).max(dist(quad[1], quad[2])) as usize;
    if width == 0 || height == 0 { return None; }

    let dst: [Pt; 4] = [
        (0.0, 0.0),
        (width as f64, 0.0),
        (width as f64, height as f64),
        (0.0, height as f64),
    ];
    let m = perspective_matrix(&dst, quad)?;
    let mut out = vec![0u8; width * height * 3];
    for y in 0..height {
        for x in 0..width {
            let (sx, sy) = apply_perspective(&m, x as f64, y as f64)?;
            let px = sample_bilinear_rgb(img, w, h, sx, sy);
            let o = (y * width + x) * 3;
            out[o] = px[0]; out[o + 1] = px[1]; out[o + 2] = px[2];
        }
    }
    Some((out, width, height))
}

/// RGB 双线性采样（边界 clamp）。三通道各自插值，保留颜色对比。
pub fn sample_bilinear_rgb(img: &[u8], w: usize, h: usize, x: f64, y: f64) -> [u8; 3] {
    if w == 0 || h == 0 { return [0, 0, 0]; }
    let x = x.clamp(0.0, w as f64 - 1.0);
    let y = y.clamp(0.0, h as f64 - 1.0);
    let x0 = x.floor() as usize;
    let y0 = y.floor() as usize;
    let x1 = (x0 + 1).min(w - 1);
    let y1 = (y0 + 1).min(h - 1);
    let fx = x - x0 as f64;
    let fy = y - y0 as f64;
    let i00 = (y0 * w + x0) * 3;
    let i01 = (y0 * w + x1) * 3;
    let i10 = (y1 * w + x0) * 3;
    let i11 = (y1 * w + x1) * 3;
    let mut out = [0u8; 3];
    for c in 0..3 {
        let v = img[i00 + c] as f64 * (1.0 - fx) * (1.0 - fy)
            + img[i01 + c] as f64 * fx * (1.0 - fy)
            + img[i10 + c] as f64 * (1.0 - fx) * fy
            + img[i11 + c] as f64 * fx * fy;
        out[c] = v.round().clamp(0.0, 255.0) as u8;
    }
    out
}

/// 灰度双线性采样（边界 clamp，等效 cv2 INTER_LINEAR + BORDER_CONSTANT 近似）。
pub fn sample_bilinear_gray(img: &[u8], w: usize, h: usize, x: f64, y: f64) -> u8 {
    if w == 0 || h == 0 { return 0; }
    let x = x.clamp(0.0, w as f64 - 1.0);
    let y = y.clamp(0.0, h as f64 - 1.0);
    let x0 = x.floor() as usize;
    let y0 = y.floor() as usize;
    let x1 = (x0 + 1).min(w - 1);
    let y1 = (y0 + 1).min(h - 1);
    let fx = x - x0 as f64;
    let fy = y - y0 as f64;
    let p00 = img[y0 * w + x0] as f64;
    let p01 = img[y0 * w + x1] as f64;
    let p10 = img[y1 * w + x0] as f64;
    let p11 = img[y1 * w + x1] as f64;
    let v = p00 * (1.0 - fx) * (1.0 - fy) + p01 * fx * (1.0 - fy) + p10 * (1.0 - fx) * fy + p11 * fx * fy;
    v.round().clamp(0.0, 255.0) as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contours_rectangle() {
        // 10x8 掩码中 (2,2)-(7,5) 实心矩形
        let (w, h) = (10, 8);
        let mut mask = vec![0u8; w * h];
        for y in 2..=5 {
            for x in 2..=7 {
                mask[y * w + x] = 1;
            }
        }
        let cs = find_contours(&mask, w, h);
        assert_eq!(cs.len(), 1);
        let (rect, side) = min_area_rect(&cs[0]);
        assert_eq!(rect.len(), 4);
        // 像素中心矩形宽 6 高 4 → 最小外接矩形短边 ≈ 3（点坐标跨度）
        assert!((side - 3.0).abs() < 0.5, "side={side}");
        let area = polygon_area(&rect);
        assert!((area - 15.0).abs() < 3.0, "area={area}");
    }

    #[test]
    fn contours_thin_neck() {
        // 单像素宽"哑铃"：两实心块由 1px 细颈相连，应只出一个连通轮廓
        let (w, h) = (12, 7);
        let mut mask = vec![0u8; w * h];
        for y in 1..=5 {
            for x in 1..=3 { mask[y * w + x] = 1; }
            for x in 8..=10 { mask[y * w + x] = 1; }
        }
        mask[3 * w + 4] = 1;
        mask[3 * w + 5] = 1;
        mask[3 * w + 6] = 1;
        mask[3 * w + 7] = 1;
        let cs = find_contours(&mask, w, h);
        assert_eq!(cs.len(), 1, "细颈连通域应只有一个外轮廓");
        // 轮廓应覆盖左右两块的极值
        let min_x = cs[0].iter().map(|p| p.0).fold(f64::INFINITY, f64::min);
        let max_x = cs[0].iter().map(|p| p.0).fold(f64::NEG_INFINITY, f64::max);
        assert_eq!(min_x, 1.0);
        assert_eq!(max_x, 10.0);
    }

    #[test]
    fn contours_two_pixel_bar() {
        // 2 像素横条：不得死循环/不得漏轮廓（回归：乒乓缺陷）
        let (w, h) = (6, 3);
        let mut mask = vec![0u8; w * h];
        mask[1 * w + 2] = 1;
        mask[1 * w + 3] = 1;
        let cs = find_contours(&mask, w, h);
        assert_eq!(cs.len(), 1);
        assert!(cs[0].len() >= 2);
    }

    #[test]
    fn contours_isolated_pixel() {
        let (w, h) = (5, 5);
        let mut mask = vec![0u8; w * h];
        mask[2 * w + 2] = 1;
        let cs = find_contours(&mask, w, h);
        assert_eq!(cs.len(), 1);
        assert_eq!(cs[0].len(), 1);
    }

    #[test]
    fn contours_two_regions() {
        let (w, h) = (20, 6);
        let mut mask = vec![0u8; w * h];
        for y in 1..=3 {
            for x in 1..=4 { mask[y * w + x] = 1; }
            for x in 12..=17 { mask[y * w + x] = 1; }
        }
        let cs = find_contours(&mask, w, h);
        assert_eq!(cs.len(), 2);
    }

    #[test]
    fn hull_and_rect_rotated() {
        // 旋转 45° 的正方形（边长 √2 * 2），最小外接矩形应还原边长 2√2≈2.83
        let s = 2.0f64;
        let pts: Vec<Pt> = vec![(0.0, s), (s, 0.0), (2.0 * s, s), (s, 2.0 * s)];
        let hull = convex_hull(&pts);
        assert_eq!(hull.len(), 4);
        let (rect, side) = min_area_rect(&pts);
        assert_eq!(rect.len(), 4);
        assert!((side - 2.0 * 2.0f64.sqrt()).abs() < 1e-6, "side={side}");
        let area = polygon_area(&rect);
        assert!((area - 8.0).abs() < 1e-6, "area={area}");
    }

    #[test]
    fn mini_boxes_order() {
        // 轴对齐矩形 (1,1)-(9,4)：排序后应为 左上/右上/右下/左下
        let pts: Vec<Pt> = vec![(1.0, 1.0), (9.0, 1.0), (9.0, 4.0), (1.0, 4.0)];
        let (quad, side) = mini_boxes(&pts);
        assert!((side - 3.0).abs() < 1e-6);
        assert!(quad[0].0 <= quad[3].0 && quad[1].0 >= quad[2].0 - 1e-9);
        assert!(quad[0].1 <= quad[3].1, "左上应不高于左下");
        assert!(quad[1].1 <= quad[2].1, "右上应不高于右下");
    }

    #[test]
    fn offset_square() {
        // 正方形 (0,0)-(4,4) 外扩 1 → (-1,-1)-(5,5)
        let sq: Vec<Pt> = vec![(0.0, 0.0), (4.0, 0.0), (4.0, 4.0), (0.0, 4.0)];
        let out = offset_convex_polygon(&sq, 1.0);
        assert_eq!(out.len(), 4);
        let (rect, side) = min_area_rect(&out);
        assert_eq!(rect.len(), 4);
        assert!((side - 6.0).abs() < 1e-6, "side={side}");
        assert!((polygon_area(&out) - 36.0).abs() < 1e-6);
        // 反绕向输入结果一致
        let mut rev = sq.clone();
        rev.reverse();
        let out2 = offset_convex_polygon(&rev, 1.0);
        assert!((polygon_area(&out2) - 36.0).abs() < 1e-6);
    }

    #[test]
    fn perspective_identity_and_shift() {
        let src: [Pt; 4] = [(0.0, 0.0), (10.0, 0.0), (10.0, 5.0), (0.0, 5.0)];
        let dst: [Pt; 4] = [(2.0, 3.0), (12.0, 3.0), (12.0, 8.0), (2.0, 8.0)];
        let m = perspective_matrix(&src, &dst).unwrap();
        for i in 0..4 {
            let p = apply_perspective(&m, src[i].0, src[i].1).unwrap();
            assert!((p.0 - dst[i].0).abs() < 1e-6 && (p.1 - dst[i].1).abs() < 1e-6);
        }
        // 奇异（四点共线）→ None
        let bad: [Pt; 4] = [(0.0, 0.0), (1.0, 0.0), (2.0, 0.0), (3.0, 0.0)];
        assert!(perspective_matrix(&bad, &dst).is_none());
    }

    #[test]
    fn crop_rotate_axis_aligned() {
        // 8x8 渐变灰度，裁剪 (1,2)-(6,5) 区域应保尺寸且左上像素来自源 (1,2)
        let (w, h) = (8, 8);
        let img: Vec<u8> = (0..w * h).map(|i| (i % 256) as u8).collect();
        let quad: [Pt; 4] = [(1.0, 2.0), (6.0, 2.0), (6.0, 5.0), (1.0, 5.0)];
        let (out, ow, oh) = crop_rotate(&img, w, h, &quad).unwrap();
        assert_eq!((ow, oh), (5, 3));
        assert_eq!(out[0], img[2 * w + 1]);
    }

    #[test]
    fn crop_rotate_rgb_axis_aligned() {
        // 8x8 彩色渐变，裁剪 (1,2)-(6,5)：尺寸与左上像素应与源一致
        let (w, h) = (8, 8);
        let img: Vec<u8> = (0..w * h * 3).map(|i| (i % 256) as u8).collect();
        let quad: [Pt; 4] = [(1.0, 2.0), (6.0, 2.0), (6.0, 5.0), (1.0, 5.0)];
        let (out, ow, oh) = crop_rotate_rgb(&img, w, h, &quad).unwrap();
        assert_eq!((ow, oh), (5, 3));
        assert_eq!(out.len(), 5 * 3 * 3);
        let src = (2 * w + 1) * 3;
        assert_eq!(&out[0..3], &img[src..src + 3]);
    }

    #[test]
    fn crop_rotate_rgb_degenerate_none() {
        let img = vec![0u8; 4 * 4 * 3];
        // 零宽框
        let quad: [Pt; 4] = [(1.0, 1.0), (1.0, 1.0), (1.0, 3.0), (1.0, 3.0)];
        assert!(crop_rotate_rgb(&img, 4, 4, &quad).is_none());
    }

    #[test]
    fn sample_bilinear_rgb_clamps() {
        let img = vec![10u8, 20, 30, 40, 50, 60, 70, 80, 90, 100, 110, 120];
        // 2x2，越界采样应 clamp 到边缘而非 panic
        assert_eq!(sample_bilinear_rgb(&img, 2, 2, -5.0, -5.0), [10, 20, 30]);
        assert_eq!(sample_bilinear_rgb(&img, 2, 2, 99.0, 99.0), [100, 110, 120]);
        // 空图安全
        assert_eq!(sample_bilinear_rgb(&[], 0, 0, 0.0, 0.0), [0, 0, 0]);
    }

    #[test]
    fn fill_polygon_triangle() {
        let (w, h) = (10, 10);
        let mut mask = vec![0u8; w * h];
        let tri: Vec<Pt> = vec![(1.0, 1.0), (8.0, 1.0), (1.0, 8.0)];
        fill_polygon(&mut mask, w, h, &tri);
        assert_eq!(mask[2 * w + 2], 1); // 内部
        assert_eq!(mask[8 * w + 8], 0); // 外部
        let count: usize = mask.iter().map(|&v| v as usize).sum();
        // 直角边 7 的三角形面积 ≈ 24.5，像素数应在合理区间
        assert!((18..=32).contains(&count), "count={count}");
    }
}