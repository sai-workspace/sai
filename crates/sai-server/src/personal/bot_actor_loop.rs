//! 【Personal Agent】【BotActor 非阻塞事件循环】处理入站消息防抖合批、运行中 `steer` 插话、
//! 自然语言审批直通、Worker 完工 Commit-Before-LLM 持久化交付以及状态快照查询。

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, Utc};
use tokio::sync::{Mutex as AsyncMutex, broadcast, mpsc, oneshot};

use sai_core::acp::{AcpEvent, PermissionRequest, SessionUpdate};
use sai_core::kernel::agent::hooks::ExecutionMode;
use sai_core::kernel::agent::loop_runner::LoopRuntime;
use sai_core::kernel::agent::BuiltinSession;
use sai_core::kernel::ai::ThinkingLevel;
use sai_core::kernel::personal::{BotProfile, format_worker_event_wakeup};
use sai_core::kernel::tools::background::BackgroundTaskCompleted;
use sai_core::worker::runtime::WorkerRuntimeEvent;

use crate::hub::SessionHub;
use crate::protocol::stream::ClientSessionCommand;

use super::bot_actor::{BotInboundMessage, BotOutboundEvent, BotRuntimeStatus};
use super::bot_elicitation::PendingBotElicitationStore;
use super::bot_mailbox::{
    CircuitBreakerState, DeliveryLedger, DeliveryRecord, DeliveryState, IdempotencyRing,
    parse_natural_approval_reply,
};
use super::bot_worker_approval::{
    PendingWorkerApproval, register_worker_permission_request, resolve_worker_permission,
};
use super::worker_bridge::UnifiedWorkerBridge;

/// 最近一次交互的外部渠道回传锚点（确保异步 Worker 完工后把结果推回用户所在通道）。
#[derive(Debug, Clone, Default)]
pub(super) struct ReplyRoute {
    pub channel: String,
    pub recipient: String,
    pub context_token: Option<String>,
    /// 仅当前微信用户发起的回合可外发，跨会话插话会撤销本轮发送资格
    pub files_enabled: bool,
}

/// 发往 `BotActor` 主循环的内部控制命令。
pub(super) enum ActorCmd {
    Inbound(BotInboundMessage),
    WorkerEvent(WorkerRuntimeEvent),
    /// 外部 ACP（如 agy/codex/claude）或已纳管会话在轮次未结束时通过 `sai bot report` 发来的实时汇报
    WorkerMidTurnReport {
        worker_id: String,
        worker_name: String,
        kind: String,
        message: String,
        changed_files: Vec<String>,
        artifact_path: Option<String>,
        recent_user_messages: Vec<String>,
    },
    HubCmd(ClientSessionCommand),
    CheckedApproval(super::bot_worker_approval::CheckedApproval),
    AnswerApproval {
        worker_id: String,
        allow: bool,
        option_id: Option<String>,
    },
    SetPaused(bool),
    QueryStatus(oneshot::Sender<BotRuntimeStatus>),
    Shutdown,
}

/// `BotActor` 主循环独占状态（单任务所有权，零跨线程锁竞争）。
pub(super) struct BotActorLoopState {
    pub reviews: super::bot_reviews::BotReviews,
    pub profile: BotProfile,
    pub session_id: String,
    pub session: Arc<AsyncMutex<BuiltinSession>>,
    pub runtime: LoopRuntime,
    pub hub: Arc<SessionHub>,
    pub worker_bridge: UnifiedWorkerBridge,
    pub outbound_tx: broadcast::Sender<BotOutboundEvent>,
    pub route_slot: Arc<Mutex<ReplyRoute>>,
    pub dedup: IdempotencyRing,
    pub ledger: DeliveryLedger,
    pub breaker: CircuitBreakerState,
    pub pending_approvals: HashMap<String, PendingWorkerApproval>,
    pub pending_elicitations: PendingBotElicitationStore,
    pub paused: bool,
    pub started_at: DateTime<Utc>,
    pub turns: super::bot_turn::BotTurns,
    pub debounce_ms: u64,
}

