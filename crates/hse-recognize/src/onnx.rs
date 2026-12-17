//! ONNX PP-OCRv6 快速档引擎（M-C1）。
//!
//! 移植蓝本：VSE `backend/tools/onnx_ocr.py`（PaddleX processor 内联版）。
//! - det: DBNet 概率图 → 阈值二值化 → 轮廓 → 最小外接矩形 → unclip 扩张
//!   （阈值等参数逐档不同，从模型自带 inference.yml 读取，见 DetParams）；
//! - rec: 四点透视矫正裁剪 → (3,48,W) 动态宽张量 → CTC 贪心解码；
//! - 几何算法全部纯 Rust（geom.rs / imgops.rs），零 C/C++ 依赖；
//! - 推理经 `ort`（ONNX Runtime）。默认 load-dynamic：运行时从 exe 同目录
//!   加载 onnxruntime.dll（随包分发），CI 无需下载 import lib。
//!   若需静态链接（发布包免 DLL），构建时设 ORT_LIB_LOCATION 并改
//!   workspace 依赖去掉 load-dynamic feature 即可，代码无需改动。
//! - EP 策略：`directml` feature 打开后默认尝试 DML GPU（device=auto），
//!   失败回退 CPU；device=cpu 强制 CPU，gpu_id 可指定 DXGI 适配器序号。
//! - det 尺寸策略：字幕条带按短边放大（默认 48px，匹配 rec 训练尺度），
//!   避免模型默认策略把细长条带放大到数百万像素（CPU 慢两个数量级）。
//!
//! 接入形态（已确认决策）：runtime=onnx 时流水线强制逐条带（1x1）模式，
//! 本引擎对每条条带独立 det+rec，多行文本按阅读顺序（上→下、左→右）拼接。

use std::path::{Path, PathBuf};

use hse_core::cancel::CancelToken;
use hse_core::config::OnnxConfig;
use hse_core::contract::CellText;
use hse_core::error::{HseError, Result};

use crate::Recognizer;
use crate::{dict, geom, imgops};

// ---- DB / rec 参数 ----
// 注意：det 的 thresh/box_thresh/unclip_ratio/max_candidates/resize_long
// **随模型版本与档位变化**，必须从模型自带 inference.yml 读取，不能硬编码，
// 否则换档位/换源会显著掉召回与精度。实测（ModelScope 官方 ONNX 源）：
//   tiny   0.2 / 0.4  / 1.4 / 3000 / DetResizeForTest=null
//   small  0.2 / 0.45 / 1.4 / 3000 / null
//   medium 0.2 / 0.45 / 1.4 / 3000 / null
// 禁止与 bcebos/VSE small 混搭：其 rec 字典长度 18385 ≠ ModelScope 版 18710。
const DET_MIN_SIZE: f64 = 3.0;
const REC_IMG_H: usize = 48;
const REC_IMG_W: usize = 320;
const REC_MAX_W: usize = 3200;

/// det 预处理/后处理参数（来源：模型目录 inference.yml）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DetParams {
    pub thresh: f32,
    pub box_thresh: f64,
    pub unclip_ratio: f64,
    pub max_candidates: usize,
    /// DetResizeForTest.resize_long；None = PaddleOCR 默认
    /// （limit_side_len=736, limit_type=min，就近取 32 倍）。
    /// 采用 ModelScope 官方 ONNX 源后，tiny/small/medium 三档**均为 None**，
    /// 故此分支是主路径（已由 CI 三档冒烟覆盖）。
    pub resize_long: Option<u32>,
}

impl Default for DetParams {
    /// small 档实测值，同时作为解析失败时的安全兜底。
    fn default() -> Self {
        Self { thresh: 0.3, box_thresh: 0.6, unclip_ratio: 1.5, max_candidates: 1000, resize_long: Some(960) }
    }
}

impl DetParams {
    /// 从 inference.yml 文本解析 det 参数。缺项保留默认值。
    /// 只识别 PostProcess 段与 DetResizeForTest.resize_long，不引入 YAML 依赖。
    pub fn from_yml(yml: &str) -> Self {
        let mut p = Self::default();
        let mut in_post = false;
        for line in yml.lines() {
            let l = line.trim_end_matches(|c| c == '\r' || c == '\n');
            let t = l.trim();
            // 列表项键名可能带 "- " 前缀
            let key = t.trim_start_matches("- ").trim();
            // 见到 DetResizeForTest 算子：先按 null 处理（tiny/medium 档），
            // 若其下显式给出 resize_long 再由下面的分支覆盖为 Some。
            // 整个 yml 都没有该算子时，保留默认 Some(960) 作安全兜底。
            if key.starts_with("DetResizeForTest") {
                p.resize_long = None;
                continue;
            }
            if let Some(v) = key.strip_prefix("resize_long:") {
                if let Ok(n) = v.trim().parse::<u32>() {
                    p.resize_long = Some(n);
                }
                continue;
            }
            // 顶级键切换段落
            if !l.starts_with(' ') && !t.is_empty() {
                in_post = t.starts_with("PostProcess:");
                continue;
            }
            if !in_post { continue; }
            let Some((k, v)) = t.split_once(':') else { continue };
            let v = v.trim();
            match k.trim() {
                "thresh" => { if let Ok(x) = v.parse::<f32>() { p.thresh = x; } }
                "box_thresh" => { if let Ok(x) = v.parse::<f64>() { p.box_thresh = x; } }
                "unclip_ratio" => { if let Ok(x) = v.parse::<f64>() { p.unclip_ratio = x; } }
                "max_candidates" => { if let Ok(x) = v.parse::<usize>() { p.max_candidates = x; } }
                _ => {}
            }
        }
        p
    }

    /// 读取模型目录内的 inference.yml；文件缺失/不可读时返回默认值并告警。
    pub fn load(det_dir: &Path) -> Self {
        let path = det_dir.join("inference.yml");
        match std::fs::read_to_string(&path) {
            Ok(text) => {
                let p = Self::from_yml(&text);
                tracing::info!(
                    thresh = p.thresh, box_thresh = p.box_thresh,
                    unclip = p.unclip_ratio, max_cand = p.max_candidates,
                    resize_long = ?p.resize_long, "det 参数已从 inference.yml 载入"
                );
                p
            }
            Err(e) => {
                tracing::warn!(path = %path.display(), error = %e, "det inference.yml 不可读，使用 small 档默认参数");
                Self::default()
            }
        }
    }
}

/// ONNX 运行时 DLL 解析：HSE_ORT_DYLIB_PATH > ORT_DYLIB_PATH（ort 官方
/// 约定，CI 冒烟测试用）> exe 同目录 > 系统默认搜索。
/// 注意：DLL 版本必须与 ort crate 配套（rc.10 ↔ ONNX Runtime 1.22.x），
/// 版本不符时 ort 会在加载期报明确错误。
pub fn resolve_ort_dylib() -> Option<PathBuf> {
    for key in ["HSE_ORT_DYLIB_PATH", "ORT_DYLIB_PATH"] {
        if let Ok(p) = std::env::var(key) {
            if !p.is_empty() {
                return Some(PathBuf::from(p));
            }
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let cand = dir.join("onnxruntime.dll");
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    None
}

/// 模型目录解析：cfg.model_dir > HSE_ONNX_MODEL_DIR > exe 同目录 models/。
pub fn resolve_model_dir(cfg: &OnnxConfig) -> PathBuf {
    if let Some(d) = &cfg.model_dir {
        if !d.trim().is_empty() {
            return PathBuf::from(d);
        }
    }
    if let Ok(d) = std::env::var("HSE_ONNX_MODEL_DIR") {
        if !d.is_empty() {
            return PathBuf::from(d);
        }
    }
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("models")))
        .unwrap_or_else(|| PathBuf::from("models"))
}

/// 档位目录名（det/rec 独立分档，可混搭）。
pub fn model_subdir(kind: &str, tier: &str) -> String {
    format!("PP-OCRv6_{tier}_{kind}_onnx")
}

// =====================================================================
// 纯算法部分（不依赖 ort，可直接单测）
// =====================================================================

