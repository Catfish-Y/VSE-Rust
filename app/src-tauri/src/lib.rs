//! HSE 桌面后端：复用 hse-cli pipeline，任务线程 + manifest 轮询。
//! 命令：probe_video / start_extract / task_status / read_output / default_config

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use base64::Engine;
use hse_core::cancel::CancelToken;
use hse_core::config::{Config, DecodeConfig, Roi};
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, State};

/// 前端设置值 → 解码配置：`cpu` | `gpu`（默认首块 GPU）| GPU 友好名称。
fn decode_cfg_from_device(device: Option<&str>) -> DecodeConfig {
    let v = device.map(str::trim).unwrap_or("");
    if v.is_empty() || v.eq_ignore_ascii_case("cpu") {
        DecodeConfig::default()
    } else if v.eq_ignore_ascii_case("gpu") {
        DecodeConfig { mode: "gpu".into(), gpu_name: None }
    } else {
        DecodeConfig { mode: "gpu".into(), gpu_name: Some(v.to_string()) }
    }
}

/// 解码配置 → 前端设置值（与 decode_cfg_from_device 互逆）。
fn decode_device_from_cfg(cfg: &DecodeConfig) -> String {
    if !cfg.wants_gpu() {
        return "cpu".into();
    }
    match cfg.gpu_name.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(name) => name.to_string(),
        None => "gpu".into(),
    }
}

