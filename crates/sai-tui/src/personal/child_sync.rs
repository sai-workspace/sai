//! 【常驻 Bot】【子会话同步】只在查看托管 Worker 时按版本读取时间线。

use super::daemon_attach::DaemonAttachEvent;
use sai_core::worker::runtime::WorkerDetailSnapshot;
use sai_server::ipc::attach::AttachClient;
use std::time::Duration;
use tokio::sync::mpsc::UnboundedSender;

/// 按查看请求编号丢弃快速切换后迟到的响应
pub(crate) struct ChildSnapshot {
    pub generation: u64,
    pub result: Result<Option<WorkerDetailSnapshot>, String>,
}

/// 【常驻 Bot】【子会话同步】按 bot_id、worker_id 订阅当前标签，把 generation 对应的增量交给 tx，返回可取消的任务
pub(crate) fn subscribe(
    bot_id: String,
    worker_id: String,
    generation: u64,
    tx: UnboundedSender<DaemonAttachEvent>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut client = None;
        let mut version = None;
        let mut failed = false;
        loop {
            // 1. 【常驻 Bot】【读取快照】复用连接，版本未变时不传输历史消息
            let response = tokio::time::timeout(Duration::from_secs(5), async {
                let conn = match &client {
                    Some(c) => c,
                    None => client.insert(AttachClient::discover(None).await?),
                };
                conn.list_bot_worker_snapshots(&bot_id, version).await
            })
            .await;
            let update = match response {
                Ok(Ok((next, workers))) => {
                    version = Some(next);
                    failed = false;
                    workers
                        .map(|list| Ok(list.into_iter().find(|w| w.summary.worker_id == worker_id)))
                }
                _ => {
                    client = None;
                    version = None;
                    let notify = !failed;
                    failed = true;
                    notify.then(|| Err("暂时无法同步子会话，正在重试".to_string()))
                }
            };
            // 2. 【常驻 Bot】【分发快照】停止查看或 Worker 已移除时结束订阅
            if let Some(result) = update {
                let removed = matches!(result, Ok(None));
                if tx
                    .send(DaemonAttachEvent::ChildSnapshot(Box::new(ChildSnapshot {
                        generation,
                        result,
                    })))
                    .is_err()
                    || removed
                {
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(if failed { 2000 } else { 500 })).await;
        }
    })
}
