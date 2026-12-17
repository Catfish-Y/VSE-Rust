//! hse CLI：全流程编排（FR-INT-01/03，FR-M6-04 CLI 部分）。
//! 用法:
//!   hse extract --video <path> [--config <path>] [--output-dir <dir>] [--format srt,json] [--verbose] [--debug]
//!   hse init-config --video <path> [--out config.json]

use std::path::PathBuf;

use clap::{Parser, Subcommand};
use hse_core::Config;

#[derive(Parser)]
#[command(name = "hse", version, about = "视频硬字幕提取工具（Rust）")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// 提取硬字幕（有软字幕轨时直接导出）
    Extract {
        #[arg(long)]
        video: PathBuf,
        /// 配置文件；缺省用内置默认值
        #[arg(long)]
        config: Option<PathBuf>,
        /// 工作目录（中间产物 + 输出）
        #[arg(long, default_value = "./work")]
        output_dir: PathBuf,
        /// 输出格式，逗号分隔: srt,json
        #[arg(long, default_value = "srt,json")]
        format: String,
        #[arg(long, short)]
        verbose: bool,
        /// 调试模式：保留全部中间图像与日志（默认仅保留 manifest 等小 JSON）
        #[arg(long)]
        debug: bool,
    },
    /// 生成默认配置模板
    InitConfig {
        #[arg(long)]
        video: PathBuf,
        #[arg(long, default_value = "config.json")]
        out: PathBuf,
    },
}

fn main() {
    let cli = Cli::parse();
    let code = match cli.command {
        Command::Extract { video, config, output_dir, format, verbose, debug } => {
            run_extract(video, config, output_dir, format, verbose, debug)
        }
        Command::InitConfig { video, out } => {
            let cfg = Config::template(&video.to_string_lossy(), "./work");
            match serde_json::to_string_pretty(&cfg) {
                Ok(json) => match std::fs::write(&out, json) {
                    Ok(()) => { println!("配置模板已写入 {}", out.display()); 0 }
                    Err(e) => { eprintln!("写入失败: {e}"); 1 }
                },
                Err(e) => { eprintln!("配置序列化失败: {e}"); 1 }
            }
        }
    };
    std::process::exit(code);
}

fn run_extract(video: PathBuf, config: Option<PathBuf>, output_dir: PathBuf, format: String, verbose: bool, debug: bool) -> i32 {
    let mut cfg = match config {
        Some(p) => match Config::load(&p) {
            Ok(c) => c,
            Err(e) => { eprintln!("{e}"); return e.exit_code(); }
        },
        None => Config::template(&video.to_string_lossy(), &output_dir.to_string_lossy()),
    };
    cfg.video = video.to_string_lossy().into_owned();
    cfg.workdir = output_dir.to_string_lossy().into_owned();
    cfg.output.formats = format.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
    if debug {
        cfg.artifacts.mode = "debug".into();
    }

    if let Err(e) = cfg.validate() {
        eprintln!("{e}");
        return e.exit_code();
    }
    let wd = match hse_core::WorkDir::create_mode(&cfg.workdir, cfg.debug_mode()) {
        Ok(w) => w,
        Err(e) => { eprintln!("{e}"); return e.exit_code(); }
    };
    let log_dir = if cfg.debug_mode() { Some(wd.logs()) } else { None };
    hse_core::logging::init(log_dir.as_deref(), verbose);
    // 配置快照落盘（可复现）
    let _ = wd.save_json(&wd.config(), &cfg);

    match hse_cli::run(&cfg, &wd) {
        Ok(summary) => {
            println!("{summary}");
            0
        }
        Err(e) => {
            tracing::error!(code = e.code(), "{e}");
            eprintln!("{e}");
            e.exit_code()
        }
    }
}
