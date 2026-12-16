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

    // 文字字幕轨（排除 PGS/DVD 等图形字幕，它们不能直接转 SRT 文本）。
    //
    // BUG-03 修复：index 必须是 **ffmpeg `-map 0:s:N` 语义下的序号**，
    // 即「该流在所有 subtitle 流中的位次」，**包含被排除的图形字幕**。
    // 旧实现在 filter 之后才 enumerate()，得到的是「文字字幕内部的位次」：
    //   流布局 [0:v, 1:a, 2:s(PGS), 3:s(srt)] →
    //   旧 index=0 → `-map 0:s:0` 命中 PGS → `-c:s srt` 转换失败/产出空文件。
    // 现在先按 subtitle 顺序计位，再决定是否纳入列表，index 与 ffmpeg 一致。
    let subtitle_streams = pick_text_subtitles(&parsed.streams);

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

/// 导出第 sub_index 条字幕轨为 SRT（等价 `ffmpeg -map 0:s:N`）。
///
/// BUG-03：`sub_index` 是 **ffmpeg 的 subtitle 流序号**（含图形字幕在内
/// 的第 N 条 subtitle 流），不是「文字字幕列表里的第 N 项」。
/// 调用方应传 `VideoMeta.subtitle_streams[k].index`，而非字面 0。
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

/// 从 ffprobe 的 streams 数组挑选文字字幕轨（BUG-03 的核心逻辑，
/// 抽成纯函数以便单测覆盖各种流布局，无需真实视频）。
///
/// 返回的 `index` 与 `ffmpeg -map 0:s:N` 的 N 严格一致：
/// 按 subtitle 流出现顺序计位，图形字幕**占位但不入选**。
fn pick_text_subtitles(streams: &[ProbeStream]) -> Vec<SubtitleStreamInfo> {
    let mut ordinal = 0usize;
    let mut out = Vec::new();
    for s in streams.iter().filter(|s| s.codec_type == "subtitle") {
        let i = ordinal;
        ordinal += 1;
        let c = s.codec_name.as_deref().unwrap_or("");
        if matches!(c, "hdmv_pgs_subtitle" | "dvd_subtitle" | "dvb_subtitle" | "xsub") {
            continue;
        }
        out.push(SubtitleStreamInfo {
            index: i,
            codec_name: c.to_string(),
            language: s.tags.as_ref().and_then(|t| t.language.clone()),
        });
    }
    out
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

    fn st(codec_type: &str, codec_name: Option<&str>, lang: Option<&str>) -> ProbeStream {
        ProbeStream {
            codec_type: codec_type.into(),
            codec_name: codec_name.map(|s| s.to_string()),
            width: None, height: None,
            avg_frame_rate: None, r_frame_rate: None,
            pix_fmt: None, duration: None,
            tags: lang.map(|l| ProbeTags { language: Some(l.to_string()) }),
        }
    }

    /// BUG-03 回归：首条 subtitle 是 PGS 图形字幕时，
    /// 文字字幕的 index 必须是 1（ffmpeg `-map 0:s:1`），不能是 0。
    #[test]
    fn text_subtitle_index_counts_graphic_streams() {
        let streams = vec![
            st("video", Some("h264"), None),
            st("audio", Some("aac"), None),
            st("subtitle", Some("hdmv_pgs_subtitle"), Some("eng")),
            st("subtitle", Some("subrip"), Some("chi")),
        ];
        let subs = pick_text_subtitles(&streams);
        assert_eq!(subs.len(), 1);
        assert_eq!(subs[0].index, 1, "必须跳过 PGS 占位");
        assert_eq!(subs[0].codec_name, "subrip");
        assert_eq!(subs[0].language.as_deref(), Some("chi"));
    }

    /// 多条图形字幕 + 多条文字字幕交错：index 逐项对齐 ffmpeg 序号。
    #[test]
    fn text_subtitle_index_mixed_layout() {
        let streams = vec![
            st("subtitle", Some("subrip"), Some("chi")),            // s:0
            st("subtitle", Some("hdmv_pgs_subtitle"), None),        // s:1
            st("subtitle", Some("ass"), Some("eng")),               // s:2
            st("subtitle", Some("dvd_subtitle"), None),             // s:3
            st("subtitle", Some("mov_text"), Some("jpn")),          // s:4
        ];
        let subs = pick_text_subtitles(&streams);
        let idx: Vec<usize> = subs.iter().map(|s| s.index).collect();
        assert_eq!(idx, vec![0, 2, 4]);
        let names: Vec<&str> = subs.iter().map(|s| s.codec_name.as_str()).collect();
        assert_eq!(names, vec!["subrip", "ass", "mov_text"]);
    }

    /// 全图形字幕 → 无文字轨（has_soft_sub=false，走硬字幕流水线）。
    #[test]
    fn graphic_only_yields_no_text_subtitle() {
        let streams = vec![
            st("video", Some("h264"), None),
            st("subtitle", Some("hdmv_pgs_subtitle"), None),
            st("subtitle", Some("dvd_subtitle"), None),
        ];
        assert!(pick_text_subtitles(&streams).is_empty());
    }

    /// 无 subtitle 流 / codec_name 缺失（视为文字轨，index 从 0 起）。
    #[test]
    fn no_subtitle_and_unknown_codec() {
        assert!(pick_text_subtitles(&[st("video", Some("h264"), None)]).is_empty());
        let subs = pick_text_subtitles(&[st("subtitle", None, None)]);
        assert_eq!(subs.len(), 1);
        assert_eq!(subs[0].index, 0);
        assert_eq!(subs[0].codec_name, "");
    }
}