/// 驱动单个常驻 `BotActor` 的非阻塞主循环。
pub(super) async fn run_actor_loop(
    mut st: BotActorLoopState,
    mut cmd_rx: mpsc::UnboundedReceiver<ActorCmd>,
    bg_rx: &mut mpsc::UnboundedReceiver<BackgroundTaskCompleted>,
) {
    // 1. 启动时补发上次未消费的持久化 Pending Worker 交付记录
    st.drain_pending_deliveries().await;

    let mut staged_inbound: Option<BotInboundMessage> = None;
    let mut flush_deadline: Option<tokio::time::Instant> = None;

    loop {
        let sleep_fut = async {
            match flush_deadline {
                Some(dl) => tokio::time::sleep_until(dl).await,
                None => std::future::pending::<()>().await,
            }
        };
        tokio::select! {
            result = st.turns.finished() => {
                st.resume_after_turn(result).await;
            }
            _ = sleep_fut => {
                flush_deadline = None;
                if let Some(msg) = staged_inbound.take() {
                    st.dispatch_user_message(msg).await;
                }
            }
            Some((task, text)) = st.reviews.completed.recv() => {
                // 【个人助手】【审批回传】其他外部用户接手后，不向该渠道发送前一项操作结果
                let local = st.route_slot.lock().is_ok_and(|r| matches!(r.channel.as_str(), "" | "attach" | "winc" | "tui"));
                if local || st.session.lock().await.bot_guard.as_ref().is_some_and(|g| !task.is_empty() && g.task_key == task) {
                    st.dispatch_raw_prompt(text).await;
                }
            }
            Some(done) = bg_rx.recv() => {
                st.dispatch_raw_prompt(done.format_wakeup_prompt()).await;
            }
            maybe_cmd = cmd_rx.recv() => {
                let Some(cmd) = maybe_cmd else { break; };
                match cmd {
                    ActorCmd::Inbound(msg) => {
                        if !st.handle_inbound_fast_path(&msg) {
                            continue;
                        }
                        if st.debounce_ms == 0 || msg.channel != "wechat" {
                            if let Some(prev) = staged_inbound.take() {
                                flush_deadline = None;
                                st.dispatch_user_message(prev).await;
                            }
                            st.dispatch_user_message(msg).await;
                        } else {
                            match &mut staged_inbound {
                                Some(prev)
                                    if prev.channel == msg.channel
                                        && prev.sender_id == msg.sender_id =>
                                {
                                    prev.text.push('\n');
                                    prev.text.push_str(msg.text.trim());
                                    if msg.context_token.is_some() {
                                        prev.context_token = msg.context_token;
                                    }
                                }
                                Some(_) => {
                                    let prev = staged_inbound.replace(msg).unwrap();
                                    st.dispatch_user_message(prev).await;
                                }
                                None => {
                                    staged_inbound = Some(msg);
                                }
                            }
                            flush_deadline = Some(
                                tokio::time::Instant::now()
                                    + Duration::from_millis(st.debounce_ms),
                            );
                        }
                    }
                    ActorCmd::HubCmd(hub_cmd) => {
                        st.handle_hub_command(hub_cmd).await;
                    }
                    ActorCmd::WorkerEvent(ev) => {
                        st.handle_worker_event(ev).await;
                    }
                    ActorCmd::WorkerMidTurnReport {
                        worker_id,
                        worker_name,
                        kind,
                        message,
                        changed_files,
                        artifact_path,
                        recent_user_messages,
                    } => {
                        st.handle_worker_mid_turn_report(
                            worker_id,
                            worker_name,
                            kind,
                            message,
                            changed_files,
                            artifact_path,
                            recent_user_messages,
                        )
                        .await;
                    }
                    ActorCmd::CheckedApproval(answer) => {
                        let valid = answer.matches(&st.pending_approvals);
                        if valid {
                            st.resolve_worker_approval(&answer.worker, answer.option.is_some(), answer.option);
                        }
                        let _ = answer.result.send(valid);
                    }
                    ActorCmd::AnswerApproval { worker_id, allow, option_id } => {
                        st.resolve_worker_approval(&worker_id, allow, option_id);
                    }
                    ActorCmd::SetPaused(p) => {
                        st.paused = p;
                    }
                    ActorCmd::QueryStatus(reply) => {
                        let entries = st.session.lock().await.tree.entries.len();
                        let active_workers = st
                            .worker_bridge
                            .list_worker_summaries(Some(&st.session_id))
                            .iter()
                            .filter(|w| w.status == "running" || w.status == "waiting_permission")
                            .count();
                        let _ = reply.send(BotRuntimeStatus {
                            bot_id: st.profile.config.id.clone(),
                            name: st.profile.config.name.clone(),
                            session_id: st.session_id.clone(),
                            role_mode: st.profile.config.role_mode,
                            online: true,
                            paused: st.paused,
                            auto_start: st.profile.config.auto_start,
                            auto_connect_im: st.profile.config.auto_connect_im,
                            active_workers,
                            pending_approvals: st.pending_approvals.len()
                                + st.pending_elicitations.len() + st.reviews.count(),
                            session_entries: entries,
                            started_at: st.started_at,
                        });
                    }
                    ActorCmd::Shutdown => {
                        st.turns.stop();
                        st.pending_elicitations
                            .cancel_all_in_hub(&st.hub, &st.session_id);
                        st.hub.unregister_bot_session(&st.session_id);
                        let tasks = st.runtime.background_tasks.clone();
                        let sid = st.session_id.clone();
                        tokio::spawn(async move {
                            let _ = tasks.stop_task(&sid, "all").await;
                        });
                        break;
                    }
                }
            }
        }
    }
}

