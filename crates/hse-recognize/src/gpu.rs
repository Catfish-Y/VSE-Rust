//! 兼容转发：GPU 枚举实现位于 `hse_core::gpu`，
//! 供 DirectML 推理与 D3D12VA/D3D11VA 视频解码共用同一份 DXGI 序号。

pub use hse_core::gpu::{list_gpus, resolve_device_id, GpuInfo};