/// det 缩放尺寸（按模型 inference.yml 的 DetResizeForTest 语义）：
/// - `Some(L)`（small 档 `resize_long: 960`）：ratio = L / max(h,w)，**可放大**，
///   宽高向上取 128 倍数；
/// - `None`（tiny/medium 档 `DetResizeForTest: null`）：PaddleOCR 默认
///   limit_side_len=736 / limit_type=min（短边不足则放大到 736），
///   宽高就近取 32 倍数。此分支依据公开实现推导，未用真实 tiny/medium 实测。
pub fn det_resize_dims_with(src_w: u32, src_h: u32, resize_long: Option<u32>) -> (u32, u32) {
    let (w, h) = (src_w.max(1), src_h.max(1));
    match resize_long {
        Some(limit) => {
            let ratio = limit.max(32) as f64 / w.max(h) as f64;
            let rw = ((w as f64 * ratio) as u32).max(1);
            let rh = ((h as f64 * ratio) as u32).max(1);
            let up128 = |v: u32| ((v + 127) / 128) * 128;
            (up128(rw).max(128), up128(rh).max(128))
        }
        None => {
            let limit = 736.0f64;
            let short = w.min(h) as f64;
            let ratio = if short < limit { limit / short } else { 1.0 };
            let near32 = |v: f64| (((v / 32.0).round() as u32) * 32).max(32);
            (near32(w as f64 * ratio), near32(h as f64 * ratio))
        }
    }
}

/// det 缩放尺寸（small 档：长边 960、向上取 128 倍）。
pub fn det_resize_dims(src_w: u32, src_h: u32) -> (u32, u32) {
    det_resize_dims_with(src_w, src_h, Some(960))
}

/// det 输入像素上限缺省值：字幕条带极细长（如 720x60），在 `resize_long=None`
/// 分支会被放大到 8832x736（≈650 万像素），推理耗时与内存不可接受。
/// 超限时按面积等比回缩，并对齐到该分支的倍数要求。
/// 实际生效值可由 OnnxConfig.det_max_pixels 覆盖。
pub const DET_MAX_PIXELS: usize = 1_500_000;

/// 带上限保护的 det 缩放尺寸（模型默认策略分支）。
pub fn det_resize_dims_capped(src_w: u32, src_h: u32, resize_long: Option<u32>) -> (u32, u32) {
    det_resize_dims_capped_px(src_w, src_h, resize_long, DET_MAX_PIXELS)
}

/// 同 det_resize_dims_capped，像素上限可配。
pub fn det_resize_dims_capped_px(src_w: u32, src_h: u32, resize_long: Option<u32>, max_pixels: usize) -> (u32, u32) {
    let (w, h) = det_resize_dims_with(src_w, src_h, resize_long);
    cap_dims(w, h, max_pixels, if resize_long.is_some() { 128 } else { 32 })
}

/// det 输入方案：先等比缩放，再右/下 pad 到 32 倍数。
// 含 f64 的 visible 比例，不能 derive Eq（f64 无 Eq 实现）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DetResizePlan {
    /// 等比缩放后的**有效内容尺寸**（不含 pad）
    pub content: (u32, u32),
    /// pad 到 32 倍数后的模型输入尺寸
    pub dims: (u32, u32),
    /// 有效内容占输入的比例 `(cw/rw, ch/rh)`，供框坐标映射与 pad 区屏蔽
    pub visible: (f64, f64),
}

impl DetResizePlan {
    fn new(content: (u32, u32), dims: (u32, u32)) -> Self {
        Self {
            content, dims,
            visible: (
                content.0 as f64 / dims.0 as f64,
                content.1 as f64 / dims.1 as f64,
            ),
        }
    }
}

fn ceil32(v: u32) -> u32 { (v.saturating_add(31) / 32 * 32).max(32) }

/// 字幕条带专用 det 尺寸策略：按短边等比放大到 short_side（只放大不缩小），
/// 再右/下 pad 到 32 倍数（PaddleOCR resize+pad 语义）。
/// 等比保证框坐标不失真；短边尺度与 rec 的 48px 训练尺度匹配，
/// 也避免模型默认策略把细长条带放大到数百万像素。
pub fn det_resize_plan(src_w: u32, src_h: u32, short_side: u32, max_pixels: usize) -> DetResizePlan {
    let (w, h) = (src_w.max(1), src_h.max(1));
    let short = w.min(h) as f64;
    let mut ratio = if short_side > 0 && short < short_side as f64 { short_side as f64 / short } else { 1.0 };
    let cap = max_pixels.max(10_000);
    // 像素上限按 **pad 后的输入** 校验。先用解析式一次性缩到上限附近
    // （sqrt 比例），再迭代微调 ceil32 额外引入的 ≤31px/轴，避免极端尺寸下
    // 32 轮等比回缩仍收敛不到目标。
    let c0 = (w as f64 * ratio).round().max(1.0) as u32;
    let r0 = (h as f64 * ratio).round().max(1.0) as u32;
    let px0 = ceil32(c0) as f64 * ceil32(r0) as f64;
    if px0 > cap as f64 { ratio *= (cap as f64 / px0).sqrt(); }
    for _ in 0..32 {
        let cw = (w as f64 * ratio).round().max(1.0) as u32;
        let ch = (h as f64 * ratio).round().max(1.0) as u32;
        let dims = (ceil32(cw), ceil32(ch));
        if (dims.0 as usize).saturating_mul(dims.1 as usize) <= cap {
            return DetResizePlan::new((cw, ch), dims);
        }
        ratio *= 0.98;
    }
    // 理论上不可达（cap≥10000 > 32x32=1024），保留确定性兜底
    DetResizePlan::new((1, 1), (32, 32))
}

/// 兼容包装：只返回模型输入尺寸（pad 后）。新代码请用 `det_resize_plan`。
pub fn det_resize_strip(src_w: u32, src_h: u32, short_side: u32, max_pixels: usize) -> (u32, u32) {
    det_resize_plan(src_w, src_h, short_side, max_pixels).dims
}

fn cap_dims(w: u32, h: u32, max_pixels: usize, align: u32) -> (u32, u32) {
    let px = (w as usize) * (h as usize);
    let max_pixels = max_pixels.max(10_000);
    if px <= max_pixels {
        return (w, h);
    }
    let scale = (max_pixels as f64 / px as f64).sqrt();
    let shrink = |v: u32| {
        let x = ((v as f64 * scale) / align as f64).floor() as u32;
        (x.max(1)) * align
    };
    let (nw, nh) = (shrink(w), shrink(h));
    tracing::debug!(from = %format!("{w}x{h}"), to = %format!("{nw}x{nh}"), "det 输入超像素上限，已等比回缩");
    (nw, nh)
}

/// DB `_box_score_fast`：四点框内概率均值。
pub fn box_score_fast(pred: &[f32], w: usize, h: usize, quad: &[geom::Pt; 4]) -> f64 {
    if w == 0 || h == 0 { return 0.0; }
    let xmin = quad.iter().map(|p| p.0).fold(f64::INFINITY, f64::min).floor().max(0.0);
    let xmax = quad.iter().map(|p| p.0).fold(f64::NEG_INFINITY, f64::max).ceil().min(w as f64 - 1.0);
    let ymin = quad.iter().map(|p| p.1).fold(f64::INFINITY, f64::min).floor().max(0.0);
    let ymax = quad.iter().map(|p| p.1).fold(f64::NEG_INFINITY, f64::max).ceil().min(h as f64 - 1.0);
    if xmax < xmin || ymax < ymin || xmin >= w as f64 || ymin >= h as f64 { return 0.0; }
    let (xmin, xmax, ymin, ymax) = (xmin as usize, xmax as usize, ymin as usize, ymax as usize);
    let bw = xmax - xmin + 1;
    let bh = ymax - ymin + 1;
    let local: [geom::Pt; 4] = [
        (quad[0].0 - xmin as f64, quad[0].1 - ymin as f64),
        (quad[1].0 - xmin as f64, quad[1].1 - ymin as f64),
        (quad[2].0 - xmin as f64, quad[2].1 - ymin as f64),
        (quad[3].0 - xmin as f64, quad[3].1 - ymin as f64),
    ];
    let mut mask = vec![0u8; bw * bh];
    geom::fill_polygon(&mut mask, bw, bh, &local);
    let mut sum = 0.0f64;
    let mut n = 0usize;
    for y in 0..bh {
        for x in 0..bw {
            if mask[y * bw + x] != 0 {
                sum += pred[(ymin + y) * w + xmin + x] as f64;
                n += 1;
            }
        }
    }
    if n == 0 { 0.0 } else { sum / n as f64 }
}

