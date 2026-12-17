//! hse-output: M6 输出（FR-M6-01/02）：SRT + 结构化 JSON。ASS 为二期。

use std::path::Path;

use hse_core::contract::FinalSubtitles;
use hse_core::error::{HseError, Result};
use hse_core::timeutil::srt_timestamp;
use hse_core::workdir::WorkDir;

/// 输出文件名主干：取源视频文件名（去扩展名），空则回退 "subtitles"。
pub fn output_stem(video: &str) -> String {
    std::path::Path::new(video)
        .file_stem()
        .and_then(|s| s.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("subtitles")
        .to_string()
}

/// 按配置格式写出字幕文件（以源视频名命名，同名覆盖），返回产物相对路径列表。
pub fn write_outputs(subs: &FinalSubtitles, formats: &[String], encoding: &str, wd: &WorkDir) -> Result<Vec<String>> {
    let mut outputs = Vec::new();
    let stem = output_stem(&subs.video);
    for fmt in formats {
        match fmt.as_str() {
            "srt" => {
                let path = wd.output().join(format!("{stem}.srt"));
                write_srt(subs, &path, encoding == "utf-8-sig")?;
                outputs.push(wd.relative(&path));
            }
            "json" => {
                let rel = wd.save_json(&wd.output().join(format!("{stem}.json")), subs)?;
                outputs.push(rel);
            }
            "ass" => return Err(HseError::EngineNotReady("ASS 输出为二期功能（FR-M6-03）".into())),
            other => return Err(HseError::ConfigInvalid(format!("未知输出格式: {other}"))),
        }
    }
    Ok(outputs)
}

/// SRT：序号 / HH:MM:SS,mmm --> HH:MM:SS,mmm / 文本 / 空行（FR-M6-01）。
/// 空字幕输出空文件（调用方负责告警，FR-ERR-03）。
pub fn write_srt(subs: &FinalSubtitles, path: &Path, with_bom: bool) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut buf = String::new();
    if with_bom { buf.push('\u{FEFF}'); }
    for s in &subs.subtitles {
        buf.push_str(&format!(
            "{}\n{} --> {}\n{}\n\n",
            s.id,
            srt_timestamp(s.t),
            srt_timestamp(s.end_t),
            s.text.replace('\r', ""),
        ));
    }
    std::fs::write(path, buf)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use hse_core::contract::{Subtitle, SubtitleSource};

    fn sample() -> FinalSubtitles {
        FinalSubtitles {
            video: "a.mp4".into(),
            language: "zh".into(),
            subtitles: vec![Subtitle {
                id: 1, t: 0.82, end_t: 1.32, text: "为什么大和型战舰".into(),
                confidence: Some(0.94), review_required: false,
                source: SubtitleSource { strip_id: "s0001".into(), grid_id: "g001".into() },
            }],
        }
    }

    #[test]
    fn srt_format() {
        let dir = std::env::temp_dir().join(format!("hse_out_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("t.srt");
        write_srt(&sample(), &p, false).unwrap();
        let text = std::fs::read_to_string(&p).unwrap();
        assert!(text.starts_with("1\n00:00:00,820 --> 00:00:01,320\n为什么大和型战舰\n\n"));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn srt_bom() {
        let dir = std::env::temp_dir().join(format!("hse_out_bom_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("t.srt");
        write_srt(&sample(), &p, true).unwrap();
        let bytes = std::fs::read(&p).unwrap();
        assert_eq!(&bytes[..3], &[0xEF, 0xBB, 0xBF]);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn empty_srt_ok() {
        let dir = std::env::temp_dir().join(format!("hse_out_empty_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("t.srt");
        let empty = FinalSubtitles { video: "a".into(), language: "zh".into(), subtitles: vec![] };
        write_srt(&empty, &p, false).unwrap();
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn output_names_follow_video_stem() {
        let dir = std::env::temp_dir().join(format!("hse_out_name_{}", std::process::id()));
        let wd = WorkDir::create(&dir).unwrap();
        let subs = FinalSubtitles {
            video: "D:/videos/示例 视频.mp4".into(),
            language: "zh".into(),
            subtitles: vec![],
        };
        let formats = vec!["srt".to_string(), "json".to_string()];
        let outs = write_outputs(&subs, &formats, "utf-8-sig", &wd).unwrap();
        assert_eq!(outs, vec!["output/示例 视频.srt", "output/示例 视频.json"]);
        assert!(wd.output().join("示例 视频.srt").is_file());
        assert_eq!(output_stem("no_ext"), "no_ext");
        assert_eq!(output_stem(""), "subtitles");
        std::fs::remove_dir_all(&dir).ok();
    }
}
