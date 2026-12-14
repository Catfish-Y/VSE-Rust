//! 文本清洗（FR-M5-02）：typoMap 正则替换、不可见字符清理、标点规范化。

use std::collections::BTreeMap;
use std::path::Path;

use hse_core::error::{HseError, Result};
use regex::Regex;

pub struct TypoRule {
    pub pattern: String,
    pub re: Regex,
    pub replacement: String,
}

/// 加载 typoMap.json：{"模式": "替换"}，值为空串表示删除。模式按正则编译。
pub fn load_typo_map(path: &Path) -> Result<Vec<TypoRule>> {
    let text = std::fs::read_to_string(path)?;
    let map: BTreeMap<String, String> = serde_json::from_str(&text)?;
    let mut rules = Vec::with_capacity(map.len());
    for (pattern, replacement) in map {
        let re = Regex::new(&pattern)
            .map_err(|e| HseError::ConfigInvalid(format!("typoMap 正则无效 {pattern:?}: {e}")))?;
        rules.push(TypoRule { pattern, re, replacement });
    }
    Ok(rules)
}

/// 清洗单条文本，返回 (结果, 规则命中计数)。
pub fn clean_text(text: &str, rules: &[TypoRule], normalize_punct: bool) -> (String, BTreeMap<String, usize>) {
    let mut hits = BTreeMap::new();
    let mut s = text.to_string();

    // 去不可见字符（保留换行/制表符转空格）
    s = s.chars().filter(|c| !c.is_control() || *c == '\n').collect();
    // 连续空格折叠
    while s.contains("  ") { s = s.replace("  ", " "); }
    s = s.trim().to_string();

    for rule in rules {
        let count = rule.re.find_iter(&s).count();
        if count > 0 {
            s = rule.re.replace_all(&s, rule.replacement.as_str()).into_owned();
            hits.insert(rule.pattern.clone(), count);
        }
    }

    if normalize_punct {
        s = normalize_punctuation(&s);
    }
    (s.trim().to_string(), hits)
}

/// 英文语境半角化：中文标点在全中文文本中保留；仅折叠重复标点与首尾空白。
/// v1 保守策略：重复标点去重（!!! → !），不做激进全半角转换以免破坏中文语义。
fn normalize_punctuation(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_punct: Option<char> = None;
    for c in s.chars() {
        let is_punct = matches!(c, '!' | '?' | '。' | '！' | '？' | '，' | ',' | '.' | '…');
        if is_punct && prev_punct == Some(c) { continue; }
        prev_punct = if is_punct { Some(c) } else { None };
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules() -> Vec<TypoRule> {
        vec![
            TypoRule { pattern: "视频水印文字".into(), re: Regex::new("视频水印文字").unwrap(), replacement: "".into() },
            TypoRule { pattern: "威筋".into(), re: Regex::new("威筋").unwrap(), replacement: "威胁".into() },
        ]
    }

    #[test]
    fn delete_and_replace() {
        let (s, hits) = clean_text("你好视频水印文字 威筋", &rules(), true);
        assert_eq!(s, "你好 威胁");
        assert_eq!(hits.get("视频水印文字"), Some(&1));
        assert_eq!(hits.get("威筋"), Some(&1));
    }

    #[test]
    fn collapse_spaces_and_control() {
        let (s, _) = clean_text("  a\u{0000}   b  ", &[], true);
        assert_eq!(s, "a b");
    }

    #[test]
    fn repeated_punct() {
        let (s, _) = clean_text("真的吗？？？", &[], true);
        assert_eq!(s, "真的吗？");
    }

    #[test]
    fn empty_rules_passthrough() {
        let (s, hits) = clean_text("正常文本", &[], false);
        assert_eq!(s, "正常文本");
        assert!(hits.is_empty());
    }
}
