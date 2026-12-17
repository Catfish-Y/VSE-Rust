//! hse-recognize: M4 识别层（FR-M4-01~06）。
//!
//! 引擎可插拔：
//! - openai: 外部 OpenAI 兼容 API（vLLM / Ollama / llama-server 均可）
//! - llama-server: 本地 sidecar 常驻（自动拉起 llama-server，健康检查，崩溃重启）
//! - onnx: PP-OCRv6 快速档（M-C1）：本地 det+rec 双模型，逐条带识别，
//!   CPU 先行、directml feature 可选 GPU；几何/解码全部纯 Rust。

pub mod dict;
pub mod geom;
pub mod gpu;
pub mod imgops;
pub mod onnx;
pub mod openai;
pub mod prompt;
pub mod sidecar;

use std::collections::HashMap;
use std::path::Path;

use hse_core::cancel::CancelToken;
use hse_core::config::RecognitionConfig;
use hse_core::contract::{CellText, GridEntry, GridSet, RecognitionResult, RecognizedStrip};
use hse_core::error::{HseError, Result};
use hse_core::workdir::WorkDir;
use image::RgbImage;

/// 统一识别接口：输入网格图，输出逐格文本。
pub trait Recognizer {
    fn recognize(&mut self, image_png: &[u8], rows: u32, cols: u32) -> Result<Vec<CellText>>;

    /// 是否支持跨条带批量识别（1×1 RGB 条带图）。
    /// ONNX 引擎为 true：驱动按 `rec_batch` 成批传入，批量跨条带生效；
    /// 外部 VLM/API 引擎保持 false（逐张走 PNG 接口）。
    fn supports_strip_batch(&self) -> bool { false }

    /// 批量识别一批 1×1 条带图（RGB8），返回顺序与输入一致。
    /// 默认实现逐张编码 PNG 后调用 [`Recognizer::recognize`]。
    fn recognize_strip_batch(
        &mut self,
        images: &[RgbImage],
        cancel: &CancelToken,
    ) -> Result<Vec<Vec<CellText>>> {
        let mut out = Vec::with_capacity(images.len());
        for img in images {
            cancel.check()?;
            let mut png = Vec::new();
            image::DynamicImage::ImageRgb8(img.clone())
                .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
                .map_err(|e| HseError::Image(format!("条带 PNG 编码失败: {e}")))?;
            out.push(self.recognize(&png, 1, 1)?);
        }
        Ok(out)
    }
}

/// 引擎句柄：持有 sidecar 进程所有权，确保其生命周期覆盖整个 M4 阶段。
pub struct EngineHandle {
    pub recognizer: Box<dyn Recognizer>,
    /// 实际执行设备标签（GPU 友好名称 / CPU / 外部服务），供 GUI 状态显示。
    pub runtime_label: String,
    _sidecar: Option<sidecar::Sidecar>,
}

/// 按配置构建引擎。llama-server 模式会拉起常驻 sidecar 并保活至句柄释放。
/// `log_dir` 为 None 时不写 sidecar 日志（内存模式）。
pub fn build_recognizer(cfg: &RecognitionConfig, log_dir: Option<&Path>) -> Result<EngineHandle> {
    match cfg.runtime.as_str() {
        "openai" => Ok(EngineHandle {
            recognizer: Box::new(openai::OpenAiClient::new(cfg, cfg.endpoint.clone())?),
            runtime_label: "OpenAI 兼容 API".into(),
            _sidecar: None,
        }),
        "llama-server" => {
            let sc = sidecar::Sidecar::start(cfg, log_dir)?;
            let client = openai::OpenAiClient::new(cfg, sc.endpoint())?;
            Ok(EngineHandle {
                recognizer: Box::new(client),
                runtime_label: "llama-server（本地 VLM）".into(),
                _sidecar: Some(sc),
            })
        }
        "onnx" => {
            let mut r = onnx::OnnxRecognizer::new(&cfg.onnx)?;
            r.set_review_threshold(cfg.review_confidence_threshold);
            let runtime_label = r.device_label();
            Ok(EngineHandle { recognizer: Box::new(r), runtime_label, _sidecar: None })
        }
        other => Err(HseError::ConfigInvalid(format!("未知 runtime: {other}"))),
    }
}

