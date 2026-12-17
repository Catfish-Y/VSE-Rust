//! hse-api: HTTP 服务（FR-M6-04）。
//! POST /api/v1/extract → 202 {task_id}
//! GET  /api/v1/task/<id> → 进度/结果（manifest 直读）
//! GET  /api/v1/task/<id>/output/<file> → 下载产物
//! GET  /health
//! 错误码：参数 400、处理失败 500、无字幕 204（FR-M6-04）。

pub mod tasks;

use std::path::PathBuf;
use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};

use tasks::TaskStore;

#[derive(Clone)]
pub struct AppState {
    pub store: Arc<TaskStore>,
    pub work_root: PathBuf,
}

#[derive(Deserialize)]
pub struct ExtractRequest {
    pub video: String,
    /// 可选内联配置（与设计文档 §4.1 同构）；缺省用默认模板
    #[serde(default)]
    pub config: Option<serde_json::Value>,
    #[serde(default)]
    pub formats: Option<Vec<String>>,
}

#[derive(Serialize)]
struct TaskCreated {
    task_id: String,
}

#[derive(Serialize)]
struct ErrorBody {
    code: String,
    message: String,
}

fn err(status: StatusCode, code: &str, msg: impl Into<String>) -> Response {
    (status, Json(ErrorBody { code: code.into(), message: msg.into() })).into_response()
}

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/api/v1/extract", post(extract))
        .route("/api/v1/task/{id}", get(task_status))
        .route("/api/v1/task/{id}/output/{file}", get(task_output))
        .with_state(state)
}

async fn health() -> &'static str { "ok" }

async fn extract(State(state): State<AppState>, Json(req): Json<ExtractRequest>) -> Response {
    let video = PathBuf::from(&req.video);
    if !video.is_file() {
        return err(StatusCode::BAD_REQUEST, "E1003", format!("视频文件不存在: {}", req.video));
    }
    let task_id = uuid::Uuid::new_v4().to_string();
    if state.store.exists(&task_id) {
        return err(StatusCode::INTERNAL_SERVER_ERROR, "E500", "任务 ID 冲突");
    }
    let workdir = state.work_root.join(&task_id);

    // 构建配置：内联 config 覆盖模板
    let mut cfg = hse_core::Config::template(&req.video, &workdir.to_string_lossy());
    if let Some(v) = req.config {
        match serde_json::from_value::<hse_core::Config>(merge_config(&cfg, v)) {
            Ok(c) => cfg = c,
            Err(e) => return err(StatusCode::BAD_REQUEST, "E1003", format!("配置无效: {e}")),
        }
    }
    cfg.video = req.video.clone();
    cfg.workdir = workdir.to_string_lossy().into_owned();
    if let Some(f) = req.formats { cfg.output.formats = f; }
    // 任务 workdir 由服务端分配，强制覆盖后校验
    if let Err(e) = cfg.validate() {
        return err(StatusCode::BAD_REQUEST, e.code(), e.to_string());
    }

    let wd = match hse_core::WorkDir::create_mode(&workdir, cfg.debug_mode()) {
        Ok(w) => w,
        Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, e.code(), e.to_string()),
    };
    let _ = wd.save_json(&wd.config(), &cfg);
    state.store.spawn(task_id.clone(), cfg, wd);
    (StatusCode::ACCEPTED, Json(TaskCreated { task_id })).into_response()
}

/// 模板 JSON 与用户内联 JSON 浅合并（用户字段优先）。
fn merge_config(base: &hse_core::Config, overlay: serde_json::Value) -> serde_json::Value {
    let mut base_v = serde_json::to_value(base).unwrap_or(serde_json::Value::Null);
    if let (Some(b), Some(o)) = (base_v.as_object_mut(), overlay.as_object()) {
        for (k, v) in o {
            b.insert(k.clone(), v.clone());
        }
    }
    base_v
}

async fn task_status(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    if !state.store.exists(&id) {
        return err(StatusCode::NOT_FOUND, "E404", format!("任务不存在: {id}"));
    }
    let mf_path = state.work_root.join(&id).join("manifest.json");
    if !mf_path.is_file() {
        return Json(serde_json::json!({"task_id": id, "status": "pending"})).into_response();
    }
    match std::fs::read_to_string(&mf_path).map(|s| serde_json::from_str::<serde_json::Value>(&s)) {
        Ok(Ok(v)) => {
            // 无字幕：manifest warnings 含 no_subtitle_detected 且已完成 → 204（FR-M6-04）
            let done = v.get("status").and_then(|s| s.as_str()) == Some("done");
            let no_sub = v.get("warnings").and_then(|w| w.as_array())
                .map(|arr| arr.iter().any(|w| w.as_str().unwrap_or("").contains("no_subtitle_detected")))
                .unwrap_or(false);
            if done && no_sub {
                return StatusCode::NO_CONTENT.into_response();
            }
            Json(v).into_response()
        }
        _ => err(StatusCode::INTERNAL_SERVER_ERROR, "E2002", "manifest 读取失败"),
    }
}

async fn task_output(State(state): State<AppState>, Path((id, file)): Path<(String, String)>) -> Response {
    // 防目录穿越：仅允许 output/ 下的单层文件名
    if file.contains("..") || file.contains('/') || file.contains('\\') || !state.store.exists(&id) {
        return err(StatusCode::BAD_REQUEST, "E400", "非法文件路径");
    }
    let path = state.work_root.join(&id).join("output").join(&file);
    match std::fs::read(&path) {
        Ok(bytes) => {
            let ct = if file.ends_with(".json") { "application/json" } else { "text/plain; charset=utf-8" };
            ([(axum::http::header::CONTENT_TYPE, ct)], bytes).into_response()
        }
        Err(_) => err(StatusCode::NOT_FOUND, "E404", "产物不存在"),
    }
}