impl BotActorLoopState {
    fn handle_inbound_fast_path(&mut self, msg: &BotInboundMessage) -> bool {
        if !self.dedup.check_and_insert(msg.dedup_key.as_deref()) {
            return false;
        }
        if self.paused && !msg.is_local_owner {
            let _ = self.outbound_tx.send(BotOutboundEvent::InstantAck {
                bot_id: self.profile.config.id.clone(),
                channel: msg.channel.clone(),
                recipient: msg.sender_id.clone(),
                context_token: msg.context_token.clone(),
                text: format!(
                    "Bot「{}」当前已暂停，请恢复后再派活。",
                    self.profile.config.name
                ),
            });
            return false;
        }
        if !self
            .profile
            .config
            .allows_requester(&msg.sender_id, msg.is_local_owner)
        {
            let _ = self.outbound_tx.send(BotOutboundEvent::Reply {
                bot_id: self.profile.config.id.clone(),
                channel: msg.channel.clone(),
                recipient: msg.sender_id.clone(),
                context_token: msg.context_token.clone(),
                text: format!(
                    "你当前不在 Bot「{}」的允许调用名单（who_can_ask）中，请联系所有者授权。",
                    self.profile.config.name
                ),
            });
            return false;
        }

        // 单条 Worker 权限卡挂起时，自然语言同意/拒绝直接零延迟放行/拦截
        if msg.is_local_owner && self.pending_approvals.len() == 1 && self.reviews.count() == 0
            && let Some(allow) = parse_natural_approval_reply(&msg.text)
            && let Some(wid) = self.pending_approvals.keys().next().cloned()
        {
            self.update_reply_route(&msg.channel, &msg.sender_id, msg.context_token.clone());
            self.resolve_worker_approval(&wid, allow, None);
            return false;
        }

        // 单条微信 ask_user 提问挂起时，直接将自然语言回复映射回表单答案
        if msg.channel == "wechat"
            && self
                .route_slot
                .lock()
                .is_ok_and(|route| route.channel == msg.channel && route.recipient == msg.sender_id)
            && self.pending_elicitations.len() == 1
            && let Some((req_id, _)) = self.pending_elicitations.try_resolve_natural_reply(&msg.text)
        {
            self.update_reply_route(&msg.channel, &msg.sender_id, msg.context_token.clone());
            self.hub
                .mark_desktop_decision_resolved(&self.session_id, &req_id, true);
            return false;
        }
        true
    }