/// DB 后处理：概率图 → 文本框列表（四点，源图坐标系，已 clip）。
/// `pred` 为模型输出概率图 (ph, pw)；src_w/src_h 为原图尺寸。
/// `visible` = 有效内容占 det 输入的比例 `(cw/rw, ch/rh)`，无 pad 时传 (1.0, 1.0)。
/// pad 区在概率图上被屏蔽，框坐标按有效比例映射，避免 padding 造成坐标偏移或贴边假框。
pub fn db_postprocess(
    pred: &[f32],
    pw: usize,
    ph: usize,
    src_w: u32,
    src_h: u32,
    p: &DetParams,
    visible: (f64, f64),
) -> Vec<([geom::Pt; 4], f64)> {
    if pw == 0 || ph == 0 { return Vec::new(); }
    debug_assert_eq!(pred.len(), pw * ph);
    let vw = visible.0.clamp(1e-6, 1.0);
    let vh = visible.1.clamp(1e-6, 1.0);
    // 概率图上有效内容对应的列/行数（右、下 pad 区域一律置 0）
    let valid_x = (pw as f64 * vw).ceil() as usize;
    let valid_y = (ph as f64 * vh).ceil() as usize;
    let bitmap: Vec<u8> = pred.iter().enumerate()
        .map(|(i, &v)| {
            let (x, y) = (i % pw, i / pw);
            if x < valid_x && y < valid_y && v > p.thresh { 1 } else { 0 }
        })
        .collect();
    // 概率图坐标 → 源图坐标：pw 对应整张（含 pad 的）det 输入 rw，
    // 其中只有 cw 列是内容，故有效的比例换算需除以 visible。
    let scale_w = src_w as f64 / (pw as f64 * vw);
    let scale_h = src_h as f64 / (ph as f64 * vh);

    let mut contours = geom::find_contours(&bitmap, pw, ph);
    // 与 PaddleX 一致：按轮廓点数降序取前 max_candidates（大框优先）
    contours.sort_by_key(|c| std::cmp::Reverse(c.len()));
    let mut out = Vec::new();
    for contour in contours.iter().take(p.max_candidates) {
        let (quad, sside) = geom::mini_boxes(contour);
        if sside < DET_MIN_SIZE || quad.len() != 4 { continue; }
        let q: [geom::Pt; 4] = [quad[0], quad[1], quad[2], quad[3]];
        let score = box_score_fast(pred, pw, ph, &q);
        if score < p.box_thresh { continue; }

        // unclip 扩张
        let area = geom::polygon_area(&quad);
        let length = geom::polygon_perimeter(&quad);
        let expanded = if length > 1e-9 {
            let distance = area * p.unclip_ratio / length;
            geom::offset_convex_polygon(&quad, distance)
        } else {
            quad.clone()
        };
        let (quad2, sside2) = geom::mini_boxes(&expanded);
        if sside2 < DET_MIN_SIZE + 2.0 || quad2.len() != 4 { continue; }

        let clip = |v: f64, max: u32| (v.round().clamp(0.0, max as f64)) as f64;
        let boxed: [geom::Pt; 4] = [
            (clip(quad2[0].0 * scale_w, src_w), clip(quad2[0].1 * scale_h, src_h)),
            (clip(quad2[1].0 * scale_w, src_w), clip(quad2[1].1 * scale_h, src_h)),
            (clip(quad2[2].0 * scale_w, src_w), clip(quad2[2].1 * scale_h, src_h)),
            (clip(quad2[3].0 * scale_w, src_w), clip(quad2[3].1 * scale_h, src_h)),
        ];
        out.push((boxed, score));
    }
    out
}

/// 文本框阅读顺序：先聚行，再行内按 x。
/// 两阶段确定性算法：按中心 y 升序，以「与当前行首框中心 y 的差 ≤ 行高半数」聚行
/// （锚定首框，避免两两比较的链式漂移与非全序）；行内按中心 x 升序，
/// x 相同按 y、再按原始下标保证稳定。同行碎片的 y 抖动不影响顺序。
pub fn sort_boxes_reading_order(boxes: &mut [([geom::Pt; 4], f64)]) {
    if boxes.len() < 2 { return; }
    let center = |q: &[geom::Pt; 4]| -> geom::Pt {
        (
            q.iter().map(|p| p.0).sum::<f64>() / 4.0,
            q.iter().map(|p| p.1).sum::<f64>() / 4.0,
        )
    };
    let height = |q: &[geom::Pt; 4]| -> f64 {
        let d = |a: geom::Pt, b: geom::Pt| ((a.0 - b.0).powi(2) + (a.1 - b.1).powi(2)).sqrt();
        d(q[0], q[3]).max(d(q[1], q[2]))
    };

    // 阶段 1：按中心 y 升序（全序，稳定）
    let mut idx: Vec<usize> = (0..boxes.len()).collect();
    idx.sort_by(|&a, &b| {
        let (ca, cb) = (center(&boxes[a].0), center(&boxes[b].0));
        ca.1.partial_cmp(&cb.1).unwrap_or(std::cmp::Ordering::Equal)
            .then(ca.0.partial_cmp(&cb.0).unwrap_or(std::cmp::Ordering::Equal))
            .then(a.cmp(&b))
    });

    // 阶段 2：聚行 —— 与行首框中心 y 的差 ≤ 行高半数即同行
    let mut rows: Vec<Vec<usize>> = Vec::new();
    for i in idx {
        let cy = center(&boxes[i].0).1;
        let h = height(&boxes[i].0);
        let joined = rows.last_mut().filter(|row| {
            let anchor = row[0];
            let acy = center(&boxes[anchor].0).1;
            let ah = height(&boxes[anchor].0);
            let tol = ah.max(h) * 0.5;
            (cy - acy).abs() <= tol
        });
        match joined {
            Some(row) => row.push(i),
            None => rows.push(vec![i]),
        }
    }

    // 阶段 3：行内按 x 升序，写回
    let mut order: Vec<usize> = Vec::with_capacity(boxes.len());
    for mut row in rows {
        row.sort_by(|&a, &b| {
            let (ca, cb) = (center(&boxes[a].0), center(&boxes[b].0));
            ca.0.partial_cmp(&cb.0).unwrap_or(std::cmp::Ordering::Equal)
                .then(ca.1.partial_cmp(&cb.1).unwrap_or(std::cmp::Ordering::Equal))
                .then(a.cmp(&b))
        });
        order.extend(row);
    }
    // 按 order 重排：元素是 Copy（[Pt;4] 与 f64 都是），先快照再按下标写回。
    let snapshot: Vec<([geom::Pt; 4], f64)> = boxes.to_vec();
    for (dst, &from) in order.iter().enumerate() {
        boxes[dst] = snapshot[from];
    }
}

/// rec 输入宽度（_prepare_rec_image）：保持纵横比缩放到高 48，
/// 上限 max(320, 48*w/h) 与 3200 的较小者。
pub fn rec_target_width(crop_w: usize, crop_h: usize) -> usize {
    let max_ratio = (REC_IMG_W as f64 / REC_IMG_H as f64).max(crop_w as f64 / crop_h.max(1) as f64);
    let target_w = ((REC_IMG_H as f64 * max_ratio) as usize).min(REC_MAX_W);
    target_w.max(1)
}

// =====================================================================
// ort 推理部分
// =====================================================================

use ort::session::Session;
use ort::value::Value;

/// CPU intra-op 线程数：显式配置优先；0 = 自动（逻辑核数一半，2~8）。
fn resolve_threads(n: usize) -> usize {
    if n > 0 { return n.min(64); }
    let cpus = std::thread::available_parallelism().map(|c| c.get()).unwrap_or(4);
    (cpus / 2).clamp(2, 8)
}

/// 创建推理会话。GPU（DirectML）优先（device=auto/gpu 且构建启用 directml），
/// 失败回退 CPU；device=cpu 或 feature 未启用时直接 CPU。
/// 返回 (会话, 实际是否走 GPU, 实际 GPU 友好名称；CPU 时 None)。
fn create_session(model_path: &Path, cfg: &OnnxConfig) -> Result<(Session, bool, Option<String>)> {
    let threads = resolve_threads(cfg.intra_threads);
    let builder = || -> std::result::Result<ort::session::builder::SessionBuilder, ort::Error> {
        let b = Session::builder()?
            .with_optimization_level(ort::session::builder::GraphOptimizationLevel::Level3)?
            .with_intra_threads(threads)?;
        Ok(b)
    };
    let want_gpu = cfg.wants_gpu() || cfg.use_dml;

    #[cfg(feature = "directml")]
    if want_gpu {
        // 按 GPU 名称解析 DXGI 序号；缺失/失配时回退 gpu_id、再回退首个非软件适配器。
        let (device_id, device_name) = crate::gpu::resolve_device_id(cfg.gpu_id, cfg.gpu_name.as_deref());
        let dml = ort::execution_providers::DirectMLExecutionProvider::default()
            .with_device_id(device_id)
            // error_on_failure：EP 注册失败必须返回 Err。ort 默认 fail_silently 会吞掉
            // 注册失败（典型：随包 onnxruntime.dll 是 CPU-only 版、缺 DML 导出符号），
            // 继续创建 CPU 会话并返回 Ok，导致日志误报"DirectML GPU 会话已建立"、
            // 实际却跑在 CPU（v0.5.0 实测问题）。
            .build()
            .error_on_failure();
        match builder().and_then(|b| b.with_execution_providers([dml])) {
            Ok(b) => match b.commit_from_file(model_path) {
                Ok(s) => {
                    let label = device_name
                        .clone()
                        .unwrap_or_else(|| format!("GPU#{device_id}"));
                    tracing::info!(
                        gpu_id = device_id,
                        gpu = %label,
                        "DirectML GPU 会话已建立"
                    );
                    return Ok((s, true, Some(label)));
                }
                Err(e) => tracing::warn!(error = %e, gpu_id = device_id, "DML 会话创建失败，回退 CPU"),
            },
            Err(e) => tracing::warn!(
                error = %e,
                "DML EP 注册失败，回退 CPU（请确认 onnxruntime.dll 为 DirectML 版，含 DmlExecutionProvider）"
            ),
        }
    }
    #[cfg(not(feature = "directml"))]
    if want_gpu && !cfg.device_is_auto() {
        tracing::warn!("当前构建未启用 directml feature，device=gpu 请求被忽略，使用 CPU");
    }

    let s = builder()
        .and_then(|b| b.commit_from_file(model_path))
        .map_err(|e| HseError::EngineNotReady(format!(
            "ONNX 会话创建失败 {}: {e}（请确认 onnxruntime.dll 与 exe 同目录，或设置 HSE_ORT_DYLIB_PATH）",
            model_path.display()
        )))?;
    Ok((s, false, None))
}

