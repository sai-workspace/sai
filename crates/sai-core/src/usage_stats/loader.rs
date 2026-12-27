//! 【用量统计】【后台读取】每次打开面板使用独立接收端，关闭后终止未完成的扫描。

use std::path::PathBuf;
use std::sync::{Arc, mpsc};

use super::{UsageStats, history};

/// 刷新时保留最近一次成功的统计结果，接收端只由当前面板持有。
#[derive(Debug, Default)]
pub struct UsageLoader {
    pub snapshot: Option<UsageStats>,
    pub failed: bool,
    pending: Option<mpsc::Receiver<std::io::Result<UsageStats>>>,
    lifetime: Arc<()>,
}

impl UsageLoader {
    /// 【用量统计】【开始刷新】后台读取 root，完成时调用 wake 通知前端。已有任务时跳过，无返回值。
    pub fn refresh(&mut self, root: PathBuf, wake: impl FnOnce() + Send + 'static) {
        if self.loading() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let owner = Arc::downgrade(&self.lifetime);
        let worker = std::thread::Builder::new()
            .name("usage-stats".into())
            .spawn(move || {
                let result = history::scan(&root, || owner.strong_count() == 0);
                if tx.send(result).is_ok() {
                    wake();
                }
            });
        self.failed = worker.is_err();
        self.pending = worker.is_ok().then_some(rx);
    }

    /// 【用量统计】【读取状态】无参数，返回是否有后台任务待接收。
    pub fn loading(&self) -> bool {
        self.pending.is_some()
    }

    /// 【用量统计】【接收结果】无参数，非阻塞接收后台结果，返回界面是否需要重绘。
    pub fn poll(&mut self) -> bool {
        let Some(rx) = &self.pending else {
            return false;
        };
        match rx.try_recv() {
            Err(mpsc::TryRecvError::Empty) => return false,
            Ok(Ok(stats)) => self.snapshot = Some(stats),
            _ => self.failed = true,
        }
        self.pending = None;
        true
    }
}
