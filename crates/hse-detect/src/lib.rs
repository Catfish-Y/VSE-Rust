//! hse-detect: M0 字幕带定位 + M1 自研探测器（FR-M0-04 / FR-M1-02~05）。
//! 判据：位置固定 + 内容高频变化；不加载任何 OCR/VLM 模型。

pub mod band;
pub mod imgproc;
pub mod native;

pub use band::{probe_band, RoiCandidate};
pub use native::{detect_native, detect_native_stream, DetectionOutput};
