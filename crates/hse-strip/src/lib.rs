//! hse-strip: M2 帧去重、分句、条带生成（FR-M2-01~04）。

pub mod dedup;
pub mod strips;

pub use strips::{build_strips, load_strip_images, measured_sample_interval, StripBuildStats};
