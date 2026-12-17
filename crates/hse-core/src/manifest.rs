//! manifest.json 状态机（FR-INT-01 / FR-INT-03 / FR-DC-02）。
//! 阶段状态: pending / running / done / failed / skipped；每次变更立即落盘，支持断点续跑。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::Result;
use crate::timeutil;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Stage {
    M0,
    M1,
    M2,
    M3,
    M4,
    M5,
    M6,
}

impl Stage {
    pub const ALL: [Stage; 7] = [Self::M0, Self::M1, Self::M2, Self::M3, Self::M4, Self::M5, Self::M6];

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::M0 => "M0", Self::M1 => "M1", Self::M2 => "M2", Self::M3 => "M3",
            Self::M4 => "M4", Self::M5 => "M5", Self::M6 => "M6",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StageStatus {
    Pending,
    Running,
    Done,
    Failed,
    Skipped,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StageState {
    pub status: StageStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ts: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub elapsed_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl Default for StageState {
    fn default() -> Self {
        Self { status: StageStatus::Pending, ts: None, output: None, progress: None, elapsed_ms: None, error: None }
    }
}

/// 本次任务实际调用的运行设备（GUI 预览下方两行状态显示）。
/// decode 示例：`D3D12VA@Intel(R) UHD Graphics 630` / `D3D11VA@...`（回退）/ `CPU`；
/// ocr 示例：`DirectML@Intel(R) UHD Graphics 630`（GPU 友好名与设置界面一致）/ `CPU` / `llama-server（本地 VLM）`。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeInfo {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ocr: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Manifest {
    pub task_id: String,
    pub video: String,
    pub status: String,
    pub stages: BTreeMap<String, StageState>,
    #[serde(default)]
    pub warnings: Vec<String>,
    /// 运行设备（实际/目标），缺省兼容旧 manifest。
    #[serde(default)]
    pub runtime: RuntimeInfo,
    /// 影响 M3 及之后产物的配置指纹（如 grid.enabled / runtime）。
    /// 续跑时不一致则重置 M3–M6，避免复用错误模式的缓存。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_hash: Option<String>,
    /// 检测参数指纹（ROI / search_fps 等），失配重置 M1–M6。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detect_hash: Option<String>,
    /// 条带参数指纹（去重阈值 / 代表帧数等），失配重置 M2–M6。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strip_hash: Option<String>,
    /// 预检产物版本标记。`detect_hash` 失配只重置 M1–M6，不含 M0；
    /// 候选坐标换算规则变化时靠本字段显式失效 M0，避免复用旧候选。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preflight_ver: Option<String>,
    /// 输出产物相对路径列表（如 output/视频名.srt），供 GUI/API 读取实际文件名。
    #[serde(default)]
    pub outputs: Vec<String>,
    #[serde(skip)]
    path: PathBuf,
    #[serde(skip)]
    stage_start: BTreeMap<String, std::time::Instant>,
}

impl Manifest {
    /// 加载已有 manifest（断点续跑）；不存在则新建。
    pub fn load_or_create(path: &Path, task_id: &str, video: &str) -> Result<Self> {
        let mut m = if path.is_file() {
            let text = std::fs::read_to_string(path)?;
            let mut m: Manifest = serde_json::from_str(&text)?;
            m.path = path.to_path_buf();
            m
        } else {
            let mut stages = BTreeMap::new();
            for s in Stage::ALL {
                stages.insert(s.as_str().to_string(), StageState::default());
            }
            Manifest {
                task_id: task_id.to_string(),
                video: video.to_string(),
                status: "pending".into(),
                stages,
                warnings: Vec::new(),
                runtime: RuntimeInfo::default(),
                config_hash: None,
                detect_hash: None,
                strip_hash: None,
                preflight_ver: None,
                outputs: Vec::new(),
                path: path.to_path_buf(),
                stage_start: BTreeMap::new(),
            }
        };
        // 上次异常退出留下的 running 状态重置为 pending，允许续跑
        for st in m.stages.values_mut() {
            if st.status == StageStatus::Running {
                st.status = StageStatus::Pending;
                st.progress = None;
            }
        }
        m.save()?;
        Ok(m)
    }

    pub fn save(&self) -> Result<()> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let tmp = self.path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_string_pretty(self)?)?;
        std::fs::rename(&tmp, &self.path)?;
        Ok(())
    }

    pub fn status_of(&self, stage: Stage) -> StageStatus {
        self.stages.get(stage.as_str()).map(|s| s.status).unwrap_or(StageStatus::Pending)
    }

