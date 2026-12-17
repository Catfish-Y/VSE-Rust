//! 视频解码方式解析：CPU 软件解码 / GPU 硬件解码（默认 D3D12VA，失败回退 D3D11VA）。
//!
//! ## 解码管线（GPU 模式，需自建 FFmpeg hse6+；D3D11VA 回退链兼容 hse5+）
//! 1. D3D12VA（默认）：
//!    `-hwaccel d3d12va -hwaccel_device N -hwaccel_output_format d3d12`；
//!    滤镜链 `fps=F,scale_d3d12=crop(ROI),hwdownload,format=nv12|p010le,setparams=...,format=gray|rgb24`
//!    在 GPU 上完成 fps 降采样与字幕 ROI 裁剪（VPP SourceRectangle，1:1 不缩放），
//!    `setparams` 复位 D3D12 滤镜输出的 bt709/tv 色彩元数据（避免后续 swscale
//!    色彩转换造成灰度/颜色偏移），再把 **ROI 小帧** 回读 CPU 转灰度/rgb24。
//!    依赖 scripts/patches/ffmpeg-scale-d3d12-hse.patch 提供的 crop_x/y/w/h。
//! 2. D3D11VA（回退）：`-hwaccel d3d11va -hwaccel_device N -hwaccel_output_format d3d11`；
//!    滤镜链 `fps=F,scale_d3d11=crop(ROI),hwdownload,format=nv12|p010le,format=gray|rgb24`，
//!    依赖 scripts/patches/ffmpeg-scale-d3d11-hse.patch（单 slice 输出池 + 裁剪参数）。
//! 3. 时间轴仍由 `fps` 滤镜 CFR 网格决定（fps 作用于硬件帧，只改时间戳/丢帧），
//!    帧顺序与 PTS 与 CPU 路径同源；实测硬解与 CPU 解码的 NV12 Y/UV 平面逐字节一致，
//!    回读后仅因 swscale 路径/硬件缩放存在极小像素差异（不影响阈值 28 的检测与 OCR）。
//! 4. 仅对编译了 D3D12VA/D3D11VA hwaccel 的编码尝试硬解（见 [`HW_CODECS`]）；
//!    其余编码（mpeg4/vp8/theora/rv40 等）直接走 CPU，避免 ffmpeg 静默软解冒充硬解。
//! 5. 启动前用同一适配器、同一 GPU 滤镜链试解一帧（含 VPP 裁剪）：D3D12VA 失败
//!    （旧 FFmpeg 缺 d3d12va/scale_d3d12/补丁、显卡/驱动不支持或该编码硬解不可用）
//!    自动回退 D3D11VA 再探测；两者都失败才回退 CPU 并记录告警。
//! 6. 适配器序号取自 DXGI 枚举，与 DirectML 的 `device_id` 同一套序号；
//!    默认取第一块非软件适配器（多显卡可在设置中心按名称指定）。
//! 7. M0/预览的 seek 抽帧不走硬解：每次调用都新起 ffmpeg 并初始化 GPU 设备，
//!    实测 4K 8 次 seek D3D11VA 12.5s / D3D12VA 11.1s，CPU 仅 8.5s（见 decode.rs seek_raw）。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, OnceLock};

use hse_core::config::DecodeConfig;
use hse_core::gpu::GpuInfo;

use crate::{ensure_ok, ffmpeg_bin, ffprobe_bin, tail_chars, tool_missing};

/// 启用了硬件解码 hwaccel 的视频编码（与 scripts/build-ffmpeg.sh 的 hwaccels 白名单一致）。
pub const HW_CODECS: &[&str] = &["h264", "hevc", "vp9", "mpeg2video", "vc1", "wmv3"];

/// D3D12VA 滤镜输出的色彩元数据复位滤镜：scale_d3d12 会把输出帧标记为
/// bt709/tv，直接接 format=gray/rgb24 会触发 swscale 色彩矩阵/范围转换
/// （实测灰度均差约 12 级），复位为 unknown 后与 CPU/D3D11 路径同源转换。
pub(crate) const D3D12_COLOR_RESET: &str =
    "setparams=range=unknown:colorspace=unknown:color_primaries=unknown:color_trc=unknown";

