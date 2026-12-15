//! ffprobe 探测：元数据 + 软字幕轨；ffmpeg 软字幕导出（FR-M0-01/02）。

use std::path::Path;

use hse_core::contract::{SubtitleStreamInfo, VideoMeta};
use hse_core::error::{HseError, Result};
use serde::Deserialize;

use crate::{ensure_ok, ffmpeg_bin, ffprobe_bin, tool_missing};

#[derive(Debug, Deserialize)]
struct ProbeOutput {
    #[serde(default)]
    streams: Vec<ProbeStream>,
    #[serde(default)]
    format: ProbeFormat,
}

#[derive(Debug, Deserialize)]
struct ProbeStream {
    codec_type: String,
    #[serde(default)]
    codec_name: Option<String>,
    #[serde(default)]
    width: Option<u32>,
    #[serde(default)]
    height: Option<u32>,
    #[serde(default)]
    avg_frame_rate: Option<String>,
    #[serde(default)]
    r_frame_rate: Option<String>,
    #[serde(default)]
    pix_fmt: Option<String>,
    #[serde(default)]
    duration: Option<String>,
    #[serde(default)]
    tags: Option<ProbeTags>,
}

#[derive(Debug, Default, Deserialize)]
struct ProbeTags {
    #[serde(default)]
    language: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct ProbeFormat {
    #[serde(default)]
    duration: Option<String>,
}

/// "30000/1001" → 29.97；解析失败返回 None。
fn parse_rate(s: &str) -> Option<f64> {
    let (n, d) = s.split_once('/')?;
    let n: f64 = n.parse().ok()?;
    let d: f64 = d.parse().ok()?;
    if d == 0.0 || n <= 0.0 { return None; }
    Some(n / d)
}

pub fn probe_video(video: &Path) -> Result<VideoMeta> {
    let out = hse_core::proc::command_no_window(ffprobe_bin())
        .args(["-v", "error", "-print_format", "json", "-show_streams", "-show_format"])
        .arg(video)
        .output()
        .map_err(|e| tool_missing("ffprobe", &e))?;
    ensure_ok("ffprobe", out.status, &String::from_utf8_lossy(&out.stderr))?;

    let parsed: ProbeOutput = serde_json::from_slice(&out.stdout).map_err(|e| HseError::UnsupportedVideo {
        path: video.display().to_string(),
        reason: format!("ffprobe 输出解析失败: {e}"),
    })?;

    let v = parsed.streams.iter().find(|s| s.codec_type == "video").ok_or_else(|| HseError::UnsupportedVideo {
        path: video.display().to_string(),
        reason: "无视频流".into(),
    })?;

    let width = v.width.unwrap_or(0);
    let height = v.height.unwrap_or(0);
    if width == 0 || height == 0 {
        return Err(HseError::UnsupportedVideo { path: video.display().to_string(), reason: "无法读取分辨率".into() });
    }
    let fps = v.avg_frame_rate.as_deref().and_then(parse_rate)
        .or_else(|| v.r_frame_rate.as_deref().and_then(parse_rate))
        .ok_or_else(|| HseError::UnsupportedVideo { path: video.display().to_string(), reason: "无法读取帧率".into() })?;
    let duration = v.duration.as_deref().and_then(|s| s.parse::<f64>().ok())
        .or_else(|| parsed.format.duration.as_deref().and_then(|s| s.parse::<f64>().ok()))
        .filter(|d| *d > 0.0)
        .ok_or_else(|| HseError::UnsupportedVideo { path: video.display().to_string(), reason: "无法读取时长".into() })?;

    // 文字字幕轨（排除 PGS/DVD 等图形字幕，它们不能直接转 SRT 文本）
    let subtitle_streams: Vec<SubtitleStreamInfo> = parsed.streams.iter()
        .filter(|s| s.codec_type == "subtitle")
        .filter(|s| {
            let c = s.codec_name.as_deref().unwrap_or("");
            !matches!(c, "hdmv_pgs_subtitle" | "dvd_subtitle" | "dvb_subtitle" | "xsub")
        })
        .enumerate()
        .map(|(i, s)| SubtitleStreamInfo {
            index: i,
            codec_name: s.codec_name.clone().unwrap_or_default(),
            language: s.tags.as_ref().and_then(|t| t.language.clone()),
        })
        .collect();

    Ok(VideoMeta {
        width,
        height,
        fps,
        duration,
        pix_fmt: v.pix_fmt.clone().unwrap_or_default(),
        has_soft_sub: !subtitle_streams.is_empty(),
        subtitle_streams,
    })
}

/// 导出第 sub_index 条文字字幕轨为 SRT（等价 ffmpeg -map 0:s:N）。
pub fn export_soft_sub(video: &Path, sub_index: usize, out_srt: &Path) -> Result<()> {
    if let Some(parent) = out_srt.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let out = hse_core::proc::command_no_window(ffmpeg_bin())
        .args(["-hide_banner", "-loglevel", "error", "-y", "-i"])
        .arg(video)
        .args(["-map", &format!("0:s:{sub_index}"), "-c:s", "srt"])
        .arg(out_srt)
        .output()
        .map_err(|e| tool_missing("ffmpeg", &e))?;
    ensure_ok("ffmpeg", out.status, &String::from_utf8_lossy(&out.stderr))?;
    if !out_srt.is_file() {
        return Err(HseError::external("ffmpeg", "软字幕导出未生成文件"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rate_parse() {
        assert!((parse_rate("30000/1001").unwrap() - 29.97).abs() < 0.01);
        assert_eq!(parse_rate("25/1"), Some(25.0));
        assert_eq!(parse_rate("0/0"), None);
        assert_eq!(parse_rate("garbage"), None);
    }
}
