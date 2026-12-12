//! 【个人助手】【异步审批】聊天和收件箱消费同一份申请，审批及恢复操作独立于 Bot 的消息循环。

use super::bot_elicitation::{CONFIRM_TOOL, review_form};
use crate::hub::SessionHub;
use sai_core::acp::AcpEvent;
use sai_core::kernel::agent::loop_runner::LoopRuntime;
use sai_core::kernel::agent::{BuiltinSession, resume_approved_action};
use sai_core::kernel::personal::{
    BotConfig, BotRuntimeScheduler, InboxResolutionKind, NeedsYouStatus,
};
use serde_json::Value;
use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use tokio::sync::{Mutex, mpsc};
use tokio::task::{JoinHandle, JoinSet};

use crate::hub::bot_hooks::BOT_REVIEW_PREFIX as PREFIX;

pub(super) struct BotReviews {
    answers: mpsc::UnboundedSender<(String, bool)>,
    pub completed: mpsc::UnboundedReceiver<(String, String)>,
    pending: Arc<AtomicUsize>,
    watcher: JoinHandle<()>,
}

impl Drop for BotReviews {
    /// 【个人助手】【注销监听】随所属 Actor 停止监听和已启动的执行任务，保留磁盘待办。
    fn drop(&mut self) {
        self.watcher.abort();
    }
}

impl BotReviews {
    /// 【个人助手】【统计审批】无参数，返回当前尚未处理的操作数量。
    pub fn count(&self) -> usize {
        self.pending.load(Ordering::Relaxed)
    }

    /// 【个人助手】【聊天裁决】接收请求编号和表单，仅识别持久化审批。只有明确同意才批准。
    pub fn answer(&self, request: &str, decision: &str, content: Option<&Value>) -> bool {
        let Some(id) = request.strip_prefix(PREFIX) else {
            return false;
        };
        let allow = decision == "accept" && content.is_some_and(|v| v[CONFIRM_TOOL] == true);
        let _ = self.answers.send((id.to_owned(), allow));
        true
    }

    /// 【个人助手】【订阅审批】传入调度器、Bot 配置、会话及执行环境，返回控制句柄和独立结果流。
    pub fn start(
        scheduler: BotRuntimeScheduler,
        config: BotConfig,
        sid: String,
        session: Arc<Mutex<BuiltinSession>>,
        runtime: LoopRuntime,
        hub: Arc<SessionHub>,
    ) -> Self {
        let (answers, mut rx) = mpsc::unbounded_channel::<(String, bool)>();
        let (tx, completed) = mpsc::unbounded_channel();
        let pending = Arc::new(AtomicUsize::new(0));
        let count = pending.clone();
        let watcher = tokio::spawn(async move {
            let store = &scheduler.inbox;
            let mut shown = HashSet::<String>::new();
            let mut jobs = JoinSet::new();
            let mut interval = tokio::time::interval(Duration::from_millis(350));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let mut stamp = None;
            let mut next_expiry = None;
            loop {
                // 1. 仅文件发生变化、卡片到期或已有操作结束时重新读取，兼容其他进程提交审批
                tokio::select! {
                    _ = interval.tick() => {
                        let modified = tokio::fs::metadata(store.path()).await.ok().and_then(|m| m.modified().ok());
                        if modified == stamp && next_expiry.is_none_or(|t| chrono::Utc::now() < t) {
                            continue;
                        }
                        stamp = modified;
                    }
                    Some(_) = jobs.join_next(), if !jobs.is_empty() => {}
                    answer = rx.recv() => {
                        let Some((id, allow)) = answer else { break };
                        if !shown.contains(&id) { continue; }
                        let kind = if allow { InboxResolutionKind::ApproveOnce } else { InboxResolutionKind::Deny { reason: None } };
                        let db = store.clone();
                        let _ = tokio::task::spawn_blocking(move || db.resolve(&id, kind, "chat")).await;
                    }
                }
                let db = store.clone();
                let bot = config.id.clone();
                let Ok(Ok(rows)) = tokio::task::spawn_blocking(move || db.bot_actions(&bot)).await
                else {
                    stamp = None;
                    continue;
                };
                // 2. 同步跨端状态，关闭已处理或过期的卡片
                let active: HashSet<_> = rows
                    .iter()
                    .filter(|(i, _)| i.status == NeedsYouStatus::Pending)
                    .map(|(i, _)| i.id.clone())
                    .collect();
                next_expiry = rows.iter().filter_map(|(i, _)| i.expires_at).min();
                for id in shown.difference(&active) {
                    hub.mark_desktop_decision_resolved(&sid, &format!("{PREFIX}{id}"), true);
                }
                count.store(active.len(), Ordering::Relaxed);
                for (item, _) in rows {
                    let id = item.id;
                    if active.contains(&id) {
                        if !shown.contains(&id) {
                            let req =
                                review_form(format!("bot_review_{id}"), sid.clone(), item.detail);
                            hub.ingest_bot_event(&sid, &AcpEvent::ElicitationRequested(req));
                        }
                        continue;
                    }
                    // 3. 每个 Bot 同时最多恢复一个操作，消费后重启也不会重复执行
                    if !jobs.is_empty() {
                        continue;
                    }
                    let (scheduler, config, sid, session, runtime, tx) = (
                        scheduler.clone(),
                        config.clone(),
                        sid.clone(),
                        session.clone(),
                        runtime.clone(),
                        tx.clone(),
                    );
                    jobs.spawn(async move {
                        let db = scheduler.inbox.clone();
                        let bot = config.id.clone();
                        let key = id.clone();
                        let Ok(Ok(Some(action))) =
                            tokio::task::spawn_blocking(move || db.claim_action(&bot, &key)).await
                        else {
                            return;
                        };
                        let task = action.task.clone();
                        let result = resume_approved_action(
                            &runtime, &session, &sid, &scheduler, &config, &id, action,
                        )
                        .await
                        .unwrap_or_else(|e| format!("未执行，{e}"));
                        let _ = tx.send((
                            task,
                            format!(
                                "审批单 {id} 已处理。请根据结果回复，不要重复调用原操作。\n{result}"
                            ),
                        ));
                    });
                }
                shown = active;
            }
        });
        Self {
            answers,
            completed,
            pending,
            watcher,
        }
    }
}