/// M4 主流程：逐网格识别 → Schema 校验 → missing 标记 → 低置信度标记 → results.json。
/// 单网格失败重试 3 次；仍失败且配置了备用端点则切换（FR-M4-06 / FR-ERR-06），
/// 无备用时抛出最后一个错误，不静默丢弃。
///
/// ONNX 逐条带模式（`supports_strip_batch()==true`）按 `rec_batch` 成批识别，
/// 批内跨条带合并 rec 调用让「识别批大小」真正生效；每批/每条带检查 `cancel`。
pub fn recognize_grids(
    grids: &GridSet,
    cfg: &RecognitionConfig,
    wd: &WorkDir,
    recognizer: &mut dyn Recognizer,
    cancel: &CancelToken,
    progress: impl FnMut(f64),
) -> Result<RecognitionResult> {
    recognize_grids_impl(grids, cfg, wd, recognizer, cancel, progress, |grid| {
        let img = image::open(wd.root.join(&grid.image))
            .map_err(|e| HseError::Image(format!("网格图读取失败 {}: {e}", grid.grid_id)))?
            .to_rgb8();
        Ok(img)
    })
}

/// 同 recognize_grids，但网格图从内存读取（内存模式不落盘网格 PNG）。
pub fn recognize_grids_with_images(
    grids: &GridSet,
    images: &HashMap<String, RgbImage>,
    cfg: &RecognitionConfig,
    wd: &WorkDir,
    recognizer: &mut dyn Recognizer,
    cancel: &CancelToken,
    progress: impl FnMut(f64),
) -> Result<RecognitionResult> {
    recognize_grids_impl(grids, cfg, wd, recognizer, cancel, progress, |grid| {
        images.get(&grid.grid_id)
            .cloned()
            .ok_or_else(|| HseError::Image(format!("网格图缺失: {}", grid.grid_id)))
    })
}

fn recognize_grids_impl<F>(
    grids: &GridSet,
    cfg: &RecognitionConfig,
    wd: &WorkDir,
    recognizer: &mut dyn Recognizer,
    cancel: &CancelToken,
    mut progress: impl FnMut(f64),
    load_image: F,
) -> Result<RecognitionResult>
where
    F: Fn(&GridEntry) -> Result<RgbImage>,
{
    let mut items: Vec<RecognizedStrip> = Vec::new();
    let mut fallback: Option<Box<dyn Recognizer>> = None;
    let total = grids.grids.len().max(1);
    let batch_mode = recognizer.supports_strip_batch();
    let chunk_size = if batch_mode { cfg.onnx.rec_batch.max(1) } else { 1 };
    let mut gi = 0usize;

    while gi < grids.grids.len() {
        cancel.check()?;
        let end = (gi + chunk_size).min(grids.grids.len());
        let chunk = &grids.grids[gi..end];
        let mut done = false;

        // 批量路径：仅对 1×1 逐条带网格生效；成批调用可让 rec 跨条带组 batch
        if batch_mode && chunk.iter().all(|g| g.rows == 1 && g.cols == 1) {
            let imgs = chunk.iter().map(|g| load_image(g)).collect::<Result<Vec<_>>>()?;
            for attempt in 1..=3u32 {
                cancel.check()?;
                match recognizer.recognize_strip_batch(&imgs, cancel) {
                    Ok(results) => {
                        for (grid, cells) in chunk.iter().zip(results.iter()) {
                            items.extend(map_cells(grid, cells, cfg.review_confidence_threshold));
                        }
                        done = true;
                        break;
                    }
                    Err(e) if matches!(e, HseError::Cancelled) => return Err(e),
                    Err(e) => {
                        tracing::warn!(batch = imgs.len(), attempt, error = %e, "条带批量识别失败");
                    }
                }
            }
            if !done {
                tracing::warn!(batch = imgs.len(), "批量识别连续失败 3 次，本批回退逐条带重试");
            }
        }

        if !done {
            for grid in chunk {
                cancel.check()?;
                let img = load_image(grid)?;
                let mut png = Vec::new();
                image::DynamicImage::ImageRgb8(img)
                    .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
                    .map_err(|e| HseError::Image(format!("网格图编码失败 {}: {e}", grid.grid_id)))?;
                let mut last_err: Option<HseError> = None;
                let mut cells: Option<Vec<CellText>> = None;
                for attempt in 1..=3u32 {
                    cancel.check()?;
                    match recognizer.recognize(&png, grid.rows, grid.cols) {
                        Ok(c) => { cells = Some(c); break; }
                        Err(e) if matches!(e, HseError::Cancelled) => return Err(e),
                        Err(e) => {
                            tracing::warn!(grid = %grid.grid_id, attempt, error = %e, "网格识别失败");
                            last_err = Some(e);
                        }
                    }
                }
                if cells.is_none() {
                    if let Some(ep) = &cfg.fallback_endpoint {
                        if fallback.is_none() {
                            tracing::warn!(endpoint = %ep, "主模型连续失败 3 次，切换备用端点");
                            fallback = Some(Box::new(openai::OpenAiClient::new(cfg, ep.clone())?));
                        }
                        if let Some(fb) = fallback.as_mut() {
                            cells = Some(fb.recognize(&png, grid.rows, grid.cols)?);
                        }
                    }
                }
                let cells = match cells {
                    Some(c) => c,
                    None => return Err(last_err.unwrap_or_else(|| HseError::ServiceUnavailable("未知识别错误".into()))),
                };
                items.extend(map_cells(grid, &cells, cfg.review_confidence_threshold));
            }
        }

        gi = end;
        progress(gi as f64 / total as f64);
    }

    let result = RecognitionResult { items };
    wd.save_json(&wd.results_json(), &result)?;
    Ok(result)
}

