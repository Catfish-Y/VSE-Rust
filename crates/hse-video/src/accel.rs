//! 视频解码方式解析：CPU 软件解码 / D3D11VA 硬件解码。
//!
//! ## 行为一致性约束（硬件 vs 软件）
//! 1. 只加 `-hwaccel d3d11va -hwaccel_device N`，**不设置** `-hwaccel_output_format`：
//!    ffmpeg 会把硬解帧传回系统内存，`fps` / `crop exact=1` / 显式 `scale` /
//!    `format` 仍全部在 CPU 滤镜链上执行，输出尺寸、色度对齐与 rawvideo 字节数
//!    与软件解码路径完全同源。
//! 2. 时间轴仍由 `fps` 滤镜 CFR 网格决定，帧顺序与 PTS 不因硬解改变。
//! 3. 仅对编译了 D3D11VA hwaccel 的编码尝试硬解（见 [`HW_CODECS`]）；
//!    其余编码（mpeg4/vp8/theora/rv40 等）直接走 CPU，避免 ffmpeg 静默软解冒充硬解。
//! 4. 启动前用同一适配器试解一帧：不支持该编码档次（如老显卡的 10-bit HEVC）
//!    或驱动/设备不可用时直接回退 CPU，不改变最终结果。
//! 5. 适配器序号取自 DXGI 枚举，与 DirectML 的 `device_id` 同一套序号。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, OnceLock};

use hse_core::config::DecodeConfig;
use hse_core::gpu::GpuInfo;

use crate::{ensure_ok, ffmpeg_bin, ffprobe_bin, tail_chars, tool_missing};

/// 启用了 D3D11VA hwaccel 的视频编码（与 scripts/build-ffmpeg.sh 的 hwaccels 白名单一致）。
pub const HW_CODECS: &[&str] = &["h264", "hevc", "vp9", "mpeg2video", "vc1", "wmv3"];

/// 一次解码的最终计划（进程内按视频 + 配置缓存）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodePlan {
    /// D3D11VA 使用的 DXGI 适配器序号；None = CPU 软件解码。
    pub hw_adapter: Option<u32>,
    /// 实际使用的 GPU 友好名称（日志展示）。
    pub adapter_name: Option<String>,
    /// 请求了 GPU 但回退 CPU 时的原因。
    pub fallback_reason: Option<String>,
}

impl DecodePlan {
    pub fn cpu() -> Self {
        Self { hw_adapter: None, adapter_name: None, fallback_reason: None }
    }

    fn fallback(reason: String) -> Self {
        tracing::warn!(reason = %reason, "GPU 解码不可用，回退 CPU 软件解码");
        Self { hw_adapter: None, adapter_name: None, fallback_reason: Some(reason) }
    }

    pub fn is_hw(&self) -> bool { self.hw_adapter.is_some() }
}

/// 向 ffmpeg 命令追加输入侧硬件解码参数（必须位于 `-i` 之前）。
pub fn append_hwaccel_args(cmd: &mut Command, plan: &DecodePlan) {
    if let Some(idx) = plan.hw_adapter {
        let idx_s = idx.to_string();
        cmd.args(["-hwaccel", "d3d11va", "-hwaccel_device", &idx_s]);
    }
}

/// 编码是否在 D3D11VA 白名单内（大小写不敏感）。
pub fn codec_hw_supported(codec: &str) -> bool {
    let c = codec.trim().to_ascii_lowercase();
    HW_CODECS.iter().any(|x| *x == c)
}

/// 纯函数：从非软件 GPU 列表中选出目标适配器。
/// 指定名称未找到时不擅自换卡（结果虽同但性能/行为不可预期），返回回退原因。
fn select_adapter<'a>(gpus: &'a [GpuInfo], wanted: Option<&str>) -> std::result::Result<&'a GpuInfo, String> {
    if gpus.is_empty() {
        return Err("未检测到可用的 GPU 设备，使用 CPU".into());
    }
    match wanted.map(str::trim).filter(|s| !s.is_empty()) {
        Some(name) => gpus
            .iter()
            .find(|g| g.name.eq_ignore_ascii_case(name))
            .ok_or_else(|| format!("未找到所选 GPU「{name}」，使用 CPU")),
        None => Ok(&gpus[0]),
    }
}

type PlanKey = (PathBuf, String); // (video, gpu_name; 空串 = 默认首卡)

fn cache() -> &'static Mutex<HashMap<PlanKey, DecodePlan>> {
    static CACHE: OnceLock<Mutex<HashMap<PlanKey, DecodePlan>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 解析并缓存解码计划。CPU 模式零探测开销；GPU 模式首次调用做一次
/// ffprobe（取编码）+ 一帧硬解探测，之后命中缓存。
pub fn resolve_decode_plan(video: &Path, cfg: &DecodeConfig) -> DecodePlan {
    if !cfg.wants_gpu() {
        return DecodePlan::cpu();
    }
    let key: PlanKey = (video.to_path_buf(), cfg.gpu_name.clone().unwrap_or_default());
    // 持有锁完成探测：预览抽帧等多线程同时首调时只探测一次
    let mut guard = cache().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(p) = guard.get(&key) {
        return p.clone();
    }
    let plan = resolve_uncached(video, cfg);
    guard.insert(key, plan.clone());
    plan
}

