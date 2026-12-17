//! GPU 适配器枚举：给设置界面提供可读显卡名称与 DXGI 序号。
//!
//! ## 为什么必须用 DXGI 而不是 WMI
//! `Win32_VideoController`（WMI）也能给出友好名称，但它的**枚举顺序与
//! DXGI 适配器顺序不一致**，而 DirectML `device_id` 与 FFmpeg D3D12VA /
//! D3D11VA `-hwaccel_device` 吃的都是 DXGI 适配器序号。直接拿 WMI 的 index 当序号
//! 会选错显卡（例如想选独显却跑了核显）。
//! 这里用 `CreateDXGIFactory1` + `EnumAdapters1`，序号与两者天然对齐，
//! 且 `DXGI_ADAPTER_DESC1.Description` 本身就是友好名称（如
//! "NVIDIA GeForce GTX 1070 with Max-Q Design"），无需额外映射。
//!
//! 非 Windows 平台返回空列表（DirectML / D3D12VA / D3D11VA 仅 Windows 可用），
//! 调用方据此隐藏 GPU 选项并回退 CPU。

use serde::{Deserialize, Serialize};

/// 一块可用 GPU 的友好描述。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GpuInfo {
    /// DXGI 适配器序号 —— 直接作为 DirectML `device_id` / D3D12VA、D3D11VA 适配器序号。
    pub id: i32,
    /// 人类可读显卡名称（不含设备编码/UID）。
    pub name: String,
    /// 专用显存（MB）。核显/共享内存显卡可能为 0。
    pub vram_mb: u64,
    /// 是否为软件适配器（Microsoft Basic Render Driver 等）。
    /// 软件适配器不应作为 GPU 加速目标，UI 需标注或过滤。
    pub software: bool,
}

/// DXGI_ADAPTER_DESC1.Flags 中的软件适配器标志。
const DXGI_ADAPTER_FLAG_SOFTWARE: u32 = 2;

/// 枚举本机 GPU（按 DXGI 序号升序）。
/// 失败或无适配器时返回空 Vec —— **不报错**，调用方回退 CPU 即可。
#[cfg(windows)]
pub fn list_gpus() -> Vec<GpuInfo> {
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1};

    let mut out = Vec::new();
    unsafe {
        let Ok(factory) = CreateDXGIFactory1::<IDXGIFactory1>() else {
            tracing::debug!("CreateDXGIFactory1 失败，GPU 列表为空");
            return out;
        };
        let mut idx = 0u32;
        // EnumAdapters1 越界时返回 DXGI_ERROR_NOT_FOUND，据此结束
        while let Ok(adapter) = factory.EnumAdapters1(idx) {
            if let Ok(desc) = adapter.GetDesc1() {
                let name = utf16_nul_terminated(&desc.Description);
                if !name.is_empty() {
                    out.push(GpuInfo {
                        id: idx as i32,
                        name,
                        vram_mb: (desc.DedicatedVideoMemory as u64) / (1024 * 1024),
                        software: (desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE) != 0,
                    });
                }
            }
            idx += 1;
            if idx >= 32 { break; } // 防御性上限：正常机器远少于此
        }
    }
    tracing::debug!(count = out.len(), "DXGI GPU 枚举完成");
    out
}

/// 非 Windows：无 GPU 可选。
#[cfg(not(windows))]
pub fn list_gpus() -> Vec<GpuInfo> { Vec::new() }

/// UTF-16 定长数组 → String（截到首个 NUL，去首尾空白）。
#[cfg(windows)]
fn utf16_nul_terminated(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end]).trim().to_string()
}

/// 解析最终使用的 DXGI 序号。
///
/// 优先按 `gpu_name` 匹配（**名称比序号稳定**：插拔显卡/驱动更新后
/// DXGI 序号可能变化，而名称不变）；名称匹配不到时回退 `gpu_id`；
/// 两者都无效时回退第一块非软件适配器并告警。
///
/// 返回 (最终序号, 匹配到的名称)。无可用 GPU 时返回 (gpu_id, None)。
pub fn resolve_device_id(gpu_id: i32, gpu_name: Option<&str>) -> (i32, Option<String>) {
    let gpus = list_gpus();
    if gpus.is_empty() {
        return (gpu_id.max(0), None);
    }
    // ① 名称精确匹配（忽略大小写与首尾空白）
    if let Some(want) = gpu_name.map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(g) = gpus.iter().find(|g| g.name.eq_ignore_ascii_case(want)) {
            if g.id != gpu_id {
                tracing::info!(
                    name = %g.name, old_id = gpu_id, new_id = g.id,
                    "GPU 序号已变化，按名称重新对齐"
                );
            }
            return (g.id, Some(g.name.clone()));
        }
        tracing::warn!(wanted = %want, "配置的 GPU 名称未找到，回退序号/默认适配器");
    }
    // ② 序号匹配
    if let Some(g) = gpus.iter().find(|g| g.id == gpu_id) {
        return (g.id, Some(g.name.clone()));
    }
    // ③ 兜底：第一块非软件适配器
    let fallback = gpus.iter().find(|g| !g.software).or_else(|| gpus.first());
    match fallback {
        Some(g) => {
            tracing::warn!(requested = gpu_id, using = g.id, name = %g.name, "GPU 序号无效，回退默认适配器");
            (g.id, Some(g.name.clone()))
        }
        None => (0, None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_gpus_never_panics() {
        // 无显卡的 CI runner 上也必须安全返回（可能为空）
        let gpus = list_gpus();
        for g in &gpus {
            assert!(g.id >= 0);
            assert!(!g.name.is_empty(), "名称不得为空（UI 需可读）");
            // 名称不应是纯数字/UID 形式
            assert!(!g.name.chars().all(|c| c.is_ascii_digit()), "名称不应是设备编码: {}", g.name);
        }
        // 序号唯一
        let mut ids: Vec<i32> = gpus.iter().map(|g| g.id).collect();
        ids.sort_unstable();
        let n = ids.len();
        ids.dedup();
        assert_eq!(ids.len(), n, "DXGI 序号不得重复");
    }

    #[test]
    fn resolve_falls_back_gracefully() {
        // 不存在的名称 + 越界序号：必须返回非负序号，不得 panic
        let (id, _) = resolve_device_id(9999, Some("不存在的显卡 XYZ"));
        assert!(id >= 0);
        let (id2, _) = resolve_device_id(-5, None);
        assert!(id2 >= 0, "负序号应被规整为非负");
    }

    #[test]
    fn resolve_prefers_name_over_stale_id() {
        let gpus = list_gpus();
        if gpus.len() < 2 { return; } // 单显卡机器无法验证错位纠正
        // 故意给出「A 的名称 + B 的序号」，应纠正为 A 的序号
        let a = &gpus[0];
        let b = &gpus[1];
        let (id, name) = resolve_device_id(b.id, Some(&a.name));
        assert_eq!(id, a.id, "名称优先于过期序号");
        assert_eq!(name.as_deref(), Some(a.name.as_str()));
    }

    #[cfg(windows)]
    #[test]
    fn utf16_conversion_stops_at_nul() {
        let mut buf = [0u16; 8];
        let s = "AB";
        for (i, c) in s.encode_utf16().enumerate() { buf[i] = c; }
        buf[4] = 0x4343; // NUL 之后的脏数据必须被忽略
        assert_eq!(utf16_nul_terminated(&buf), "AB");
        // 全零 → 空串
        assert_eq!(utf16_nul_terminated(&[0u16; 4]), "");
        // 无 NUL 且带空白 → trim
        assert_eq!(utf16_nul_terminated(&[0x20, 0x41, 0x20]), "A");
    }
}
