//! hse-core: 契约类型、配置、manifest 状态机、错误码与公共工具。
//! 本 crate 不依赖图像/视频/推理库，保持核心轻量。

pub mod cancel;
pub mod config;
pub mod contract;
pub mod error;
pub mod gpu;
pub mod logging;
pub mod manifest;
pub mod proc;
pub mod timeutil;
pub mod workdir;

pub use config::Config;
pub use error::{HseError, Result};
pub use manifest::{Manifest, Stage, StageStatus};
pub use workdir::WorkDir;