/// 网格映射回填：丢失格子标记 missing（FR-M4-04），低置信度标记 review_required（FR-M4-05）。
fn map_cells(grid: &GridEntry, cells: &[CellText], conf_threshold: f64) -> Vec<RecognizedStrip> {
    use std::collections::HashMap;
    let by_pos: HashMap<(u32, u32), &CellText> = cells.iter().map(|c| ((c.row, c.col), c)).collect();
    grid.cells.iter().map(|cell| {
        match by_pos.get(&(cell.row, cell.col)) {
            Some(c) => {
                let review = c.confidence.map(|v| v < conf_threshold).unwrap_or(false);
                RecognizedStrip {
                    strip_id: cell.strip_id.clone(),
                    grid_id: grid.grid_id.clone(),
                    text: c.text.trim().to_string(),
                    confidence: c.confidence,
                    missing: false,
                    review_required: review,
                }
            }
            None => RecognizedStrip {
                strip_id: cell.strip_id.clone(),
                grid_id: grid.grid_id.clone(),
                text: String::new(),
                confidence: None,
                missing: true,
                review_required: true,
            },
        }
    }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use hse_core::contract::GridCell;

    fn grid() -> GridEntry {
        GridEntry {
            grid_id: "g001".into(),
            image: "grids/grid_001.png".into(),
            rows: 1, cols: 2,
            cells: vec![
                GridCell { row: 1, col: 1, strip_id: "s0001".into() },
                GridCell { row: 1, col: 2, strip_id: "s0002".into() },
            ],
        }
    }

    #[test]
    fn missing_cell_marked() {
        let cells = vec![CellText { row: 1, col: 1, text: "你好".into(), confidence: Some(0.9) }];
        let out = map_cells(&grid(), &cells, 0.7);
        assert_eq!(out.len(), 2);
        assert!(!out[0].missing);
        assert!(out[1].missing);
        assert!(out[1].review_required);
    }

    #[test]
    fn low_confidence_flagged() {
        let cells = vec![
            CellText { row: 1, col: 1, text: "a".into(), confidence: Some(0.5) },
            CellText { row: 1, col: 2, text: "b".into(), confidence: Some(0.95) },
        ];
        let out = map_cells(&grid(), &cells, 0.7);
        assert!(out[0].review_required);
        assert!(!out[1].review_required);
    }
}
