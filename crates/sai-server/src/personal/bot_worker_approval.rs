//! 【子会话】【审批同步】同一项实时授权在主会话、Worker、微信和收件箱之间共享。

use super::bot_actor::BotOutboundEvent;
use super::bot_actor_loop::BotActorLoopState;
use super::bot_elicitation::{CONFIRM_TOOL, approval_message, review_form};
use crate::hub::bot_hooks::BOT_REVIEW_PREFIX;
use chrono::Utc;
use sai_core::acp::{AcpEvent, PermissionRequest};
use sai_core::kernel::personal::{
    InboxResolutionKind, NeedsYouItem, NeedsYouKind, NeedsYouStatus, format_needs_you_card,
    short_inbox_id,
};
use serde_json::Value;
use std::collections::HashMap;

#[derive(Clone)]
pub(super) struct PendingWorkerApproval {
    worker_name: String,
    rpc_id: Value,
    session_id: String,
    call_id: String,
    default_allow_option: Option<String>,
    item_id: String,
}

impl PendingWorkerApproval {
    /// 【子会话】【核对请求】传入实时请求 req，返回原后端、调用与审批编号是否均匹配
    fn current(&self, req: &PermissionRequest) -> bool {
        self.rpc_id == req.rpc_id
            && self.session_id == req.session_id
            && self.call_id == req.tool_call_id
    }
}

impl BotActorLoopState {
    /// 【子会话】【待办索引】按编号整理当前卡片，供所有者查询审批进度
    pub(super) fn worker_review_ids(&self) -> Vec<String> {
        let mut ids: Vec<_> = self
            .pending_approvals
            .values()
            .map(|p| p.item_id.clone())
            .collect();
        ids.sort();
        ids
    }

    /// 【子会话】【微信通知】将 worker 的名称 name 和消息 text 交由微信桥核验主人后投递
    fn notify_worker_review(&self, worker: &str, name: &str, text: String) {
        let cfg = &self.profile.config;
        let prefs = &cfg.preferences;
        if !cfg.enabled
            || !prefs.wechat_enabled
            || prefs.notifications.muted
            || !prefs.notifications.decisions
        {
            return;
        }
        // 1. 最近的聊天对象可能是访客，只允许使用当前扫码主人对应的上下文
        let route = self
            .route_slot
            .lock()
            .ok()
            .map(|route| route.clone())
            .filter(|route| route.channel == "wechat")
            .unwrap_or_default();
        let _ = self.outbound_tx.send(BotOutboundEvent::ApprovalCard {
            bot_id: cfg.id.clone(),
            worker_id: worker.into(),
            worker_name: name.into(),
            channel: "worker_owner".into(),
            recipient: route.recipient,
            context_token: route.context_token,
            text,
        });
    }

