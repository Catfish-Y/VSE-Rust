//! 协作式取消令牌：GUI「终止任务」跨线程传递，流水线各阶段轮询。
//!
//! 取消不是杀线程：流水线在帧循环 / 识别批次 / 阶段边界调用 `check()?`，
//! 返回 `HseError::Cancelled` 后由 `FrameReader::drop` 结束 ffmpeg 子进程，
//! 外层再把 manifest 标记为 `cancelled`（已完成的阶段保留，可续跑）。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use crate::error::{HseError, Result};

/// 克隆共享同一取消标志；默认永不取消。
#[derive(Debug, Clone, Default)]
pub struct CancelToken {
    flag: Arc<AtomicBool>,
}

impl CancelToken {
    pub fn new() -> Self {
        Self::default()
    }

    /// 请求取消（幂等，可从任意线程调用）。
    pub fn cancel(&self) {
        self.flag.store(true, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.flag.load(Ordering::SeqCst)
    }

    /// 已取消则返回 `HseError::Cancelled`。
    pub fn check(&self) -> Result<()> {
        if self.is_cancelled() {
            Err(HseError::Cancelled)
        } else {
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancel_is_shared_across_clones() {
        let a = CancelToken::new();
        let b = a.clone();
        assert!(!a.is_cancelled());
        assert!(a.check().is_ok());
        b.cancel();
        assert!(a.is_cancelled());
        assert!(matches!(a.check(), Err(HseError::Cancelled)));
    }
}