    async fn handle_hub_command(&mut self, cmd: ClientSessionCommand) {
        match cmd {
            ClientSessionCommand::Prompt { text, images, .. } => {
                let msg = BotInboundMessage {
                    channel: "attach".into(),
                    sender_id: "local-owner".into(),
                    context_token: None,
                    text,
                    dedup_key: None,
                    is_local_owner: true,
                };
                if self.handle_inbound_fast_path(&msg) {
                    self.dispatch_user_message_with_images(msg, images).await;
                }
            }
            ClientSessionCommand::Cancel => {
                self.turns.stop();
                self.pending_elicitations
                    .cancel_all_in_hub(&self.hub, &self.session_id);
            }
            ClientSessionCommand::AnswerPermission {
                request_id,
                option_id,
            } => {
                let allow = option_id.is_some();
                self.resolve_worker_approval(&request_id, allow, option_id);
            }
            ClientSessionCommand::AnswerElicitation {
                request_id,
                action,
                content,
            } => {
                if self.reviews.answer(&request_id, &action, content.as_ref()) {
                    return;
                }
                self.pending_elicitations.resolve_in_hub(
                    &self.hub,
                    &self.session_id,
                    &request_id,
                    action,
                    content,
                );
            }
            ClientSessionCommand::SetConfigOption { config_id, value } => {
                let mut changed = false;
                let (opts, mode_str, model_label) = {
                    let mut guard = self.session.lock().await;
                    match config_id.as_str() {
                        "thought_level" | "reasoning_effort" | "thinking" => {
                            if let Some(level) = ThinkingLevel::parse(&value) {
                                guard.thinking = guard.model.clamp_thinking(level);
                                changed = true;
                            }
                        }
                        "model" => {
                            let found = self
                                .runtime
                                .config
                                .with_registry(|reg| reg.find_or_derive(&value));
                            if let Some(m) = found {
                                guard.thinking = m.clamp_thinking(guard.thinking);
                                guard.model = m;
                                changed = true;
                            }
                        }
                        "mode" => {
                            if let Some(m) = ExecutionMode::parse(&value) {
                                guard.mode = m;
                                changed = true;
                            }
                        }
                        _ => {}
                    }
                    let mode_s = guard.mode.as_str().to_owned();
                    let opts = self.runtime.config.with_registry(|reg| {
                        reg.build_config_options(&guard.model, guard.thinking, &mode_s)
                    });
                    (opts, mode_s, guard.model.name.clone())
                };
                if changed {
                    self.hub
                        .ingest_bot_event(&self.session_id, &AcpEvent::ConfigUpdated(opts));
                    self.hub.ingest_bot_event(
                        &self.session_id,
                        &AcpEvent::Update {
                            session_id: self.session_id.clone(),
                            update: SessionUpdate::CurrentMode(mode_str.clone()),
                        },
                    );
                    self.hub.hydrate_bot_session_state(
                        &self.session_id,
                        &[],
                        Vec::new(),
                        Some(mode_str),
                        Some(model_label),
                        0,
                        0,
                    );
                }
            }
            ClientSessionCommand::SetMode { mode_id } => {
                if let Some(m) = ExecutionMode::parse(&mode_id) {
                    let (opts, mode_s) = {
                        let mut guard = self.session.lock().await;
                        guard.mode = m;
                        let ms = guard.mode.as_str().to_owned();
                        let opts = self.runtime.config.with_registry(|reg| {
                            reg.build_config_options(&guard.model, guard.thinking, &ms)
                        });
                        (opts, ms)
                    };
                    self.hub
                        .ingest_bot_event(&self.session_id, &AcpEvent::ConfigUpdated(opts));
                    self.hub.ingest_bot_event(
                        &self.session_id,
                        &AcpEvent::Update {
                            session_id: self.session_id.clone(),
                            update: SessionUpdate::CurrentMode(mode_s),
                        },
                    );
                }
            }
            _ => {}
        }
    }

    async fn handle_worker_event(&mut self, ev: WorkerRuntimeEvent) {
        match ev {
            WorkerRuntimeEvent::PermissionRequested { worker_id, request } => {
                self.handle_worker_permission_request(worker_id, *request);
            }
            WorkerRuntimeEvent::TurnFinished {
                worker_id,
                name,
                status,
                summary,
                error,
                changed_files,
                diff_stat,
                artifact_path,
                recent_user_messages,
                ..
            } => {
                self.pending_approvals.remove(&worker_id);
                let succeeded = error.is_none() && status != "error" && status != "disconnected";
                let tripped = self.breaker.record_outcome(succeeded);
                let kind = if error.is_some() || status == "error" {
                    "error"
                } else if status == "interrupted" {
                    "interrupted"
                } else {
                    "completed"
                };
                let mut body = if let Some(err) = error {
                    if summary.trim().is_empty() {
                        format!("执行失败: {err}")
                    } else {
                        format!("执行失败: {err}\n{summary}")
                    }
                } else {
                    summary
                };
                if tripped {
                    body.push_str(
                        "\n[熔断提示] Worker 已连续失败 3 次，请停止自动重试并请示用户决策。",
                    );
                }

                let rec = DeliveryRecord {
                    id: format!(
                        "dlv-{}-{}",
                        worker_id,
                        Utc::now().timestamp_nanos_opt().unwrap_or(0)
                    ),
                    worker_id,
                    worker_name: name,
                    kind: kind.to_owned(),
                    summary: body,
                    changed_files,
                    diff_stat,
                    artifact_path,
                    recent_user_messages,
                    state: DeliveryState::Pending,
                    created_at: Utc::now(),
                    updated_at: Utc::now(),
                };
                let _ = self.ledger.enqueue(rec);
                self.drain_pending_deliveries().await;
            }
            WorkerRuntimeEvent::SnapshotsChanged(_) => {}
        }
    }