    /// 【子会话】【登记审批】为 worker 的请求 req 建立唯一待办，返回是否已同步
    pub(super) fn register_worker_review(
        &mut self,
        worker: String,
        req: PermissionRequest,
    ) -> bool {
        // 【子会话】【重复事件】后端消费裁决前，旧快照可能仍有相同请求
        if self
            .completed_worker_reviews
            .get(&worker)
            .is_some_and(|p| p.current(&req))
        {
            return true;
        }
        if self
            .pending_approvals
            .get(&worker)
            .is_some_and(|p| p.current(&req))
        {
            return true;
        }
        let Some(summary) = self
            .worker_bridge
            .list_worker_summaries(Some(&self.session_id))
            .into_iter()
            .find(|w| w.worker_id == worker && w.session_id.as_ref() == Some(&req.session_id))
        else {
            return false;
        };
        self.close_worker_review(&worker);
        // 1. 收件箱只保存供确认的操作说明，原调用继续挂在 Worker 内，不创建第二条执行任务
        let name = summary.name;
        let title = format!("子会话 · {name} ({worker})");
        let message = approval_message(&req.title, req.raw_input);
        let detail = self
            .worker_redactor
            .redact_output(&format!("{title}\n工作目录：{}\n{message}", summary.cwd));
        let now = Utc::now();
        let result = self.worker_inbox.enqueue(NeedsYouItem {
            id: String::new(),
            bot_id: self.profile.config.id.clone(),
            bot_name: self.profile.config.name.clone(),
            session_id: Some(self.session_id.clone()),
            routine_id: None,
            title,
            detail,
            payload: NeedsYouKind::Approval {
                tool_name: "worker_permission".into(),
                target_summary: name.clone(),
                irreversible: None,
            },
            status: NeedsYouStatus::Pending,
            created_at: now,
            expires_at: Some(now + chrono::Duration::hours(1)),
            resolution: None,
        });
        let Ok(item) = result else {
            let _ = self.runtime.event_tx.send(AcpEvent::Error(format!(
                "【子会话】【登记审批】{worker} 无法写入收件箱，将重试"
            )));
            return false;
        };
        // 2. 仅按选项类型选择单次允许，拒绝默认值和永久授权均不能当作批准
        let default_allow_option = req
            .options
            .iter()
            .find(|o| o.kind == "allow_once")
            .map(|o| o.option_id.clone());
        self.pending_approvals.insert(
            worker.clone(),
            PendingWorkerApproval {
                worker_name: name.clone(),
                rpc_id: req.rpc_id,
                session_id: req.session_id,
                call_id: req.tool_call_id,
                item_id: item.id.clone(),
                default_allow_option,
            },
        );
        let form = review_form(
            format!("bot_review_{}", item.id),
            self.session_id.clone(),
            item.detail.clone(),
        );
        self.hub
            .ingest_bot_event(&self.session_id, &AcpEvent::ElicitationRequested(form));
        self.notify_worker_review(&worker, &name, format_needs_you_card(&item));
        true
    }

    /// 【子会话】【主会话裁决】按 request 和表单 action、content 提交决定，返回是否属于子会话
    pub(super) fn answer_worker_form(
        &mut self,
        request: &str,
        action: &str,
        content: Option<&Value>,
    ) -> bool {
        let Some(id) = request.strip_prefix(BOT_REVIEW_PREFIX) else {
            return false;
        };
        let Some(worker) = self
            .pending_approvals
            .iter()
            .find(|(_, p)| p.item_id == id)
            .map(|(w, _)| w.clone())
        else {
            return false;
        };
        let allow = action == "accept" && content.is_some_and(|v| v[CONFIRM_TOOL] == true);
        self.resolve_worker_approval(&worker, allow, None);
        true
    }

    /// 【子会话】【精准裁决】核对 answer 中的 Worker 和原始请求，返回本次是否胜出
    pub(super) fn answer_checked_worker(&mut self, answer: &CheckedApproval) -> bool {
        if !answer.matches(&self.pending_approvals) {
            self.sync_worker_reviews();
        }
        if !answer.matches(&self.pending_approvals) {
            return false;
        }
        let approved = answer.option.is_some()
            && answer.option == self.pending_approvals[&answer.worker].default_allow_option;
        self.resolve_worker_approval(&answer.worker, approved, answer.option.clone())
    }

    /// 【子会话】【统一裁决】按 worker 与 allow、option 原子落盘，返回是否首次提交并投递
    pub(super) fn resolve_worker_approval(
        &mut self,
        worker: &str,
        allow: bool,
        option: Option<String>,
    ) -> bool {
        let Some(p) = self.pending_approvals.get(worker).cloned() else {
            return false;
        };
        if allow && option.is_some() && option != p.default_allow_option {
            return false;
        }
        let allow = allow && p.default_allow_option.is_some();
        let kind = if allow {
            InboxResolutionKind::ApproveOnce
        } else {
            InboxResolutionKind::Deny { reason: None }
        };
        let Ok(item) = self.worker_inbox.resolve(&p.item_id, kind, "bot-worker") else {
            self.sync_worker_reviews();
            return false;
        };
        self.finish_worker_review(worker, item)
    }

