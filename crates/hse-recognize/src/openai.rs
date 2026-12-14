//! OpenAI 兼容 chat/completions 客户端（vLLM / Ollama / llama-server 通用）。
//! FR-M4-03/04：temperature 0.2，解析失败降 0.1 重试一次；原始输出落日志。

use std::time::Duration;

use base64::Engine;
use hse_core::config::RecognitionConfig;
use hse_core::contract::{validate_cell_texts, CellText};
use hse_core::error::{HseError, Result};
use serde::{Deserialize, Serialize};

use crate::prompt::grid_prompt;
use crate::Recognizer;

pub struct OpenAiClient {
    endpoint: String,
    model: String,
    temperature: f64,
    client: reqwest::blocking::Client,
}

#[derive(Serialize)]
struct ChatRequest<'a> {
    model: &'a str,
    temperature: f64,
    messages: Vec<Message<'a>>,
}

#[derive(Serialize)]
struct Message<'a> {
    role: &'a str,
    content: Vec<ContentPart>,
}

// 两个变体均持有 String（无借用），故不需要生命周期参数。
#[derive(Serialize)]
#[serde(tag = "type")]
enum ContentPart {
    #[serde(rename = "text")]
    Text { text: String },
    #[serde(rename = "image_url")]
    ImageUrl { image_url: ImageUrl },
}

#[derive(Serialize)]
struct ImageUrl {
    url: String,
}

#[derive(Deserialize)]
struct ChatResponse {
    choices: Vec<Choice>,
}

#[derive(Deserialize)]
struct Choice {
    message: ResponseMessage,
}

#[derive(Deserialize)]
struct ResponseMessage {
    content: Option<String>,
}

impl OpenAiClient {
    pub fn new(cfg: &RecognitionConfig, endpoint: String) -> Result<Self> {
        let client = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(cfg.timeout_s))
            .build()
            .map_err(|e| HseError::ServiceUnavailable(format!("HTTP 客户端构建失败: {e}")))?;
        Ok(Self { endpoint, model: cfg.model.clone(), temperature: cfg.temperature, client })
    }

    fn call(&self, png: &[u8], rows: u32, cols: u32, temperature: f64) -> Result<String> {
        let b64 = base64::engine::general_purpose::STANDARD.encode(png);
        let req = ChatRequest {
            model: &self.model,
            temperature,
            messages: vec![Message {
                role: "user",
                content: vec![
                    ContentPart::Text { text: grid_prompt(rows, cols) },
                    ContentPart::ImageUrl { image_url: ImageUrl { url: format!("data:image/png;base64,{b64}") } },
                ],
            }],
        };
        let resp = self.client.post(&self.endpoint)
            .json(&req)
            .send()
            .map_err(|e| HseError::ServiceUnavailable(format!("请求失败: {e}")))?;
        let status = resp.status();
        let body = resp.text().map_err(|e| HseError::ServiceUnavailable(format!("响应读取失败: {e}")))?;
        if !status.is_success() {
            return Err(HseError::ServiceUnavailable(format!(
                "HTTP {status}: {}", body.chars().take(300).collect::<String>()
            )));
        }
        let parsed: ChatResponse = serde_json::from_str(&body)
            .map_err(|e| HseError::RecognitionFormat(format!("响应结构解析失败: {e}")))?;
        parsed.choices.into_iter().next()
            .and_then(|c| c.message.content)
            .ok_or_else(|| HseError::RecognitionFormat("响应缺少 content".into()))
    }
}

impl Recognizer for OpenAiClient {
    fn recognize(&mut self, image_png: &[u8], rows: u32, cols: u32) -> Result<Vec<CellText>> {
        // 第一次：配置温度；失败降温重试一次（FR-ERR-07）
        let raw = self.call(image_png, rows, cols, self.temperature)?;
        match parse_cells(&raw, rows, cols) {
            Ok(cells) => Ok(cells),
            Err(first_err) => {
                tracing::warn!(raw = %raw.chars().take(500).collect::<String>(), "首次解析失败，降温重试");
                let retry_raw = self.call(image_png, rows, cols, (self.temperature * 0.5).min(0.1))?;
                parse_cells(&retry_raw, rows, cols).map_err(|e| {
                    HseError::RecognitionFormat(format!("两次解析均失败: {first_err}; {e}; raw={}", retry_raw.chars().take(300).collect::<String>()))
                })
            }
        }
    }
}

/// 从模型输出提取 JSON 数组（容忍 ```json 围栏与前后杂文），再做 Schema 校验。
pub fn parse_cells(raw: &str, rows: u32, cols: u32) -> Result<Vec<CellText>> {
    let json = extract_json_array(raw)
        .ok_or_else(|| HseError::RecognitionFormat("输出中未找到 JSON 数组".into()))?;
    let cells: Vec<CellText> = serde_json::from_str(json)
        .map_err(|e| HseError::RecognitionFormat(format!("JSON 反序列化失败: {e}")))?;
    validate_cell_texts(&cells, rows, cols)
        .map_err(HseError::RecognitionFormat)?;
    Ok(cells)
}

fn extract_json_array(raw: &str) -> Option<&str> {
    let start = raw.find('[')?;
    let end = raw.rfind(']')?;
    if end <= start { return None; }
    Some(&raw[start..=end])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_plain() {
        let raw = r#"[{"row":1,"col":1,"text":"你好"}]"#;
        let cells = parse_cells(raw, 10, 3).unwrap();
        assert_eq!(cells[0].text, "你好");
    }

    #[test]
    fn parse_fenced() {
        let raw = "```json\n[{\"row\":2,\"col\":3,\"text\":\"世界\",\"confidence\":0.8}]\n```";
        let cells = parse_cells(raw, 10, 3).unwrap();
        assert_eq!(cells[0].confidence, Some(0.8));
    }

    #[test]
    fn parse_out_of_range_rejected() {
        let raw = r#"[{"row":99,"col":1,"text":"x"}]"#;
        assert!(parse_cells(raw, 10, 3).is_err());
    }

    #[test]
    fn parse_garbage_rejected() {
        assert!(parse_cells("完全不是 JSON", 10, 3).is_err());
        assert!(parse_cells("[broken", 10, 3).is_err());
    }
}
