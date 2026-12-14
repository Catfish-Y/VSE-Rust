//! HSE 桌面后端：复用 hse-cli pipeline，任务线程 + manifest 轮询。
//! 命令：probe_video / start_extract / task_status / read_output / default_config

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use base64::Engine;
use hse_core::config::{Config, Roi};
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, State};

/// ROI 参数（前端传入，与 hse_core::config::Roi 同构）
#[derive(serde::Deserialize, Clone, Copy)]
pub struct RoiArg {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl From<RoiArg> for Roi {
    fn from(r: RoiArg) -> Self { Roi { x: r.x, y: r.y, width: r.width, height: r.height } }
}

#[derive(Default)]
pub struct TaskState {
    tasks: Mutex<HashMap<String, PathBuf>>,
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
#[tauri::command]
async fn probe_video(video: String) -> Result<ProbeResult, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let path = PathBuf::from(&video);
        let meta = hse_video::probe_video(&path).map_err(err_str)?;
        let src_size = Some((meta.width, meta.height)); // 元数据已知，后续抽帧免 ffprobe
        // 预览帧：彩色 RGB（JPEG 直接编码），宽 960
        let preview = hse_video::decode::seek_rgb_frame_sized(&path, (meta.duration * 0.3).min(5.0), 960, src_size)
            .map_err(err_str)?;
        // ROI 候选：抽 8 帧灰度做时域差分
        let mut frames = Vec::new();
        for i in 0..8 {
            let t = meta.duration * (i as f64) / 8.0;
            if let Ok(f) = hse_video::decode::seek_gray_frame_sized(&path, t.min(meta.duration - 0.1).max(0.0), 960, src_size) {
                frames.push(f);
            }
        }
        let scale = meta.width as f64 / 960.0;
        let cands = hse_detect::probe_band(&frames, (24.0 / scale).ceil().max(2.0) as u32);
        let rois: Vec<Roi> = cands.iter().map(|c| Roi {
            x: 0,
            y: (c.roi.y as f64 * scale) as u32,
            width: meta.width,
            height: ((c.roi.height as f64 * scale) as u32).max(1),
        }.pad(8, meta.width, meta.height)).collect();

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
    cfg.validate().map_err(err_str)?;

    {
        let mut running = state.running.lock().map_err(err_str)?;
        if *running >= MAX_CONCURRENT {
            return Err(format!("已有 {MAX_CONCURRENT} 个任务在运行，请等待完成"));
        }
        *running += 1;
    }
    let wd = match hse_core::WorkDir::create(&workdir) {
        Ok(w) => w,
        Err(e) => {
            if let Ok(mut r) = state.running.lock() { *r = r.saturating_sub(1); }
            return Err(err_str(e));
        }
    };
    let _ = wd.save_json(&wd.config(), &cfg);
    state.tasks.lock().map_err(err_str)?.insert(task_id.clone(), workdir.clone());
    hse_core::logging::init(&wd.logs(), false);

    let done_flag = Arc::new(AtomicBool::new(false));

    // 任务线程（8MB 栈，图像处理递归浅但留余量）
    let cfg2 = cfg.clone();
    let wd2 = wd.clone();
    let flag = Arc::clone(&done_flag);
    let spawn_res = std::thread::Builder::new()
        .name(format!("hse-task-{task_id}"))
        .stack_size(8 * 1024 * 1024)
        .spawn(move || {
            match hse_cli::run(&cfg2, &wd2) {
                Ok(s) => tracing::info!("{s}"),
                Err(e) => tracing::error!("{e}"),
            }
            flag.store(true, Ordering::SeqCst);
        });
    if let Err(e) = spawn_res {
        if let Ok(mut r) = state.running.lock() { *r = r.saturating_sub(1); }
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
                        if status == "done" || status == "failed" { break; }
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

#[tauri::command]
async fn task_status(state: State<'_, TaskState>, task_id: String) -> Result<serde_json::Value, String> {
    let workdir = state.tasks.lock().map_err(err_str)?.get(&task_id).cloned()
        .ok_or_else(|| format!("任务不存在: {task_id}"))?;
    let text = std::fs::read_to_string(workdir.join("manifest.json")).map_err(err_str)?;
    serde_json::from_str(&text).map_err(err_str)
}

/// 读取输出产物文本（仅 output/ 下单层文件名，防穿越）。
#[tauri::command]
async fn read_output(state: State<'_, TaskState>, task_id: String, file: String) -> Result<String, String> {
    if file.contains("..") || file.contains('/') || file.contains('\\') {
        return Err("非法文件名".into());
    }
    let workdir = state.tasks.lock().map_err(err_str)?.get(&task_id).cloned()
        .ok_or_else(|| format!("任务不存在: {task_id}"))?;
    std::fs::read_to_string(workdir.join("output").join(&file)).map_err(err_str)
}

/// 在资源管理器中打开任务输出目录。
#[tauri::command]
async fn open_output_dir(state: State<'_, TaskState>, task_id: String) -> Result<(), String> {
    let workdir = state.tasks.lock().map_err(err_str)?.get(&task_id).cloned()
        .ok_or_else(|| format!("任务不存在: {task_id}"))?;
    let out = workdir.join("output");
    std::process::Command::new("explorer").arg(&out).spawn().map_err(err_str)?;
    Ok(())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .manage(TaskState::default())
        .invoke_handler(tauri::generate_handler![
            probe_video, start_extract, task_status, read_output, open_output_dir
        ])
        .run(tauri::generate_context!())
        .expect("Tauri 启动失败");
}
