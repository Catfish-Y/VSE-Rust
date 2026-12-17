use serde::{Deserialize, Serialize};

use crate::error::{HseError, Result};

/// 主配置，契约见设计文档 §4.1。字段名与文档 JSON 一致（camelCase 处用 rename）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub version: String,
    pub video: String,
    pub workdir: String,
    #[serde(default)]
    pub detection: DetectionConfig,
    #[serde(default)]
    pub strip: StripConfig,
    #[serde(default)]
    pub grid: GridConfig,
    pub recognition: RecognitionConfig,
    #[serde(default)]
    pub post: PostConfig,
    #[serde(default)]
    pub output: OutputConfig,
    #[serde(default)]
    pub artifacts: ArtifactsConfig,
    #[serde(default)]
    pub decode: DecodeConfig,
}

/// 视频解码方式（M1 检测的全片顺序解码生效：GPU 侧完成 fps 降采样与字幕 ROI 裁剪后
/// 只回读 ROI 小帧；M0 探测帧与 GUI 预览的 seek 抽帧固定走 CPU——每次新起进程初始化
/// GPU 设备反而更慢）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DecodeConfig {
    /// "cpu"（默认，软件解码）| "gpu"（GPU 硬件解码：默认 D3D12VA，探测失败回退
    /// D3D11VA，两者都不可用时回退 CPU）
    #[serde(default = "dec_mode")]
    pub mode: String,
    /// GPU 友好名称（DXGI 适配器描述）。mode=gpu 时生效：
    /// None/空 = 第一块非软件 GPU（DXGI 顺序）；指定名称不存在或硬解不可用时回退 CPU 并告警。
    #[serde(default)]
    pub gpu_name: Option<String>,
}

fn dec_mode() -> String { "cpu".into() }

impl Default for DecodeConfig {
    fn default() -> Self {
        Self { mode: dec_mode(), gpu_name: None }
    }
}