/// ROI 参数（前端传入，与 hse_core::config::Roi 同构）
#[derive(serde::Deserialize, Clone, Copy)]
pub struct RoiArg {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl From<RoiArg> for Roi {
    /// BUG-01/07：前端拖拽框选产出的是任意像素坐标（含奇数）。
    /// 这里统一色度对齐，保证 roi.json / ffmpeg crop / rawvideo 帧字节数
    /// 三者一致。对齐后过小时保留原值，由下游 clamp_to + align_chroma
    /// 统一判空（避免在转换层静默丢用户选区）。
    fn from(r: RoiArg) -> Self {
        let raw = Roi { x: r.x, y: r.y, width: r.width, height: r.height };
        raw.align_chroma().unwrap_or(raw)
    }
}

#[derive(Clone)]
pub struct TaskRecord {
    pub workdir: PathBuf,
    /// 协作式取消令牌（「终止任务」置位，流水线在帧循环/识别批次间退出）
    pub cancel: CancelToken,
}

#[derive(Default)]
pub struct TaskState {
    tasks: Mutex<HashMap<String, TaskRecord>>,
    /// 全局任务并发上限（识别阶段吃 CPU/显存，避免多任务叠加）
    running: Mutex<u32>,
}

const MAX_CONCURRENT: u32 = 2;

#[derive(Serialize, Clone)]
pub struct ProbeResult {
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    pub duration: f64,
    pub has_soft_sub: bool,
    pub roi_candidates: Vec<Roi>,
    /// 首帧预览（JPEG base64，宽 960）
    pub preview_jpeg: String,
}

#[derive(Serialize, Clone)]
pub struct TaskStatus {
    pub task_id: String,
    pub manifest: serde_json::Value,
}

fn err_str(e: impl std::fmt::Display) -> String { e.to_string() }

/// M0 预检：元数据 + ROI 候选 + 首帧预览（不跑全流水线）。
/// `decode_device` 参数仅为接口兼容保留：预检的 seek 抽帧在 hse-video 内部固定走
/// CPU（每次新起 ffmpeg 初始化 D3D11 设备对少量帧不划算，实测 4K M0 GPU 19s vs CPU 7s）。
#[tauri::command]
async fn probe_video(video: String, decode_device: Option<String>) -> Result<ProbeResult, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let path = PathBuf::from(&video);
        let decode = decode_cfg_from_device(decode_device.as_deref());
        let meta = hse_video::probe_video(&path).map_err(err_str)?;
        let src_size = Some((meta.width, meta.height)); // 元数据已知，后续抽帧免 ffprobe
        // 预览帧：彩色 RGB（JPEG 直接编码），宽 960
        let preview = hse_video::decode::seek_rgb_frame_sized(
            &path, (meta.duration * 0.3).min(5.0), 960, src_size, &decode,
        ).map_err(err_str)?;
        // ROI 候选：并行抽 8 帧灰度做时域差分（每个 seek 独立 ffmpeg 子进程）
        let mut slots: Vec<Option<image::GrayImage>> = (0..8).map(|_| None).collect();
        let duration = meta.duration;
        let p = path.as_path();
        std::thread::scope(|s| {
            for (i, slot) in slots.iter_mut().enumerate() {
                let decode = &decode;
                s.spawn(move || {
                    let t = (duration * (i as f64) / 8.0).min(duration - 0.1).max(0.0);
                    if let Ok(f) = hse_video::decode::seek_gray_frame_sized(p, t, 960, src_size, decode) {
                        *slot = Some(f);
                    }
                });
            }
        });
        let frames: Vec<image::GrayImage> = slots.into_iter().flatten().collect();
        // BUG-04：换算分母用探测帧**实际宽度**（抽帧只缩不涨），
        // 否则窄视频（宽 <960）会得到 scale<1，把候选带反向压缩到错误位置。
        let probe_w = hse_video::decode::probe_frame_width(meta.width, 960);
        let scale = meta.width as f64 / probe_w as f64;
        let cands = hse_detect::probe_band(&frames, (24.0 / scale).ceil().max(2.0) as u32);
        // BUG-01/07：候选 ROI 统一 clamp + 色度对齐后再返回前端
        let rois: Vec<Roi> = cands.iter().filter_map(|c| {
            let raw = Roi {
                x: 0,
                y: (c.roi.y as f64 * scale) as u32,
                width: meta.width,
                height: ((c.roi.height as f64 * scale) as u32).max(1),
            }.pad(8, meta.width, meta.height);
            raw.clamp_to(meta.width, meta.height)?.align_chroma()
        }).collect();

        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 80)
            .encode_image(&preview)
            .map_err(err_str)?;
        Ok(ProbeResult {
            width: meta.width,
            height: meta.height,
            fps: meta.fps,
            duration: meta.duration,
            has_soft_sub: meta.has_soft_sub,
            roi_candidates: rois,
            preview_jpeg: base64::engine::general_purpose::STANDARD.encode(jpeg),
        })
    }).await.map_err(err_str)?
}

/// GUI 设置（前端设置中心传入；None = 用内置默认值）。
/// 字段与 hse_core::config 对应，仅暴露对精度/速度有影响的项。
#[derive(serde::Deserialize, Default, Clone)]
#[serde(rename_all = "camelCase", default)]
pub struct SettingsArg {
    // 识别
    pub onnx_device: Option<String>,        // auto | gpu | cpu
    pub onnx_gpu_id: Option<i32>,
    /// v0.3.0：GPU 友好名称（前端按名称选择，后端映射 DXGI 序号）
    pub onnx_gpu_name: Option<String>,
    pub onnx_intra_threads: Option<usize>,
    pub onnx_rec_batch: Option<usize>,
    pub onnx_det_short_side: Option<u32>,
    pub onnx_det_max_pixels: Option<u32>,
    pub onnx_det_thresh: Option<f32>,
    pub onnx_det_box_thresh: Option<f64>,
    pub onnx_retry_low_confidence: Option<bool>,
    pub review_confidence_threshold: Option<f64>,
    // 识别密度与调试模式
    pub ocr_density: Option<String>,
    pub debug_mode: Option<bool>,
    // 视频解码方式
    pub decode_mode: Option<String>,
    pub decode_gpu_name: Option<String>,
    // 检测
    pub search_fps: Option<f64>,
    pub roi_padding: Option<u32>,
    pub min_band_height: Option<u32>,
    // 条带
    pub strip_fps: Option<f64>,
    pub phash_threshold: Option<u32>,
    pub ssim_threshold: Option<f64>,
    pub max_ocr_image_width: Option<u32>,
    // 后处理
    pub merge_similarity: Option<f64>,
    pub min_gap_s: Option<f64>,
    pub normalize_punctuation: Option<bool>,
}

