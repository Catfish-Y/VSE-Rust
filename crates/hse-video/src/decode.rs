//! ffmpeg rawvideo 管道解码：顺序帧流（M1 检测）与 seek 单帧（M0 探测帧）。
//! 输出灰度帧（format=gray），缩放由 ffmpeg scale 完成，减少管道带宽。

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Stdio};

use hse_core::error::{HseError, Result};
use image::GrayImage;

use crate::{ffmpeg_bin, tool_missing};

/// 一帧灰度图 + 时间戳。
#[derive(Debug, Clone)]
pub struct GrayFrame {
    pub t: f64,
    pub frame_index: u64,
    pub img: GrayImage,
}

/// 顺序解码帧流：按 sample_fps 采样，可限定 ROI 与时间范围。
pub struct FrameReader {
    child: Child,
    stdout: ChildStdout,
    width: u32,
    height: u32,
    frame_bytes: usize,
    next_index: u64,
    sample_interval: f64,
    start_t: f64,
    finished: bool,
    stderr_buf: std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
}

pub struct FrameReaderSpec<'a> {
    pub video: &'a Path,
    pub sample_fps: f64,
    /// 输出宽度（0 = 保持原宽）；ROI 裁剪在 ffmpeg crop 完成
    pub out_width: u32,
    pub roi: Option<(u32, u32, u32, u32)>,
    pub start_t: f64,
    pub duration_limit: Option<f64>,
    /// 已知的裁剪前尺寸（ROI 尺寸或视频原尺寸，来自 M0 元数据）。
    /// Some 时直接计算输出尺寸，省去一次 ffprobe 子进程；None 时回退探测。
    pub src_size: Option<(u32, u32)>,
}

impl FrameReader {
    pub fn spawn(spec: FrameReaderSpec<'_>) -> Result<Self> {
        if spec.sample_fps <= 0.0 {
            return Err(HseError::ConfigInvalid("sample_fps 必须 > 0".into()));
        }
        let mut cmd = hse_core::proc::command_no_window(ffmpeg_bin());
        cmd.args(["-hide_banner", "-loglevel", "error"]);
        if spec.start_t > 0.0 {
            cmd.args(["-ss", &format!("{:.3}", spec.start_t)]);
        }
        cmd.arg("-i").arg(spec.video);
        if let Some(d) = spec.duration_limit {
            cmd.args(["-t", &format!("{d:.3}")]);
        }

        let mut filters: Vec<String> = vec![format!("fps={}", spec.sample_fps)];
        if let Some((x, y, w, h)) = spec.roi {
            filters.push(format!("crop={w}:{h}:{x}:{y}"));
        }
        if spec.out_width > 0 {
            filters.push(format!("scale={}:{}", spec.out_width, -2));
        }
        filters.push("format=gray".into());
        cmd.args(["-vf", &filters.join(","), "-an", "-sn", "-f", "rawvideo", "-pix_fmt", "gray", "pipe:1"]);
        cmd.stdout(Stdio::piped()).stderr(Stdio::piped()).stdin(Stdio::null());

        let mut child = cmd.spawn().map_err(|e| tool_missing("ffmpeg", &e))?;
        let stdout = child.stdout.take().ok_or_else(|| HseError::external("ffmpeg", "无法获取 stdout 管道"))?;

        // 后台线程持续排空 stderr，防止管道写满导致 ffmpeg 阻塞
        let stderr_buf = std::sync::Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
        if let Some(mut err) = child.stderr.take() {
            let sink = std::sync::Arc::clone(&stderr_buf);
            std::thread::spawn(move || {
                let mut raw = Vec::new();
                let _ = err.read_to_end(&mut raw);
                if let Ok(mut g) = sink.lock() {
                    *g = raw;
                }
            });
        }

        // 输出尺寸：优先用调用方传入的已知尺寸（M0 元数据/ROI），避免重复 ffprobe
        let (width, height) = match spec.src_size {
            Some((w, h)) => out_size_from(w, h, spec.out_width),
            None => probe_out_size(spec.video, spec.roi, spec.out_width)?,
        };
        let frame_bytes = (width as usize) * (height as usize);
        if frame_bytes == 0 {
            child.kill().ok();
            return Err(HseError::external("ffmpeg", "输出帧尺寸为 0"));
        }

        Ok(Self {
            child,
            stdout,
            width,
            height,
            frame_bytes,
            next_index: 0,
            sample_interval: 1.0 / spec.sample_fps,
            start_t: spec.start_t,
            finished: false,
            stderr_buf,
        })
    }

    pub fn size(&self) -> (u32, u32) { (self.width, self.height) }

    /// 读取下一帧；流结束返回 None。每帧新分配缓冲。
    pub fn next_frame(&mut self) -> Result<Option<GrayFrame>> {
        self.next_frame_recycle(None)
    }

