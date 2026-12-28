//! 【内置内核】【调试导出】按会话取出最近一次主模型请求，文件操作不占用会话锁。

use std::path::PathBuf;
use std::sync::Arc;

use tokio::sync::{Mutex, mpsc};

use crate::acp::AcpEvent;
use crate::kernel::agent::BuiltinSession;

/// 【内置内核】【调试导出】从 session 取快照并写入可选的 path，经 tx 将结果交还 session_id，无返回值。
pub(super) fn dispatch(
    session: Option<Arc<Mutex<BuiltinSession>>>,
    session_id: String,
    path: Option<PathBuf>,
    tx: mpsc::UnboundedSender<AcpEvent>,
) {
    tokio::spawn(async move {
        // 1. 只取当前会话的实时快照，恢复的历史消息不能代表实际发出的请求
        let source = if let Some(session) = session {
            let guard = session.lock().await;
            guard
                .last_request
                .latest()
                .map(|snapshot| (snapshot, guard.cwd.clone()))
        } else {
            None
        };
        // 2. 解析和格式化大请求时不阻塞模型流或命令分发
        let result = match source {
            Some((snapshot, cwd)) => {
                tokio::task::spawn_blocking(move || snapshot.export(cwd.as_ref(), path))
                    .await
                    .map_err(std::io::Error::other)
                    .and_then(|result| result.map(Some))
            }
            None => Ok(None),
        };
        let _ = tx.send(AcpEvent::RequestExported { session_id, result });
    });
}
