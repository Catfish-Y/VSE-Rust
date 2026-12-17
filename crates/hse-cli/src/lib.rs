//! M0→M6 编排状态机：断点续跑、软字幕短路、无字幕告警、异常降级。
//! 供 hse-cli / hse-api / Tauri 后端共用。

pub mod pipeline;

pub use pipeline::{run, run_with_cancel};