/// PP-OCRv6 ONNX 识别器：det + rec 双会话常驻。
pub struct OnnxRecognizer {
    det: Session,
    rec: Session,
    char_list: Vec<String>,
    rec_batch: usize,
    /// det 前后处理参数（按档位从 inference.yml 读取，各档不同；可被配置覆盖）
    det_params: DetParams,
    /// det 尺寸策略：短边目标（0 = 模型默认策略）与像素上限
    det_short_side: u32,
    det_max_pixels: usize,
    /// 低置信度重识别开关与触发阈值
    retry_low_conf: bool,
    review_threshold: f64,
    /// 实际执行设备（日志/诊断用）
    pub using_gpu: bool,
    /// 实际 GPU 友好名称（与设置界面显卡名称一致；CPU 时为 None）
    device_name: Option<String>,
}

impl OnnxRecognizer {
    /// 加载模型并建立会话。模型缺失/DLL 缺失返回 E1008。
    pub fn new(cfg: &OnnxConfig) -> Result<Self> {
        // load-dynamic：显式指定 DLL 路径。ort 环境为进程全局，
        // 重复 commit 返回 Err（已初始化），忽略即可；首次失败会在
        // create_session 时以明确错误暴露（DLL 缺失/版本不配套）。
        // ort rc.10 源码（environment.rs）确认：
        //   init_from(path: impl ToString) -> EnvironmentBuilder  ← 直接返回，非 Result
        //   init() -> EnvironmentBuilder
        //   EnvironmentBuilder::commit(self) -> Result<bool>
        // commit 返回 Err 表示环境已初始化（进程全局），忽略即可；
        // DLL 缺失/版本不配套会在 create_session 时以明确错误暴露。
        if let Some(dylib) = resolve_ort_dylib() {
            let _ = ort::init_from(dylib.to_string_lossy().as_ref())
                .with_name("hse-onnx")
                .commit();
        } else {
            let _ = ort::init().with_name("hse-onnx").commit();
        }

        let root = resolve_model_dir(cfg);
        let det_dir = root.join(model_subdir("det", &cfg.det_tier));
        let rec_dir = root.join(model_subdir("rec", &cfg.rec_tier));
        let det_path = det_dir.join("inference.onnx");
        let rec_path = rec_dir.join("inference.onnx");
        for p in [&det_path, &rec_path] {
            if !p.is_file() {
                return Err(HseError::EngineNotReady(format!(
                    "ONNX 模型缺失: {}（请放置 PP-OCRv6 模型目录，或设置 recognition.onnx.model_dir / HSE_ONNX_MODEL_DIR）",
                    p.display()
                )));
            }
        }

        let char_list = dict::load_char_list(&rec_dir)?;
        let mut det_params = DetParams::load(&det_dir);
        // 用户覆盖 det 阈值（GUI 高级设置）
        if let Some(t) = cfg.det_thresh { det_params.thresh = t; }
        if let Some(t) = cfg.det_box_thresh { det_params.box_thresh = t; }
        let (det, det_gpu, det_name) = create_session(&det_path, cfg)?;
        let (rec, rec_gpu, rec_name) = create_session(&rec_path, cfg)?;
        let using_gpu = det_gpu && rec_gpu;
        // det/rec 均走 GPU 才算真正启用；名称用于 GUI 状态显示（与设置界面取值一致）
        let device_name = if using_gpu {
            rec_name.or(det_name).or_else(|| Some("DirectML GPU".into()))
        } else {
            None
        };

        // 字典长度与 rec 输出类别数一致性校验在首次推理时进行
        //（recognize_crops 内比对输出末维；动态 shape 下会话期无法预知）

        tracing::info!(
            det = %cfg.det_tier, rec = %cfg.rec_tier,
            chars = char_list.len(),
            device = if using_gpu { device_name.as_deref().unwrap_or("DirectML GPU") } else { "CPU" },
            "ONNX PP-OCRv6 引擎就绪"
        );
        Ok(Self {
            det, rec, char_list, rec_batch: cfg.rec_batch.max(1), det_params,
            det_short_side: cfg.det_short_side, det_max_pixels: cfg.det_max_pixels.max(10_000) as usize,
            retry_low_conf: cfg.retry_low_confidence, review_threshold: 0.7,
            using_gpu, device_name,
        })
    }

    /// 实际执行设备标签：`DirectML@<GPU 友好名称>`（与设置界面一致）或 `CPU`。
    /// det/rec 均成功注册 DML EP 才算 using_gpu，故此处反映会话建立后的真实设备；
    /// 若 DML 会话创建失败则 create_session 已回退 CPU，这里显示 CPU。
    pub fn device_label(&self) -> String {
        if self.using_gpu {
            format!("DirectML@{}", self.device_name.as_deref().unwrap_or("GPU"))
        } else {
            "CPU".into()
        }
    }

    /// 由流水线注入低置信度判定阈值（与 review_confidence_threshold 同源）。
    pub fn set_review_threshold(&mut self, t: f64) { self.review_threshold = t.clamp(0.0, 1.0); }

    /// det 输入方案：字幕条带短边策略优先，0 时退回模型默认策略（该分支无 pad）。
    fn det_plan(&self, w: usize, h: usize) -> DetResizePlan {
        self.det_plan_with_short(w, h, self.det_short_side)
    }

    fn det_plan_with_short(&self, w: usize, h: usize, short_side: u32) -> DetResizePlan {
        if short_side > 0 {
            det_resize_plan(w as u32, h as u32, short_side, self.det_max_pixels)
        } else {
            let dims = det_resize_dims_capped_px(
                w as u32, h as u32, self.det_params.resize_long, self.det_max_pixels,
            );
            DetResizePlan::new(dims, dims)
        }
    }

    /// det：彩色条带（RGB HWC，贴合 PP-OCRv6 训练分布）→ 文本框（源图坐标，阅读顺序）。
    /// `params` / `plan` 供低置信度重试传入更宽松参数与更大输入。
    fn detect_with(
        &mut self,
        rgb: &[u8],
        w: usize,
        h: usize,
        params: &DetParams,
        plan: DetResizePlan,
    ) -> Result<Vec<([geom::Pt; 4], f64)>> {
        let (cw, ch) = plan.content;
        let (rw, rh) = plan.dims;
        // 等比缩放到 content，再右/下补零到 32 倍数（不双轴拉伸）
        let resized = imgops::resize_hwc(rgb, w, h, 3, cw as usize, ch as usize);
        let padded = imgops::pad_hwc(&resized, cw as usize, ch as usize, 3, rw as usize, rh as usize);
        let input = imgops::det_normalize_chw(&padded, rw as usize, rh as usize);

        let tensor = Value::from_array((vec![1usize, 3, rh as usize, rw as usize], input))
            .map_err(|e| HseError::Image(format!("det 张量构造失败: {e}")))?;
        let outputs = self.det.run(ort::inputs!["x" => tensor])
            .map_err(|e| HseError::ServiceUnavailable(format!("det 推理失败: {e}")))?;
        let (shape, data) = outputs[0].try_extract_tensor::<f32>()
            .map_err(|e| HseError::RecognitionFormat(format!("det 输出解析失败: {e}")))?;
        // 期望 (1, 1, H, W)
        if shape.len() != 4 {
            return Err(HseError::RecognitionFormat(format!("det 输出维度异常: {shape:?}")));
        }
        let ph = shape[2] as usize;
        let pw = shape[3] as usize;
        if data.len() != pw * ph {
            return Err(HseError::RecognitionFormat(format!(
                "det 输出数据长度 {} 与 shape {shape:?} 不符", data.len()
            )));
        }
        let mut boxes = db_postprocess(data, pw, ph, w as u32, h as u32, params, plan.visible);
        sort_boxes_reading_order(&mut boxes);
        Ok(boxes)
    }