impl DecodeConfig {
    /// 是否请求 GPU 解码（实际是否生效由 hse_video 的运行时探测决定）。
    pub fn wants_gpu(&self) -> bool { self.mode == "gpu" }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArtifactsConfig {
    /// memory（默认）：图像中间产物与日志不落盘，仅保留 manifest 等小 JSON；
    /// debug：全部中间图像与日志落盘，便于排查。
    #[serde(default = "a_mode")]
    pub mode: String,
}

fn a_mode() -> String { "memory".into() }

impl Default for ArtifactsConfig {
    fn default() -> Self { Self { mode: a_mode() } }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DetectionConfig {
    /// native | vsf；vsf 需要 vsf_path 指向用户自备的 VideoSubFinder（GPLv2，不随包分发）
    #[serde(default = "d_engine")]
    pub engine: String,
    #[serde(default)]
    pub vsf_path: Option<String>,
    #[serde(default = "d_threads")]
    pub cpu_threads: usize,
    #[serde(default = "d_search_fps")]
    pub search_fps: f64,
    #[serde(default)]
    pub roi: Option<Roi>,
    #[serde(default = "d_true")]
    pub native_fallback: bool,
    #[serde(default = "d_roi_padding")]
    pub roi_padding: u32,
    #[serde(default = "d_min_band_height")]
    pub min_band_height: u32,
    #[serde(default = "d_probe_width")]
    pub probe_frame_width: u32,
}

fn d_engine() -> String { "native".into() }
fn d_threads() -> usize { num_cpus_default() }
fn d_search_fps() -> f64 { 3.0 }
fn d_true() -> bool { true }
fn d_roi_padding() -> u32 { 8 }
fn d_min_band_height() -> u32 { 24 }
fn d_probe_width() -> u32 { 960 }

fn num_cpus_default() -> usize {
    std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4)
}

impl Default for DetectionConfig {
    fn default() -> Self {
        Self {
            engine: d_engine(),
            vsf_path: None,
            cpu_threads: d_threads(),
            search_fps: d_search_fps(),
            roi: None,
            native_fallback: d_true(),
            roi_padding: d_roi_padding(),
            min_band_height: d_min_band_height(),
            probe_frame_width: d_probe_width(),
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct Roi {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl Roi {
    pub fn right(&self) -> u32 { self.x.saturating_add(self.width) }
    pub fn bottom(&self) -> u32 { self.y.saturating_add(self.height) }

    /// 裁剪到帧边界内；越界或零面积返回 None。
    pub fn clamp_to(&self, frame_w: u32, frame_h: u32) -> Option<Roi> {
        let x = self.x.min(frame_w);
        let y = self.y.min(frame_h);
        let r = self.right().min(frame_w);
        let b = self.bottom().min(frame_h);
        if r <= x || b <= y { return None; }
        Some(Roi { x, y, width: r - x, height: b - y })
    }

    pub fn pad(&self, padding: u32, frame_w: u32, frame_h: u32) -> Roi {
        let x = self.x.saturating_sub(padding);
        let y = self.y.saturating_sub(padding);
        let r = self.right().saturating_add(padding).min(frame_w);
        let b = self.bottom().saturating_add(padding).min(frame_h);
        Roi { x, y, width: r.saturating_sub(x), height: b.saturating_sub(y) }
    }

    /// 对齐 ROI 到偶数坐标/尺寸：ffmpeg crop 对色度二次采样格式会隐式取偶，
    /// 此处提前统一，保证名义值 == 实际输出，rawvideo 字节切分不失步。
    /// 所有产生 ROI 的路径（自动候选、用户手选、GUI）都必须经过它。
    /// 只缩不涨；对齐后宽或高 < 2 返回 None。
    pub fn align_chroma(&self) -> Option<Roi> {
        let x = self.x & !1;
        let y = self.y & !1;
        let w = self.width & !1;
        let h = self.height & !1;
        if w < 2 || h < 2 { return None; }
        Some(Roi { x, y, width: w, height: h })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StripConfig {
    /// 采样帧率兜底值：M2 的断句/end_t 由 `frames.json` 实测间隔决定
    /// （见 `hse_strip::measured_sample_interval`），本字段仅在帧记录不足时回退。
    /// 要调时间轴精度请改 `detection.search_fps`。
    #[serde(default = "s_fps")]
    pub fps: f64,
    #[serde(default = "s_phash")]
    pub phash_threshold: u32,
    #[serde(default = "s_ssim")]
    pub ssim_threshold: f64,
    #[serde(default = "s_cells")]
    pub cells_per_row: u32,
    #[serde(default = "s_max_width")]
    pub max_ocr_image_width: u32,
    /// 每条条带保留的代表帧上限。runtime=onnx 时流水线强制为 1：
    /// det+rec 逐条带识别下，多帧拼进同一张条带会把不同帧的文字
    /// 混进同一条字幕（识别错误的常见来源）；VLM 网格档可保留多帧。
    #[serde(default = "s_max_frames")]
    pub max_frames_per_strip: u32,
}

fn s_fps() -> f64 { 2.0 }
fn s_phash() -> u32 { 10 }
fn s_ssim() -> f64 { 0.88 }
fn s_cells() -> u32 { 6 }
fn s_max_width() -> u32 { 960 }
fn s_max_frames() -> u32 { 1 }

impl Default for StripConfig {
    fn default() -> Self {
        Self {
            fps: s_fps(), phash_threshold: s_phash(), ssim_threshold: s_ssim(),
            cells_per_row: s_cells(), max_ocr_image_width: s_max_width(),
            max_frames_per_strip: s_max_frames(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GridConfig {
    #[serde(default = "g_true")]
    pub enabled: bool,
    #[serde(default = "g_rows")]
    pub max_rows: u32,
    #[serde(default = "g_cols")]
    pub max_cols: u32,
    #[serde(default = "g_size")]
    pub target_size: u32,
}

fn g_true() -> bool { true }
fn g_rows() -> u32 { 10 }
fn g_cols() -> u32 { 3 }
fn g_size() -> u32 { 1500 }

impl Default for GridConfig {
    fn default() -> Self {
        Self { enabled: g_true(), max_rows: g_rows(), max_cols: g_cols(), target_size: g_size() }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecognitionConfig {
    /// glm-ocr | hyocr | pp-ocrv6（runtime=onnx 时对应 PP-OCRv6）
    #[serde(default = "r_model")]
    pub model: String,
    /// llama-server（本地 sidecar）| openai（外部 OpenAI 兼容 API）| onnx（PP-OCRv6 快速档）
    #[serde(default = "r_runtime")]
    pub runtime: String,
    #[serde(default = "r_endpoint")]
    pub endpoint: String,
    #[serde(default = "r_mode")]
    pub service_mode: String,
    #[serde(default = "r_timeout")]
    pub timeout_s: u64,
    #[serde(default = "r_batch")]
    pub batch_size: u32,
    #[serde(default = "r_temp")]
    pub temperature: f64,
    /// llama-server 可执行文件（runtime=llama-server 时必填）
    #[serde(default)]
    pub server_bin: Option<String>,
    /// GGUF 模型路径（runtime=llama-server 时必填）
    #[serde(default)]
    pub model_path: Option<String>,
    /// 多模态投影 mmproj 路径（VLM 需要）
    #[serde(default)]
    pub mmproj_path: Option<String>,
    /// 备用模型端点（主服务连续失败 3 次后切换，FR-M4-06）
    #[serde(default)]
    pub fallback_endpoint: Option<String>,
    #[serde(default = "r_conf")]
    pub review_confidence_threshold: f64,
    /// 识别密度：default（去重后代表帧）| adaptive（短闪/低置信句逐帧）| dense（全部帧逐帧）
    #[serde(default = "r_density")]
    pub ocr_density: String,
    /// ONNX PP-OCRv6 引擎配置（runtime=onnx 时生效）
    #[serde(default)]
    pub onnx: OnnxConfig,
}

/// ONNX PP-OCRv6 快速档配置（M-C1）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OnnxConfig {
    /// 模型根目录（含 PP-OCRv6_{tier}_{det,rec}_onnx 子目录）。
    /// 缺省解析顺序：HSE_ONNX_MODEL_DIR 环境变量 > exe 同目录 models/
    #[serde(default)]
    pub model_dir: Option<String>,
    /// 检测模型档位：tiny | small | medium
    #[serde(default = "o_tier")]
    pub det_tier: String,
    /// 识别模型档位：tiny | small | medium（可与 det 混搭）
    #[serde(default = "o_tier")]
    pub rec_tier: String,
    /// rec 批大小（同批内动态宽补齐）
    #[serde(default = "o_batch")]
    pub rec_batch: usize,
    /// 请求 DirectML GPU 加速（需构建时启用 directml feature；
    /// 不可用时自动回退 CPU，仅告警不失败）
    #[serde(default)]
    pub use_dml: bool,
    /// 推理设备："auto"（有 GPU 用 GPU，失败回退 CPU）| "gpu" | "cpu"。
    /// 显式设置时优先于 use_dml（后者保留向后兼容）。
    #[serde(default = "o_device")]
    pub device: String,
    /// DirectML 设备序号（DXGI 适配器枚举序，0 = 默认适配器）。
    /// 多显卡机器可指定独显；序号无效时回退默认设备并告警。
    /// 优先用 gpu_name 匹配，本字段为兼容兜底。
    #[serde(default)]
    pub gpu_id: i32,
    /// GPU 友好名称（如 "NVIDIA GeForce GTX 1070 with Max-Q Design"）。
    /// UI 按名称选择：名称比 DXGI 序号稳定；匹配不到回退 gpu_id，再回退默认适配器。
    #[serde(default)]
    pub gpu_name: Option<String>,
    /// CPU 推理线程数（intra-op）。0 = 自动（逻辑核数的一半，2~8）。
    /// GPU 模式下该值只影响少量 CPU 回退算子。
    #[serde(default)]
    pub intra_threads: usize,
    /// det 输入短边目标（像素）。字幕条带很矮，直接按模型默认策略
    /// 会把 720x60 放大到 7000+ 宽（数百万像素，CPU 上极慢）。
    /// 引擎按此短边等比放大（只放大不缩小），文字高度 ≈48px 时识别最佳。
    /// 0 = 沿用模型 inference.yml 的默认策略。
    #[serde(default = "o_det_short")]
    pub det_short_side: u32,
    /// det 输入总像素上限（防止极端条带放大爆内存/显存）。
    #[serde(default = "o_det_max_px")]
    pub det_max_pixels: u32,
    /// DB 二值化阈值覆盖（0~1）。None = 用模型 inference.yml 自带值。
    /// 调低 → 召回更多淡色/描边字幕但噪声框变多；调高相反。
    #[serde(default)]
    pub det_thresh: Option<f32>,
    /// DB 框得分阈值覆盖（0~1）。None = 用模型自带值。
    /// 调低 → 保留更多低置信文本框（可能引入误检）。
    #[serde(default)]
    pub det_box_thresh: Option<f64>,
    /// 低置信度重识别：整条置信度低于 review_confidence_threshold 时，
    /// 用更宽松的 det 阈值 + 更大输入再识别一次，取置信度更高的结果。
    /// 只对低置信条带生效，速度开销可控。
    #[serde(default = "o_true")]
    pub retry_low_confidence: bool,
}

fn o_tier() -> String { "small".into() }
fn o_batch() -> usize { 8 }
fn o_device() -> String { "auto".into() }
fn o_det_short() -> u32 { 48 }
fn o_det_max_px() -> u32 { 1_500_000 }
fn o_true() -> bool { true }

impl Default for OnnxConfig {
    fn default() -> Self {
        Self {
            model_dir: None, det_tier: o_tier(), rec_tier: o_tier(), rec_batch: o_batch(),
            use_dml: false, device: o_device(), gpu_id: 0, gpu_name: None, intra_threads: 0,
            det_short_side: o_det_short(), det_max_pixels: o_det_max_px(),
            det_thresh: None, det_box_thresh: None, retry_low_confidence: true,
        }
    }
}

impl OnnxConfig {
    /// 是否请求 GPU：device 显式指定优先，未识别值按 auto 处理。
    pub fn wants_gpu(&self) -> bool {
        match self.device.as_str() {
            "cpu" => false,
            "gpu" => true,
            _ => true, // auto：尝试 GPU，失败回退 CPU
        }
    }

    /// device 是否允许失败回退 CPU（"gpu" 硬指定时同样回退，仅日志级别不同）。
    pub fn device_is_auto(&self) -> bool { self.device == "auto" }
}

fn r_model() -> String { "glm-ocr".into() }
// 默认 onnx：随包 PP-OCRv6 模型开箱即用（与 GUI 一致）；
// VLM 质量档通过 runtime=llama-server/openai 显式切换。
fn r_runtime() -> String { "onnx".into() }
fn r_endpoint() -> String { "http://127.0.0.1:8080/v1/chat/completions".into() }
fn r_mode() -> String { "resident".into() }
fn r_timeout() -> u64 { 120 }
fn r_batch() -> u32 { 1 }
fn r_temp() -> f64 { 0.2 }
fn r_conf() -> f64 { 0.7 }
fn r_density() -> String { "default".into() }

impl Default for RecognitionConfig {
    fn default() -> Self {
        Self {
            model: r_model(), runtime: r_runtime(), endpoint: r_endpoint(),
            service_mode: r_mode(), timeout_s: r_timeout(), batch_size: r_batch(),
            temperature: r_temp(), server_bin: None, model_path: None,
            mmproj_path: None, fallback_endpoint: None,
            review_confidence_threshold: r_conf(),
            ocr_density: r_density(),
            onnx: OnnxConfig::default(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PostConfig {
    #[serde(default = "p_sim")]
    pub merge_similarity: f64,
    #[serde(default = "p_gap")]
    pub min_gap_s: f64,
    #[serde(default)]
    pub typo_map: Option<String>,
    #[serde(default)]
    pub script_path: Option<String>,
    #[serde(default = "p_true")]
    pub normalize_punctuation: bool,
}

fn p_sim() -> f64 { 0.85 }
fn p_gap() -> f64 { 0.3 }
fn p_true() -> bool { true }

impl Default for PostConfig {
    fn default() -> Self {
        Self { merge_similarity: p_sim(), min_gap_s: p_gap(), typo_map: None, script_path: None, normalize_punctuation: p_true() }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OutputConfig {
    #[serde(default = "o_formats")]
    pub formats: Vec<String>,
    #[serde(default = "o_enc")]
    pub encoding: String,
    #[serde(default = "o_lang")]
    pub language: String,
}

fn o_formats() -> Vec<String> { vec!["srt".into(), "json".into()] }
fn o_enc() -> String { "utf-8-sig".into() }
fn o_lang() -> String { "zh".into() }

impl Default for OutputConfig {
    fn default() -> Self {
        Self { formats: o_formats(), encoding: o_enc(), language: o_lang() }
    }
}

impl Config {
    pub fn load(path: &std::path::Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)?;
        let mut cfg: Config = serde_json::from_str(&text)?;
        cfg.apply_env_overrides();
        cfg.validate()?;
        Ok(cfg)
    }

    /// 环境变量覆盖（FR-INT-02）：HSE_VLM_ENDPOINT / HSE_VLM_RUNTIME / HSE_VIDEO
    pub fn apply_env_overrides(&mut self) {
        if let Ok(v) = std::env::var("HSE_VLM_ENDPOINT") { self.recognition.endpoint = v; }
        if let Ok(v) = std::env::var("HSE_VLM_RUNTIME") { self.recognition.runtime = v; }
        if let Ok(v) = std::env::var("HSE_VIDEO") { self.video = v; }
    }

    /// 是否调试模式：中间图像与日志落盘。
    pub fn debug_mode(&self) -> bool { self.artifacts.mode == "debug" }

    pub fn validate(&self) -> Result<()> {
        let bad = |msg: &str| HseError::ConfigInvalid(msg.to_string());
        if !matches!(self.artifacts.mode.as_str(), "memory" | "debug") {
            return Err(bad(&format!("artifacts.mode 必须是 memory/debug: {}", self.artifacts.mode)));
        }
        if !matches!(self.decode.mode.as_str(), "cpu" | "gpu") {
            return Err(bad(&format!("decode.mode 必须是 cpu/gpu: {}", self.decode.mode)));
        }
        if !matches!(self.recognition.ocr_density.as_str(), "default" | "adaptive" | "dense") {
            return Err(bad(&format!("recognition.ocr_density 必须是 default/adaptive/dense: {}", self.recognition.ocr_density)));
        }
        if self.video.trim().is_empty() { return Err(bad("video 不能为空")); }
        if self.workdir.trim().is_empty() { return Err(bad("workdir 不能为空")); }
        if !std::path::Path::new(&self.video).is_file() {
            return Err(bad(&format!("视频文件不存在: {}", self.video)));
        }
        if self.detection.search_fps <= 0.0 || self.detection.search_fps > 30.0 {
            return Err(bad("detection.search_fps 应在 (0, 30]"));
        }
        if self.strip.fps <= 0.0 || self.strip.fps > 30.0 {
            return Err(bad("strip.fps 应在 (0, 30]"));
        }
        if self.strip.cells_per_row == 0 {
            return Err(bad("strip.cells_per_row 必须 > 0"));
        }
        if self.strip.max_frames_per_strip == 0 {
            return Err(bad("strip.max_frames_per_strip 必须 > 0"));
        }
        if self.grid.target_size < 64 {
            return Err(bad("grid.target_size 必须 ≥ 64"));
        }
        if self.detection.min_band_height == 0 {
            return Err(bad("detection.min_band_height 必须 > 0"));
        }
        if self.detection.probe_frame_width < 64 {
            return Err(bad("detection.probe_frame_width 必须 ≥ 64"));
        }
        if !(0.0..=1.0).contains(&self.strip.ssim_threshold) {
            return Err(bad("strip.ssim_threshold 应在 [0, 1]"));
        }
        if self.grid.max_rows == 0 || self.grid.max_cols == 0 {
            return Err(bad("grid.max_rows / max_cols 必须 > 0"));
        }
        if !(0.0..=2.0).contains(&self.recognition.temperature) {
            return Err(bad("recognition.temperature 应在 [0, 2]"));
        }
        match self.recognition.runtime.as_str() {
            "openai" => {
                if !self.recognition.endpoint.starts_with("http://")
                    && !self.recognition.endpoint.starts_with("https://")
                {
                    return Err(bad("recognition.endpoint 必须是 http(s) URL"));
                }
            }
            "llama-server" => {
                if self.recognition.server_bin.as_deref().unwrap_or("").is_empty() {
                    return Err(bad("runtime=llama-server 需要 recognition.server_bin"));
                }
                let mp = self.recognition.model_path.as_deref().unwrap_or("");
                if mp.is_empty() || !std::path::Path::new(mp).is_file() {
                    return Err(bad("runtime=llama-server 需要有效的 recognition.model_path"));
                }
            }
            "onnx" => {
                let o = &self.recognition.onnx;
                for (name, tier) in [("det_tier", &o.det_tier), ("rec_tier", &o.rec_tier)] {
                    if !matches!(tier.as_str(), "tiny" | "small" | "medium") {
                        return Err(bad(&format!("recognition.onnx.{name} 必须是 tiny/small/medium: {tier}")));
                    }
                }
                if o.rec_batch == 0 {
                    return Err(bad("recognition.onnx.rec_batch 必须 > 0"));
                }
                if o.rec_batch > 1000 {
                    return Err(bad("recognition.onnx.rec_batch 应在 1..=1000（过大易爆显存/内存）"));
                }
                if !matches!(o.device.as_str(), "auto" | "gpu" | "cpu") {
                    return Err(bad(&format!("recognition.onnx.device 必须是 auto/gpu/cpu: {}", o.device)));
                }
                if o.gpu_id < 0 {
                    return Err(bad("recognition.onnx.gpu_id 必须 ≥ 0"));
                }
                if o.det_short_side > 4096 {
                    return Err(bad("recognition.onnx.det_short_side 应在 [0, 4096]"));
                }
                if o.det_max_pixels < 10_000 {
                    return Err(bad("recognition.onnx.det_max_pixels 必须 ≥ 10000"));
                }
                if let Some(t) = o.det_thresh {
                    if !(0.0..=1.0).contains(&t) {
                        return Err(bad("recognition.onnx.det_thresh 应在 [0, 1]"));
                    }
                }
                if let Some(t) = o.det_box_thresh {
                    if !(0.0..=1.0).contains(&t) {
                        return Err(bad("recognition.onnx.det_box_thresh 应在 [0, 1]"));
                    }
                }
                if let Some(d) = &o.model_dir {
                    if !d.trim().is_empty() && !std::path::Path::new(d).is_dir() {
                        return Err(bad(&format!("recognition.onnx.model_dir 目录不存在: {d}")));
                    }
                }
                // 模型文件/DLL 的存在性在引擎构建时校验（E1008），
                // 此处不强制，允许 env/exe 目录缺省解析。
            }
            other => return Err(bad(&format!("未知 recognition.runtime: {other}"))),
        }
        if self.detection.engine == "vsf" {
            let p = self.detection.vsf_path.as_deref().unwrap_or("");
            if (p.is_empty() || !std::path::Path::new(p).is_file())
                && !self.detection.native_fallback
            {
                return Err(bad("engine=vsf 需要有效 vsf_path，或开启 native_fallback"));
            }
        } else if self.detection.engine != "native" {
            return Err(bad(&format!("未知 detection.engine: {}", self.detection.engine)));
        }
        for f in &self.output.formats {
            if !matches!(f.as_str(), "srt" | "json" | "ass") {
                return Err(bad(&format!("不支持的输出格式: {f}")));
            }
            if f == "ass" {
                return Err(HseError::EngineNotReady("ASS 输出为二期功能（FR-M6-03）".into()));
            }
        }
        Ok(())
    }

    /// 默认配置模板（FR-INT-02）
    pub fn template(video: &str, workdir: &str) -> Self {
        Self {
            version: "1.0".into(),
            video: video.into(),
            workdir: workdir.into(),
            detection: DetectionConfig::default(),
            strip: StripConfig::default(),
            grid: GridConfig::default(),
            recognition: RecognitionConfig::default(),
            post: PostConfig::default(),
            output: OutputConfig::default(),
            artifacts: ArtifactsConfig::default(),
            decode: DecodeConfig::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roi_clamp_and_pad() {
        let r = Roi { x: 100, y: 900, width: 1920, height: 180 };
        let c = r.clamp_to(1920, 1080).unwrap();
        assert_eq!(c.width, 1820);
        assert!(r.clamp_to(50, 50).is_none());
        let p = Roi { x: 4, y: 4, width: 10, height: 10 }.pad(8, 100, 100);
        assert_eq!((p.x, p.y), (0, 0));
        assert_eq!(p.right(), 22);
    }

    /// 真实奇数 ROI（x=878, y=1905, 2401×191）的对齐回归。
    #[test]
    fn roi_align_chroma_real_case() {
        let r = Roi { x: 878, y: 1905, width: 2401, height: 191 };
        let a = r.align_chroma().unwrap();
        assert_eq!((a.x, a.y, a.width, a.height), (878, 1904, 2400, 190));
        // 只缩不涨：右/下边界不得越过原 ROI
        assert!(a.right() <= r.right());
        assert!(a.bottom() <= r.bottom());
        // 幂等
        assert_eq!(a.align_chroma().unwrap(), a);
    }

    #[test]
    fn roi_align_chroma_rules() {
        // 全偶数不变
        let e = Roi { x: 10, y: 20, width: 100, height: 40 };
        assert_eq!(e.align_chroma().unwrap(), e);
        // 全奇数一律向下取偶
        let o = Roi { x: 11, y: 21, width: 101, height: 41 };
        let a = o.align_chroma().unwrap();
        assert_eq!((a.x, a.y, a.width, a.height), (10, 20, 100, 40));
        // 对齐后仍在 clamp 边界内（先 clamp 再 align 的顺序）
        let c = Roi { x: 1900, y: 1070, width: 100, height: 100 }
            .clamp_to(1920, 1080).unwrap();
        assert_eq!((c.width, c.height), (20, 10));
        let ca = c.align_chroma().unwrap();
        assert!(ca.right() <= 1920 && ca.bottom() <= 1080);
        // 过小 → None（ffmpeg crop 会拒绝）
        assert!(Roi { x: 0, y: 0, width: 1, height: 40 }.align_chroma().is_none());
        assert!(Roi { x: 0, y: 0, width: 40, height: 1 }.align_chroma().is_none());
        assert!(Roi { x: 0, y: 0, width: 0, height: 0 }.align_chroma().is_none());
        // 最小合法：2x2
        assert!(Roi { x: 1, y: 1, width: 3, height: 3 }.align_chroma().is_some());
    }

    #[test]
    fn decode_config_defaults_and_validation() {
        let dir = std::env::temp_dir().join(format!("hse_dec_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let video = dir.join("v.mp4");
        std::fs::write(&video, b"x").unwrap();
        let mut cfg = Config::template(&video.to_string_lossy(), &dir.to_string_lossy());
        assert_eq!(cfg.decode.mode, "cpu");
        assert!(cfg.decode.gpu_name.is_none());
        assert!(!cfg.decode.wants_gpu());
        cfg.decode.mode = "gpu".into();
        cfg.decode.gpu_name = Some("Some GPU".into());
        assert!(cfg.decode.wants_gpu());
        assert!(cfg.validate().is_ok());
        cfg.decode.mode = "d3d11va".into();
        assert!(matches!(cfg.validate().unwrap_err(), HseError::ConfigInvalid(_)));
        // 序列化往返保留 decode 字段
        cfg.decode.mode = "gpu".into();
        let s = serde_json::to_string(&cfg).unwrap();
        let back: Config = serde_json::from_str(&s).unwrap();
        assert_eq!(back.decode.mode, "gpu");
        assert_eq!(back.decode.gpu_name.as_deref(), Some("Some GPU"));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn template_roundtrip() {
        let cfg = Config::template("a.mp4", "./work");
        let s = serde_json::to_string(&cfg).unwrap();
        let back: Config = serde_json::from_str(&s).unwrap();
        assert_eq!(back.strip.phash_threshold, 10);
        assert_eq!(back.grid.max_rows, 10);
    }

    #[test]
    fn onnx_config_defaults_and_validation() {
        // validate() 先检查 video 文件存在性，用临时文件触达 onnx 分支
        let dir = std::env::temp_dir().join(format!("hse_cfg_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let video = dir.join("v.mp4");
        std::fs::write(&video, b"x").unwrap();
        let mut cfg = Config::template(&video.to_string_lossy(), &dir.to_string_lossy());
        cfg.recognition.runtime = "onnx".into();
        // 档位非法 → E1003
        cfg.recognition.onnx.det_tier = "huge".into();
        assert!(matches!(cfg.validate().unwrap_err(), HseError::ConfigInvalid(_)));
        cfg.recognition.onnx.det_tier = "small".into();
        // rec_batch=0 → E1003
        cfg.recognition.onnx.rec_batch = 0;
        assert!(matches!(cfg.validate().unwrap_err(), HseError::ConfigInvalid(_)));
        cfg.recognition.onnx.rec_batch = 8;
        // rec_batch 上限 1000：1000 通过、1001 → E1003
        cfg.recognition.onnx.rec_batch = 1000;
        assert!(cfg.validate().is_ok());
        cfg.recognition.onnx.rec_batch = 1001;
        assert!(matches!(cfg.validate().unwrap_err(), HseError::ConfigInvalid(_)));
        cfg.recognition.onnx.rec_batch = 8;
        // model_dir 不存在 → E1003
        cfg.recognition.onnx.model_dir = Some(dir.join("nope").to_string_lossy().into_owned());
        assert!(matches!(cfg.validate().unwrap_err(), HseError::ConfigInvalid(_)));
        // 合法配置通过（模型文件存在性留给引擎构建时校验）
        cfg.recognition.onnx.model_dir = None;
        assert!(cfg.validate().is_ok());
        // 默认值与序列化往返
        let d = OnnxConfig::default();
        assert_eq!((d.det_tier.as_str(), d.rec_tier.as_str(), d.rec_batch, d.use_dml), ("small", "small", 8, false));
        assert_eq!((d.device.as_str(), d.gpu_id, d.det_short_side, d.det_max_pixels), ("auto", 0, 48, 1_500_000));
        assert!(d.wants_gpu() && d.retry_low_confidence);
        // device 非法 → E1003
        cfg.recognition.onnx.device = "cuda".into();
        assert!(matches!(cfg.validate().unwrap_err(), HseError::ConfigInvalid(_)));
        cfg.recognition.onnx.device = "cpu".into();
        assert!(!cfg.recognition.onnx.wants_gpu());
        assert!(cfg.validate().is_ok());
        cfg.recognition.onnx.device = "auto".into();
        let s = serde_json::to_string(&cfg).unwrap();
        let back: Config = serde_json::from_str(&s).unwrap();
        assert_eq!(back.recognition.onnx.rec_tier, "small");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn unknown_field_rejected() {
        let s = r#"{"version":"1.0","video":"a.mp4","workdir":"w","recognition":{},"typo":1}"#;
        assert!(serde_json::from_str::<Config>(s).is_err());
    }
}
