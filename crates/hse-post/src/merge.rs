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

/// 合并上限间隙：文本再相似，间隔超过 max(2s, 4×min_gap_s) 也不合并——
/// 防止相隔很远的重复句（如口头禅/片头片尾同句）被并成一条长时间轴。
fn merge_gap_limit(cfg: &PostConfig) -> f64 { 2.0f64.max(cfg.min_gap_s * 4.0) }

/// 相邻文本相似度 ≥ merge_similarity 且时间紧邻才合并；间隔 < min_gap_s 微调衔接；
/// 时间单调无重叠。先按条带真实时间排序再合并，避免识别结果乱序把句子前后颠倒。
pub fn merge_subtitles(recognition: &RecognitionResult, strips: &StripSet, cfg: &PostConfig) -> Vec<MergedItem> {
    let times: HashMap<&str, (f64, f64)> = strips.strips.iter()
        .map(|s| (s.strip_id.as_str(), (s.t, s.end_t)))
        .collect();
    let groups: HashMap<&str, &str> = strips.strips.iter()
        .filter_map(|s| s.group.as_deref().map(|g| (s.strip_id.as_str(), g)))
        .collect();

    // 按时间排序（t 相同按 end_t，再按 strip_id 保持稳定）
    let mut ordered: Vec<(&hse_core::contract::RecognizedStrip, f64, f64, Option<&str>)> = recognition.items.iter()
        .filter(|i| !i.missing && !i.text.trim().is_empty())
        .map(|i| {
            let (t, end_t) = times.get(i.strip_id.as_str()).copied().unwrap_or((0.0, 0.0));
            let group = groups.get(i.strip_id.as_str()).copied();
            (i, t, end_t, group)
        })
        .collect();
    ordered.sort_by(|a, b| {
        a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal)
            .then(a.2.partial_cmp(&b.2).unwrap_or(std::cmp::Ordering::Equal))
            .then(a.0.strip_id.cmp(&b.0.strip_id))
    });

    // 同 group 的逐帧识别结果先在句内聚合（择优文本 + 取时间并集）。
    struct FrameAgg {
        t: f64,
        end_t: f64,
        text: String,
        confidence: Option<f64>,
        review_required: bool,
        strip_id: String,
        grid_id: String,
        group: Option<String>,
    }
    let mut agg: Vec<FrameAgg> = Vec::new();
    for (item, t, end_t, group) in ordered {
        let text = item.text.trim().to_string();
        if let Some(g) = group {
            if let Some(last) = agg.last_mut() {
                if last.group.as_deref() == Some(g) {
                    let sim = strsim::normalized_levenshtein(&last.text, &text);
                    if sim >= 0.5 {
                        last.t = last.t.min(t);
                        last.end_t = last.end_t.max(end_t);
                        last.review_required |= item.review_required;
                        let higher_conf = match (last.confidence, item.confidence) {
                            (None, Some(_)) => true,
                            (Some(a), Some(b)) => b > a,
                            _ => false,
                        };
                        let same_conf_longer = last.confidence == item.confidence
                            && text.chars().count() > last.text.chars().count();
                        if higher_conf || same_conf_longer {
                            last.confidence = item.confidence;
                            last.text = text;
                        }
                        continue;
                    }
                }
            }
        }
        agg.push(FrameAgg {
            t, end_t, text,
            confidence: item.confidence,
            review_required: item.review_required,
            strip_id: item.strip_id.clone(),
            grid_id: item.grid_id.clone(),
            group: group.map(|s| s.to_string()),
        });
    }

    let gap_limit = merge_gap_limit(cfg);
    let mut out: Vec<MergedItem> = Vec::new();
    for item in agg {
        let text = item.text;
        if let Some(last) = out.last_mut() {
            let gap = item.t - last.end_t;
            let sim = strsim::normalized_levenshtein(&last.text, &text);
            if sim >= cfg.merge_similarity && gap <= gap_limit {
                // 同句延续（时间紧邻）：取最早 t 与最晚 endT
                last.end_t = last.end_t.max(item.end_t);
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
                last.end_t = item.t;
            }
        }
        out.push(MergedItem {
            t: item.t, end_t: item.end_t, text,
            confidence: item.confidence,
            review_required: item.review_required,
            strip_id: item.strip_id,
            grid_id: item.grid_id,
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
            StripEntry { strip_id: "s1".into(), image: "a".into(), t: 1.0, end_t: 2.0, frame_count: 1, rows: 1, cols: 1, watermark_overlap: false, short_flash: false, confidence_hint: None, group: None },
            StripEntry { strip_id: "s2".into(), image: "b".into(), t: 2.1, end_t: 3.0, frame_count: 1, rows: 1, cols: 1, watermark_overlap: false, short_flash: false, confidence_hint: None, group: None },
            StripEntry { strip_id: "s3".into(), image: "c".into(), t: 5.0, end_t: 6.0, frame_count: 1, rows: 1, cols: 1, watermark_overlap: false, short_flash: false, confidence_hint: None, group: None },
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
    fn out_of_order_items_sorted_by_time() {
        // 回归：识别结果乱序（B 在前 A 在后）时，输出必须按真实时间 A→B
        let strips = StripSet { strips: vec![
            StripEntry { strip_id: "a".into(), image: "x".into(), t: 1.0, end_t: 2.0, frame_count: 1, rows: 1, cols: 1, watermark_overlap: false, short_flash: false, confidence_hint: None, group: None },
            StripEntry { strip_id: "b".into(), image: "y".into(), t: 3.0, end_t: 4.0, frame_count: 1, rows: 1, cols: 1, watermark_overlap: false, short_flash: false, confidence_hint: None, group: None },
        ]};
        let rec = RecognitionResult { items: vec![
            RecognizedStrip { strip_id: "b".into(), grid_id: "g".into(), text: "后出现的句子".into(), confidence: None, missing: false, review_required: false },
            RecognizedStrip { strip_id: "a".into(), grid_id: "g".into(), text: "先出现的句子".into(), confidence: None, missing: false, review_required: false },
        ]};
        let out = merge_subtitles(&rec, &strips, &PostConfig::default());
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].text, "先出现的句子");
        assert_eq!(out[0].t, 1.0);
        assert_eq!(out[1].text, "后出现的句子");
        assert_eq!(out[1].t, 3.0);
    }

    #[test]
    fn similar_but_distant_not_merged() {
        // 文本几乎相同但相隔 10s 不得合并
        let strips = StripSet { strips: vec![
            StripEntry { strip_id: "a".into(), image: "x".into(), t: 1.0, end_t: 2.0, frame_count: 1, rows: 1, cols: 1, watermark_overlap: false, short_flash: false, confidence_hint: None, group: None },
            StripEntry { strip_id: "b".into(), image: "y".into(), t: 12.0, end_t: 13.0, frame_count: 1, rows: 1, cols: 1, watermark_overlap: false, short_flash: false, confidence_hint: None, group: None },
        ]};
        let rec = RecognitionResult { items: vec![
            RecognizedStrip { strip_id: "a".into(), grid_id: "g".into(), text: "相同的口头禅".into(), confidence: None, missing: false, review_required: false },
            RecognizedStrip { strip_id: "b".into(), grid_id: "g".into(), text: "相同的口头禅".into(), confidence: None, missing: false, review_required: false },
        ]};
        let out = merge_subtitles(&rec, &strips, &PostConfig::default());
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].end_t, 2.0);
        assert_eq!(out[1].t, 12.0);
    }

    #[test]
    fn monotonic_no_overlap() {
        let strips = StripSet { strips: vec![
            StripEntry { strip_id: "a".into(), image: "x".into(), t: 1.0, end_t: 3.0, frame_count: 1, rows: 1, cols: 1, watermark_overlap: false, short_flash: false, confidence_hint: None, group: None },
            StripEntry { strip_id: "b".into(), image: "y".into(), t: 2.0, end_t: 2.5, frame_count: 1, rows: 1, cols: 1, watermark_overlap: false, short_flash: false, confidence_hint: None, group: None },
        ]};
        let rec = RecognitionResult { items: vec![
            RecognizedStrip { strip_id: "a".into(), grid_id: "g".into(), text: "第一句".into(), confidence: None, missing: false, review_required: false },
            RecognizedStrip { strip_id: "b".into(), grid_id: "g".into(), text: "第二句完全不同".into(), confidence: None, missing: false, review_required: false },
        ]};
        let out = merge_subtitles(&rec, &strips, &PostConfig::default());
        assert!(out[1].t >= out[0].end_t);
    }

    #[test]
    fn same_group_frames_aggregated() {
        let strips = StripSet { strips: vec![
            StripEntry { strip_id: "s1.00".into(), image: "x".into(), t: 1.0, end_t: 1.3, frame_count: 1, rows: 1, cols: 1, watermark_overlap: false, short_flash: true, confidence_hint: None, group: Some("s1".into()) },
            StripEntry { strip_id: "s1.01".into(), image: "y".into(), t: 1.3, end_t: 1.6, frame_count: 1, rows: 1, cols: 1, watermark_overlap: false, short_flash: true, confidence_hint: None, group: Some("s1".into()) },
        ]};
        let rec = RecognitionResult { items: vec![
            RecognizedStrip { strip_id: "s1.00".into(), grid_id: "g".into(), text: "您好".into(), confidence: Some(0.6), missing: false, review_required: true },
            RecognizedStrip { strip_id: "s1.01".into(), grid_id: "g".into(), text: "你好".into(), confidence: Some(0.9), missing: false, review_required: false },
        ]};
        let out = merge_subtitles(&rec, &strips, &PostConfig::default());
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].text, "你好");
        assert_eq!(out[0].confidence, Some(0.9));
        assert_eq!(out[0].t, 1.0);
        assert_eq!(out[0].end_t, 1.6);
    }
}
