use thiserror::Error;

pub type Result<T> = std::result::Result<T, HseError>;

/// 全流程统一错误类型。code() 返回稳定错误码，供 CLI 退出码与 HTTP API 使用。
#[derive(Debug, Error)]
pub enum HseError {
    #[error("[E1001] 视频无法解码: {path}: {reason}")]
    UnsupportedVideo { path: String, reason: String },

    #[error("[E1002] 未检测到字幕: {0}")]
    NoSubtitle(String),

    #[error("[E1003] 配置无效: {0}")]
    ConfigInvalid(String),

    #[error("[E1004] 外部工具失败: {tool}: {reason}")]
    ExternalTool { tool: String, reason: String },

    #[error("[E1005] 识别输出格式错误: {0}")]
    RecognitionFormat(String),

    #[error("[E1006] 推理服务不可用: {0}")]
    ServiceUnavailable(String),

    #[error("[E1007] 磁盘空间不足: 需要约 {need_mb}MB, 可用 {avail_mb}MB")]
    DiskSpace { need_mb: u64, avail_mb: u64 },

    #[error("[E1008] 模型或运行时未就绪: {0}")]
    EngineNotReady(String),

    #[error("[E1009] 任务已终止")]
    Cancelled,

    #[error("[E2001] IO 错误: {0}")]
    Io(#[from] std::io::Error),

    #[error("[E2002] JSON 错误: {0}")]
    Json(#[from] serde_json::Error),

    #[error("[E2003] 图像错误: {0}")]
    Image(String),
}

impl HseError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::UnsupportedVideo { .. } => "E1001",
            Self::NoSubtitle(_) => "E1002",
            Self::ConfigInvalid(_) => "E1003",
            Self::ExternalTool { .. } => "E1004",
            Self::RecognitionFormat(_) => "E1005",
            Self::ServiceUnavailable(_) => "E1006",
            Self::DiskSpace { .. } => "E1007",
            Self::EngineNotReady(_) => "E1008",
            Self::Cancelled => "E1009",
            Self::Io(_) => "E2001",
            Self::Json(_) => "E2002",
            Self::Image(_) => "E2003",
        }
    }

    /// CLI 进程退出码：按错误类别区分，0 保留给成功。
    pub fn exit_code(&self) -> i32 {
        match self {
            Self::UnsupportedVideo { .. } => 10,
            Self::NoSubtitle(_) => 11,
            Self::ConfigInvalid(_) => 12,
            Self::ExternalTool { .. } => 13,
            Self::RecognitionFormat(_) => 14,
            Self::ServiceUnavailable(_) => 15,
            Self::DiskSpace { .. } => 16,
            Self::EngineNotReady(_) => 17,
            Self::Cancelled => 18,
            _ => 1,
        }
    }

    pub fn external(tool: impl Into<String>, reason: impl Into<String>) -> Self {
        Self::ExternalTool { tool: tool.into(), reason: reason.into() }
    }
}