/// GPU 硬解后端：D3D12VA 为默认，探测失败回退 D3D11VA。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HwApi {
    D3d12va,
    D3d11va,
}

impl HwApi {
    /// ffmpeg `-hwaccel` 与日志使用的 API 名。
    pub fn ffmpeg_name(self) -> &'static str {
        match self {
            HwApi::D3d12va => "d3d12va",
            HwApi::D3d11va => "d3d11va",
        }
    }

    /// `-hwaccel_output_format` 使用的硬件帧格式名。
    pub fn output_format(self) -> &'static str {
        match self {
            HwApi::D3d12va => "d3d12",
            HwApi::D3d11va => "d3d11",
        }
    }

    /// 运行设备展示标签前缀（`D3D12VA@<GPU 名称>` / `D3D11VA@<GPU 名称>`）。
    pub fn label(self) -> &'static str {
        match self {
            HwApi::D3d12va => "D3D12VA",
            HwApi::D3d11va => "D3D11VA",
        }
    }
}

/// 一次解码的最终计划（进程内按视频 + 配置缓存）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodePlan {
    /// 实际使用的 GPU 硬解 API；None = CPU 软件解码。
    pub hw_api: Option<HwApi>,
    /// GPU 解码使用的 DXGI 适配器序号；None = CPU 软件解码。
    pub hw_adapter: Option<u32>,
    /// 实际使用的 GPU 友好名称（日志展示）。
    pub adapter_name: Option<String>,
    /// 请求了 GPU 但回退 CPU 时的原因（D3D12VA→D3D11VA 成功回退不算 CPU 回退）。
    pub fallback_reason: Option<String>,
    /// GPU 解码帧回读后的软件像素格式名（`scale_d3d11`/`scale_d3d12` 的 format
    /// / `hwdownload` 后）：8bit 用 `nv12`，10/12bit 用 `p010le`；CPU 计划为 None。
    pub hw_format: Option<&'static str>,
}

impl DecodePlan {
    pub fn cpu() -> Self {
        Self {
            hw_api: None,
            hw_adapter: None,
            adapter_name: None,
            fallback_reason: None,
            hw_format: None,
        }
    }

    fn fallback(reason: String) -> Self {
        tracing::warn!(reason = %reason, "GPU 解码不可用，回退 CPU 软件解码");
        Self { fallback_reason: Some(reason), ..Self::cpu() }
    }

    pub fn is_hw(&self) -> bool { self.hw_api.is_some() && self.hw_adapter.is_some() }
}

/// 向 ffmpeg 命令追加输入侧硬件解码参数（必须位于 `-i` 之前）。
/// 保留硬件帧输出（d3d12/d3d11），由后续 GPU 滤镜链完成 fps/crop 后再 hwdownload。
pub fn append_hwaccel_args(cmd: &mut Command, plan: &DecodePlan) {
    if let (Some(api), Some(idx)) = (plan.hw_api, plan.hw_adapter) {
        append_hwaccel(cmd, api, idx);
    }
}

fn append_hwaccel(cmd: &mut Command, api: HwApi, adapter: u32) {
    let idx_s = adapter.to_string();
    cmd.args([
        "-hwaccel", api.ffmpeg_name(),
        "-hwaccel_device", &idx_s,
        "-hwaccel_output_format", api.output_format(),
    ]);
}

/// 编码是否在硬件解码白名单内（大小写不敏感）。
pub fn codec_hw_supported(codec: &str) -> bool {
    let c = codec.trim().to_ascii_lowercase();
    HW_CODECS.iter().any(|x| *x == c)
}