fn resolve_uncached(video: &Path, cfg: &DecodeConfig) -> DecodePlan {
    let codec = match probe_codec(video) {
        Ok(c) => c,
        Err(e) => return DecodePlan::fallback(format!("无法读取视频编码: {e}")),
    };
    if !codec_hw_supported(&codec) {
        return DecodePlan::fallback(format!("视频编码 {codec} 不支持 D3D11VA 硬件解码，使用 CPU"));
    }
    let wanted = cfg.gpu_name.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let gpus: Vec<GpuInfo> = hse_core::gpu::list_gpus().into_iter().filter(|g| !g.software).collect();
    let adapter = match select_adapter(&gpus, wanted) {
        Ok(g) => g,
        Err(reason) => return DecodePlan::fallback(reason),
    };
    let adapter_id = adapter.id.max(0) as u32;
    if let Err(reason) = probe_hw_decode(video, adapter_id) {
        return DecodePlan::fallback(format!("GPU 硬解探测失败（{}）: {reason}", adapter.name));
    }
    tracing::info!(
        codec = %codec, adapter = adapter_id, gpu = %adapter.name,
        "视频解码使用 D3D11VA 硬件加速"
    );
    DecodePlan {
        hw_adapter: Some(adapter_id),
        adapter_name: Some(adapter.name.clone()),
        fallback_reason: None,
    }
}

/// 读取首个视频流的编码名（速度远快于完整 probe_video）。
fn probe_codec(video: &Path) -> Result<String, String> {
    let out = hse_core::proc::command_no_window(ffprobe_bin())
        .args([
            "-v", "error", "-select_streams", "v:0",
            "-show_entries", "stream=codec_name", "-of", "default=noprint_wrappers=1:nokey=1",
        ])
        .arg(video)
        .output()
        .map_err(|e| format!("无法启动 ffprobe: {e}"))?;
    ensure_ok("ffprobe", out.status, &String::from_utf8_lossy(&out.stderr))
        .map_err(|e| e.to_string())?;
    let codec = String::from_utf8_lossy(&out.stdout)
        .lines().next().unwrap_or("").trim().to_ascii_lowercase();
    if codec.is_empty() {
        return Err("ffprobe 未返回视频编码名".into());
    }
    Ok(codec)
}

/// 用目标适配器试解一帧：验证 ffmpeg 编译了 d3d11va、设备可用、该视频确实能硬解。
/// 输出缩到 160×90 灰度，避免为大分辨率视频传输整帧。
fn probe_hw_decode(video: &Path, adapter: u32) -> Result<(), String> {
    let adapter_s = adapter.to_string();
    let out = hse_core::proc::command_no_window(ffmpeg_bin())
        .args([
            "-hide_banner", "-loglevel", "error",
            "-hwaccel", "d3d11va", "-hwaccel_device", &adapter_s,
        ])
        .arg("-i").arg(video)
        .args([
            "-map", "0:v:0", "-frames:v", "1", "-an", "-sn",
            "-vf", "scale=160:90,format=gray",
            "-f", "rawvideo", "-pix_fmt", "gray", "pipe:1",
        ])
        .output()
        .map_err(|e| tool_missing("ffmpeg", &e).to_string())?;
    if !out.status.success() {
        let msg = tail_chars(&String::from_utf8_lossy(&out.stderr), 300)
            .trim().replace('\r', " ").replace('\n', " ");
        return Err(if msg.is_empty() {
            format!("ffmpeg 退出码 {:?}", out.status.code())
        } else {
            msg
        });
    }
    if out.stdout.is_empty() {
        return Err("硬解探测未产出任何帧".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gpu(id: i32, name: &str) -> GpuInfo {
        GpuInfo { id, name: name.into(), vram_mb: 0, software: false }
    }

    #[test]
    fn codec_whitelist_matches_build_recipe() {
        assert!(codec_hw_supported("h264"));
        assert!(codec_hw_supported(" HEVC "));
        assert!(codec_hw_supported("vp9"));
        assert!(!codec_hw_supported("mpeg4"));
        assert!(!codec_hw_supported("vp8"));
        assert!(!codec_hw_supported("av1"));
        assert!(!codec_hw_supported(""));
    }

    #[test]
    fn select_adapter_defaults_to_first_and_respects_name() {
        let gpus = vec![gpu(0, "Intel UHD"), gpu(2, "NVIDIA RTX")];
        assert_eq!(select_adapter(&gpus, None).unwrap().id, 0);
        assert_eq!(select_adapter(&gpus, Some("  ")).unwrap().id, 0);
        assert_eq!(select_adapter(&gpus, Some("nvidia rtx")).unwrap().id, 2);
        // 指定名称不存在：回退 CPU，不擅自换卡
        let err = select_adapter(&gpus, Some("AMD 不存在")).unwrap_err();
        assert!(err.contains("AMD 不存在"));
        // 无可用 GPU
        assert!(select_adapter(&[], None).is_err());
    }

    #[test]
    fn hwaccel_args_only_for_gpu_plan() {
        let mut cpu = Command::new("ffmpeg");
        append_hwaccel_args(&mut cpu, &DecodePlan::cpu());
        assert!(cpu.get_args().next().is_none());

        let plan = DecodePlan {
            hw_adapter: Some(2),
            adapter_name: Some("NVIDIA RTX".into()),
            fallback_reason: None,
        };
        let mut gpu = Command::new("ffmpeg");
        append_hwaccel_args(&mut gpu, &plan);
        let args: Vec<_> = gpu.get_args().map(|s| s.to_string_lossy().into_owned()).collect();
        let expected = ["-hwaccel", "d3d11va", "-hwaccel_device", "2"].map(String::from);
        assert_eq!(args, expected);
    }

    #[test]
    fn cpu_config_never_requires_probe() {
        // 不存在的视频 + CPU 配置：直接返回 CPU 计划，不触发任何子进程
        let plan = resolve_decode_plan(Path::new("no-such-video.mp4"), &DecodeConfig::default());
        assert_eq!(plan, DecodePlan::cpu());
    }
}