    /// rec：批量识别**彩色**裁剪图，返回 (text, confidence) 顺序与输入一致。
    /// crops 元素为 (RGB HWC 数据, w, h)。
    fn recognize_crops(&mut self, crops: &[(Vec<u8>, usize, usize)]) -> Result<Vec<(String, f64)>> {
        let mut results = Vec::with_capacity(crops.len());
        for chunk in crops.chunks(self.rec_batch) {
            // 每图目标宽（保持纵横比、高 48），批内统一补到最大宽；
            // RGB→CHW 张量一步完成（零中间拷贝）
            let widths: Vec<(usize, usize)> = chunk.iter().map(|(_, cw, ch)| {
                let (cw, ch) = ((*cw).max(1), (*ch).max(1));
                let target_w = rec_target_width(cw, ch);
                let resized_w = target_w.min(((REC_IMG_H as f64 * cw as f64 / ch as f64).ceil() as usize).max(1));
                (resized_w, target_w)
            }).collect();
            let max_w = widths.iter().map(|&(_, tw)| tw).max().unwrap_or(REC_IMG_W);
            let n = chunk.len();
            let batch = imgops::rec_batch_rgb_to_chw(chunk, REC_IMG_H, max_w, &widths);
            let tensor = Value::from_array((vec![n, 3, REC_IMG_H, max_w], batch))
                .map_err(|e| HseError::Image(format!("rec 张量构造失败: {e}")))?;
            let outputs = self.rec.run(ort::inputs!["x" => tensor])
                .map_err(|e| HseError::ServiceUnavailable(format!("rec 推理失败: {e}")))?;
            let (shape, data) = outputs[0].try_extract_tensor::<f32>()
                .map_err(|e| HseError::RecognitionFormat(format!("rec 输出解析失败: {e}")))?;
            // 期望 (N, T, C)
            if shape.len() != 3 || shape[0] as usize != n {
                return Err(HseError::RecognitionFormat(format!("rec 输出维度异常: {shape:?}")));
            }
            let t_len = shape[1] as usize;
            let c_len = shape[2] as usize;
            if data.len() != n * t_len * c_len {
                return Err(HseError::RecognitionFormat(format!(
                    "rec 输出数据长度 {} 与 shape {shape:?} 不符", data.len()
                )));
            }
            if c_len != self.char_list.len() {
                return Err(HseError::RecognitionFormat(format!(
                    "rec 输出类别数 {c_len} 与字典长度 {} 不一致", self.char_list.len()
                )));
            }
            for i in 0..n {
                let probs = &data[i * t_len * c_len..(i + 1) * t_len * c_len];
                results.push(dict::ctc_greedy_decode(probs, t_len, c_len, &self.char_list));
            }
        }
        Ok(results)
    }

    /// 文本框 → 彩色裁剪图列表（退化框用中性灰 1x1 占位，保持索引对齐）。
    fn make_crops(rgb: &[u8], w: usize, h: usize, boxes: &[([geom::Pt; 4], f64)]) -> Vec<(Vec<u8>, usize, usize)> {
        let mut crops = Vec::with_capacity(boxes.len());
        for (quad, _) in boxes {
            match geom::crop_rotate_rgb(rgb, w, h, quad) {
                Some(c) => crops.push(c),
                // 退化框占位（中性灰 1x1，避免纯色块被误识别），保持索引对齐
                None => crops.push((vec![128u8; 3], 1, 1)),
            }
        }
        crops
    }

    /// 拼接一条条带内各文本框的 rec 结果并取平均置信度（与旧 rec_boxes 完全同语义）。
    fn join_rec_texts(texts: Vec<(String, f64)>) -> (String, f64) {
        let mut joined = String::new();
        let mut conf_sum = 0.0;
        let mut conf_n = 0usize;
        for (text, conf) in texts {
            if text.trim().is_empty() { continue; }
            if !joined.is_empty() { joined.push('\n'); }
            joined.push_str(text.trim());
            conf_sum += conf;
            conf_n += 1;
        }
        let conf = if conf_n > 0 { conf_sum / conf_n as f64 } else { 0.0 };
        (joined, conf)
    }

    /// 文本框 → 彩色裁剪 → 批量 rec → 拼接文本 + 平均置信度。
    fn rec_boxes(&mut self, rgb: &[u8], w: usize, h: usize, boxes: &[([geom::Pt; 4], f64)]) -> Result<(String, f64)> {
        if boxes.is_empty() {
            return Ok((String::new(), 0.0));
        }
        let crops = Self::make_crops(rgb, w, h, boxes);
        let texts = self.recognize_crops(&crops)?;
        Ok(Self::join_rec_texts(texts))
    }

    /// 低置信度重试：阈值放宽（thresh×0.6 / box_thresh×0.75），短边放大 1.5 倍；
    /// 取置信度更高结果。与批量路径共用，保持单张/批量行为一致。
    fn maybe_retry(
        &mut self,
        rgb: &[u8],
        w: usize,
        h: usize,
        params: &DetParams,
        plan: DetResizePlan,
        boxes_empty: bool,
        text: String,
        conf: f64,
    ) -> Result<(String, f64)> {
        let need_retry = self.retry_low_conf && (boxes_empty || conf < self.review_threshold);
        if !need_retry {
            return Ok((text, conf));
        }
        let mut p2 = *params;
        p2.thresh = (params.thresh * 0.6).max(0.05);
        p2.box_thresh = (params.box_thresh * 0.75).max(0.1);
        let short2 = if self.det_short_side > 0 { (self.det_short_side as f64 * 1.5) as u32 } else { 0 };
        let plan2 = self.det_plan_with_short(w, h, short2);
        if plan2 == plan && p2 == *params {
            return Ok((text, conf));
        }
        let boxes2 = self.detect_with(rgb, w, h, &p2, plan2)?;
        let (text2, conf2) = self.rec_boxes(rgb, w, h, &boxes2)?;
        if conf2 > conf || (text.is_empty() && !text2.is_empty()) {
            tracing::debug!(conf1 = conf, conf2 = conf2, "低置信度重试取得更优结果");
            Ok((text2, conf2))
        } else {
            Ok((text, conf))
        }
    }

    /// 单张**彩色**条带 → 拼接文本 + 平均置信度（逐张回退路径/兼容入口）。
    fn recognize_rgb(&mut self, rgb: &[u8], w: usize, h: usize) -> Result<(String, f64)> {
        let plan = self.det_plan(w, h);
        let params = self.det_params;
        let boxes = self.detect_with(rgb, w, h, &params, plan)?;
        let (text, conf) = self.rec_boxes(rgb, w, h, &boxes)?;
        self.maybe_retry(rgb, w, h, &params, plan, boxes.is_empty(), text, conf)
    }

    /// 跨条带批量识别核心：先对整批条带逐张 det/裁剪，再把**所有条带的文本框**
    /// 合并后按 `rec_batch` 统一分块送入 rec 模型（批内跨条带边界），
    /// 最后逐条带拼接文本并做低置信度重试。取消信号在每个条带与每个 rec 批间检查。
    fn recognize_strip_batch_onnx(
        &mut self,
        images: &[image::RgbImage],
        cancel: &CancelToken,
    ) -> Result<Vec<Vec<CellText>>> {
        struct Pending {
            boxes: Vec<([geom::Pt; 4], f64)>,
            start: usize,
            end: usize,
            w: usize,
            h: usize,
            plan: DetResizePlan,
            params: DetParams,
        }
        // 1) 逐条带 det + 裁剪，裁剪图按条带顺序拼接为一条连续列表
        let mut states: Vec<Option<Pending>> = Vec::with_capacity(images.len());
        let mut all_crops: Vec<(Vec<u8>, usize, usize)> = Vec::new();
        for img in images {
            cancel.check()?;
            let (w, h) = (img.width() as usize, img.height() as usize);
            if w == 0 || h == 0 {
                states.push(None);
                continue;
            }
            let plan = self.det_plan(w, h);
            let params = self.det_params;
            let boxes = self.detect_with(img.as_raw(), w, h, &params, plan)?;
            let start = all_crops.len();
            if !boxes.is_empty() {
                all_crops.extend(Self::make_crops(img.as_raw(), w, h, &boxes));
            }
            let end = all_crops.len();
            states.push(Some(Pending { boxes, start, end, w, h, plan, params }));
        }
        // 2) 全部条带的文本框一起按 rec_batch 分块推理（真正的识别批大小）
        let mut rec_texts: Vec<(String, f64)> = Vec::with_capacity(all_crops.len());
        for chunk in all_crops.chunks(self.rec_batch) {
            cancel.check()?;
            rec_texts.extend(self.recognize_crops(chunk)?);
        }
        // 3) 逐条带回填 + 低置信度重试
        let mut out: Vec<Vec<CellText>> = Vec::with_capacity(images.len());
        for (idx, st) in states.into_iter().enumerate() {
            cancel.check()?;
            let Some(st) = st else {
                out.push(vec![CellText { row: 1, col: 1, text: String::new(), confidence: None }]);
                continue;
            };
            let texts: Vec<(String, f64)> = rec_texts[st.start..st.end].to_vec();
            let (text, conf) = Self::join_rec_texts(texts);
            let (text, conf) = self.maybe_retry(
                images[idx].as_raw(), st.w, st.h, &st.params, st.plan, st.boxes.is_empty(), text, conf,
            )?;
            let confidence = if text.is_empty() { None } else { Some(conf.clamp(0.0, 1.0)) };
            out.push(vec![CellText { row: 1, col: 1, text, confidence }]);
        }
        Ok(out)
    }
}