/// 源视频像素格式 → 硬解帧回读用的软件格式名。
/// 8bit → NV12；10/12bit → P010（scale_d3d11/scale_d3d12 均统一输出 P010）。
pub fn hw_frame_format(pix_fmt: &str) -> &'static str {
    let p = pix_fmt.trim().to_ascii_lowercase();
    // 注意不能简单用 contains("12")：8bit 的 "nv12" 也含 "12"，必须按位深后缀/前缀判断
    let high_bit = p.starts_with("p010")
        || p.starts_with("p012")
        || p.starts_with("p016")
        || p.contains("10")
        || p.ends_with("12le")
        || p.ends_with("12be");
    if high_bit {
        "p010le"
    } else {
        "nv12"
    }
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
/// ffprobe（取编码）+ 一帧硬解探测（先 D3D12VA，失败再试 D3D11VA），之后命中缓存。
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
    let info = match probe_stream_info(video) {
        Ok(i) => i,
        Err(e) => return DecodePlan::fallback(format!("无法读取视频编码: {e}")),
    };
    if !codec_hw_supported(&info.codec) {
        return DecodePlan::fallback(format!(
            "视频编码 {} 不支持 GPU 硬件解码（D3D12VA/D3D11VA），使用 CPU",
            info.codec
        ));
    }
    let wanted = cfg.gpu_name.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let gpus: Vec<GpuInfo> = hse_core::gpu::list_gpus().into_iter().filter(|g| !g.software).collect();
    let adapter = match select_adapter(&gpus, wanted) {
        Ok(g) => g,
        Err(reason) => return DecodePlan::fallback(reason),
    };
    let adapter_id = adapter.id.max(0) as u32;
    let sw = hw_frame_format(&info.pix_fmt);
    let api = match probe_hw_decode(video, adapter_id, sw, HwApi::D3d12va) {
        Ok(()) => HwApi::D3d12va,
        Err(err12) => match probe_hw_decode(video, adapter_id, sw, HwApi::D3d11va) {
            Ok(()) => {
                tracing::warn!(
                    gpu = %adapter.name, error = %err12,
                    "D3D12VA 硬解探测失败，回退 D3D11VA"
                );
                HwApi::D3d11va
            }
            Err(err11) => {
                return DecodePlan::fallback(format!(
                    "GPU 硬解探测失败（{}）: D3D12VA: {err12}；D3D11VA: {err11}",
                    adapter.name
                ));
            }
        },
    };
    tracing::info!(
        codec = %info.codec, pix_fmt = %info.pix_fmt, api = %api.label(),
        adapter = adapter_id, gpu = %adapter.name,
        "视频解码使用 GPU 硬件加速（GPU 侧 fps+裁剪，仅回读 ROI）"
    );
    DecodePlan {
        hw_api: Some(api),
        hw_adapter: Some(adapter_id),
        adapter_name: Some(adapter.name.clone()),
        fallback_reason: None,
        hw_format: Some(sw),
    }
}

struct StreamInfo {
    codec: String,
    pix_fmt: String,
}

/// 读取首个视频流的编码名与像素格式（速度远快于完整 probe_video）。
fn probe_stream_info(video: &Path) -> Result<StreamInfo, String> {
    let out = hse_core::proc::command_no_window(ffprobe_bin())
        .args([
            "-v", "error", "-select_streams", "v:0",
            "-show_entries", "stream=codec_name,pix_fmt", "-of", "default=noprint_wrappers=1",
        ])
        .arg(video)
        .output()
        .map_err(|e| format!("无法启动 ffprobe: {e}"))?;
    ensure_ok("ffprobe", out.status, &String::from_utf8_lossy(&out.stderr))
        .map_err(|e| e.to_string())?;
    let text = String::from_utf8_lossy(&out.stdout);
    let mut codec = String::new();
    let mut pix_fmt = String::new();
    for line in text.lines() {
        if let Some(v) = line.strip_prefix("codec_name=") { codec = v.trim().to_ascii_lowercase(); }
        if let Some(v) = line.strip_prefix("pix_fmt=") { pix_fmt = v.trim().to_ascii_lowercase(); }
    }
    if codec.is_empty() {
        return Err("ffprobe 未返回视频编码名".into());
    }
    Ok(StreamInfo { codec, pix_fmt })
}

