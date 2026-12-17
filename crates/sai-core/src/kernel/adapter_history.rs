//! 【内置内核】【历史列表】独立处理磁盘扫描，避免阻塞会话创建、消息分发和取消操作。

use super::session::jsonl_store::JsonlSessionStore;
use crate::acp::AcpEvent;
use tokio::sync::mpsc;

/// 同一个内核按请求顺序返回历史列表，避免旧扫描覆盖后续刷新结果。
#[derive(Default)]
pub(super) struct SessionLists {
    requests: Option<mpsc::UnboundedSender<Option<String>>>,
}

impl SessionLists {
    /// 【内置内核】【请求列表】以 cwd 筛选 store 中的会话，结果通过 events 异步返回。
    pub(super) fn request(
        &mut self,
        store: Option<&JsonlSessionStore>,
        cwd: Option<String>,
        events: &mpsc::UnboundedSender<AcpEvent>,
    ) {
        let Some(store) = store else {
            let _ = events.send(AcpEvent::SessionsListed(Vec::new()));
            return;
        };
        // 1. 【内置内核】【按需启动】只有首次查询持久化会话时才创建接收任务
        let requests = self.requests.get_or_insert_with(|| {
            let (tx, rx) = mpsc::unbounded_channel();
            tokio::spawn(scan_requests(rx, store.clone(), events.clone()));
            tx
        });
        let _ = requests.send(cwd);
    }
}

/// 【内置内核】【扫描历史】依次处理 requests 中的目录条件，后台读取 store 后经 events 发送列表。
async fn scan_requests(
    mut requests: mpsc::UnboundedReceiver<Option<String>>,
    store: JsonlSessionStore,
    events: mpsc::UnboundedSender<AcpEvent>,
) {
    while let Some(cwd) = requests.recv().await {
        if requests.is_closed() || events.is_closed() {
            break;
        }
        let store = store.clone();
        let list = tokio::task::spawn_blocking(move || store.list(cwd.as_deref()))
            .await
            .unwrap_or_default();
        if requests.is_closed() || events.send(AcpEvent::SessionsListed(list)).is_err() {
            break;
        }
    }
}
