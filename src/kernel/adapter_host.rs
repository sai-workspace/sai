//! 【内置内核】【ACP 宿主交互桥接】实现 `InteractiveHost`，将权限审批与提问表单
//! 转换为标准 `AcpEvent` 并按会话跟踪挂起的异步回执等待者。

use std::collections::HashMap;
use std::sync::Mutex;

use serde_json::Value;
use tokio::sync::{mpsc, oneshot};

use crate::acp::{
    AcpEvent, ElicitationRequest, PermissionRequest, PlanItem, SessionUpdate,
};

use super::tools::{BoxFuture, ElicitationAnswer, InteractiveHost};

/// 挂起的权限或提问等待条目（附带所属会话 ID，便于按会话取消）。
struct PendingWaiter<T> {
    session_id: String,
    tx: oneshot::Sender<Option<T>>,
}

/// 实现 `InteractiveHost` 的宿主桥接器：将权限与表单请求转为 `AcpEvent` 并挂起等待回执。
pub struct AdapterHost {
    event_tx: mpsc::UnboundedSender<AcpEvent>,
    permissions: Mutex<HashMap<String, PendingWaiter<String>>>,
    elicitations: Mutex<HashMap<String, PendingWaiter<ElicitationAnswer>>>,
}

impl AdapterHost {
    /// 创建绑定到前端事件通道的交互桥接器。
    pub fn new(event_tx: mpsc::UnboundedSender<AcpEvent>) -> Self {
        Self {
            event_tx,
            permissions: Mutex::new(HashMap::new()),
            elicitations: Mutex::new(HashMap::new()),
        }
    }

    /// 唤醒指定 `rpc_id` 对应的挂起权限审批请求。
    pub fn resolve_permission(&self, rpc_id: &Value, option_id: Option<String>) {
        let key = rpc_id_key(rpc_id);
        let waiter = self
            .permissions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&key);
        if let Some(w) = waiter {
            let _ = w.tx.send(option_id);
        }
    }

    /// 唤醒指定 `rpc_id` 对应的挂起提问表单请求。
    pub fn resolve_elicitation(
        &self,
        rpc_id: &Value,
        action: String,
        content: Option<Value>,
    ) {
        let key = rpc_id_key(rpc_id);
        let waiter = self
            .elicitations
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&key);
        if let Some(w) = waiter {
            let _ = w.tx.send(Some(ElicitationAnswer { action, content }));
        }
    }

    /// 取消指定会话下全部挂起的权限与提问等待者，防止回合中止后死等。
    pub fn cancel_session_waiters(&self, session_id: &str) {
        {
            let mut map = self
                .permissions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let keys: Vec<String> = map
                .iter()
                .filter(|(_, w)| w.session_id == session_id)
                .map(|(k, _)| k.clone())
                .collect();
            for k in keys {
                if let Some(w) = map.remove(&k) {
                    let _ = w.tx.send(None);
                }
            }
        }
        {
            let mut map = self
                .elicitations
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let keys: Vec<String> = map
                .iter()
                .filter(|(_, w)| w.session_id == session_id)
                .map(|(k, _)| k.clone())
                .collect();
            for k in keys {
                if let Some(w) = map.remove(&k) {
                    let _ = w.tx.send(None);
                }
            }
        }
    }
}

impl InteractiveHost for AdapterHost {
    fn request_permission<'a>(&'a self, req: PermissionRequest) -> BoxFuture<'a, Option<String>> {
        Box::pin(async move {
            let key = rpc_id_key(&req.rpc_id);
            let (tx, rx) = oneshot::channel();
            {
                let mut map = self
                    .permissions
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                map.insert(
                    key,
                    PendingWaiter {
                        session_id: req.session_id.clone(),
                        tx,
                    },
                );
            }
            if self
                .event_tx
                .send(AcpEvent::PermissionRequested(req))
                .is_err()
            {
                return None;
            }
            rx.await.ok().flatten()
        })
    }

    fn request_elicitation<'a>(
        &'a self,
        req: ElicitationRequest,
    ) -> BoxFuture<'a, Option<ElicitationAnswer>> {
        Box::pin(async move {
            let key = rpc_id_key(&req.rpc_id);
            let (tx, rx) = oneshot::channel();
            {
                let mut map = self
                    .elicitations
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                map.insert(
                    key,
                    PendingWaiter {
                        session_id: req.session_id.clone(),
                        tx,
                    },
                );
            }
            if self
                .event_tx
                .send(AcpEvent::ElicitationRequested(req))
                .is_err()
            {
                return None;
            }
            rx.await.ok().flatten()
        })
    }

    fn update_plan(&self, session_id: &str, items: Vec<PlanItem>) {
        let _ = self.event_tx.send(AcpEvent::Update {
            session_id: session_id.to_string(),
            update: SessionUpdate::Plan(items),
        });
    }
}

fn rpc_id_key(val: &Value) -> String {
    match val {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}