    /// 读取下一帧，回收上一帧的缓冲（热循环稳态零分配）。
    /// 调用方消费完上一帧后把其 `img` 传回（所有权交还）；
    /// 传 None 时退化为新分配。背景建模等需要保留帧的场景用 next_frame。
    pub fn next_frame_recycle(&mut self, prev: Option<GrayImage>) -> Result<Option<GrayFrame>> {
        if self.finished { return Ok(None); }
        let mut buf = match prev {
            Some(img) => {
                let mut v = img.into_raw();
                v.clear();
                v.resize(self.frame_bytes, 0); // 容量复用，仅补长度
                v
            }
            None => vec![0u8; self.frame_bytes],
        };
        match self.stdout.read_exact(&mut buf) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
                self.finished = true;
                self.reap();
                return Ok(None);
            }
            Err(e) => {
                self.finished = true;
                let stderr = self.drain_stderr();
                self.reap();
                return Err(HseError::external("ffmpeg", format!("管道读取失败: {e}; {stderr}")));
            }
        }
        let img = GrayImage::from_raw(self.width, self.height, buf)
            .ok_or_else(|| HseError::Image("灰度帧构造失败".into()))?;
        let idx = self.next_index;
        self.next_index += 1;
        Ok(Some(GrayFrame {
            t: self.start_t + idx as f64 * self.sample_interval,
            frame_index: idx,
            img,
        }))
    }

    fn drain_stderr(&mut self) -> String {
        self.stderr_buf.lock()
            .map(|g| String::from_utf8_lossy(&g).chars().take(400).collect())
            .unwrap_or_default()
    }

    fn reap(&mut self) {
        let _ = self.child.wait();
    }
}

