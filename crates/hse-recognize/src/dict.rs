//! CTC 字符字典加载（M-C1）：从 PP-OCRv6 rec 模型目录的 inference.yml
//! 读取 PostProcess.character_dict。
//!
//! 移植蓝本：VSE onnx_ocr.py `_read_char_dict`。要点：
//! - 数字/标点条目在 yml 中带引号（如 `- '0'`），必须剥掉成对引号，
//!   否则数字会被识别成 "'2''0'"；
//! - CTCLabelDecode(add_special_char) 行为：首位插 blank（索引 0），
//!   use_space_char=True 时末尾补一个空格；
//! - 字典长度必须与模型输出类别数一致（由调用方在会话建立后校验）。
//!
//! 不引入 YAML 依赖：inference.yml 的 character_dict 是规整的
//! `- <值>` 列表，逐行解析即可（与 VSE 的无 PyYAML 回退路径一致）。

use std::path::Path;

use hse_core::error::{HseError, Result};

/// 解析 inference.yml 文本中的 character_dict（不含 blank/空格增补）。
pub fn parse_character_dict(yml: &str) -> Vec<String> {
    let mut chars = Vec::new();
    let mut in_dict = false;
    for line in yml.lines() {
        // 只剥行尾换行，绝不 trim 空白：真实 inference.yml 含 "  - 　"
        // （U+3000 表意空格）条目，trim_end() 会把它削成 "  -" 而丢项，
        // 使字典比模型输出类别数少 1，首次推理即校验失败（三档模型均受影响）。
        let trimmed_end = line.trim_end_matches(|c| c == '\r' || c == '\n');
        if !in_dict {
            if trimmed_end.trim_start().starts_with("character_dict:") {
                in_dict = true;
            }
            continue;
        }
        // 列表项：两空格缩进 + "- "
        if let Some(rest) = trimmed_end.strip_prefix("  - ") {
            chars.push(unquote(rest));
        } else if !trimmed_end.trim().is_empty() && !trimmed_end.starts_with(' ') {
            break; // 遇到下一个顶级键，字典结束
        }
        // 其余（空行/更深缩进）跳过
    }
    chars
}

/// 剥掉成对引号；yml 单引号转义 '' → '。
fn unquote(v: &str) -> String {
    let b = v.as_bytes();
    if b.len() >= 2 && (b[0] == b'\'' || b[0] == b'"') && b[0] == b[b.len() - 1] {
        let inner = &v[1..v.len() - 1];
        if b[0] == b'\'' {
            return inner.replace("''", "'");
        }
        return inner.to_string();
    }
    v.to_string()
}

/// 加载完整字典：blank 首位 + character_dict + 末尾补空格。
pub fn load_char_list(model_dir: &Path) -> Result<Vec<String>> {
    let yml_path = model_dir.join("inference.yml");
    let text = std::fs::read_to_string(&yml_path).map_err(|e| {
        HseError::EngineNotReady(format!("未找到字符字典配置 {}: {e}", yml_path.display()))
    })?;
    let chars = parse_character_dict(&text);
    if chars.is_empty() {
        return Err(HseError::EngineNotReady(format!(
            "字符字典为空: {}", yml_path.display()
        )));
    }
    let mut list = Vec::with_capacity(chars.len() + 2);
    list.push("<blank>".to_string()); // 索引 0，解码时跳过
    list.extend(chars);
    if !list.iter().any(|c| c == " ") {
        list.push(" ".to_string());
    }
    Ok(list)
}

