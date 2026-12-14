//! 工作目录布局（设计文档 §2.4，FR-DC-08）。

use std::path::{Path, PathBuf};

use crate::error::{HseError, Result};

#[derive(Debug, Clone)]
pub struct WorkDir {
    pub root: PathBuf,
}

impl WorkDir {
    /// 创建全部子目录。
    pub fn create(root: impl AsRef<Path>) -> Result<Self> {
        let root = root.as_ref().to_path_buf();
        let wd = Self { root };
        for d in [
            wd.preflight(), wd.probe_frames(), wd.detection(), wd.cleared_images(),
            wd.strips(), wd.grids(), wd.recognition(), wd.post(), wd.output(), wd.logs(),
        ] {
            std::fs::create_dir_all(d)?;
        }
        Ok(wd)
    }

    pub fn config(&self) -> PathBuf { self.root.join("config.json") }
    pub fn manifest(&self) -> PathBuf { self.root.join("manifest.json") }
    pub fn video_meta(&self) -> PathBuf { self.root.join("video.meta.json") }
    pub fn preflight(&self) -> PathBuf { self.root.join("preflight") }
    pub fn probe_frames(&self) -> PathBuf { self.preflight().join("probe_frames") }
    pub fn detection(&self) -> PathBuf { self.root.join("detection") }
    pub fn roi_json(&self) -> PathBuf { self.detection().join("roi.json") }
    pub fn frames_json(&self) -> PathBuf { self.detection().join("frames.json") }
    pub fn cleared_images(&self) -> PathBuf { self.detection().join("cleared_text_images") }
    pub fn strips(&self) -> PathBuf { self.root.join("strips") }
    pub fn strips_json(&self) -> PathBuf { self.strips().join("strips.json") }
    pub fn grids(&self) -> PathBuf { self.root.join("grids") }
    pub fn grids_json(&self) -> PathBuf { self.grids().join("grids.json") }
    pub fn recognition(&self) -> PathBuf { self.root.join("recognition") }
    pub fn results_json(&self) -> PathBuf { self.recognition().join("results.json") }
    pub fn post(&self) -> PathBuf { self.root.join("post") }
    pub fn merged_json(&self) -> PathBuf { self.post().join("merged.json") }
    pub fn output(&self) -> PathBuf { self.root.join("output") }
    pub fn logs(&self) -> PathBuf { self.root.join("logs") }

    /// 保存 JSON（原子写：tmp + rename），返回相对 root 的路径字符串。
    pub fn save_json<T: serde::Serialize>(&self, path: &Path, value: &T) -> Result<String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_string_pretty(value)?)?;
        std::fs::rename(&tmp, path)?;
        Ok(self.relative(path))
    }

    pub fn load_json<T: serde::de::DeserializeOwned>(&self, path: &Path) -> Result<T> {
        let text = std::fs::read_to_string(path)?;
        Ok(serde_json::from_str(&text)?)
    }

    pub fn relative(&self, path: &Path) -> String {
        path.strip_prefix(&self.root)
            .unwrap_or(path)
            .to_string_lossy()
            .replace('\\', "/")
    }

    /// 磁盘空间预检（FR-ERR-08）：估算需求 = 时长(s) × search_fps × 每帧清理图约 100KB + 64MB 余量。
    /// std 无跨平台容量 API，此处写 1MB 探针验证可写性；精确容量查询由 CLI 层按平台补充。
    pub fn check_disk_space(&self, duration_s: f64, search_fps: f64) -> Result<()> {
        let need_mb = (duration_s * search_fps * 0.1).ceil() as u64 + 64;
        let probe = self.root.join(".disk_probe");
        let buf = vec![0u8; 1024 * 1024];
        std::fs::write(&probe, &buf).map_err(|_| HseError::DiskSpace { need_mb, avail_mb: 0 })?;
        std::fs::remove_file(&probe).ok();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout() {
        let dir = std::env::temp_dir().join(format!("hse_wd_{}", std::process::id()));
        let wd = WorkDir::create(&dir).unwrap();
        assert!(wd.cleared_images().is_dir());
        assert!(wd.grids().is_dir());
        let rel = wd.save_json(&wd.video_meta(), &serde_json::json!({"a":1})).unwrap();
        assert_eq!(rel, "video.meta.json");
        std::fs::remove_dir_all(&dir).ok();
    }
}