    pub fn is_done(&self, stage: Stage) -> bool {
        self.status_of(stage) == StageStatus::Done
    }

    pub fn start(&mut self, stage: Stage) -> Result<()> {
        let st = self.stages.entry(stage.as_str().to_string()).or_default();
        st.status = StageStatus::Running;
        st.ts = Some(timeutil::now_iso8601());
        st.error = None;
        self.status = "running".into();
        self.stage_start.insert(stage.as_str().to_string(), std::time::Instant::now());
        self.save()
    }

    pub fn set_progress(&mut self, stage: Stage, progress: f64) -> Result<()> {
        if let Some(st) = self.stages.get_mut(stage.as_str()) {
            st.progress = Some(progress.clamp(0.0, 1.0));
        }
        self.save()
    }

    pub fn finish(&mut self, stage: Stage, output: &str) -> Result<()> {
        let elapsed = self.stage_start.remove(stage.as_str()).map(|i| i.elapsed().as_millis() as u64);
        let st = self.stages.entry(stage.as_str().to_string()).or_default();
        st.status = StageStatus::Done;
        st.progress = Some(1.0);
        st.output = Some(output.to_string());
        st.elapsed_ms = elapsed;
        self.save()
    }

    pub fn fail(&mut self, stage: Stage, err: &str) -> Result<()> {
        let elapsed = self.stage_start.remove(stage.as_str()).map(|i| i.elapsed().as_millis() as u64);
        let st = self.stages.entry(stage.as_str().to_string()).or_default();
        st.status = StageStatus::Failed;
        st.error = Some(err.to_string());
        st.elapsed_ms = elapsed;
        self.status = "failed".into();
        self.save()
    }

    pub fn skip(&mut self, stage: Stage, reason: &str) -> Result<()> {
        let st = self.stages.entry(stage.as_str().to_string()).or_default();
        st.status = StageStatus::Skipped;
        st.error = Some(reason.to_string());
        self.save()
    }

    pub fn complete(&mut self) -> Result<()> {
        self.status = "done".into();
        self.save()
    }

    /// 校验配置指纹：首次记录；不一致时按影响范围重置阶段并更新指纹。
    /// - hash（识别/网格/后处理）失配 → 重置 M3–M6
    /// - detect_hash（检测参数）失配 → 重置 M1–M6
    /// - strip_hash（条带参数）失配 → 重置 M2–M6
    ///
    /// 返回是否发生了重置。
    pub fn check_config_hash(&mut self, hash: &str, detect_hash: &str, strip_hash: &str) -> Result<bool> {
        let mut reset_from: Option<usize> = None; // 0=M0 .. 6=M6
        let mut consider = |old: &Option<String>, new: &str, from: usize| {
            match old {
                Some(h) if h == new => {}
                Some(_) => reset_from = Some(reset_from.map(|r| r.min(from)).unwrap_or(from)),
                None => {}
            }
        };
        consider(&self.config_hash, hash, 3);
        consider(&self.detect_hash, detect_hash, 1);
        consider(&self.strip_hash, strip_hash, 2);

        let changed = reset_from.is_some()
            || self.config_hash.is_none() || self.detect_hash.is_none() || self.strip_hash.is_none();
        if let Some(from) = reset_from {
            self.reset_stages(from);
        }
        self.config_hash = Some(hash.to_string());
        self.detect_hash = Some(detect_hash.to_string());
        self.strip_hash = Some(strip_hash.to_string());
        if changed { self.save()?; }
        Ok(reset_from.is_some())
    }

    /// 把 `from`（Stage::ALL 的下标，0=M0）及之后的阶段重置为 pending。
    /// 不落盘，由调用方决定保存时机。
    fn reset_stages(&mut self, from: usize) {
        for s in Stage::ALL.iter().skip(from) {
            let st = self.stages.entry(s.as_str().to_string()).or_default();
            st.status = StageStatus::Pending;
            st.progress = None;
            st.output = None;
            st.error = None;
            st.elapsed_ms = None;
        }
        self.status = "pending".into();
    }

    /// 显式失效某阶段及其后续（M0 不在 detect_hash 重置范围内，需单独失效）。
    /// **不落盘**，由调用方 save()。
    pub fn invalidate_from(&mut self, stage: Stage) {
        let from = Stage::ALL.iter().position(|s| *s == stage).unwrap_or(0);
        self.reset_stages(from);
    }

    /// 写入视频解码设备标签（有变化才落盘）。GUI 轮询 manifest 变化即刷新显示。
    pub fn set_runtime_decode(&mut self, label: &str) -> Result<()> {
        if self.runtime.decode.as_deref() != Some(label) {
            self.runtime.decode = Some(label.to_string());
            self.save()?;
        }
        Ok(())
    }