/// 启动提取任务；进度经 "task-progress" 事件推送（每 0.8s 轮询 manifest）。
#[tauri::command]
async fn start_extract(
    app: AppHandle,
    state: State<'_, TaskState>,
    video: String,
    roi: Option<RoiArg>,
    runtime: Option<String>,
    endpoint: Option<String>,
    model_path: Option<String>,
    server_bin: Option<String>,
    mmproj_path: Option<String>,
    onnx_model_dir: Option<String>,
    onnx_tier: Option<String>,
    settings: Option<SettingsArg>,
) -> Result<String, String> {
    // 先构建并校验配置，失败不占用并发额度
    let task_id = uuid::Uuid::new_v4().to_string();
    let work_root = app.path().app_data_dir().map_err(err_str)?.join("tasks");
    let workdir = work_root.join(&task_id);
    let mut cfg = Config::template(&video, &workdir.to_string_lossy());
    if let Some(r) = roi { cfg.detection.roi = Some(r.into()); }
    if let Some(rt) = runtime { cfg.recognition.runtime = rt; }
    if let Some(ep) = endpoint { cfg.recognition.endpoint = ep; }
    if let Some(mp) = model_path { cfg.recognition.model_path = Some(mp); }
    if let Some(sb) = server_bin { cfg.recognition.server_bin = Some(sb); }
    if let Some(mm) = mmproj_path { cfg.recognition.mmproj_path = Some(mm); }
    if let Some(d) = onnx_model_dir { cfg.recognition.onnx.model_dir = Some(d); }
    if let Some(t) = onnx_tier {
        cfg.recognition.onnx.det_tier = t.clone();
        cfg.recognition.onnx.rec_tier = t;
    }
    if let Some(s) = settings {
        let o = &mut cfg.recognition.onnx;
        if let Some(v) = s.onnx_device { o.device = v; }
        if let Some(v) = s.onnx_gpu_id { o.gpu_id = v; }
        if let Some(v) = s.onnx_gpu_name { o.gpu_name = if v.trim().is_empty() { None } else { Some(v) }; }
        if let Some(v) = s.onnx_intra_threads { o.intra_threads = v; }
        if let Some(v) = s.onnx_rec_batch { o.rec_batch = v; }
        if let Some(v) = s.onnx_det_short_side { o.det_short_side = v; }
        if let Some(v) = s.onnx_det_max_pixels { o.det_max_pixels = v; }
        if let Some(v) = s.onnx_det_thresh { o.det_thresh = Some(v); }
        if let Some(v) = s.onnx_det_box_thresh { o.det_box_thresh = Some(v); }
        if let Some(v) = s.onnx_retry_low_confidence { o.retry_low_confidence = v; }
        if let Some(v) = s.review_confidence_threshold { cfg.recognition.review_confidence_threshold = v; }
        if let Some(v) = s.search_fps { cfg.detection.search_fps = v; }
        if let Some(v) = s.roi_padding { cfg.detection.roi_padding = v; }
        if let Some(v) = s.min_band_height { cfg.detection.min_band_height = v; }
        if let Some(v) = s.strip_fps { cfg.strip.fps = v; }
        if let Some(v) = s.phash_threshold { cfg.strip.phash_threshold = v; }
        if let Some(v) = s.ssim_threshold { cfg.strip.ssim_threshold = v; }
        if let Some(v) = s.max_ocr_image_width { cfg.strip.max_ocr_image_width = v; }
        if let Some(v) = s.merge_similarity { cfg.post.merge_similarity = v; }
        if let Some(v) = s.min_gap_s { cfg.post.min_gap_s = v; }
        if let Some(v) = s.normalize_punctuation { cfg.post.normalize_punctuation = v; }
        if let Some(v) = s.ocr_density { cfg.recognition.ocr_density = v; }
        if let Some(v) = s.debug_mode {
            cfg.artifacts.mode = if v { "debug".into() } else { "memory".into() };
        }
        if let Some(v) = s.decode_mode { cfg.decode.mode = v; }
        if let Some(v) = s.decode_gpu_name {
            cfg.decode.gpu_name = if v.trim().is_empty() { None } else { Some(v) };
        }
    }
    cfg.validate().map_err(err_str)?;
    let debug = cfg.debug_mode();

    {
        let mut running = state.running.lock().map_err(err_str)?;
        if *running >= MAX_CONCURRENT {
            return Err(format!("已有 {MAX_CONCURRENT} 个任务在运行，请等待完成"));
        }
        *running += 1;
    }
    let wd = match hse_core::WorkDir::create_mode(&workdir, debug) {
        Ok(w) => w,
        Err(e) => {
            if let Ok(mut r) = state.running.lock() { *r = r.saturating_sub(1); }
            return Err(err_str(e));
        }
    };
    let _ = wd.save_json(&wd.config(), &cfg);
    let cancel = CancelToken::new();
    state.tasks.lock().map_err(err_str)?.insert(
        task_id.clone(),
        TaskRecord { workdir: workdir.clone(), cancel: cancel.clone() },
    );
    let log_dir = if debug { Some(wd.logs()) } else { None };
    hse_core::logging::init(log_dir.as_deref(), false);

    let done_flag = Arc::new(AtomicBool::new(false));

    // 任务线程（8MB 栈，图像处理递归浅但留余量）
    let cfg2 = cfg.clone();
    let wd2 = wd.clone();
    let flag = Arc::clone(&done_flag);
    let cancel2 = cancel.clone();
    let spawn_res = std::thread::Builder::new()
        .name(format!("hse-task-{task_id}"))
        .stack_size(8 * 1024 * 1024)
        .spawn(move || {
            match hse_cli::run_with_cancel(&cfg2, &wd2, &cancel2) {
                Ok(s) => tracing::info!("{s}"),
                Err(hse_core::HseError::Cancelled) => tracing::info!("任务已终止（用户取消）"),
                Err(e) => tracing::error!("{e}"),
            }
            flag.store(true, Ordering::SeqCst);
        });
    if let Err(e) = spawn_res {
        if let Ok(mut r) = state.running.lock() { *r = r.saturating_sub(1); }
        if let Ok(mut t) = state.tasks.lock() { t.remove(&task_id); }
        return Err(err_str(e));
    }

    // 进度轮询线程：manifest 变更即 emit；任务结束或超时（2h）退出并释放并发额度
    let app2 = app.clone();
    let tid = task_id.clone();
    let mf_path = wd.manifest();
    let flag2 = Arc::clone(&done_flag);
    std::thread::spawn(move || {
        let mut last = String::new();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(7200);
        loop {
            if let Ok(text) = std::fs::read_to_string(&mf_path) {
                if text != last {
                    last = text.clone();
                    if let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) {
                        let status = v.get("status").and_then(|s| s.as_str()).unwrap_or("").to_string();
                        let _ = app2.emit("task-progress", TaskStatus { task_id: tid.clone(), manifest: v });
                        if status == "done" || status == "failed" || status == "cancelled" { break; }
                    }
                }
            }
            if flag2.load(Ordering::SeqCst) || std::time::Instant::now() > deadline { break; }
            std::thread::sleep(std::time::Duration::from_millis(800));
        }
        if let Some(st) = app2.try_state::<TaskState>() {
            if let Ok(mut r) = st.running.lock() { *r = r.saturating_sub(1); }
        }
    });

    Ok(task_id)
}

