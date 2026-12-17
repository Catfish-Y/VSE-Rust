//! hse-video: M0 预检 + 解码抽帧（FR-M0-01~03）。
//!
//! 解码策略：调用系统 ffmpeg/ffprobe 子进程（rawvideo 管道），不引入 C 绑定，
//! 构建零负担；支持 CPU 软件解码与 GPU 硬件解码（默认 D3D12VA，失败回退 D3D11VA；配置 decode.mode）。

pub mod accel;
pub mod decode;
pub mod probe;

pub use accel::{
    append_hwaccel_args, codec_hw_supported, resolve_decode_plan, DecodePlan, HwApi, HW_CODECS,
};
pub use decode::{
    rgb_to_gray, rgb_to_gray_into, rgb_to_gray_value, FrameReader, FrameReaderSpec, GrayFrame,
    RgbFrame,
};
pub use probe::{export_soft_sub, probe_video};

use hse_core::error::{HseError, Result};

/// 外部工具路径解析：HSE_FFMPEG / HSE_FFPROBE 环境变量优先，
/// 其次当前 exe 同目录（随包分发场景），最后 PATH。
pub fn ffmpeg_bin() -> String { resolve_tool("HSE_FFMPEG", "ffmpeg") }

pub fn ffprobe_bin() -> String { resolve_tool("HSE_FFPROBE", "ffprobe") }

fn resolve_tool(env_key: &str, name: &str) -> String {
    if let Ok(p) = std::env::var(env_key) {
        if !p.is_empty() { return p; }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let cand = dir.join(format!("{name}.exe"));
            if cand.is_file() { return cand.to_string_lossy().into_owned(); }
        }
    }
    name.into()
}

pub(crate) fn tool_missing(tool: &str, e: &std::io::Error) -> HseError {
    HseError::external(tool, format!("无法启动（请安装或设置 HSE_FFMPEG/HSE_FFPROBE）: {e}"))
}

pub(crate) fn ensure_ok(tool: &str, status: std::process::ExitStatus, stderr: &str) -> Result<()> {
    if status.success() {
        Ok(())
    } else {
        let tail: String = tail_chars(stderr, 400);
        Err(HseError::external(tool, format!("退出码 {:?}: {}", status.code(), tail.trim())))
    }
}

/// 取字符串末尾 n 个字符（错误日志尾部信息最有价值）。
pub(crate) fn tail_chars(s: &str, n: usize) -> String {
    let total = s.chars().count();
    s.chars().skip(total.saturating_sub(n)).collect()
}