impl Recognizer for OnnxRecognizer {
    /// 逐条带模式（1x1 网格）。多格网格输入直接拒绝——
    /// 流水线在 runtime=onnx 时强制 grid.enabled=false，不应出现此情况。
    fn recognize(&mut self, image_png: &[u8], rows: u32, cols: u32) -> Result<Vec<CellText>> {
        if rows != 1 || cols != 1 {
            return Err(HseError::ConfigInvalid(
                "onnx 引擎仅支持逐条带（1x1）模式，请保持 grid.enabled=false（runtime=onnx 时流水线自动设置）".into(),
            ));
        }
        // 保留真彩色；灰度 PNG 输入时 to_rgb8 三通道复制，向后兼容。
        let img = image::load_from_memory(image_png)
            .map_err(|e| HseError::Image(format!("条带 PNG 解码失败: {e}")))?
            .to_rgb8();
        let (w, h) = (img.width() as usize, img.height() as usize);
        if w == 0 || h == 0 {
            return Ok(vec![CellText { row: 1, col: 1, text: String::new(), confidence: None }]);
        }
        let (text, conf) = self.recognize_rgb(img.as_raw(), w, h)?;
        // 先算 confidence 再 move text：否则 text 被移入结构体后
        // 同一表达式里再借用判空会触发 E0382（borrow of moved value）。
        let confidence = if text.is_empty() { None } else { Some(conf.clamp(0.0, 1.0)) };
        Ok(vec![CellText { row: 1, col: 1, text, confidence }])
    }

    fn supports_strip_batch(&self) -> bool { true }

