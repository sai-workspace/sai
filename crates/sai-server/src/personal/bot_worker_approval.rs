//! 【Personal Agent】【Worker 权限审批中继】管理常驻 `BotActor` 挂起的 Worker 权限审批卡片、
//! 出站推送与用户批准/拒绝回传逻辑。

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use serde_json::Value;
use tokio::sync::broadcast;

use sai_core::acp::PermissionRequest;

use super::bot_actor::BotOutboundEvent;
use super::bot_actor_loop::ReplyRoute;
use super::worker_bridge::UnifiedWorkerBridge;

/// 记录等待用户自然语言或按钮批复的 Worker 权限条目。
#[derive(Debug, Clone)]
pub(super) struct PendingWorkerApproval {
    pub worker_id: String,
    pub worker_name: String,
    pub rpc_id: Value,
    pub default_allow_option: Option<String>,
    pub title: String,
}

/// 登记一条挂起中的 Worker 权限请求，并向最近交互渠道发出审批卡片。
pub(super) fn register_worker_permission_request(
    bot_id: &str,
    pending_approvals: &mut HashMap<String, PendingWorkerApproval>,
    worker_bridge: &UnifiedWorkerBridge,
    route_slot: &Arc<Mutex<ReplyRoute>>,
    outbound_tx: &broadcast::Sender<BotOutboundEvent>,
    worker_id: String,
    req: PermissionRequest,
) {
    let worker_name = worker_bridge
        .list_worker_summaries(None)
        .into_iter()
        .find(|w| w.worker_id == worker_id)
        .map(|w| w.name)
        .unwrap_or_else(|| worker_id.clone());
    let default_allow = req.options.first().map(|o| o.option_id.clone());
    let card = format!(
        "[Bot:{bot_id} · Worker审批]\nWorker「{worker_name}」({worker_id}) 请求授权：{}\n直接回复「同意」放行或「拒绝」拦截。",
        req.title
    );
    pending_approvals.insert(
        worker_id.clone(),
        PendingWorkerApproval {
            worker_id: worker_id.clone(),
            worker_name: worker_name.clone(),
            rpc_id: req.rpc_id,
            default_allow_option: default_allow,
            title: req.title,
        },
    );
    let route = route_slot.lock().map(|g| g.clone()).unwrap_or_default();
    let _ = outbound_tx.send(BotOutboundEvent::ApprovalCard {
        bot_id: bot_id.to_owned(),
        worker_id,
        worker_name,
        channel: route.channel,
        recipient: route.recipient,
        context_token: route.context_token,
        text: card,
    });
}

/// 消费并执行指定 Worker 的权限裁决，同时向用户回传处理结果。
#[allow(clippy::too_many_arguments)]
pub(super) fn resolve_worker_permission(
    bot_id: &str,
    pending_approvals: &mut HashMap<String, PendingWorkerApproval>,
    worker_bridge: &UnifiedWorkerBridge,
    route_slot: &Arc<Mutex<ReplyRoute>>,
    outbound_tx: &broadcast::Sender<BotOutboundEvent>,
    worker_id: &str,
    allow: bool,
    explicit_option: Option<String>,
) {
    let target_key = if pending_approvals.contains_key(worker_id) {
        Some(worker_id.to_owned())
    } else if pending_approvals.len() == 1 {
        pending_approvals.keys().next().cloned()
    } else {
        None
    };
    let Some(key) = target_key else {
        return;
    };
    let Some(pending) = pending_approvals.remove(&key) else {
        return;
    };
    let chosen = if allow {
        explicit_option.or(pending.default_allow_option)
    } else {
        None
    };
    worker_bridge.answer_permission(pending.worker_id.clone(), pending.rpc_id, chosen);
    let verdict = if allow {
        "已批准放行"
    } else {
        "已拒绝拦截"
    };
    let route = route_slot.lock().map(|g| g.clone()).unwrap_or_default();
    let _ = outbound_tx.send(BotOutboundEvent::Reply {
        bot_id: bot_id.to_owned(),
        channel: route.channel,
        recipient: route.recipient,
        context_token: route.context_token,
        text: format!(
            "[Bot:{bot_id}] {verdict} Worker「{}」({}) 的请求：{}",
            pending.worker_name, pending.worker_id, pending.title
        ),
    });
}

/// 【网页对话】【任务审批】携带点击时的任务与请求编号，避免把过期答复应用到后续请求。
pub(super) struct CheckedApproval {
    pub worker: String,
    pub request: String,
    pub option: Option<String>,
    pub result: tokio::sync::oneshot::Sender<bool>,
}

impl CheckedApproval {
    /// 【网页对话】【核对审批】接收当前挂起的请求集合，返回任务和审批是否仍然匹配。
    pub(super) fn matches(&self, pending: &HashMap<String, PendingWorkerApproval>) -> bool {
        pending.get(&self.worker).is_some_and(|item| {
            crate::hub::bridge::stable_request_id(&item.rpc_id, "perm") == self.request
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 【网页对话】【审批测试】无参数，确认过期卡片和其他任务的答复不会被应用到唯一挂起项。
    #[test]
    fn checked_approval_matches_both_worker_and_request() {
        let mut pending = HashMap::new();
        pending.insert(
            "w-1".into(),
            PendingWorkerApproval {
                worker_id: "w-1".into(),
                worker_name: "review".into(),
                rpc_id: Value::String("current".into()),
                default_allow_option: None,
                title: "read".into(),
            },
        );
        let (result, _rx) = tokio::sync::oneshot::channel();
        let mut answer = CheckedApproval {
            worker: "w-2".into(),
            request: "rpc_current".into(),
            option: None,
            result,
        };
        assert!(!answer.matches(&pending));
        answer.worker = "w-1".into();
        assert!(answer.matches(&pending));
        answer.request = "rpc_old".into();
        assert!(!answer.matches(&pending));
    }
}
