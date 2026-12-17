//! 任务存储与后台执行：每任务一个 OS 线程跑 pipeline（阻塞式），状态以 manifest 为准。

use std::collections::HashMap;
use std::sync::Mutex;

use hse_core::config::Config;
use hse_core::workdir::WorkDir;

pub struct TaskStore {
    /// task_id → 线程句柄（仅用于存在性判断与收尾）
    tasks: Mutex<HashMap<String, std::thread::JoinHandle<()>>>,
}

impl TaskStore {
    pub fn new() -> Self {
        Self { tasks: Mutex::new(HashMap::new()) }
    }

    pub fn exists(&self, id: &str) -> bool {
        self.tasks.lock().map(|m| m.contains_key(id)).unwrap_or(false)
    }

    pub fn spawn(&self, task_id: String, cfg: Config, wd: WorkDir) {
        let id = task_id.clone();
        let log_dir = if cfg.debug_mode() { Some(wd.logs()) } else { None };
        let handle = std::thread::Builder::new()
            .name(format!("hse-task-{id}"))
            .stack_size(8 * 1024 * 1024)
            .spawn(move || {
                hse_core::logging::init(log_dir.as_deref(), false);
                match hse_cli::run(&cfg, &wd) {
                    Ok(summary) => tracing::info!(task = %id, "{summary}"),
                    Err(e) => tracing::error!(task = %id, code = e.code(), "{e}"),
                }
            })
            .expect("任务线程创建失败");
        if let Ok(mut m) = self.tasks.lock() {
            // 回收已完成句柄，避免无限增长
            m.retain(|_, h| !h.is_finished());
            m.insert(task_id, handle);
        }
    }
}

impl Default for TaskStore {
    fn default() -> Self { Self::new() }
}