    fn recognize_strip_batch(
        &mut self,
        images: &[image::RgbImage],
        cancel: &CancelToken,
    ) -> Result<Vec<Vec<CellText>>> {
        self.recognize_strip_batch_onnx(images, cancel)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn det_dims_round128() {
        // 与 VSE onnx_ocr.py `_det_predict` 逐位一致：先按长边 960 求比例，
        // 再对宽高各自 **向上** 取 128 倍数 —— 960 本身不是 128 的倍数，
        // (960+127)//128*128 = 1024，故结果是 1024 而非 960。
        // 1920x1080 → 960x540 → 1024x640
        assert_eq!(det_resize_dims(1920, 1080), (1024, 640));
        // 小图放大：320x40 → ratio 3 → 960x120 → 1024x128
        assert_eq!(det_resize_dims(320, 40), (1024, 128));
        // 方形：100x100 → 960x960 → 1024x1024
        assert_eq!(det_resize_dims(100, 100), (1024, 1024));
    }

    #[test]
    fn db_postprocess_synthetic() {
        // 40x20 概率图，中央 (5,5)-(35,15) 高概率矩形 → 应出一个框
        let (pw, ph) = (40, 20);
        let mut pred = vec![0.0f32; pw * ph];
        for y in 5..=15 {
            for x in 5..=35 {
                pred[y * pw + x] = 0.9;
            }
        }
        let boxes = db_postprocess(&pred, pw, ph, 80, 40, &DetParams::default(), (1.0, 1.0));
        assert_eq!(boxes.len(), 1);
        let (q, score) = &boxes[0];
        assert!(*score > 0.8);
        // 源图坐标放大 2 倍 + unclip 扩张：框应覆盖 (10,10)-(70,30) 附近
        assert!(q[0].0 <= 12.0 && q[0].1 <= 12.0, "quad={q:?}");
        assert!(q[2].0 >= 66.0 && q[2].1 >= 28.0, "quad={q:?}");
    }

    #[test]
    fn db_postprocess_low_score_rejected() {
        // 概率 0.35 > thresh 但 box_score < 0.6 → 拒绝
        let (pw, ph) = (30, 10);
        let mut pred = vec![0.0f32; pw * ph];
        for y in 2..=7 {
            for x in 2..=27 {
                pred[y * pw + x] = 0.35;
            }
        }
        let boxes = db_postprocess(&pred, pw, ph, 30, 10, &DetParams::default(), (1.0, 1.0));
        assert!(boxes.is_empty());
    }

    #[test]
    fn det_params_differ_by_tier() {
        // small：显式 resize_long=960 + 0.3/0.6/1.5/1000
        let small = "PreProcess:\n  transform_ops:\n  - DetResizeForTest:\n      resize_long: 960\nPostProcess:\n  name: DBPostProcess\n  thresh: 0.3\n  box_thresh: 0.6\n  max_candidates: 1000\n  unclip_ratio: 1.5\n";
        let p = DetParams::from_yml(small);
        assert_eq!(p, DetParams { thresh: 0.3, box_thresh: 0.6, unclip_ratio: 1.5, max_candidates: 1000, resize_long: Some(960) });
        // tiny：DetResizeForTest 为 null（无 resize_long）+ 0.2/0.4/1.4/3000
        let tiny = "PreProcess:\n  transform_ops:\n  - DetResizeForTest: null\nPostProcess:\n  box_thresh: 0.4\n  max_candidates: 3000\n  name: DBPostProcess\n  thresh: 0.2\n  unclip_ratio: 1.4\n";
        let p = DetParams::from_yml(tiny);
        assert_eq!((p.thresh, p.box_thresh, p.unclip_ratio, p.max_candidates), (0.2, 0.4, 1.4, 3000));
        assert_eq!(p.resize_long, None, "tiny 无 resize_long，走默认 736/min 分支");
        // medium：0.2/0.45/1.4/3000，DetResizeForTest 同为 null
        let medium = "PreProcess:\n  transform_ops:\n  - DetResizeForTest: null\nPostProcess:\n  box_thresh: 0.45\n  max_candidates: 3000\n  name: DBPostProcess\n  thresh: 0.2\n  unclip_ratio: 1.4\n";
        let p = DetParams::from_yml(medium);
        assert_eq!((p.thresh, p.box_thresh, p.unclip_ratio, p.max_candidates), (0.2, 0.45, 1.4, 3000));
        assert_eq!(p.resize_long, None);
        // 回归：`- DetResizeForTest: null` 必须把 resize_long 置 None，
        // 不能保留默认 Some(960)（否则 tiny/medium 走错缩放分支）。
        // CRLF 行尾同样成立。
        let crlf = "PreProcess:\r\n  - DetResizeForTest: null\r\nPostProcess:\r\n  thresh: 0.2\r\n";
        assert_eq!(DetParams::from_yml(crlf).resize_long, None);
        // 完全没有 DetResizeForTest 算子时保留默认兜底
        assert_eq!(DetParams::from_yml("Global:\n  model_name: x\n"), DetParams::default());
    }

    #[test]
    fn det_resize_two_branches() {
        // small 分支：可放大，宽高各自向上取 128 倍（960 → 1024）
        assert_eq!(det_resize_dims_with(320, 40, Some(960)), (1024, 128));
        assert_eq!(det_resize_dims_with(1920, 1080, Some(960)), (1024, 640));
        // None 分支：短边 ≥736 不缩放，仅就近取 32 倍（1080/32=33.75 → 34*32=1088）
        assert_eq!(det_resize_dims_with(1920, 1080, None), (1920, 1088));
        // None 分支：短边 <736 放大到 736（800x600 → ratio 1.2267 → 981x736 → 992x736）
        assert_eq!(det_resize_dims_with(800, 600, None), (992, 736));
        // 极端细长条带在 None 分支会被放大到极大尺寸（下方 cap 逻辑负责收敛）
        let (w, h) = det_resize_dims_with(720, 60, None);
        assert_eq!(h, 736);
        assert!(w > 8000);
    }

    #[test]
    fn det_dims_capped_for_long_strip() {
        // 细长条带上限保护：面积不超过配置上限，且保持 32 倍数与纵横比近似
        let (w, h) = det_resize_dims_capped(720, 60, None);
        assert!((w as usize) * (h as usize) <= DET_MAX_PIXELS, "{w}x{h}");
        assert_eq!(w % 32, 0);
        assert_eq!(h % 32, 0);
        // small 档正常尺寸不受 cap 影响（1024x640 = 65 万像素，低于上限）
        assert_eq!(det_resize_dims_capped(1920, 1080, Some(960)), (1024, 640));
        assert_eq!(det_resize_dims_capped(320, 40, Some(960)), (1024, 128));
        // 自定义上限同样生效
        let (w2, h2) = det_resize_dims_capped_px(720, 60, None, 4_200_000);
        assert_eq!((w2, h2), (7072, 576));
    }

    #[test]
    fn det_strip_short_side_strategy() {
        // 720x60 短边 60 ≥ 48：不放大的 content 720x60，pad 后 dims 736x64
        assert_eq!(det_resize_strip(720, 60, 48, 1_500_000), (736, 64));
        // 矮条带 720x30：放大 1.6 倍 → content 1152x48，pad 后 1152x64
        assert_eq!(det_resize_strip(720, 30, 48, 1_500_000), (1152, 64));
        // short_side=0：不放大
        assert_eq!(det_resize_strip(720, 60, 0, 1_500_000), (736, 64));
        // 极端细长在像素上限内收敛
        let (w, h) = det_resize_strip(4000, 20, 48, 1_500_000);
        assert!((w as usize) * (h as usize) <= 1_500_000, "{w}x{h}");
        assert_eq!(w % 32, 0);
        assert_eq!(h % 32, 0);
        // 全帧尺寸不放大（短边 1080 ≥ 48），但 pad 后 1920x1088=209 万像素超上限
        // → 解析式等比回缩 + 迭代微调，结果只需满足 32 倍数与像素上限
        // onnx 档只喂字幕条带，此分支仅防误用全帧时爆内存。
        let (w2, h2) = det_resize_strip(1920, 1080, 48, 1_500_000);
        assert_eq!(w2 % 32, 0);
        assert_eq!(h2 % 32, 0);
        assert!((w2 as usize) * (h2 as usize) <= 1_500_000);
    }

    /// 等比缩放 + 右/下 pad，画面纵横比严格保持。
    #[test]
    fn det_resize_plan_keeps_aspect_ratio() {
        let p = det_resize_plan(720, 60, 48, 1_500_000);
        assert_eq!(p.content, (720, 60));
        assert_eq!(p.dims, (736, 64));
        assert_eq!(p.visible, (720.0 / 736.0, 60.0 / 64.0));
        assert_eq!(p.dims.0 % 32, 0);
        assert_eq!(p.dims.1 % 32, 0);
        assert!(p.visible.0 > 0.0 && p.visible.0 <= 1.0);
        assert!(p.visible.1 > 0.0 && p.visible.1 <= 1.0);
        // content 与源图同纵横比
        assert_eq!(p.content.0 as f64 / p.content.1 as f64, 720.0 / 60.0);
        assert!((p.dims.0 as f64 / p.dims.1 as f64 - 12.0).abs() > 0.1, "pad 区不参与画面");

        // 短边放大：ratio=1.6，content 两轴同倍率
        let q = det_resize_plan(720, 30, 48, 1_500_000);
        assert_eq!(q.content, (1152, 48));
        assert_eq!(q.dims, (1152, 64));
        assert_eq!(q.visible, (1.0, 0.75));
        assert_eq!(q.content.0 as f64 / q.content.1 as f64, 24.0);
    }

    /// 像素上限按 pad 后输入校验，且回缩仍是等比。
    #[test]
    fn det_resize_plan_cap_converges_equally() {
        let q = det_resize_plan(1920, 1080, 48, 1_500_000);
        assert_eq!(q.dims.0 % 32, 0);
        assert_eq!(q.dims.1 % 32, 0);
        assert!((q.dims.0 as usize) * (q.dims.1 as usize) <= 1_500_000);
        assert!((q.content.0 as f64 / q.content.1 as f64 - 1920.0 / 1080.0).abs() < 0.01);
        // 极端细长：不超上限，content 严格等比
        let r = det_resize_plan(4000, 20, 48, 1_500_000);
        assert_eq!(r.content, (9600, 48));
        assert_eq!(r.dims, (9600, 64));
        assert!((r.dims.0 as usize) * (r.dims.1 as usize) <= 1_500_000);
        // 退化输入不 panic
        // 退化 0x0 输入：按 1x1 放大到短边 48，pad 后 64x64
        assert_eq!(det_resize_plan(0, 0, 48, 0).dims, (64, 64));
    }

    /// pad 区不产框，有效区框坐标按 visible 正确映射。
    #[test]
    fn db_postprocess_padding_ignored_and_scaled() {
        let (pw, ph) = (40, 20);
        let p = DetParams::default();
        // 高概率矩形完全落在右侧 pad 区（visible.0=0.75 → 有效列 <30）
        let mut pad_only = vec![0.0f32; pw * ph];
        for y in 5..=15 {
            for x in 32..=38 { pad_only[y * pw + x] = 0.9; }
        }
        let b_pad = db_postprocess(&pad_only, pw, ph, 80, 40, &p, (0.75, 1.0));
        assert!(b_pad.is_empty(), "右/下 pad 区不得产生任何框");

        // 同一矩形放在有效区：visible.0=0.75 → scale_w = 80/(40*0.75) ≈ 2.667
        let mut inside = vec![0.0f32; pw * ph];
        for y in 5..=15 {
            for x in 5..=25 { inside[y * pw + x] = 0.9; }
        }
        let b_scaled = db_postprocess(&inside, pw, ph, 80, 40, &p, (0.75, 1.0));
        let b_plain = db_postprocess(&inside, pw, ph, 80, 40, &p, (1.0, 1.0));
        assert_eq!(b_scaled.len(), 1);
        assert_eq!(b_plain.len(), 1);
        let max_x = |q: &[geom::Pt; 4]| q.iter().map(|v| v.0).fold(f64::NEG_INFINITY, f64::max);
        assert!(max_x(&b_scaled[0].0) > max_x(&b_plain[0].0),
            "含 pad 时有效区应映射到更宽的源坐标范围");
    }

    /// pad_hwc 只在右/下补零，内容逐字节不变。
    #[test]
    fn pad_hwc_only_right_and_bottom() {
        let src: Vec<u8> = (0..(2 * 2 * 3)).map(|i| (i + 1) as u8).collect();
        let out = imgops::pad_hwc(&src, 2, 2, 3, 4, 3);
        assert_eq!(out.len(), 4 * 3 * 3);
        // 左上 2x2 内容不变
        for y in 0..2 {
            for x in 0..2 {
                for c in 0..3 {
                    assert_eq!(out[(y * 4 + x) * 3 + c], src[(y * 2 + x) * 3 + c]);
                }
            }
        }
        // 右侧 pad 列与底部 pad 行全 0
        for y in 0..2 {
            for x in 2..4 {
                for c in 0..3 { assert_eq!(out[(y * 4 + x) * 3 + c], 0); }
            }
        }
        assert!(out[(2 * 4 * 3)..].iter().all(|&v| v == 0));
        // 尺寸相同则原样返回
        assert_eq!(imgops::pad_hwc(&src, 2, 2, 3, 2, 2), src);
    }

    /// 左上角 (x,y) + 宽 w 高 h 的矩形框（与 mini_boxes 的点序一致）
    fn rect(x: f64, y: f64, w: f64, h: f64) -> ([geom::Pt; 4], f64) {
        ([(x, y), (x + w, y), (x + w, y + h), (x, y + h)], 0.9)
    }

    #[test]
    fn reading_order_two_lines() {
        let mk = |x: f64, y: f64| rect(x, y, 40.0, 10.0);
        // 乱序：第二行左、第一行右、第一行左
        let mut boxes = vec![mk(0.0, 30.0), mk(50.0, 0.0), mk(0.0, 0.0)];
        sort_boxes_reading_order(&mut boxes);
        assert_eq!(boxes[0].0[0], (0.0, 0.0));
        assert_eq!(boxes[1].0[0], (50.0, 0.0));
        assert_eq!(boxes[2].0[0], (0.0, 30.0));
    }

    /// 非全序比较器会构成 A<B<C<A 三元环；新算法对任意输入排列结果一致。
    /// A(10) → C(12) 同行，B(22) 另起一行。
    /// 故顺序 = 行1 按 x [C(cx40), A(cx60)] + 行2 [B(cx20)]。
    #[test]
    fn reading_order_non_transitive_counterexample() {
        let a = rect(40.0, 0.0, 40.0, 20.0);
        let b = rect(0.0, 12.0, 40.0, 20.0);
        let c = rect(20.0, 2.0, 40.0, 20.0);
        // 六种输入排列都必须得到同一结果（确定性）
        let perms = [
            vec![a, b, c], vec![a, c, b], vec![b, a, c],
            vec![b, c, a], vec![c, a, b], vec![c, b, a],
        ];
        for mut boxes in perms {
            sort_boxes_reading_order(&mut boxes);
            assert_eq!(boxes[0].0[0], (20.0, 2.0), "行1 左 = C");
            assert_eq!(boxes[1].0[0], (40.0, 0.0), "行1 右 = A");
            assert_eq!(boxes[2].0[0], (0.0, 12.0), "行2 = B");
        }
    }

    /// 同一行碎片 y 有轻微抖动时仍严格按 x 从左到右，不出现倒序。
    #[test]
    fn reading_order_same_line_fragments_with_y_jitter() {
        // 「当数字浪潮遇见」+「千年营造智慧」被切成 4 段，y 抖动 ±3
        let mut boxes = vec![
            rect(300.0, 21.0, 90.0, 26.0), // 段4（最右）
            rect(0.0,   18.0, 95.0, 30.0), // 段1（最左）
            rect(200.0, 23.0, 95.0, 24.0), // 段3
            rect(100.0, 19.0, 95.0, 28.0), // 段2
        ];
        sort_boxes_reading_order(&mut boxes);
        let xs: Vec<f64> = boxes.iter().map(|b| b.0[0].0).collect();
        assert_eq!(xs, vec![0.0, 100.0, 200.0, 300.0]);
    }

    /// 多行 + 行内乱序 + 行间 y 接近，验证不跨行串序。
    #[test]
    fn reading_order_multi_line_stable() {
        let mut boxes = vec![
            rect(120.0, 40.0, 60.0, 20.0), // 行2 右
            rect(0.0,   0.0,  60.0, 20.0), // 行1 左
            rect(120.0, 0.0,  60.0, 20.0), // 行1 右
            rect(0.0,   40.0, 60.0, 20.0), // 行2 左
            rect(60.0,  0.0,  60.0, 20.0), // 行1 中
        ];
        sort_boxes_reading_order(&mut boxes);
        let coords: Vec<(f64, f64)> = boxes.iter().map(|b| b.0[0]).collect();
        assert_eq!(coords, vec![
            (0.0, 0.0), (60.0, 0.0), (120.0, 0.0),
            (0.0, 40.0), (120.0, 40.0),
        ]);
    }

    /// 排序不得丢框/改分：输出是输入的排列，score 一一对应。
    #[test]
    fn reading_order_is_permutation() {
        let mut boxes = vec![
            (rect(50.0, 5.0, 30.0, 18.0).0, 0.71),
            (rect(10.0, 2.0, 30.0, 20.0).0, 0.82),
            (rect(90.0, 8.0, 30.0, 16.0).0, 0.93),
        ];
        let mut scores: Vec<f64> = boxes.iter().map(|b| b.1).collect();
        scores.sort_by(|a, b| a.partial_cmp(b).unwrap());
        sort_boxes_reading_order(&mut boxes);
        let mut after: Vec<f64> = boxes.iter().map(|b| b.1).collect();
        after.sort_by(|a, b| a.partial_cmp(b).unwrap());
        assert_eq!(scores, after);
        assert_eq!(boxes.len(), 3);
        // 空/单元素不 panic
        sort_boxes_reading_order(&mut []);
        let mut one = vec![rect(0.0, 0.0, 10.0, 10.0)];
        sort_boxes_reading_order(&mut one);
        assert_eq!(one.len(), 1);
    }

    #[test]
    fn rec_width_rules() {
        // 短文本：保持 320 基准
        assert_eq!(rec_target_width(100, 48), 320);
        // 长文本：按纵横比扩展
        assert_eq!(rec_target_width(960, 48), 960);
        // 超长：cap 3200
        assert_eq!(rec_target_width(10000, 48), 3200);
    }

    #[test]
    fn model_subdir_names() {
        assert_eq!(model_subdir("det", "small"), "PP-OCRv6_small_det_onnx");
        assert_eq!(model_subdir("rec", "tiny"), "PP-OCRv6_tiny_rec_onnx");
    }
}

/// ONNX 端到端集成测试（需真实 DLL + 模型，CI 冒烟门禁专用）。
/// 运行：cargo test -p hse-recognize -- --ignored
/// 环境：ORT_DYLIB_PATH 指向 onnxruntime.dll（1.22.x），
///       HSE_ONNX_MODEL_DIR 指向含 PP-OCRv6_small_{det,rec}_onnx 的目录。
#[cfg(test)]
mod integration {
    use super::*;

