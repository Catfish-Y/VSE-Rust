//! Prompt 模板（FR-M4-03，设计文档 §3 M4）。

/// 网格识别 Prompt：四条约束 + row/col/text 字段 + 仅输出 JSON。
pub fn grid_prompt(rows: u32, cols: u32) -> String {
    format!(
        "你是一个字幕识别助手。下图中是一个 {rows} 行 {cols} 列的网格，每个格子是一条视频字幕的截图，\
格子按从左到右、从上到下的顺序编号（row 从 1 开始，col 从 1 开始）。\n\n\
请逐格识别文字，严格遵守：\n\
1. 按人类阅读顺序输出，不翻译、不改写、不补全。\n\
2. 结合画面语境判断字形，不要逐像素猜测。\n\
3. 每格输出一条 JSON，包含 row、col、text 三个字段。\n\
4. 只输出 JSON 数组，不要任何解释文字。\n\n\
输出格式：\n\
[\n  {{\"row\": 1, \"col\": 1, \"text\": \"识别出的字幕\"}}\n]"
    )
}

/// 双语字幕特化指令（可注入）。
pub const BILINGUAL_HINT: &str =
    "格子内若为上下双行双语字幕，按上行在前、下行在后合并为一条 text，用换行分隔。";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompt_contains_constraints() {
        let p = grid_prompt(10, 3);
        assert!(p.contains("不翻译"));
        assert!(p.contains("row、col、text"));
        assert!(p.contains("只输出 JSON"));
        assert!(p.contains("10 行 3 列"));
    }
}
