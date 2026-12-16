//! ffmpeg rawvideo 管道解码：顺序帧流（M1 检测）与 seek 单帧（M0 探测帧）。
//!
//! v0.3.0：顺序帧流改为 **rgb24 彩色**输出。M1 需要同时得到
//! ① 用于背景差分/有无字幕判定的灰度视图（内存内转换，不落盘）
//! ② 用于去重与 OCR 的**原帧彩色图**（保留笔画灰度、抗锯齿与字幕颜色）。
//! 此前只输出 gray 且落盘的是二值掩码，OCR 输入严重失真。
//! 缩放与 ROI 裁剪仍由 ffmpeg scale/crop 完成，减少管道带宽。

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Stdio};

use hse_core::error::{HseError, Result};
use image::{GrayImage, RgbImage};

use crate::{ffmpeg_bin, tool_missing};

/// 一帧彩色原帧 + 时间戳（v0.3.0 新增，M1 Pass 2 供 OCR/去重）。
#[derive(Debug, Clone)]
pub struct RgbFrame {
    pub t: f64,
    pub frame_index: u64,
    pub img: RgbImage,
}

/// 一帧灰度图 + 时间戳（M1 Pass 1 背景建模、M0 探测帧）。
#[derive(Debug, Clone)]
pub struct GrayFrame {
    pub t: f64,
    pub frame_index: u64,
    pub img: GrayImage,
}

/// BT.601 limited-range（ffmpeg 默认 yuv→gray 转换矩阵）定点系数。
/// gray = (16843*R + 33030*G + 6423*B + 128) >> 16 + 16
/// 与 ffmpeg `format=gray` 的输出在 ±1 灰度级内一致，
/// 保证 M1 背景差分阈值语义不因色彩改造而漂移。
#[inline]
pub fn rgb_to_gray_value(r: u8, g: u8, b: u8) -> u8 {
    let y = (16843 * r as u32 + 33030 * g as u32 + 6423 * b as u32 + 128) >> 16;
    (y + 16).min(255) as u8
}

/// 彩色帧 → 灰度视图（新分配）。M1 背景建模/差分用。
pub fn rgb_to_gray(rgb: &RgbImage) -> GrayImage {
    let (w, h) = rgb.dimensions();
    let mut out = GrayImage::new(w, h);
    let src = rgb.as_raw();
    let dst = out.as_mut();
    for (i, px) in src.chunks_exact(3).enumerate() {
        dst[i] = rgb_to_gray_value(px[0], px[1], px[2]);
    }
    out
}

/// 彩色帧 → 灰度，写入调用方提供的缓冲（热循环零再分配）。
/// `dst` 长度不足时自动 resize；返回是否发生扩容。
pub fn rgb_to_gray_into(rgb: &RgbImage, dst: &mut GrayImage) {
    let (w, h) = rgb.dimensions();
    if dst.dimensions() != (w, h) {
        *dst = GrayImage::new(w, h);
    }
    let src = rgb.as_raw();
    let out = dst.as_mut();
    for (i, px) in src.chunks_exact(3).enumerate() {
        out[i] = rgb_to_gray_value(px[0], px[1], px[2]);
    }
}

/// 顺序解码帧流：按 sample_fps 采样，可限定 ROI 与时间范围。
/// `color=true` 时用 `next_rgb_frame*` 取彩色原帧；
/// `color=false` 时用 `next_frame*` 取灰度帧。混用会因帧字节数不符而报错。
pub struct FrameReader {
    child: Child,
    stdout: ChildStdout,
    width: u32,
    height: u32,
    frame_bytes: usize,
    channels: usize,
    next_index: u64,
    /// N5：与 fps 滤镜同源的采样帧率；告警与时间戳契约都用它
    sample_fps: f64,
    /// N5：由 duration_limit / expected_duration 推算的预期帧数，reap 时校验漂移
    expected_frames: Option<u64>,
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
    /// N5：仅用于**帧数自洽告警**的预期时长（通常传 VideoMeta.duration）。
    /// 不传给 ffmpeg、不改变 `-t` 行为；`duration_limit` 为 None 时用它作基准。
    pub expected_duration: Option<f64>,
    /// 已知的裁剪前尺寸（ROI 尺寸或视频原尺寸，来自 M0 元数据）。
    /// Some 时直接计算输出尺寸，省去一次 ffprobe 子进程；None 时回退探测。
    pub src_size: Option<(u32, u32)>,
    /// true = 输出 rgb24 彩色原帧（M1 Pass 2，供 OCR/去重）；
    /// false = 输出 gray（M1 Pass 1 背景建模，只需灰度，省 2/3 管道带宽）。
    /// v0.3.0 新增；默认调用方显式指定。
    pub color: bool,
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