impl Drop for FrameReader {
    fn drop(&mut self) {
        if !self.finished {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

/// 用 ffprobe 计算 crop/scale 后的输出尺寸（scale=w:-2 保持纵横比、偶数高）。
fn probe_out_size(video: &Path, roi: Option<(u32, u32, u32, u32)>, out_width: u32) -> Result<(u32, u32)> {
    let meta = crate::probe::probe_video(video)?;
    let (w, h) = match roi {
        Some((_, _, rw, rh)) => (rw, rh),
        None => (meta.width, meta.height),
    };
    Ok(out_size_from(w, h, out_width))
}

/// 已知裁剪前尺寸时直接计算 scale=w:-2 后的输出尺寸（纯算术，无子进程）。
fn out_size_from(w: u32, h: u32, out_width: u32) -> (u32, u32) {
    if out_width == 0 || out_width >= w {
        (w, h)
    } else {
        (out_width, scaled_even_height(w, h, out_width))
    }
}

/// seek 抽取单帧原始数据（灰度/RGB 共用）。src_size=Some 时免去 ffprobe。
fn seek_raw(
    video: &Path,
    t: f64,
    out_width: u32,
    rgb: bool,
    src_size: Option<(u32, u32)>,
) -> Result<(u32, u32, Vec<u8>)> {
    let (w, h) = match src_size {
        Some((sw, sh)) => out_size_from(sw, sh, out_width),
        None => probe_out_size(video, None, out_width)?,
    };
    let channels = if rgb { 3 } else { 1 };
    let fmt = if rgb { "rgb24" } else { "gray" };
    let mut cmd = hse_core::proc::command_no_window(ffmpeg_bin());
    cmd.args(["-hide_banner", "-loglevel", "error", "-ss", &format!("{t:.3}"), "-i"])
        .arg(video)
        .args(["-frames:v", "1"]);
    if out_width > 0 {
        cmd.args(["-vf", &format!("scale={out_width}:-2,format={fmt}")]);
    } else {
        cmd.args(["-vf", &format!("format={fmt}")]);
    }
    cmd.args(["-f", "rawvideo", "-pix_fmt", fmt, "pipe:1"]);
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped()).stdin(Stdio::null());

    let mut child = cmd.spawn().map_err(|e| tool_missing("ffmpeg", &e))?;
    let expected = (w as usize) * (h as usize) * channels;
    let mut raw = Vec::with_capacity(expected);
    if let Some(mut out) = child.stdout.take() {
        out.read_to_end(&mut raw)?;
    }
    let status = child.wait()?;
    if !status.success() {
        let mut err = String::new();
        if let Some(mut e) = child.stderr.take() {
            let _ = e.read_to_string(&mut err);
        }
        return Err(HseError::external("ffmpeg", format!("seek 抽帧失败: {}", err.chars().take(300).collect::<String>())));
    }
    if raw.len() < expected {
        return Err(HseError::UnsupportedVideo {
            path: video.display().to_string(),
            reason: format!("t={t:.2}s 处解码数据不足 ({} < {expected} 字节)", raw.len()),
        });
    }
    raw.truncate(expected);
    Ok((w, h, raw))
}

/// seek 抽取单帧灰度图（M0 探测帧，FR-M0-03）。out_width=0 保持原宽。
pub fn seek_gray_frame(video: &Path, t: f64, out_width: u32) -> Result<GrayImage> {
    seek_gray_frame_sized(video, t, out_width, None)
}

/// 同 seek_gray_frame，但可传入已知视频尺寸以省去 ffprobe 子进程。
pub fn seek_gray_frame_sized(video: &Path, t: f64, out_width: u32, src_size: Option<(u32, u32)>) -> Result<GrayImage> {
    let (w, h, raw) = seek_raw(video, t, out_width, false, src_size)?;
    GrayImage::from_raw(w, h, raw).ok_or_else(|| HseError::Image("seek 帧构造失败".into()))
}

/// seek 抽取单帧彩色图（GUI 预览用）。out_width=0 保持原宽。
pub fn seek_rgb_frame(video: &Path, t: f64, out_width: u32) -> Result<image::RgbImage> {
    seek_rgb_frame_sized(video, t, out_width, None)
}

/// 同 seek_rgb_frame，但可传入已知视频尺寸以省去 ffprobe 子进程。
pub fn seek_rgb_frame_sized(video: &Path, t: f64, out_width: u32, src_size: Option<(u32, u32)>) -> Result<image::RgbImage> {
    let (w, h, raw) = seek_raw(video, t, out_width, true, src_size)?;
    image::RgbImage::from_raw(w, h, raw).ok_or_else(|| HseError::Image("seek RGB 帧构造失败".into()))
}

/// 均匀抽取 n 个探测帧并落盘 PNG，文件名含序号与时间戳（FR-M0-03）。
/// 返回 (时间戳, 灰度图, 落盘路径)。末帧取 duration - 0.1s 防止越界。
pub fn extract_probe_frames(
    video: &Path,
    duration: f64,
    n: u32,
    out_width: u32,
    out_dir: &Path,
) -> Result<Vec<(f64, GrayImage, PathBuf)>> {
    extract_probe_frames_sized(video, duration, n, out_width, out_dir, None)
}

/// 同 extract_probe_frames，但可传入已知视频尺寸：整批只探测一次（或零次）。
pub fn extract_probe_frames_sized(
    video: &Path,
    duration: f64,
    n: u32,
    out_width: u32,
    out_dir: &Path,
    src_size: Option<(u32, u32)>,
) -> Result<Vec<(f64, GrayImage, PathBuf)>> {
    std::fs::create_dir_all(out_dir)?;
    let src = match src_size {
        Some(s) => s,
        None => { let m = crate::probe::probe_video(video)?; (m.width, m.height) }
    };
    let mut frames = Vec::with_capacity(n as usize);
    let last_t = (duration - 0.1).max(0.0);
    for i in 0..n {
        let t = if n <= 1 { 0.0 } else { last_t * (i as f64) / ((n - 1) as f64) };
        let img = seek_gray_frame_sized(video, t, out_width, Some(src))?;
        let path = out_dir.join(format!("frame_{i:02}_{t:.2}s.png"));
        img.save(&path).map_err(|e| HseError::Image(format!("探测帧保存失败: {e}")))?;
        frames.push((t, img, path));
    }
    Ok(frames)
}

/// 计算 scale=out_width:-2 的输出高（与 libswscale 就近取偶一致）。
pub fn scaled_even_height(src_w: u32, src_h: u32, out_width: u32) -> u32 {
    if out_width == 0 || out_width >= src_w || src_w == 0 {
        return src_h;
    }
    let exact = (src_h as f64) * (out_width as f64) / (src_w as f64);
    ((exact / 2.0).round() as u32 * 2).max(2)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn even_height_matches_swscale() {
        // 1920x1080 → 960: 540 精确
        assert_eq!(scaled_even_height(1920, 1080, 960), 540);
        // 1280x720 → 960: 540 精确
        assert_eq!(scaled_even_height(1280, 720, 960), 540);
        // 1920x800 → 960: 400 精确
        assert_eq!(scaled_even_height(1920, 800, 960), 400);
        // 1000x533 → 960: 511.68 → /2=255.84 → round 256 → 512
        assert_eq!(scaled_even_height(1000, 533, 960), 512);
        // 1000x531 → 960: 509.76 → /2=254.88 → round 255 → 510（向上取偶）
        assert_eq!(scaled_even_height(1000, 531, 960), 510);
        // 不缩放
        assert_eq!(scaled_even_height(640, 360, 0), 360);
        assert_eq!(scaled_even_height(640, 360, 960), 360);
    }

    #[test]
    fn invalid_fps_rejected() {
        let r = FrameReader::spawn(FrameReaderSpec {
            video: Path::new("nonexistent.mp4"),
            sample_fps: 0.0,
            out_width: 0,
            roi: None,
            start_t: 0.0,
            duration_limit: None,
            src_size: None,
        });
        assert!(r.is_err());
    }

    #[test]
    fn out_size_from_known_dims() {
        assert_eq!(out_size_from(1920, 1080, 960), (960, 540));
        assert_eq!(out_size_from(1920, 1080, 0), (1920, 1080));
        assert_eq!(out_size_from(640, 360, 960), (640, 360));
        assert_eq!(out_size_from(1000, 533, 960), (960, 512));
    }
}