/// 按时间抽取彩色预览帧（JPEG base64）。GUI 预览播放器的降级路径：
/// WebView2 无法直接播放该容器/编码时，用 ffmpeg 抽帧轮播。
#[tauri::command]
async fn video_frame(
    video: String,
    t: f64,
    width: Option<u32>,
    decode_device: Option<String>,
) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let path = PathBuf::from(&video);
        let w = width.unwrap_or(960).clamp(320, 1920);
        let decode = decode_cfg_from_device(decode_device.as_deref());
        let img = hse_video::decode::seek_rgb_frame(&path, t.max(0.0), w, &decode)
            .map_err(err_str)?;
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 82)
            .encode_image(&img)
            .map_err(err_str)?;
        Ok(base64::engine::general_purpose::STANDARD.encode(jpeg))
    }).await.map_err(err_str)?
}

/// 枚举本机可用 GPU（v0.3.0）：返回友好名称 + DXGI 序号 + 显存。
/// 前端据此渲染下拉选项，用户按**名称**选择，不再手填序号。
/// 无可用 GPU（或非 Windows）时返回空数组，前端隐藏 GPU 选择项。
#[tauri::command]
async fn list_gpus() -> Result<Vec<hse_recognize::gpu::GpuInfo>, String> {
    // DXGI 枚举是轻量 COM 调用，但放到阻塞池避免占用异步运行时
    tauri::async_runtime::spawn_blocking(hse_recognize::gpu::list_gpus)
        .await
        .map_err(err_str)
}

