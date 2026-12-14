//! hse-post: M5 后处理（FR-M5-01~03）：跨条带合并、清洗、时间轴校准。

pub mod clean;
pub mod merge;

use std::path::Path;

use hse_core::config::PostConfig;
use hse_core::contract::{FinalSubtitles, RecognitionResult, StripSet, Subtitle, SubtitleSource};
use hse_core::error::Result;
use hse_core::workdir::WorkDir;

/// M5 主流程：合并 → 清洗 → 校准 → merged.json + FinalSubtitles。
pub fn postprocess(
    recognition: &RecognitionResult,
    strips: &StripSet,
    cfg: &PostConfig,
    video: &str,
    language: &str,
    wd: &WorkDir,
) -> Result<FinalSubtitles> {
    let typo_rules = match &cfg.typo_map {
        Some(p) => clean::load_typo_map(Path::new(p))?,
        None => Vec::new(),
    };
    let merged = merge::merge_subtitles(recognition, strips, cfg);
    let mut subtitles: Vec<Subtitle> = Vec::with_capacity(merged.len());
    let mut rule_hits: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
    for (i, m) in merged.iter().enumerate() {
        let (text, hits) = clean::clean_text(&m.text, &typo_rules, cfg.normalize_punctuation);
        for (k, v) in hits { *rule_hits.entry(k).or_insert(0) += v; }
        if text.trim().is_empty() { continue; }
        subtitles.push(Subtitle {
            id: (i + 1) as u32,
            t: m.t,
            end_t: m.end_t,
            text,
            confidence: m.confidence,
            review_required: m.review_required,
            source: SubtitleSource { strip_id: m.strip_id.clone(), grid_id: m.grid_id.clone() },
        });
    }
    // 重排序号（清洗可能删空条目）
    for (i, s) in subtitles.iter_mut().enumerate() { s.id = (i + 1) as u32; }

    for (rule, n) in &rule_hits {
        tracing::info!(rule = %rule, hits = n, "typoMap 规则命中");
    }
    let final_subs = FinalSubtitles {
        video: video.to_string(),
        language: language.to_string(),
        subtitles,
    };
    wd.save_json(&wd.merged_json(), &final_subs)?;
    Ok(final_subs)
}
