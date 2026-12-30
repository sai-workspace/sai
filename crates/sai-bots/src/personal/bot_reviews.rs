//! 【个人助手】【异步审批】同步展示待审批申请；仅在用户明确批准后安全恢复非计划动作，
//! 启动前已存在的已批准动作不自动执行。

use super::bot_elicitation::{CONFIRM_TOOL, review_form};
use crate::hub::SessionHub;
use crate::hub::bot_hooks::BOT_REVIEW_PREFIX as PREFIX;
use sai_core::acp::AcpEvent;
use sai_core::kernel::agent::loop_runner::LoopRuntime;
use sai_core::kernel::agent::{BuiltinSession, resume_approved_action};
use sai_core::kernel::personal::{
    BotConfig, BotRuntimeScheduler, InboxResolutionKind, NeedsYouStatus,
};
use serde_json::Value;
use std::collections::HashSet;
use std::sync::Arc;
use std::sync::RwLock;
use std::time::Duration;
use tokio::sync::{Mutex as AsyncMutex, mpsc};
use tokio::task::{JoinHandle, JoinSet};

/// 单 Bot 的审批同步与安全恢复句柄。
pub(super) struct BotReviews {
    answers: Option<mpsc::UnboundedSender<(String, bool)>>,
    pub completed: mpsc::UnboundedReceiver<(String, String)>,
    pending: Arc<RwLock<Option<Vec<String>>>>,
    watcher: JoinHandle<()>,
}

impl Drop for BotReviews {
    /// 【个人助手】【注销监听】随所属 Actor 停止监听和已启动的执行任务，保留磁盘待办。
    fn drop(&mut self) {
        self.watcher.abort();
    }
}

impl BotReviews {
    /// 【个人助手】【停止审批】无参数，关闭裁决入口，等待监听器回收执行任务和回执任务。
    pub(super) async fn shutdown(&mut self) {
        self.answers.take();
        let _ = (&mut self.watcher).await;
    }

    /// 【个人助手】【统计审批】无参数，返回当前尚未处理的操作数量。
    pub fn count(&self) -> usize {
        self.pending
            .read()
            .ok()
            .and_then(|v| v.as_ref().map(Vec::len))
            .unwrap_or_default()
    }

    /// 【个人助手】【审批同步】返回本实例已核对的待办编号，首次读取前不推断为空。
    pub fn pending_ids(&self) -> Option<String> {
        self.pending.read().ok()?.as_ref().map(|ids| ids.join(", "))
    }

    /// 【个人助手】【聊天裁决】接收请求编号和表单，仅识别持久化审批，只有明确同意才批准。
    pub fn answer(&self, request: &str, decision: &str, content: Option<&Value>) -> bool {
        let Some(id) = request.strip_prefix(PREFIX) else {
            return false;
        };
        let allow = decision == "accept" && content.is_some_and(|v| v[CONFIRM_TOOL] == true);
        self.answers
            .as_ref()
            .is_some_and(|tx| tx.send((id.to_owned(), allow)).is_ok())
    }