    /// 【Personal Agent】【轮次中实时汇报交付】接收外部 ACP/纳管 Worker 经 `sai bot report` 发来的
    /// 中途进展、提问或阻塞事件：通过 Commit-Before-LLM 持久入账并实时唤醒/插话父 Bot，不触发失败熔断。
    #[allow(clippy::too_many_arguments)]
    async fn handle_worker_mid_turn_report(
        &mut self,
        worker_id: String,
        worker_name: String,
        kind: String,
        message: String,
        changed_files: Vec<String>,
        artifact_path: Option<String>,
        recent_user_messages: Vec<String>,
    ) {
        let norm_kind = match kind.trim().to_ascii_lowercase().as_str() {
            "question" | "blocker" | "done" | "error" | "progress" => {
                kind.trim().to_ascii_lowercase()
            }
            _ => "progress".to_owned(),
        };
        let rec = DeliveryRecord {
            id: format!(
                "rpt-{}-{}",
                worker_id,
                Utc::now().timestamp_nanos_opt().unwrap_or(0)
            ),
            worker_id: worker_id.clone(),
            worker_name: worker_name.clone(),
            kind: norm_kind.clone(),
            summary: message.clone(),
            changed_files,
            diff_stat: None,
            artifact_path,
            recent_user_messages,
            state: DeliveryState::Pending,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        };
        let _ = self.ledger.enqueue(rec);

        // 若 Bot 当前处于暂停态但收到阻塞/提问升级，仍直接转发给用户避免遗漏决策
        if self.paused && matches!(norm_kind.as_str(), "blocker" | "question") {
            let route = self
                .route_slot
                .lock()
                .map(|g| g.clone())
                .unwrap_or_default();
            let _ = self.outbound_tx.send(BotOutboundEvent::Reply {
                bot_id: self.profile.config.id.clone(),
                channel: route.channel,
                recipient: route.recipient,
                context_token: route.context_token,
                text: format!(
                    "[Bot:{} · Worker {}] {} ({})：{message}",
                    self.profile.config.id, norm_kind, worker_name, worker_id
                ),
            });
            return;
        }
        self.drain_pending_deliveries().await;
    }

    fn handle_worker_permission_request(&mut self, worker_id: String, req: PermissionRequest) {
        register_worker_permission_request(
            &self.profile.config.id,
            &mut self.pending_approvals,
            &self.worker_bridge,
            &self.route_slot,
            &self.outbound_tx,
            worker_id,
            req,
        );
    }

    fn resolve_worker_approval(
        &mut self,
        worker_id: &str,
        allow: bool,
        explicit_option: Option<String>,
    ) {
        resolve_worker_permission(
            &self.profile.config.id,
            &mut self.pending_approvals,
            &self.worker_bridge,
            &self.route_slot,
            &self.outbound_tx,
            worker_id,
            allow,
            explicit_option,
        );
    }

    /// Commit-Before-LLM：先推进交付账本为 `Committed`，再以非零 `prompt_id` 唤醒主会话生成汇总。
    async fn drain_pending_deliveries(&mut self) {
        let pending = self.ledger.pending_records();
        for rec in pending {
            let wakeup = format_worker_event_wakeup(
                &rec.worker_id,
                &rec.worker_name,
                &rec.kind,
                &rec.summary,
                &rec.changed_files,
                rec.diff_stat.as_deref(),
                rec.artifact_path.as_deref(),
                &rec.recent_user_messages,
            );
            let _ = self.ledger.mark_state(&rec.id, DeliveryState::Committed);
            self.dispatch_raw_prompt(wakeup).await;
            let _ = self.ledger.mark_state(&rec.id, DeliveryState::Delivered);
        }
    }
}
