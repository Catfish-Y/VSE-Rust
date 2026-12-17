//! llama-server 常驻 sidecar（FR-M4-01）：一次加载、健康检查、退出自动重启。
//! 进程随 Sidecar Drop 终止（kill + wait），不泄漏。

use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::time::{Duration, Instant};

use hse_core::config::RecognitionConfig;
use hse_core::error::{HseError, Result};

pub struct Sidecar {
    child: Child,
    port: u16,
    bin: PathBuf,
    args: Vec<String>,
    log_path: Option<PathBuf>,
}

impl Sidecar {
    /// 拉起 llama-server 并等待 /health 就绪（最长 120s，模型加载需数秒）。
    /// `log_dir` 为 None 时不落盘 sidecar 日志。
    pub fn start(cfg: &RecognitionConfig, log_dir: Option<&Path>) -> Result<Self> {
        let bin = cfg.server_bin.as_deref().unwrap_or("llama-server");
        let model = cfg.model_path.as_deref()
            .ok_or_else(|| HseError::ConfigInvalid("llama-server 需要 model_path".into()))?;
        let port = pick_port()?;
        let mut args: Vec<String> = vec![
            "-m".into(), model.into(),
            "--host".into(), "127.0.0.1".into(),
            "--port".into(), port.to_string(),
            "-c".into(), "4096".into(),
        ];
        if let Some(mm) = &cfg.mmproj_path {
            args.push("--mmproj".into());
            args.push(mm.clone());
        }
        let log_path = match log_dir {
            Some(dir) => {
                std::fs::create_dir_all(dir)?;
                Some(dir.join("llama-server.log"))
            }
            None => None,
        };
        let child = spawn(bin, &args, log_path.as_deref())?;
        let mut sc = Self { child, port, bin: PathBuf::from(bin), args, log_path };
        sc.wait_healthy(Duration::from_secs(120))?;
        Ok(sc)
    }

    pub fn endpoint(&self) -> String {
        format!("http://127.0.0.1:{}/v1/chat/completions", self.port)
    }

    fn health_url(&self) -> String { format!("http://127.0.0.1:{}/health", self.port) }

    fn wait_healthy(&mut self, timeout: Duration) -> Result<()> {
        let client = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(2))
            .build()
            .map_err(|e| HseError::ServiceUnavailable(e.to_string()))?;
        let deadline = Instant::now() + timeout;
        let mut restarts = 0u32;
        while Instant::now() < deadline {
            // 进程退出 → 自动重启（最多 2 次，FR-M4-01）
            if let Some(status) = self.child.try_wait()? {
                if restarts >= 2 {
                    return Err(HseError::ServiceUnavailable(format!(
                        "llama-server 反复退出（{status}）{}", self.log_hint()
                    )));
                }
                restarts += 1;
                tracing::warn!(restarts, "llama-server 退出，自动重启");
                self.child = spawn(self.bin.to_str().unwrap_or("llama-server"), &self.args, self.log_path.as_deref())?;
            }
            if let Ok(resp) = client.get(self.health_url()).send() {
                if resp.status().is_success() {
                    tracing::info!(port = self.port, "llama-server 就绪");
                    return Ok(());
                }
            }
            std::thread::sleep(Duration::from_millis(500));
        }
        Err(HseError::ServiceUnavailable(format!(
            "llama-server 健康检查超时（{}s）{}", timeout.as_secs(), self.log_hint()
        )))
    }

    fn log_hint(&self) -> String {
        self.log_path
            .as_ref()
            .map(|p| format!("，详见 {}", p.display()))
            .unwrap_or_default()
    }
}

impl Drop for Sidecar {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn spawn(bin: &str, args: &[String], log_path: Option<&Path>) -> Result<Child> {
    let mut cmd = hse_core::proc::command_no_window(bin);
    cmd.args(args).stdin(Stdio::null());
    match log_path {
        Some(p) => {
            let log = std::fs::OpenOptions::new().create(true).append(true).open(p)?;
            let log2 = log.try_clone()?;
            cmd.stdout(Stdio::from(log)).stderr(Stdio::from(log2));
        }
        None => {
            cmd.stdout(Stdio::null()).stderr(Stdio::null());
        }
    }
    cmd.spawn()
        .map_err(|e| HseError::external("llama-server", format!("无法启动 {bin}: {e}")))
}

/// 用 OS 分配空闲端口（bind :0 后读取实际端口再释放）。
fn pick_port() -> Result<u16> {
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port();
    drop(listener);
    Ok(port)
}
