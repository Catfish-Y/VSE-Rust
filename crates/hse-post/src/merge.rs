//! 跨条带合并 + 时间轴校准（FR-M5-01/03，设计文档 §5.4）。

use std::collections::HashMap;

use hse_core::config::PostConfig;
use hse_core::contract::{RecognitionResult, StripSet};

#[derive(Debug, Clone)]
pub struct MergedItem {
    pub t: f64,
    pub end_t: f64,
    pub text: String,
    pub confidence: Option<f64>,
    pub review_required: bool,
    pub strip_id: String,
    pub grid_id: String,
}

/// 相邻文本相似度 ≥ merge_similarity 合并；间隔 < min_gap_s 微调衔接；时间单调无重叠。
pub fn merge_subtitles(recognition: &RecognitionResult, strips: &StripSet, cfg: &PostConfig) -> Vec<MergedItem> {
    let times: HashMap<&str, (f64, f64)> = strips.strips.iter()
        .map(|s| (s.strip_id.as_str(), (s.t, s.end_t)))
        .collect();

    let mut out: Vec<MergedItem> = Vec::new();
    for item in &recognition.items {
        if item.missing || item.text.trim().is_empty() { continue; }
        let (t, end_t) = times.get(item.strip_id.as_str()).copied().unwrap_or((0.0, 0.0));
        let text = item.text.trim().to_string();

        if let Some(last) = out.last_mut() {
            let sim = strsim::normalized_levenshtein(&last.text, &text);
            let gap = t - last.end_t;
            if sim >= cfg.merge_similarity {
                // 同句延续：取最早 t 与最晚 endT
                last.end_t = last.end_t.max(end_t);
                last.review_required |= item.review_required;
                last.confidence = match (last.confidence, item.confidence) {
                    (Some(a), Some(b)) => Some(a.min(b)),
                    (a, b) => a.or(b),
                };
                // 保留较长文本（信息更全）
                if text.chars().count() > last.text.chars().count() { last.text = text; }
                continue;
            }
            if gap >= 0.0 && gap < cfg.min_gap_s {
                // 小间隔：衔接前一条结束时间，避免闪烁
                last.end_t = t;
            }
        }
        out.push(MergedItem {
            t, end_t, text,
            confidence: item.confidence,
            review_required: item.review_required,
            strip_id: item.strip_id.clone(),
            grid_id: item.grid_id.clone(),
        });
    }

    // 时间单调化：消除重叠（后条 start >= 前条 end），最短显示 0.2s
    for i in 1..out.len() {
        let prev_end = out[i - 1].end_t;
        if out[i].t < prev_end {
            out[i].t = prev_end;
            if out[i].end_t < out[i].t + 0.2 { out[i].end_t = out[i].t + 0.2; }
        }
    }
    // 首条最短时长兜底
    if let Some(first) = out.first_mut() {
        if first.end_t < first.t + 0.2 { first.end_t = first.t + 0.2; }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use hse_core::contract::{RecognizedStrip, StripEntry};

    fn fixture() -> (RecognitionResult, StripSet) {
        let strips = StripSet { strips: vec![
            StripEntry { strip_id: "s1".into(), image: "a".into(), t: 1.0, end_t: 2.0, frame_count: 1, rows: 1, cols: 1, watermark_overlap: false, short_flash: false, confidence_hint: None },
            StripEntry { strip_id: "s2".into(), image: "b".into(), t: 2.1, end_t: 3.0, frame_count: 1, rows: 1, cols: 1, watermark_overlap: false, short_flash: false, confidence_hint: None },
            StripEntry { strip_id: "s3".into(), image: "c".into(), t: 5.0, end_t: 6.0, frame_count: 1, rows: 1, cols: 1, watermark_overlap: false, short_flash: false, confidence_hint: None },
        ]};
        let rec = RecognitionResult { items: vec![
            RecognizedStrip { strip_id: "s1".into(), grid_id: "g1".into(), text: "今天天气很好".into(), confidence: Some(0.9), missing: false, review_required: false },
            RecognizedStrip { strip_id: "s2".into(), grid_id: "g1".into(), text: "今天天气很好啊".into(), confidence: Some(0.8), missing: false, review_required: false },
            RecognizedStrip { strip_id: "s3".into(), grid_id: "g1".into(), text: "完全不同的一句".into(), confidence: None, missing: false, review_required: false },
        ]};
        (rec, strips)
    }

    #[test]
    fn similar_merged() {
        let (rec, strips) = fixture();
        let cfg = PostConfig::default();
        let out = merge_subtitles(&rec, &strips, &cfg);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].t, 1.0);
        assert_eq!(out[0].end_t, 3.0);
        assert_eq!(out[0].confidence, Some(0.8));
    }

    #[test]
    fn missing_skipped() {
        let (mut rec, strips) = fixture();
        rec.items[2].missing = true;
        let out = merge_subtitles(&rec, &strips, &PostConfig::default());
        assert_eq!(out.len(), 1);
    }

    #[test]
    fn monotonic_no_overlap() {
        let strips = StripSet { strips: vec![
            StripEntry { strip_id: "a".into(), image: "x".into(), t: 1.0, end_t: 3.0, frame_count: 1, rows: 1, cols: 1, watermark_overlap: false, short_flash: false, confidence_hint: None },
            StripEntry { strip_id: "b".into(), image: "y".into(), t: 2.0, end_t: 2.5, frame_count: 1, rows: 1, cols: 1, watermark_overlap: false, short_flash: false, confidence_hint: None },
        ]};
        let rec = RecognitionResult { items: vec![
            RecognizedStrip { strip_id: "a".into(), grid_id: "g".into(), text: "第一句".into(), confidence: None, missing: false, review_required: false },
            RecognizedStrip { strip_id: "b".into(), grid_id: "g".into(), text: "第二句完全不同".into(), confidence: None, missing: false, review_required: false },
        ]};
        let out = merge_subtitles(&rec, &strips, &PostConfig::default());
        assert!(out[1].t >= out[0].end_t);
    }
}
