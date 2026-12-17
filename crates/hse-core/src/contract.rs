//! 数据契约类型，严格对应设计文档 §4.2–§4.4 与 strips/grids 结构。

use serde::{Deserialize, Serialize};

/// 视频元数据（video.meta.json，FR-M0-02）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VideoMeta {
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    pub duration: f64,
    pub pix_fmt: String,
    pub has_soft_sub: bool,
    /// 软字幕轨列表（codec_name / language），供多轨选择
    #[serde(default)]
    pub subtitle_streams: Vec<SubtitleStreamInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubtitleStreamInfo {
    pub index: usize,
    pub codec_name: String,
    #[serde(default)]
    pub language: Option<String>,
}

/// 帧记录（detection/frames.json，FR-M1-03）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FrameRecord {
    pub frame_index: u64,
    pub t: f64,
    pub has_subtitle: bool,
    #[serde(default)]
    pub watermark_overlap: bool,
    /// `detection/source_frames/` 下的彩色原帧 ROI 图文件名（has_subtitle=true 时存在）。
    /// M2 去重与 M4 OCR 均消费此图，保留笔画灰度/抗锯齿/字幕颜色。
    #[serde(default)]
    pub image: Option<String>,
    /// 前景像素占比（0~1），M1 背景差分统计。
    /// 供 M2 判断文字区域密度，辅助去重与短闪判定。
    #[serde(default)]
    pub fg_ratio: f64,
}

/// 条带索引（strips/strips.json，FR-M2-04）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StripEntry {
    pub strip_id: String,
    pub image: String,
    pub t: f64,
    #[serde(rename = "endT")]
    pub end_t: f64,
    pub frame_count: u32,
    pub rows: u32,
    pub cols: u32,
    #[serde(default)]
    pub watermark_overlap: bool,
    #[serde(default)]
    pub short_flash: bool,
    #[serde(default)]
    pub confidence_hint: Option<f64>,
    /// 同一句拆成多条逐帧条带时的分组键（如 s0001），M5 据此聚合投票。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct StripSet {
    pub strips: Vec<StripEntry>,
}

/// 网格映射（grids/grids.json，FR-M3-02）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GridCell {
    pub row: u32,
    pub col: u32,
    pub strip_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GridEntry {
    pub grid_id: String,
    pub image: String,
    pub rows: u32,
    pub cols: u32,
    pub cells: Vec<GridCell>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct GridSet {
    pub grids: Vec<GridEntry>,
}

/// VLM 单格输出（§4.3 Schema：row/col/text 必填，confidence 可选）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CellText {
    pub row: u32,
    pub col: u32,
    pub text: String,
    #[serde(default)]
    pub confidence: Option<f64>,
}

/// 校验 VLM 输出数组：必需字段、正整数行列、confidence 范围。
/// 返回错误描述；调用方负责重试与 missing 标记（FR-M4-04）。
pub fn validate_cell_texts(cells: &[CellText], max_rows: u32, max_cols: u32) -> Result<(), String> {
    for (i, c) in cells.iter().enumerate() {
        if c.row == 0 || c.col == 0 {
            return Err(format!("第 {i} 项 row/col 必须为正整数"));
        }
        if c.row > max_rows || c.col > max_cols {
            return Err(format!("第 {i} 项 ({},{}) 超出网格范围 {max_rows}x{max_cols}", c.row, c.col));
        }
        if let Some(conf) = c.confidence {
            if !(0.0..=1.0).contains(&conf) {
                return Err(format!("第 {i} 项 confidence={conf} 超出 [0,1]"));
            }
        }
    }
    Ok(())
}

/// 识别结果落盘（recognition/results.json）：strip_id → 文本
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecognizedStrip {
    pub strip_id: String,
    pub grid_id: String,
    pub text: String,
    #[serde(default)]
    pub confidence: Option<f64>,
    #[serde(default)]
    pub missing: bool,
    #[serde(default)]
    pub review_required: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct RecognitionResult {
    pub items: Vec<RecognizedStrip>,
}

/// 最终字幕（§4.4）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Subtitle {
    pub id: u32,
    pub t: f64,
    #[serde(rename = "endT")]
    pub end_t: f64,
    pub text: String,
    #[serde(default)]
    pub confidence: Option<f64>,
    #[serde(default)]
    pub review_required: bool,
    pub source: SubtitleSource,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubtitleSource {
    pub strip_id: String,
    pub grid_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FinalSubtitles {
    pub video: String,
    pub language: String,
    pub subtitles: Vec<Subtitle>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cell_validation() {
        let ok = vec![CellText { row: 1, col: 2, text: "你好".into(), confidence: Some(0.9) }];
        assert!(validate_cell_texts(&ok, 10, 3).is_ok());
        let bad_range = vec![CellText { row: 11, col: 1, text: "x".into(), confidence: None }];
        assert!(validate_cell_texts(&bad_range, 10, 3).is_err());
        let bad_conf = vec![CellText { row: 1, col: 1, text: "x".into(), confidence: Some(1.5) }];
        assert!(validate_cell_texts(&bad_conf, 10, 3).is_err());
    }

    #[test]
    fn end_t_rename() {
        let s = r#"{"strip_id":"s0001","image":"a.png","t":0.5,"endT":1.0,"frame_count":2,"rows":1,"cols":2}"#;
        let e: StripEntry = serde_json::from_str(s).unwrap();
        assert_eq!(e.end_t, 1.0);
        let out = serde_json::to_string(&e).unwrap();
        assert!(out.contains("\"endT\""));
    }
}