    /// CI 通过环境变量注入模型目录与档位，使同一套冒烟能逐档运行。
    /// 三档的 det 后处理参数与 rec 字典长度互不相同，必须分别验证。
    fn cfg_from_env() -> OnnxConfig {
        let mut cfg = OnnxConfig::default();
        if let Ok(d) = std::env::var("HSE_ONNX_MODEL_DIR") {
            cfg.model_dir = Some(d);
        }
        if let Ok(t) = std::env::var("HSE_ONNX_DET_TIER") {
            cfg.det_tier = t;
        }
        if let Ok(t) = std::env::var("HSE_ONNX_REC_TIER") {
            cfg.rec_tier = t;
        }
        eprintln!("smoke 档位: det={} rec={}", cfg.det_tier, cfg.rec_tier);
        cfg
    }

    /// 合成一张"字幕条带"：白底 + 黑色粗横条（模拟文字笔画密集区）。
    /// 不校验具体文字（合成图无真实字形），只验证全链路：
    /// 会话建立 → det 概率图 → DB 后处理出框 → rec 推理 → CTC 解码不崩溃、
    /// 输出结构合法。真实文字精度由 M-F 测试集验收。
    #[test]
    #[ignore = "需要 onnxruntime.dll 与 PP-OCRv6 模型（CI 冒烟测试运行）"]
    fn onnx_pipeline_smoke() {
        let cfg = cfg_from_env();
        let mut rec = OnnxRecognizer::new(&cfg)
            .expect("引擎构建失败：检查 ORT_DYLIB_PATH / HSE_ONNX_MODEL_DIR");

        // 720x60 **彩色**深底，中央画两条亮色横带（模拟两行字幕笔画区域）。
        // 彩色冒烟图，与 M1→M2→M4 真实链路一致。
        let (w, h) = (720usize, 60usize);
        let mut img = image::RgbImage::from_pixel(w as u32, h as u32, image::Rgb([28u8, 32, 40]));
        for y in 10..22 {
            for x in 60..660 {
                if (x / 7 + y) % 3 != 0 { // 断续笔画，避免实心块被 DB 判为背景纹理
                    img.put_pixel(x, y, image::Rgb([245u8, 245, 235]));
                }
            }
        }
        for y in 36..48 {
            for x in 100..620 {
                if (x / 5 + y) % 3 != 0 {
                    img.put_pixel(x, y, image::Rgb([250u8, 220, 90])); // 黄字，验证颜色通道保真
                }
            }
        }
        let mut png: Vec<u8> = Vec::new();
        img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).unwrap();

        let cells = rec.recognize(&png, 1, 1).expect("识别失败");
        assert_eq!(cells.len(), 1);
        assert_eq!((cells[0].row, cells[0].col), (1, 1));
        if let Some(c) = cells[0].confidence {
            assert!((0.0..=1.0).contains(&c));
        }
        eprintln!("smoke 输出: text={:?} conf={:?}", cells[0].text, cells[0].confidence);

        // 多格网格必须被拒绝（逐条带约束）
        assert!(rec.recognize(&png, 3, 10).is_err());
    }

    /// 空白条带：应返回空文本而非报错（无字幕帧路径）。
    #[test]
    #[ignore = "需要 onnxruntime.dll 与 PP-OCRv6 模型（CI 冒烟测试运行）"]
    fn onnx_blank_strip() {
        let cfg = cfg_from_env();
        let mut rec = OnnxRecognizer::new(&cfg).expect("引擎构建失败");
        let img = image::RgbImage::from_pixel(720, 60, image::Rgb([255u8, 255, 255]));
        let mut png: Vec<u8> = Vec::new();
        img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).unwrap();
        let cells = rec.recognize(&png, 1, 1).expect("空白条带不应报错");
        assert!(cells[0].text.trim().is_empty(), "空白条带应无文本: {:?}", cells[0].text);
    }
}