/// 内置默认设置（前端“恢复默认”与设置说明的数据源，与 Rust 端同源）。
#[tauri::command]
fn default_settings() -> serde_json::Value {
    let cfg = Config::template("", "");
    serde_json::json!({
        "onnxDevice": cfg.recognition.onnx.device,
        "onnxGpuId": cfg.recognition.onnx.gpu_id,
        "onnxGpuName": cfg.recognition.onnx.gpu_name,
        "onnxIntraThreads": cfg.recognition.onnx.intra_threads,
        "onnxRecBatch": cfg.recognition.onnx.rec_batch,
        "onnxDetShortSide": cfg.recognition.onnx.det_short_side,
        "onnxDetMaxPixels": cfg.recognition.onnx.det_max_pixels,
        "onnxRetryLowConfidence": cfg.recognition.onnx.retry_low_confidence,
        "reviewConfidenceThreshold": cfg.recognition.review_confidence_threshold,
        "ocrDensity": cfg.recognition.ocr_density,
        "debugMode": cfg.debug_mode(),
        "decodeDevice": decode_device_from_cfg(&cfg.decode),
        "searchFps": cfg.detection.search_fps,
        "roiPadding": cfg.detection.roi_padding,
        "minBandHeight": cfg.detection.min_band_height,
        "stripFps": cfg.strip.fps,
        "phashThreshold": cfg.strip.phash_threshold,
        "ssimThreshold": cfg.strip.ssim_threshold,
        "maxOcrImageWidth": cfg.strip.max_ocr_image_width,
        "mergeSimilarity": cfg.post.merge_similarity,
        "minGapS": cfg.post.min_gap_s,
        "normalizePunctuation": cfg.post.normalize_punctuation,
    })
}

#[tauri::command]
async fn task_status(state: State<'_, TaskState>, task_id: String) -> Result<serde_json::Value, String> {
    let workdir = state.tasks.lock().map_err(err_str)?.get(&task_id).map(|r| r.workdir.clone())
        .ok_or_else(|| format!("任务不存在: {task_id}"))?;
    let text = std::fs::read_to_string(workdir.join("manifest.json")).map_err(err_str)?;
    serde_json::from_str(&text).map_err(err_str)
}

