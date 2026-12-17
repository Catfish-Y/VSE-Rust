//! 日志初始化（NFR-06）：stderr 简洁输出 + 可选文件详细日志。
//! 文件日志默认关闭；调试模式或 CLI --debug 时通过 `init(Some(dir), ..)` 开启。
//! 订阅器只安装一次，之后调用 `init`/`set_file` 只切换日志文件目标。

use std::fs::File;
use std::io::{self, Write};
use std::path::Path;
use std::sync::Mutex;

use tracing_subscriber::{fmt, layer::SubscriberExt, util::SubscriberInitExt, EnvFilter};

static LOG_FILE: Mutex<Option<File>> = Mutex::new(None);

struct SwitchWriter;

impl io::Write for SwitchWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if let Ok(mut guard) = LOG_FILE.lock() {
            if let Some(f) = guard.as_mut() {
                let _ = f.write_all(buf);
            }
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        if let Ok(mut guard) = LOG_FILE.lock() {
            if let Some(f) = guard.as_mut() {
                let _ = f.flush();
            }
        }
        Ok(())
    }
}

/// 切换当前任务日志文件；None = 关闭文件日志（只输出 stderr）。
pub fn set_file(log_dir: Option<&Path>) {
    let file = log_dir.and_then(|dir| {
        std::fs::create_dir_all(dir).ok()?;
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(dir.join("run.log"))
            .ok()
    });
    if let Ok(mut guard) = LOG_FILE.lock() {
        *guard = file;
    }
}

/// 初始化全局 tracing。重复调用安全：首次安装订阅器，之后仅切换日志文件目标。
pub fn init(log_dir: Option<&Path>, verbose: bool) {
    set_file(log_dir);
    let level = if verbose { "debug" } else { "info" };
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(format!("hse={level},{level}")));

    let stderr_layer = fmt::layer()
        .with_target(false)
        .with_writer(std::io::stderr)
        .with_ansi(false);

    let file_layer = fmt::layer()
        .with_writer(std::sync::Mutex::new(SwitchWriter))
        .with_ansi(false);

    let _ = tracing_subscriber::registry()
        .with(filter)
        .with(stderr_layer)
        .with(file_layer)
        .try_init();
}