    /// 【子会话】【对账】从实时快照补齐缺失卡片，按落盘结果唤醒原调用，返回是否全部同步
    pub(super) fn sync_worker_reviews(&mut self) -> bool {
        let mut ok = true;
        let mut live = HashMap::new();
        for snap in self.worker_bridge.detail_snapshots(Some(&self.session_id)) {
            if let Some(req) = snap.pending_permission {
                live.insert(snap.summary.worker_id, req);
            }
        }
        self.completed_worker_reviews
            .retain(|id, p| live.get(id).is_some_and(|r| p.current(r)));
        for worker in self.pending_approvals.keys().cloned().collect::<Vec<_>>() {
            let p = &self.pending_approvals[&worker];
            if !live.get(&worker).is_some_and(|r| p.current(r)) {
                self.close_worker_review(&worker);
                continue;
            }
            live.remove(&worker);
            if let Ok(Some(item)) = self.worker_inbox.get(&p.item_id) {
                if item.status != NeedsYouStatus::Pending {
                    self.finish_worker_review(&worker, item);
                } else if item.expires_at.is_some_and(|t| t <= Utc::now()) {
                    let _ = self.worker_inbox.list_pending_now(Some(&item.bot_id));
                }
            }
        }
        for (worker, req) in live {
            ok &= self.register_worker_review(worker, req);
        }
        ok
    }

    /// 【子会话】【关闭卡片】移除 worker 对应的主会话审批和失效待办
    pub(super) fn close_worker_review(&mut self, worker: &str) {
        if let Some(p) = self.pending_approvals.remove(worker) {
            let dismissed = self.worker_inbox.resolve(
                &p.item_id,
                InboxResolutionKind::Dismiss,
                "worker-closed",
            );
            if dismissed.is_ok() {
                self.notify_worker_review(
                    worker,
                    &p.worker_name,
                    format!(
                        "{} #{} 请求已结束",
                        p.worker_name,
                        short_inbox_id(&p.item_id)
                    ),
                );
            }
            self.hub.mark_desktop_decision_resolved(
                &self.session_id,
                &format!("{BOT_REVIEW_PREFIX}{}", p.item_id),
                true,
            );
        }
    }

    /// 【子会话】【停止清理】关闭当前 Bot 所属的全部实时卡片
    pub(super) fn close_all_worker_reviews(&mut self) {
        for worker in self.pending_approvals.keys().cloned().collect::<Vec<_>>() {
            self.close_worker_review(&worker);
        }
    }

    /// 【子会话】【恢复调用】使用 worker 和已裁决的 item 答复原始 RPC，返回是否成功投递
    fn finish_worker_review(&mut self, worker: &str, item: NeedsYouItem) -> bool {
        let Some(p) = self.pending_approvals.remove(worker) else {
            return false;
        };
        self.hub.mark_desktop_decision_resolved(
            &self.session_id,
            &format!("{BOT_REVIEW_PREFIX}{}", p.item_id),
            true,
        );
        let approved = item
            .resolution
            .is_some_and(|r| r.kind == InboxResolutionKind::ApproveOnce);
        let choice = if approved {
            p.default_allow_option.clone()
        } else {
            None
        };
        let current = self
            .worker_bridge
            .detail_snapshots(Some(&self.session_id))
            .into_iter()
            .find(|w| w.summary.worker_id == worker)
            .and_then(|w| w.pending_permission)
            .is_some_and(|r| p.current(&r));
        if current {
            self.completed_worker_reviews
                .insert(worker.to_owned(), p.clone());
        }
        let sent = if !current {
            false
        } else if worker.starts_with("wa-") {
            self.worker_bridge
                .answer_adopted(worker, &p.rpc_id, choice.clone())
        } else {
            self.worker_bridge
                .answer_permission(worker.into(), p.rpc_id, choice.clone());
            true
        };
        let status = if !sent {
            "请求已失效"
        } else if choice.is_some() {
            "已批准本次操作"
        } else {
            "已拒绝"
        };
        self.notify_worker_review(
            worker,
            &p.worker_name,
            format!(
                "[{} · {}] #{} {status}",
                self.profile.config.name,
                p.worker_name,
                short_inbox_id(&item.id)
            ),
        );
        sent
    }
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
                worker_name: "review".into(),
                rpc_id: Value::String("current".into()),
                default_allow_option: None,
                item_id: "ny-test".into(),
                session_id: "session-a".into(),
                call_id: "tc-1".into(),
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