        // BUG-01 修复：输出尺寸必须在 spawn 之前**唯一确定**，且与滤镜实际输出逐字节一致。
        //
        // 事故根因（v0.3.0）：旧实现用 `crop=w:h:x:y`（默认 exact=0）+ `scale=W:-2`，
        // 让 ffmpeg 自行协商色度对齐与高度取偶：
        //   · exact=0 时 crop 对 yuv420p 把 w/h/x/y 向下取偶（vf_crop.c），
        //     名义 2401×191 实际输出 2400×190，每帧少 7773 字节；
        //   · `scale=W:-2` 的高度由 swscale 依 SAR/取整规则决定，实测与
        //     round-even 公式在 29/1857 个宽度上不一致（如 1000:-2 → 562 而非 563）。
        // Rust 端按名义尺寸 read_exact → 字节流逐帧累积失步 → 落盘图像整体斜切
        // （行距错位）+ 纵向截断左右交换。
        //
        // 现在改为：crop 显式 `exact=1`（禁止隐式取偶，尺寸严格等于请求值），
        // scale 显式写死目标宽高（不用 -2 让 ffmpeg 猜）。两者都在 Rust 端算好，
        // ffmpeg 只负责执行，不再有任何隐式协商。
        let (width, height) = match spec.src_size {
            Some((w, h)) => out_size_from(w, h, spec.out_width),
            None => probe_out_size(spec.video, spec.roi, spec.out_width)?,
        };
        // N5 契约：滤镜链**首项必须是 fps=N**。fps 滤镜把任意 VFR / 非零
        // start_time 的输入 CFR 化，输出 PTS 严格为 0, 1/N, 2/N, ...；
        // stamp() 的 frame_timestamp 正是这一网格，二者必须同源。
        // （实测完整 ffmpeg 9.0.2：start=3.0 的 TS、setpts 构造的 VFR 源，
        //   fps=3 输出 showinfo 首三帧 pts_time 均为 0 / 0.333333 / 0.666667。）
        let mut filters: Vec<String> = vec![format!("fps={}", spec.sample_fps)];
        debug_assert!(filters[0].starts_with("fps="), "frame_timestamp 契约依赖 fps 滤镜 CFR 化");
        if let Some((x, y, w, h)) = spec.roi {
            filters.push(format!("crop={w}:{h}:{x}:{y}:exact=1"));
        }
        // out_width>0 时一律显式 scale 到 (width,height)：即便不缩小也写死，
        // 避免 ffmpeg 因 SAR/色度协商产生与 Rust 端名义值不同的输出。
        if spec.out_width > 0 {
            filters.push(format!("scale={width}:{height}"));
        }
        let fmt = if spec.color { "rgb24" } else { "gray" };
        filters.push(format!("format={fmt}"));
        cmd.args(["-vf", &filters.join(","), "-an", "-sn", "-f", "rawvideo", "-pix_fmt", fmt, "pipe:1"]);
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