    /// 写入字幕识别设备标签（有变化才落盘）。
    pub fn set_runtime_ocr(&mut self, label: &str) -> Result<()> {
        if self.runtime.ocr.as_deref() != Some(label) {
            self.runtime.ocr = Some(label.to_string());
            self.save()?;
        }
        Ok(())
    }

    /// 标记为已取消：运行中的阶段记为失败（原因=用户终止），任务状态 cancelled。
    /// 已完成阶段保持 done，便于后续续跑。
    pub fn mark_cancelled(&mut self) -> Result<()> {
        for st in self.stages.values_mut() {
            if st.status == StageStatus::Running {
                st.status = StageStatus::Failed;
                st.error = Some("用户已终止任务".into());
                st.progress = None;
            }
        }
        self.status = "cancelled".into();
        self.save()
    }

    /// 按 manifest 路径就地标记取消（流水线外层在收到 Cancelled 后调用）。
    pub fn mark_file_cancelled(path: &Path) -> Result<()> {
        if !path.is_file() {
            return Ok(());
        }
        let text = std::fs::read_to_string(path)?;
        let mut m: Manifest = serde_json::from_str(&text)?;
        m.path = path.to_path_buf();
        m.mark_cancelled()
    }

    pub fn warn(&mut self, msg: impl Into<String>) -> Result<()> {
        let msg = msg.into();
        tracing::warn!("{msg}");
        if !self.warnings.contains(&msg) {
            self.warnings.push(msg);
        }
        self.save()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_hash_reset() {
        let dir = std::env::temp_dir().join(format!("hse_hash_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("manifest.json");
        let mut m = Manifest::load_or_create(&p, "t1", "a.mp4").unwrap();
        assert!(!m.check_config_hash("grid=on;rt=openai", "d1", "s1").unwrap()); // 首次记录
        m.start(Stage::M1).unwrap();
        m.finish(Stage::M1, "detection/frames.json").unwrap();
        m.start(Stage::M2).unwrap();
        m.finish(Stage::M2, "strips/strips.json").unwrap();
        m.start(Stage::M3).unwrap();
        m.finish(Stage::M3, "grids/grids.json").unwrap();
        m.start(Stage::M4).unwrap();
        m.finish(Stage::M4, "recognition/results.json").unwrap();
        assert!(!m.check_config_hash("grid=on;rt=openai", "d1", "s1").unwrap()); // 一致不动
        assert!(m.check_config_hash("grid=off;rt=onnx", "d1", "s1").unwrap()); // 识别失配重置 M3+
        assert_eq!(m.status_of(Stage::M3), StageStatus::Pending);
        assert_eq!(m.status_of(Stage::M4), StageStatus::Pending);
        assert_eq!(m.status_of(Stage::M1), StageStatus::Done); // M1/M2 不受影响
        assert_eq!(m.status_of(Stage::M2), StageStatus::Done);
        assert!(!m.check_config_hash("grid=off;rt=onnx", "d1", "s1").unwrap());
        // 条带参数失配 → 重置 M2+，M1 保留
        m.start(Stage::M2).unwrap();
        m.finish(Stage::M2, "strips/strips.json").unwrap();
        assert!(m.check_config_hash("grid=off;rt=onnx", "d1", "s2").unwrap());
        assert_eq!(m.status_of(Stage::M2), StageStatus::Pending);
        assert_eq!(m.status_of(Stage::M1), StageStatus::Done);
        // 检测参数失配 → 重置 M1+
        assert!(m.check_config_hash("grid=off;rt=onnx", "d2", "s2").unwrap());
        assert_eq!(m.status_of(Stage::M1), StageStatus::Pending);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// detect_hash 失配不重置 M0；invalidate_from(M0) 必须把 M0 及后续打回 pending。
    #[test]
    fn invalidate_from_m0_covers_preflight() {
        let dir = std::env::temp_dir().join(format!("hse_inval_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("manifest.json");
        let mut m = Manifest::load_or_create(&p, "t2", "a.mp4").unwrap();
        for s in Stage::ALL {
            m.start(s).unwrap();
            m.finish(s, "out").unwrap();
        }
        m.check_config_hash("h", "d1", "s1").unwrap();
        // 检测指纹变化：M1+ 重置，M0 仍 Done —— 这正是缺陷所在
        assert!(m.check_config_hash("h", "d2", "s1").unwrap());
        assert_eq!(m.status_of(Stage::M0), StageStatus::Done);
        assert_eq!(m.status_of(Stage::M1), StageStatus::Pending);
        // 显式失效 M0
        m.invalidate_from(Stage::M0);
        m.save().unwrap();
        for s in Stage::ALL {
            assert_eq!(m.status_of(s), StageStatus::Pending, "{} 应被重置", s.as_str());
        }
        assert_eq!(m.status, "pending");
        // 从中间阶段失效：前序保留
        m.start(Stage::M0).unwrap();
        m.finish(Stage::M0, "video.meta.json").unwrap();
        m.start(Stage::M1).unwrap();
        m.finish(Stage::M1, "detection/frames.json").unwrap();
        m.invalidate_from(Stage::M2);
        assert_eq!(m.status_of(Stage::M0), StageStatus::Done);
        assert_eq!(m.status_of(Stage::M1), StageStatus::Done);
        assert_eq!(m.status_of(Stage::M2), StageStatus::Pending);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// preflight_ver 缺省字段兼容旧 manifest（serde default）。
    #[test]
    fn preflight_ver_defaults_and_persists() {
        let dir = std::env::temp_dir().join(format!("hse_pfver_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("manifest.json");
        let mut m = Manifest::load_or_create(&p, "t3", "a.mp4").unwrap();
        assert!(m.preflight_ver.is_none());
        m.preflight_ver = Some("rgb-v4".into());
        m.save().unwrap();
        let re = Manifest::load_or_create(&p, "t3", "a.mp4").unwrap();
        assert_eq!(re.preflight_ver.as_deref(), Some("rgb-v4"));
        // 旧格式（无该字段）也能加载
        let txt = std::fs::read_to_string(&p).unwrap();
        let v: serde_json::Value = serde_json::from_str(&txt).unwrap();
        assert!(v.get("preflight_ver").is_some());
        let mut legacy = v.clone();
        legacy.as_object_mut().unwrap().remove("preflight_ver");
        std::fs::write(&p, serde_json::to_string(&legacy).unwrap()).unwrap();
        let old = Manifest::load_or_create(&p, "t3", "a.mp4").unwrap();
        assert!(old.preflight_ver.is_none());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn runtime_info_and_cancelled_roundtrip() {
        let dir = std::env::temp_dir().join(format!("hse_cancel_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("manifest.json");
        let mut m = Manifest::load_or_create(&p, "t4", "a.mp4").unwrap();
        // 旧 manifest 无 runtime 字段也能加载（serde default）
        let legacy = r#"{"task_id":"t","video":"a","status":"pending","stages":{}}"#;
        let lm: Manifest = serde_json::from_str(legacy).unwrap();
        assert_eq!(lm.runtime, RuntimeInfo::default());
        m.set_runtime_decode("D3D11VA@Intel(R) UHD Graphics 630").unwrap();
        m.set_runtime_ocr("CPU").unwrap();
        m.start(Stage::M1).unwrap();
        m.mark_cancelled().unwrap();
        let re = Manifest::load_or_create(&p, "t4", "a.mp4").unwrap();
        assert_eq!(re.status, "cancelled");
        assert_eq!(re.runtime.decode.as_deref(), Some("D3D11VA@Intel(R) UHD Graphics 630"));
        assert_eq!(re.runtime.ocr.as_deref(), Some("CPU"));
        assert_eq!(re.status_of(Stage::M1), StageStatus::Failed);
        // 文件级标记（流水线外层用）
        let p2 = dir.join("m2.json");
        let mut m2 = Manifest::load_or_create(&p2, "t5", "a.mp4").unwrap();
        m2.start(Stage::M4).unwrap();
        Manifest::mark_file_cancelled(&p2).unwrap();
        let text = std::fs::read_to_string(&p2).unwrap();
        let v: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(v["status"], "cancelled");
        assert_eq!(v["stages"]["M4"]["status"], "failed");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn lifecycle_and_resume() {
        let dir = std::env::temp_dir().join(format!("hse_test_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("manifest.json");
        let mut m = Manifest::load_or_create(&p, "t1", "a.mp4").unwrap();
        m.start(Stage::M0).unwrap();
        m.finish(Stage::M0, "video.meta.json").unwrap();
        m.start(Stage::M1).unwrap();
        drop(m);
        let m2 = Manifest::load_or_create(&p, "t1", "a.mp4").unwrap();
        assert!(m2.is_done(Stage::M0));
        assert_eq!(m2.status_of(Stage::M1), StageStatus::Pending);
        std::fs::remove_dir_all(&dir).ok();
    }
}
