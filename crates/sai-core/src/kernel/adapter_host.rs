//! 【内置内核】【宿主交互】按唯一请求编号路由权限和表单答复，自动回合取消时只撤销自身的等待。

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use serde_json::Value;
use tokio::sync::{mpsc, oneshot, watch};

use crate::acp::{AcpEvent, ElicitationRequest, PermissionRequest, PlanItem, SessionUpdate};

use super::tools::{BoxFuture, ElicitationAnswer, InteractiveHost};

type Pending<T> = Arc<Mutex<HashMap<Value, PendingWaiter<T>>>>;

/// 【内置内核】【等待回执】记录会话以支持显式取消，移除发送端等同于未收到答复。
struct PendingWaiter<T> {
    session_id: String,
    tx: oneshot::Sender<T>,
}

/// 【内置内核】【请求生命周期】异步任务提前退出时也要撤销尚未认领的卡片。
struct Registration<'a, T> {
    pending: &'a Pending<T>,
    rpc_id: Value,
    events: &'a mpsc::UnboundedSender<AcpEvent>,
}

impl<T> Drop for Registration<'_, T> {
    /// 【内置内核】【回收请求】只回收当前编号，已答复或随会话撤销的条目不重复通知。
    fn drop(&mut self) {
        if let Some(waiter) = take(self.pending, &self.rpc_id) {
            let _ = self.events.send(AcpEvent::PermissionResolved {
                session_id: waiter.session_id,
                rpc_id: self.rpc_id.clone(),
            });
        }
    }
}

/// 【内置内核】【认领回执】按 rpc_id 从 pending 原子取出唯一等待者，过期编号返回空。
fn take<T>(pending: &Pending<T>, rpc_id: &Value) -> Option<PendingWaiter<T>> {
    pending
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .remove(rpc_id)
}

/// 【内置内核】【宿主桥接】各回合共享回执表，但只订阅本回合的取消信号。
#[derive(Clone)]
pub struct AdapterHost {
    event_tx: mpsc::UnboundedSender<AcpEvent>,
    permissions: Pending<Option<String>>,
    elicitations: Pending<ElicitationAnswer>,
    cancel: Option<watch::Receiver<bool>>,
}

impl AdapterHost {
    /// 【内置内核】【创建宿主】用 event_tx 发布请求和撤销事件，返回未绑定回合的宿主。
    pub fn new(event_tx: mpsc::UnboundedSender<AcpEvent>) -> Self {
        Self {
            event_tx,
            permissions: Default::default(),
            elicitations: Default::default(),
            cancel: None,
        }
    }

    /// 【目标管理】【绑定回合】返回仅受 cancel 控制的交互宿主，不改变其他回合的等待条件。
    pub(super) fn for_turn(&self, cancel: watch::Receiver<bool>) -> Self {
        Self {
            cancel: Some(cancel),
            ..self.clone()
        }
    }

    /// 【内置内核】【等待交互】在 pending 登记 event 对应的请求，返回用户答复；撤销或断开时返回空。
    async fn request<T>(&self, pending: &Pending<T>, mut event: AcpEvent) -> Option<T> {
        // 1. 【内置内核】【分配编号】模型可能在不同会话或回合复用工具编号，回执不能沿用该编号
        let (session_id, rpc_id) = match &mut event {
            AcpEvent::PermissionRequested(r) => (&r.session_id, &mut r.rpc_id),
            AcpEvent::ElicitationRequested(r) => (&r.session_id, &mut r.rpc_id),
            _ => unreachable!(),
        };
        *rpc_id = Value::String(format!("req_{:032x}", rand::random::<u128>()));
        let (tx, rx) = oneshot::channel();
        let _registration = Registration {
            pending,
            rpc_id: rpc_id.clone(),
            events: &self.event_tx,
        };
        {
            let mut map = pending
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if self.cancel.as_ref().is_some_and(|c| *c.borrow()) {
                return None;
            }
            map.insert(
                rpc_id.clone(),
                PendingWaiter {
                    session_id: session_id.clone(),
                    tx,
                },
            );
            self.event_tx.send(event).ok()?;
        }
        // 2. 【目标管理】【中断等待】取消优先于同一时刻抵达的回执，不代答、不记忆权限
        let Some(mut cancel) = self.cancel.clone() else {
            return rx.await.ok();
        };
        tokio::select! {
            biased;
            _ = cancel.wait_for(|v| *v) => None,
            answer = rx => answer.ok(),
        }
    }

    /// 【内置内核】【权限回执】只向 rpc_id 对应的等待者发送选项 option_id。
    pub fn resolve_permission(&self, rpc_id: &Value, option_id: Option<String>) {
        if let Some(w) = take(&self.permissions, rpc_id) {
            let _ = w.tx.send(option_id);
        }
    }

    /// 【内置内核】【表单回执】向 rpc_id 对应的等待者发送操作 action 和表单值 content。
    pub fn resolve_elicitation(&self, rpc_id: &Value, action: String, content: Option<Value>) {
        if let Some(w) = take(&self.elicitations, rpc_id) {
            let _ = w.tx.send(ElicitationAnswer { action, content });
        }
    }

    /// 【内置内核】【会话中断】只撤销 session_id 下的权限与提问请求，不同于暂停单一目标。
    pub fn cancel_session_waiters(&self, session_id: &str) {
        self.withdraw(&self.permissions, session_id);
        self.withdraw(&self.elicitations, session_id);
    }

    /// 【内置内核】【撤销卡片】从 pending 移除指定 session_id 的请求并通知订阅端，不发送许可。
    fn withdraw<T>(&self, pending: &Pending<T>, session_id: &str) {
        let mut map = pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        map.retain(|rpc_id, waiter| {
            if waiter.session_id != session_id {
                return true;
            }
            let _ = self.event_tx.send(AcpEvent::PermissionResolved {
                session_id: session_id.to_owned(),
                rpc_id: rpc_id.clone(),
            });
            false
        });
    }
}

impl InteractiveHost for AdapterHost {
    /// 【内置内核】【权限审批】发送 req 并返回用户选择，未获许可时返回空。
    fn request_permission<'a>(&'a self, req: PermissionRequest) -> BoxFuture<'a, Option<String>> {
        Box::pin(async move {
            self.request(&self.permissions, AcpEvent::PermissionRequested(req))
                .await
                .flatten()
        })
    }

    /// 【内置内核】【表单提问】发送 req 并返回用户答复，撤销时返回空。
    fn request_elicitation<'a>(
        &'a self,
        req: ElicitationRequest,
    ) -> BoxFuture<'a, Option<ElicitationAnswer>> {
        Box::pin(self.request(&self.elicitations, AcpEvent::ElicitationRequested(req)))
    }

    /// 【内置内核】【任务清单】向 session_id 对应的订阅端发送 items。
    fn update_plan(&self, session_id: &str, items: Vec<PlanItem>) {
        let _ = self.event_tx.send(AcpEvent::Update {
            session_id: session_id.to_string(),
            update: SessionUpdate::Plan(items),
        });
    }
}