    /// 【个人助手】【订阅审批】传入调度器、Bot 配置、会话及执行环境，返回控制句柄和独立结果流。
    #[allow(clippy::too_many_arguments)]
    pub fn start(
        scheduler: BotRuntimeScheduler,
        config: BotConfig,
        sid: String,
        session: Arc<AsyncMutex<BuiltinSession>>,
        runtime: LoopRuntime,
        hub: Arc<SessionHub>,
    ) -> Self {
        // 1. 启动前已处于已处理状态的审批编号纳入基线，重启不自动执行；读取失败时禁止恢复历史审批
        let (baseline, baseline_ok): (HashSet<String>, bool) =
            match scheduler.inbox.bot_actions(&config.id) {
                Ok(rows) => (
                    rows.into_iter()
                        .filter(|(item, _)| item.status != NeedsYouStatus::Pending)
                        .map(|(item, _)| item.id)
                        .collect(),
                    true,
                ),
                Err(_) => (HashSet::new(), false),
            };

        let (answers, mut rx) = mpsc::unbounded_channel::<(String, bool)>();
        let (tx, completed) = mpsc::unbounded_channel();
        let pending = Arc::new(RwLock::new(None));
        let count = pending.clone();
        let watcher = tokio::spawn(async move {
            let store = &scheduler.inbox;
            let mut shown = HashSet::<String>::new();
            let mut jobs = JoinSet::new();
            let mut receipts = JoinSet::new();
            let mut interval = tokio::time::interval(Duration::from_millis(350));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let mut stamp = None;
            let mut next_expiry = None;
            while !rx.is_closed() {
                // 2. 仅文件发生变化、卡片到期或已有操作结束时重新读取，兼容其他进程提交审批
                tokio::select! {
                    _ = interval.tick() => {
                        let modified = tokio::fs::metadata(store.path()).await.ok().and_then(|m| m.modified().ok());
                        if modified == stamp && next_expiry.is_none_or(|t| chrono::Utc::now() < t) {
                            continue;
                        }
                        stamp = modified;
                    }
                    Some(finished) = jobs.join_next(), if !jobs.is_empty() => {
                        if let Ok(Some(receipt)) = finished {
                            receipts.spawn(receipt);
                        }
                    }
                    Some(_) = receipts.join_next(), if !receipts.is_empty() => continue,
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
                // 3. 【个人助手】【范围过滤】仅允许非计划、非 Worker 审批且工作目录一致的普通审批
                let cwd = std::path::Path::new(&session.lock().await.cwd)
                    .canonicalize()
                    .ok();
                let rows: Vec<_> = rows
                    .into_iter()
                    .filter(|(item, action)| {
                        !item.is_worker_review()
                            && item.routine_id.is_none()
                            && action.routine.is_none()
                    })
                    .filter(|(_, action)| cwd.as_ref() == Some(&action.cwd))
                    // 【个人助手】【禁止启动时执行】基线中的历史已批准动作不自动恢复
                    .filter(|(item, _)| {
                        item.status == NeedsYouStatus::Pending
                            || (baseline_ok && !baseline.contains(&item.id))
                    })
                    .collect();
                // 4. 同步跨端状态，关闭已处理或过期的卡片
                let active: HashSet<_> = rows
                    .iter()
                    .filter(|(i, _)| i.status == NeedsYouStatus::Pending)
                    .map(|(i, _)| i.id.clone())
                    .collect();
                next_expiry = rows.iter().filter_map(|(i, _)| i.expires_at).min();
                for id in shown.difference(&active) {
                    hub.mark_desktop_decision_resolved(&sid, &format!("{PREFIX}{id}"), true);
                }
                if let Ok(mut snapshot) = count.write() {
                    let mut ids: Vec<_> = active.iter().cloned().collect();
                    ids.sort();
                    *snapshot = Some(ids);
                }
                for (item, _) in rows {
                    if rx.is_closed() {
                        break;
                    }
                    let id = item.id;
                    if active.contains(&id) {
                        if !shown.contains(&id) {
                            let req =
                                review_form(format!("bot_review_{id}"), sid.clone(), item.detail);
                            hub.ingest_bot_event(&sid, &AcpEvent::ElicitationRequested(req));
                        }
                        continue;
                    }
                    // 5. 每个 Bot 同时最多恢复一个显式批准的动作，认领后重启也不会重复执行
                    if !jobs.is_empty() {
                        continue;
                    }
                    let (scheduler, config, sid, session, mut runtime, tx) = (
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
                            return None;
                        };
                        let task = action.task.clone();
                        let operation = if action.tool == "worker" {
                            format!("worker {} {}", action.args["action"], action.args["target"])
                        } else if action.tool == "bash" {
                            action.summary()
                        } else {
                            action.tool.clone()
                        };
                        // 6. 【个人助手】【独立回执】每次批准只接收原操作的完成事件，其他命令继续走各自的通道
                        let (tasks, mut done) = runtime.background_tasks.with_receipts();
                        if action.tool == "bash" && action.args["is_daemon"] != true {
                            runtime.background_tasks = tasks;
                        }
                        let result = resume_approved_action(
                            &runtime, &session, &sid, &scheduler, &config, &id, action,
                        ).await;
                        let header = format!(
                            "<runtime-context review=\"{id}\">审批已通过，此编号不再等待确认。仅汇报下列操作的实际结果，勿重复执行或推断其他命令的状态。\n{operation}\n"
                        );
                        let send = move |result: String| {
                            let text = format!("{header}{result}\n</runtime-context>");
                            let _ = tx.send((task, scheduler.secrets.redact_output(&text)));
                        };
                        match result {
                            Err(error) => send(format!("复核未通过，操作未执行。{error}")),
                            Ok(Some(output)) => send(output),
                            Ok(None) => {
                                // 7. 【个人助手】【后台结果】释放审批队列，独立等待该进程的终态
                                return Some(async move {
                                    if let Some(event) = done.recv().await {
                                        send(format!("执行编号 bot_exec_{id}\n{}", event.format_wakeup_prompt()));
                                    }
                                });
                            }
                        }
                        None
                    });
                }
                shown = active;
            }
            // 8. 仅回收本代次任务，已认领的操作不自动重试
            tokio::join!(jobs.shutdown(), receipts.shutdown());
        });
        Self {
            answers: Some(answers),
            completed,
            pending,
            watcher,
        }
    }
}