/// 终止当前任务：置取消令牌，流水线在帧循环/识别批次/阶段边界退出，
/// manifest 由 pipeline::run_with_cancel 标记为 cancelled；进度轮询随之中止并释放并发额度。
#[tauri::command]
async fn cancel_task(state: State<'_, TaskState>, task_id: String) -> Result<(), String> {
    let rec = state.tasks.lock().map_err(err_str)?.get(&task_id).cloned();
    match rec {
        Some(r) => {
            r.cancel.cancel();
            Ok(())
        }
        None => Err(format!("任务不存在: {task_id}")),
    }
}

#[derive(Serialize)]
pub struct ClearCacheResult {
    pub removed_tasks: usize,
}

/// 清除应用缓存：删除全部历史任务存储（`app_data_dir/tasks` 下各任务目录），
/// 并清空内存任务记录。有任务运行时拒绝（避免删除正在使用的目录）。
#[tauri::command]
async fn clear_cache(app: AppHandle, state: State<'_, TaskState>) -> Result<ClearCacheResult, String> {
    {
        let running = state.running.lock().map_err(err_str)?;
        if *running > 0 {
            return Err("有任务正在运行，请先终止任务并等待结束后再清除缓存".into());
        }
    }
    let root = app.path().app_data_dir().map_err(err_str)?.join("tasks");
    let mut removed_tasks = 0usize;
    if root.is_dir() {
        for entry in std::fs::read_dir(&root).map_err(err_str)? {
            let entry = entry.map_err(err_str)?;
            let path = entry.path();
            if path.is_dir() {
                std::fs::remove_dir_all(&path)
                    .map_err(|e| format!("删除任务目录失败 {}: {e}", path.display()))?;
                removed_tasks += 1;
            } else if path.is_file() {
                let _ = std::fs::remove_file(&path);
            }
        }
    }
    state.tasks.lock().map_err(err_str)?.clear();
    Ok(ClearCacheResult { removed_tasks })
}

/// 读取输出产物文本（仅 output/ 下单层文件名，防穿越）。
/// `file` 为空时自动选取 output/ 下首个 .srt（输出文件按源视频名命名）。
#[tauri::command]
async fn read_output(state: State<'_, TaskState>, task_id: String, file: Option<String>) -> Result<String, String> {
    let workdir = state.tasks.lock().map_err(err_str)?.get(&task_id).map(|r| r.workdir.clone())
        .ok_or_else(|| format!("任务不存在: {task_id}"))?;
    let out_dir = workdir.join("output");
    let name = match file.filter(|s| !s.trim().is_empty()) {
        Some(f) => f,
        None => {
            let mut names: Vec<String> = std::fs::read_dir(&out_dir).map_err(err_str)?
                .filter_map(|e| e.ok())
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|n| n.to_lowercase().ends_with(".srt"))
                .collect();
            names.sort();
            names.into_iter().next().ok_or_else(|| "未找到字幕输出文件".to_string())?
        }
    };
    if name.contains("..") || name.contains('/') || name.contains('\\') {
        return Err("非法文件名".into());
    }
    std::fs::read_to_string(out_dir.join(&name)).map_err(err_str)
}

/// 在资源管理器中打开任务输出目录。
#[tauri::command]
async fn open_output_dir(state: State<'_, TaskState>, task_id: String) -> Result<(), String> {
    let workdir = state.tasks.lock().map_err(err_str)?.get(&task_id).map(|r| r.workdir.clone())
        .ok_or_else(|| format!("任务不存在: {task_id}"))?;
    let out = workdir.join("output");
    hse_core::proc::command_no_window("explorer").arg(&out).spawn().map_err(err_str)?;
    Ok(())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .manage(TaskState::default())
        .invoke_handler(tauri::generate_handler![
            probe_video, start_extract, task_status, cancel_task, clear_cache, read_output, open_output_dir,
            video_frame, default_settings, list_gpus
        ])
        .run(tauri::generate_context!())
        .expect("Tauri 启动失败");
}