/// CTC 贪心解码（移植 _CTCDecode）：argmax → 去连续重复 → 去 blank →
/// 置信度取选中步均值；无有效字符时置信度 0。
/// `probs` 为 (T, C) 行主序概率矩阵。
pub fn ctc_greedy_decode(probs: &[f32], t: usize, c: usize, char_list: &[String]) -> (String, f64) {
    if t == 0 || c == 0 { return (String::new(), 0.0); }
    debug_assert_eq!(probs.len(), t * c);
    let mut text = String::new();
    let mut conf_sum = 0.0f64;
    let mut conf_n = 0usize;
    let mut prev: usize = usize::MAX;
    for step in 0..t {
        let row = &probs[step * c..(step + 1) * c];
        let mut best = 0usize;
        let mut best_v = f32::NEG_INFINITY;
        for (i, &v) in row.iter().enumerate() {
            if v > best_v {
                best_v = v;
                best = i;
            }
        }
        if best != prev && best != 0 {
            if let Some(ch) = char_list.get(best) {
                text.push_str(ch);
                conf_sum += best_v as f64;
                conf_n += 1;
            }
        }
        prev = best;
    }
    let conf = if conf_n > 0 { conf_sum / conf_n as f64 } else { 0.0 };
    (text, conf)
}

#[cfg(test)]
mod tests {
    use super::*;

    const YML: &str = "\
Global:
  model_name: PP-OCRv6_small_rec
PostProcess:
  name: CTCLabelDecode
  character_dict:
  - 　
  - 一
  - '0'
  - '1'
  - \"a\"
  - 'it''s'
  - '#'
PostProcess2:
  name: Other
";

    #[test]
    fn parse_quoted_entries() {
        let chars = parse_character_dict(YML);
        assert_eq!(chars, vec!["　", "一", "0", "1", "a", "it's", "#"]);
    }

    #[test]
    fn ideographic_space_and_crlf_preserved() {
        // 回归：真实 inference.yml 含 "  - 　"（U+3000）条目且可能为 CRLF 行尾，
        // 不得被行尾空白修剪吞掉（否则字典长度与模型类别数失配，引擎不可用）。
        let yml = "PostProcess:\r\n  character_dict:\r\n  - 　\r\n  - 一\r\n  - ' '\r\n";
        let chars = parse_character_dict(yml);
        assert_eq!(chars, vec!["　", "一", " "]);
        // 已含半角空格时 load_char_list 不应再追加
        let dir = std::env::temp_dir().join(format!("hse_dict_ideo_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("inference.yml"), yml).unwrap();
        let list = load_char_list(&dir).unwrap();
        assert_eq!(list.len(), 1 + 3); // blank + 3，不追加空格
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn blank_and_space_added() {
        let dir = std::env::temp_dir().join(format!("hse_dict_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("inference.yml"), YML).unwrap();
        let list = load_char_list(&dir).unwrap();
        assert_eq!(list[0], "<blank>");
        assert_eq!(list[1], "　");
        assert_eq!(list.last().unwrap(), " ");
        assert_eq!(list.len(), 2 + 7); // blank + 7 + space
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn missing_yml_errors() {
        let dir = std::env::temp_dir().join(format!("hse_dict_missing_{}", std::process::id()));
        assert!(load_char_list(&dir).is_err());
    }

    fn onehot(c: usize, idx: usize) -> Vec<f32> {
        let mut v = vec![0.0f32; c];
        v[idx] = 0.9;
        v
    }

    #[test]
    fn ctc_dedup_and_blank() {
        // 字典: 0=blank 1=A 2=B；序列 A A blank A B B → "AAB"
        let dict = vec!["<blank>".to_string(), "A".into(), "B".into()];
        let mut probs = Vec::new();
        for idx in [1usize, 1, 0, 1, 2, 2] {
            probs.extend(onehot(3, idx));
        }
        let (text, conf) = ctc_greedy_decode(&probs, 6, 3, &dict);
        assert_eq!(text, "AAB");
        assert!((conf - 0.9).abs() < 1e-6);
    }

    #[test]
    fn ctc_all_blank() {
        let dict = vec!["<blank>".to_string(), "A".into()];
        let probs = onehot(2, 0).repeat(4);
        let (text, conf) = ctc_greedy_decode(&probs, 4, 2, &dict);
        assert_eq!(text, "");
        assert_eq!(conf, 0.0);
    }
}