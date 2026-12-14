//! hse-server: HTTP 服务入口。
//! 用法: hse-server [--host 127.0.0.1] [--port 8787] [--work-root ./work]

use std::path::PathBuf;
use std::sync::Arc;

use clap::Parser;

#[derive(Parser)]
#[command(name = "hse-server", version, about = "硬字幕提取 HTTP 服务")]
struct Args {
    #[arg(long, default_value = "127.0.0.1")]
    host: String,
    #[arg(long, default_value_t = 8787)]
    port: u16,
    #[arg(long, default_value = "./work")]
    work_root: PathBuf,
}

#[tokio::main]
async fn main() {
    let args = Args::parse();
    std::fs::create_dir_all(&args.work_root).expect("无法创建工作根目录");
    hse_core::logging::init(&args.work_root.join("logs"), false);

    let state = hse_api::AppState {
        store: Arc::new(hse_api::tasks::TaskStore::new()),
        work_root: args.work_root.clone(),
    };
    let app = hse_api::router(state);
    let addr = format!("{}:{}", args.host, args.port);
    let listener = tokio::net::TcpListener::bind(&addr).await.expect("端口绑定失败");
    tracing::info!("hse-server 监听 http://{addr}");
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await
        .expect("服务异常退出");
}

async fn shutdown_signal() {
    let _ = tokio::signal::ctrl_c().await;
    tracing::info!("收到退出信号");
}