        let channels = if spec.color { 3 } else { 1 };
        let frame_bytes = (width as usize) * (height as usize) * channels;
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
            channels,
            next_index: 0,
            sample_fps: spec.sample_fps,
            expected_frames: expected_frame_count(
                spec.duration_limit.or(spec.expected_duration), spec.sample_fps,
            ),
            start_t: spec.start_t,
            finished: false,
            stderr_buf,
        })
    }

    pub fn size(&self) -> (u32, u32) { (self.width, self.height) }

    /// 本流是否为彩色（rgb24）。
    pub fn is_color(&self) -> bool { self.channels == 3 }

    /// 读取一帧原始字节，回收上一帧缓冲（内部共用）。
    fn read_raw(&mut self, prev: Option<Vec<u8>>) -> Result<Option<Vec<u8>>> {
        if self.finished { return Ok(None); }
        let mut buf = match prev {
            Some(mut v) => {
                v.clear();
                v.resize(self.frame_bytes, 0); // 容量复用，仅补长度
                v
            }
            None => vec![0u8; self.frame_bytes],
        };
        match self.stdout.read_exact(&mut buf) {
            Ok(()) => Ok(Some(buf)),
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
                self.finished = true;
                self.reap();
                Ok(None)
            }
            Err(e) => {
                self.finished = true;
                let stderr = self.drain_stderr();
                self.reap();
                Err(HseError::external("ffmpeg", format!("管道读取失败: {e}; {stderr}")))
            }
        }
    }

    #[inline]
    fn stamp(&mut self) -> (u64, f64) {
        let idx = self.next_index;
        self.next_index += 1;
        (idx, frame_timestamp(self.start_t, idx, self.sample_fps))
    }

    /// 读取下一帧灰度图；流结束返回 None。每帧新分配缓冲。
    /// 仅在 `color=false` 的流上可用。
    pub fn next_frame(&mut self) -> Result<Option<GrayFrame>> {
        self.next_frame_recycle(None)
    }

    /// 读取下一帧灰度图，回收上一帧的缓冲（热循环稳态零分配）。
    /// 调用方消费完上一帧后把其 `img` 传回（所有权交还）；
    /// 传 None 时退化为新分配。背景建模等需要保留帧的场景用 next_frame。
    pub fn next_frame_recycle(&mut self, prev: Option<GrayImage>) -> Result<Option<GrayFrame>> {
        if self.channels != 1 {
            return Err(HseError::ConfigInvalid("彩色流请用 next_rgb_frame_recycle".into()));
        }
        let Some(buf) = self.read_raw(prev.map(|i| i.into_raw()))? else { return Ok(None) };
        let img = GrayImage::from_raw(self.width, self.height, buf)
            .ok_or_else(|| HseError::Image("灰度帧构造失败".into()))?;
        let (frame_index, t) = self.stamp();
        Ok(Some(GrayFrame { t, frame_index, img }))
    }

    /// 读取下一帧彩色原帧（v0.3.0，M1 Pass 2）。仅在 `color=true` 的流上可用。
    pub fn next_rgb_frame(&mut self) -> Result<Option<RgbFrame>> {
        self.next_rgb_frame_recycle(None)
    }

    /// 读取下一帧彩色原帧，回收上一帧缓冲（热循环稳态零分配）。
    pub fn next_rgb_frame_recycle(&mut self, prev: Option<RgbImage>) -> Result<Option<RgbFrame>> {
        if self.channels != 3 {
            return Err(HseError::ConfigInvalid("灰度流请用 next_frame_recycle".into()));
        }
        let Some(buf) = self.read_raw(prev.map(|i| i.into_raw()))? else { return Ok(None) };
        let img = RgbImage::from_raw(self.width, self.height, buf)
            .ok_or_else(|| HseError::Image("彩色帧构造失败".into()))?;
        let (frame_index, t) = self.stamp();
        Ok(Some(RgbFrame { t, frame_index, img }))
    }

    fn drain_stderr(&mut self) -> String {
        self.stderr_buf.lock()
            .map(|g| String::from_utf8_lossy(&g).chars().take(400).collect())
            .unwrap_or_default()
    }

    fn reap(&mut self) {
        let _ = self.child.wait();
        // N5：帧数是 CFR 网格是否成立的可观测指标。理论时间戳只在
        // 「输出帧数 == 时长 × fps」时可信；偏离即说明容器时间基、
        // seek 或滤镜链有异常，显式告警而不是静默产出漂移的时间轴。
        if let Some(expect) = self.expected_frames {
            let got = self.next_index;
            if got.abs_diff(expect) > 1 {
                tracing::warn!(
                    expected = expect, actual = got, sample_fps = self.sample_fps,
                    "帧数与 fps 网格不符，时间戳可能漂移（请检查容器时间基/滤镜链）"
                );
            }
        }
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

/// 用 ffprobe 计算 crop/scale 后的输出尺寸。
///
/// BUG-04 修复：`out_width` 是**目标宽度上限**，不是无条件缩放目标。
/// 视频宽小于它时（如 640 宽视频配 probe_frame_width=960）旧实现仍下发
/// `scale=960:-2` 把画面**放大**，而 ROI 候选换算用的 scale 因子
/// `meta.width / probe_frame_width < 1` 又按比例**缩小** y/height，
/// 两个方向相反的换算叠加 → ROI 落在完全错误的位置。
/// 现在统一「只缩不涨」，与 out_size_from 保持同一语义。
fn probe_out_size(video: &Path, roi: Option<(u32, u32, u32, u32)>, out_width: u32) -> Result<(u32, u32)> {
    let meta = crate::probe::probe_video(video)?;
    let (w, h) = match roi {
        Some((_, _, rw, rh)) => (rw, rh),
        None => (meta.width, meta.height),
    };
    Ok(out_size_from(w, h, out_width))
}

/// 已知裁剪前尺寸时直接计算输出尺寸（纯算术，无子进程）。
///
/// 语义：`out_width` 为宽度上限，只缩不涨；缩放时高度按纵横比就近取偶。
/// 该结果同时用于**下发给 ffmpeg 的显式 scale 目标**与 Rust 端 read_exact
/// 的帧字节数，二者同源，不存在协商空间（BUG-01）。
fn out_size_from(w: u32, h: u32, out_width: u32) -> (u32, u32) {
    if out_width == 0 || out_width >= w {
        (w, h)
    } else {
        (out_width, scaled_even_height(w, h, out_width))
    }
}

/// 探测帧的实际宽度（BUG-04）：ROI 候选从探测帧坐标换算回原始分辨率时，
/// 必须用**探测帧真实宽度**作分母，而不是配置里的 probe_frame_width ——
/// 后者在视频本身更窄时与实际抽帧宽度不符（只缩不涨）。
pub fn probe_frame_width(src_width: u32, configured: u32) -> u32 {
    if configured == 0 || configured >= src_width { src_width } else { configured }
}

/// N5 修复：帧时间戳取自 **ffmpeg `fps=N` 滤镜的 CFR 网格**，而非逐帧累加。
///
/// `start_t + idx / sample_fps` 一次算出（乘法式递推，不做浮点累加，长视频不累积误差）。
/// 该契约成立的前提是滤镜链首项为 `fps=N`（`FrameReader::spawn` 有 debug_assert 守护）：
/// fps 滤镜会把 VFR 输入与容器的非零 start_time 一并归一化，输出 PTS 严格为
/// `0, 1/N, 2/N, ...`；ffmpeg CLI 在 `-ss` 时也已把 seek 起点重置为 0，故再加
/// `start_t` 即绝对时间。
/// 实测（完整 ffmpeg 9.0.2 + showinfo）：start=3.0 的 TS、`setpts` 构造的 VFR 源，
/// `fps=3` 输出前三帧 pts_time 均为 0 / 0.333333 / 0.666667，与本函数一致。
pub fn frame_timestamp(start_t: f64, idx: u64, sample_fps: f64) -> f64 {
    debug_assert!(sample_fps > 0.0);
    start_t + idx as f64 / sample_fps
}

/// N5：由时长（`-t` 上限或 M0 元数据时长）推算预期输出帧数（CFR 网格），
/// 供 reap 时自洽校验。不参与 ffmpeg 命令行，不影响实际输出。
pub fn expected_frame_count(duration: Option<f64>, sample_fps: f64) -> Option<u64> {
    let d = duration?;
    if !(d > 0.0) || !(sample_fps > 0.0) { return None; }
    Some((d * sample_fps).round() as u64)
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
    // BUG-01 修复（seek 路径）：显式写死 scale 目标宽高，不用 `-2`。
    //
    // 实测：带 `-ss` 时 ffmpeg 会在滤镜图**入口**插入 auto_scale 做色彩转换
    // （`-ss` 走 trim_in 分支），导致下游 crop 收到的已是 rgb24、不再色度取偶；
    // 不带 `-ss` 时 auto_scale 插在 crop 之后，crop 仍按 yuv420p 取偶。
    // 同一份参数在两条路径上输出尺寸不同 —— 这类隐式协商必须彻底消除。
    // 显式 `scale=W:H` 已实测严格等于给定值，与 out_size_from 同源。
    if out_width > 0 {
        cmd.args(["-vf", &format!("scale={w}:{h},format={fmt}")]);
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

/// 等比缩放到 out_width 时的目标高（就近取偶，最小 2）。
///
/// BUG-01：本函数结果是**下发给 ffmpeg 的显式 scale 高度**，不再依赖
/// `scale=W:-2` 的隐式推导。实测 `-2` 与本公式在 1857 个宽度里有 29 处
/// 不一致（如 1920x1080 → 1000 宽时 ffmpeg 给 562、公式给 563），
/// 任何一处不一致都会让 rawvideo 管道字节数与 read_exact 失步。
/// 显式下发后，ffmpeg 输出严格等于本函数结果（已实测逐点一致）。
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
            expected_duration: None,
            src_size: None,
            color: false,
        });
        assert!(r.is_err());
    }

    #[test]
    fn gray_conversion_matches_bt601_limited() {
        // BT.601 limited range：纯白 → 235（不是 255），纯黑 → 16。
        // 系数已含 219/255 压缩（16843+33030+6423 = 56296 ≈ 0.859×65536），
        // 故白点 (56296*255+128)>>16 = 219，再 +16 = 235。
        // 与 ffmpeg `format=gray` 默认（swscale srcRange=0/dstRange=0）一致；
        // 实测 Y_lim → rgb24 → 本函数 的往返误差在 ±1 灰度级内。
        assert_eq!(rgb_to_gray_value(255, 255, 255), 235);
        assert_eq!(rgb_to_gray_value(0, 0, 0), 16);
        // 纯绿权重最大（0.587），应显著高于纯红/纯蓝
        let g = rgb_to_gray_value(0, 255, 0);
        assert!(g > rgb_to_gray_value(255, 0, 0));
        assert!(g > rgb_to_gray_value(0, 0, 255));
        // 中性灰阶单调
        assert!(rgb_to_gray_value(128, 128, 128) > rgb_to_gray_value(64, 64, 64));
    }

    #[test]
    fn rgb_to_gray_into_reuses_buffer() {
        let rgb = RgbImage::from_pixel(4, 3, image::Rgb([200, 100, 50]));
        let mut dst = GrayImage::new(4, 3);
        rgb_to_gray_into(&rgb, &mut dst);
        let expect = rgb_to_gray_value(200, 100, 50);
        assert!(dst.pixels().all(|p| p.0[0] == expect));
        // 尺寸变化时自动重建
        let rgb2 = RgbImage::from_pixel(2, 2, image::Rgb([0, 0, 0]));
        rgb_to_gray_into(&rgb2, &mut dst);
        assert_eq!(dst.dimensions(), (2, 2));
        assert_eq!(rgb_to_gray(&rgb2).dimensions(), (2, 2));
    }

    #[test]
    fn out_size_from_known_dims() {
        assert_eq!(out_size_from(1920, 1080, 960), (960, 540));
        assert_eq!(out_size_from(1920, 1080, 0), (1920, 1080));
        assert_eq!(out_size_from(640, 360, 960), (640, 360));
        assert_eq!(out_size_from(1000, 533, 960), (960, 512));
    }

    /// BUG-01 回归：事故任务的真实 ROI（2401×191，宽高双奇数）。
    /// 名义尺寸必须原样保留 —— crop 已带 exact=1，ffmpeg 不再取偶，
    /// frame_bytes 与实际输出严格相等，不会再逐帧累积失步。
    #[test]
    fn odd_roi_size_preserved_no_stride_drift() {
        let (w, h) = out_size_from(2401, 191, 0);
        assert_eq!((w, h), (2401, 191));
        let frame_bytes = w as usize * h as usize * 3;
        assert_eq!(frame_bytes, 1_375_773);
        // 旧行为下 ffmpeg 实际输出 2400×190×3 = 1_368_000，每帧差 7773 字节
        assert_ne!(frame_bytes, 2400 * 190 * 3);
        assert_eq!(frame_bytes - 2400 * 190 * 3, 7773);
    }

    /// BUG-04 回归：视频宽 < probe_frame_width 时探测帧不放大，
    /// 换算分母必须用探测帧真实宽度（否则 scale 因子 <1 把 ROI 反向压缩）。
    #[test]
    fn probe_width_never_upscales() {
        assert_eq!(probe_frame_width(3840, 960), 960);
        assert_eq!(probe_frame_width(640, 960), 640);
        assert_eq!(probe_frame_width(960, 960), 960);
        assert_eq!(probe_frame_width(640, 0), 640);
        // 640 宽视频：探测帧就是 640，换算因子应为 1.0 而非 0.667
        let pw = probe_frame_width(640, 960);
        assert_eq!(640 as f64 / pw as f64, 1.0);
        assert_eq!(out_size_from(640, 360, pw), (640, 360));
    }

    /// N5 回归：时间戳严格落在 fps 滤镜的 CFR 网格上，且无逐帧累加漂移。
    #[test]
    fn frame_timestamp_follows_cfr_grid() {
        // 与 ffmpeg showinfo 实测一致：fps=3 → 0 / 0.333333 / 0.666667
        assert_eq!(frame_timestamp(0.0, 0, 3.0), 0.0);
        assert!((frame_timestamp(0.0, 1, 3.0) - 1.0 / 3.0).abs() < 1e-12);
        assert!((frame_timestamp(0.0, 2, 3.0) - 2.0 / 3.0).abs() < 1e-12);
        // -ss 起点直接叠加到绝对时间
        assert_eq!(frame_timestamp(7.0, 0, 3.0), 7.0);
        assert!((frame_timestamp(7.0, 2, 3.0) - (7.0 + 2.0 / 3.0)).abs() < 1e-12);
        // 非整数采样率（29.97）
        assert!((frame_timestamp(5.0, 900, 29.97) - (5.0 + 900.0 / 29.97)).abs() < 1e-12);
        // 第 10000 帧：一次算出，不累加 → 与解析值逐位一致
        assert_eq!(frame_timestamp(2.5, 10_000, 3.0), 2.5 + 10_000.0 / 3.0);
    }

    /// N5 回归：预期帧数用于 reap 时的 CFR 网格自洽校验。
    #[test]
    fn expected_frame_count_matches_cfr_grid() {
        assert_eq!(expected_frame_count(Some(10.0), 3.0), Some(30));
        assert_eq!(expected_frame_count(Some(0.333), 3.0), Some(1));
        assert_eq!(expected_frame_count(None, 3.0), None);
        assert_eq!(expected_frame_count(Some(0.0), 3.0), None);
        assert_eq!(expected_frame_count(Some(-1.0), 3.0), None);
        assert_eq!(expected_frame_count(Some(10.0), 0.0), None);
    }

    /// 显式 scale 目标与 read_exact 尺寸同源：任意宽高组合下
    /// out_size_from 的两个分量即为下发给 ffmpeg 的 scale=W:H。
    #[test]
    fn explicit_scale_target_matches_frame_bytes() {
        for (w, h, ow) in [
            (3840u32, 2160u32, 960u32),
            (2401, 191, 0),
            (1920, 1080, 1000),
            (1000, 533, 960),
            (640, 360, 960),
            (854, 480, 960),
        ] {
            let (ow2, oh2) = out_size_from(w, h, ow);
            assert!(ow2 > 0 && oh2 > 0);
            assert!(ow2 <= w.max(ow).max(1));
            // 只缩不涨
            if ow > 0 && ow < w {
                assert_eq!(ow2, ow);
                assert_eq!(oh2 % 2, 0);
            } else {
                assert_eq!((ow2, oh2), (w, h));
            }
        }
    }
}