/// 用目标适配器按与正式流水线同构的 GPU 滤镜链试解一帧：
/// 验证 ffmpeg 编译了对应 hwaccel + hwdownload + scale_d3d11/scale_d3d12 裁剪补丁、
/// 设备可用、该视频确实能硬解且 VPP 裁剪可执行。输出固定 64×64 灰度（4096 字节），
/// 避免为大分辨率视频传输整帧。
fn probe_hw_decode(video: &Path, adapter: u32, sw_format: &str, api: HwApi) -> Result<(), String> {
    // 注意：scale_d3d12 的尺寸选项是 w/h，scale_d3d11 是 width/height，二者不通用。
    // 写错会导致 ffmpeg 报 "Option not found" → 探测失败 → 错误回退到另一后端。
    let vf = match api {
        HwApi::D3d12va => format!(
            "fps=1,scale_d3d12=w=64:h=64:format={sw_format}:crop_x=0:crop_y=0:crop_w=64:crop_h=64,\
             hwdownload,format={sw_format},{},format=gray",
            D3D12_COLOR_RESET
        ),
        HwApi::D3d11va => format!(
            "fps=1,scale_d3d11=width=64:height=64:format={sw_format}:crop_x=0:crop_y=0:crop_w=64:crop_h=64,\
             hwdownload,format={sw_format},format=gray"
        ),
    };
    let mut cmd = hse_core::proc::command_no_window(ffmpeg_bin());
    cmd.args(["-hide_banner", "-loglevel", "error"]);
    append_hwaccel(&mut cmd, api, adapter);
    let out = cmd
        .arg("-i").arg(video)
        .args(["-map", "0:v:0", "-frames:v", "1", "-an", "-sn", "-vf", &vf])
        .args(["-f", "rawvideo", "-pix_fmt", "gray", "pipe:1"])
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

    fn plan(api: HwApi, adapter: u32) -> DecodePlan {
        DecodePlan {
            hw_api: Some(api),
            hw_adapter: Some(adapter),
            adapter_name: Some("GPU".into()),
            fallback_reason: None,
            hw_format: Some("nv12"),
        }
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

        let mut d12 = Command::new("ffmpeg");
        append_hwaccel_args(&mut d12, &plan(HwApi::D3d12va, 2));
        let args: Vec<_> = d12.get_args().map(|s| s.to_string_lossy().into_owned()).collect();
        // 必须保留 d3d12 帧输出（不加 -hwaccel_output_format 会每帧回读全帧）
        let expected = ["-hwaccel", "d3d12va", "-hwaccel_device", "2", "-hwaccel_output_format", "d3d12"]
            .map(String::from);
        assert_eq!(args, expected);

        let mut d11 = Command::new("ffmpeg");
        append_hwaccel_args(&mut d11, &plan(HwApi::D3d11va, 1));
        let args: Vec<_> = d11.get_args().map(|s| s.to_string_lossy().into_owned()).collect();
        let expected = ["-hwaccel", "d3d11va", "-hwaccel_device", "1", "-hwaccel_output_format", "d3d11"]
            .map(String::from);
        assert_eq!(args, expected);
    }

    #[test]
    fn hw_api_labels() {
        assert_eq!(HwApi::D3d12va.label(), "D3D12VA");
        assert_eq!(HwApi::D3d11va.label(), "D3D11VA");
        assert_eq!(HwApi::D3d12va.ffmpeg_name(), "d3d12va");
        assert_eq!(HwApi::D3d11va.output_format(), "d3d11");
    }

    #[test]
    fn hw_frame_format_maps_bit_depth() {
        assert_eq!(hw_frame_format("yuv420p"), "nv12");
        assert_eq!(hw_frame_format("yuvj420p"), "nv12");
        assert_eq!(hw_frame_format("nv12"), "nv12");
        assert_eq!(hw_frame_format("yuv420p10le"), "p010le");
        assert_eq!(hw_frame_format("YUV420P10BE"), "p010le");
        assert_eq!(hw_frame_format("yuv420p12le"), "p010le");
        assert_eq!(hw_frame_format("p010le"), "p010le");
        assert_eq!(hw_frame_format("p016le"), "p010le");
        assert_eq!(hw_frame_format(""), "nv12");
    }

    #[test]
    fn cpu_config_never_requires_probe() {
        // 不存在的视频 + CPU 配置：直接返回 CPU 计划，不触发任何子进程
        let plan = resolve_decode_plan(Path::new("no-such-video.mp4"), &DecodeConfig::default());
        assert_eq!(plan, DecodePlan::cpu());
    }
}
