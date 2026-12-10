//! 【Personal Agent】【BotActor 非阻塞事件循环】处理入站消息防抖合批、运行中 `steer` 插话、
//! 自然语言审批直通、Worker 完工 Commit-Before-LLM 持久化交付以及状态快照查询。

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde_json::Value;
use tokio::sync::{Mutex as AsyncMutex, broadcast, mpsc, oneshot, watch};

use sai_core::acp::{AcpEvent, PermissionRequest, SessionUpdate};
use sai_core::kernel::agent::hooks::ExecutionMode;
use sai_core::kernel::agent::loop_runner::{LoopRuntime, run_agent_turn};
use sai_core::kernel::agent::{ActiveTurnHandle, BuiltinSession, QueuedPromptEntry, TurnQueues};
use sai_core::kernel::ai::{ContentBlock, LlmMessage, ThinkingLevel};
use sai_core::kernel::personal::{
    BotProfile, format_active_workers_ledger, format_worker_event_wakeup,
};
use sai_core::kernel::tools::background::BackgroundTaskCompleted;
use sai_core::worker::runtime::WorkerRuntimeEvent;

use crate::hub::SessionHub;
use crate::protocol::stream::{ClientImagePayload, ClientSessionCommand};

use super::bot_actor::{BotInboundMessage, BotOutboundEvent, BotRuntimeStatus};
use super::bot_mailbox::{
    CircuitBreakerState, DeliveryLedger, DeliveryRecord, DeliveryState, IdempotencyRing,
    parse_natural_approval_reply,
};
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

/// 最近一次交互的外部渠道回传锚点（确保异步 Worker 完工后把结果推回用户所在通道）。
#[derive(Debug, Clone, Default)]
pub(super) struct ReplyRoute {
    pub channel: String,
    pub recipient: String,
    pub context_token: Option<String>,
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
    pub paused: bool,
    pub started_at: DateTime<Utc>,
    pub next_prompt_id: u64,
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
            _ = sleep_fut => {
                flush_deadline = None;
                if let Some(msg) = staged_inbound.take() {
                    st.dispatch_user_message(msg).await;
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
                            pending_approvals: st.pending_approvals.len(),
                            session_entries: entries,
                            started_at: st.started_at,
                        });
                    }
                    ActorCmd::Shutdown => {
                        st.session.lock().await.cancel_active_turn();
                        st.hub.unregister_bot_session(&st.session_id);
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
        if self.pending_approvals.len() == 1
            && let Some(allow) = parse_natural_approval_reply(&msg.text)
            && let Some(wid) = self.pending_approvals.keys().next().cloned()
        {
            self.update_reply_route(&msg.channel, &msg.sender_id, msg.context_token.clone());
            self.resolve_worker_approval(&wid, allow, None);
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
                self.session.lock().await.cancel_active_turn();
            }
            ClientSessionCommand::AnswerPermission {
                request_id,
                option_id,
            } => {
                let allow = option_id.is_some();
                self.resolve_worker_approval(&request_id, allow, option_id);
            }
            ClientSessionCommand::SetConfigOption { config_id, value } => {
                let mut changed = false;
                let (opts, mode_str, model_label) = {
                    let mut guard = self.session.lock().await;
                    match config_id.as_str() {
                        "thinking" => {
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

    async fn dispatch_user_message(&mut self, msg: BotInboundMessage) {
        self.dispatch_user_message_with_images(msg, Vec::new()).await;
    }

    async fn dispatch_user_message_with_images(
        &mut self,
        msg: BotInboundMessage,
        images: Vec<ClientImagePayload>,
    ) {
        self.update_reply_route(&msg.channel, &msg.sender_id, msg.context_token.clone());
        let workers = self
            .worker_bridge
            .list_worker_summaries(Some(&self.session_id));
        let live_sessions: Vec<_> = self
            .worker_bridge
            .list_live_sessions()
            .into_iter()
            .filter(|s| s.session_id != self.session_id)
            .collect();
        let ledger_xml = format_active_workers_ledger(&workers, &live_sessions);
        let full_prompt = if ledger_xml.is_empty() {
            msg.text.clone()
        } else {
            format!("{ledger_xml}\n\n{}", msg.text)
        };
        let image_labels: Vec<String> = images
            .iter()
            .enumerate()
            .map(|(i, img)| format!("图片#{} ({})", i + 1, img.mime_type))
            .collect();

        self.hub
            .ingest_bot_user_prompt(&self.session_id, msg.text.clone(), image_labels);

        let is_busy = self.session.lock().await.active_turn.is_some();
        if is_busy {
            let _ = self.outbound_tx.send(BotOutboundEvent::InstantAck {
                bot_id: self.profile.config.id.clone(),
                channel: msg.channel,
                recipient: msg.sender_id,
                context_token: msg.context_token,
                text: format!(
                    "[Bot:{}] 收到，已实时插话同步到当前处理中，不会阻塞。",
                    self.profile.config.id
                ),
            });
        }
        self.dispatch_raw_prompt_with_images(full_prompt, images)
            .await;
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
        let worker_name = self
            .worker_bridge
            .list_worker_summaries(None)
            .into_iter()
            .find(|w| w.worker_id == worker_id)
            .map(|w| w.name)
            .unwrap_or_else(|| worker_id.clone());
        let default_allow = req.options.first().map(|o| o.option_id.clone());
        let card = format!(
            "[Bot:{} · Worker审批]\nWorker「{}」({}) 请求授权：{}\n直接回复「同意」放行或「拒绝」拦截。",
            self.profile.config.id, worker_name, worker_id, req.title
        );
        self.pending_approvals.insert(
            worker_id.clone(),
            PendingWorkerApproval {
                worker_id: worker_id.clone(),
                worker_name: worker_name.clone(),
                rpc_id: req.rpc_id,
                default_allow_option: default_allow,
                title: req.title,
            },
        );
        let route = self
            .route_slot
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default();
        let _ = self.outbound_tx.send(BotOutboundEvent::ApprovalCard {
            bot_id: self.profile.config.id.clone(),
            worker_id,
            worker_name,
            channel: route.channel,
            recipient: route.recipient,
            context_token: route.context_token,
            text: card,
        });
    }

    fn resolve_worker_approval(
        &mut self,
        worker_id: &str,
        allow: bool,
        explicit_option: Option<String>,
    ) {
        let target_key = if self.pending_approvals.contains_key(worker_id) {
            Some(worker_id.to_owned())
        } else if self.pending_approvals.len() == 1 {
            self.pending_approvals.keys().next().cloned()
        } else {
            None
        };
        let Some(key) = target_key else {
            return;
        };
        let Some(pending) = self.pending_approvals.remove(&key) else {
            return;
        };
        let chosen = if allow {
            explicit_option.or(pending.default_allow_option)
        } else {
            None
        };
        self.worker_bridge
            .answer_permission(pending.worker_id.clone(), pending.rpc_id, chosen);
        let verdict = if allow { "已批准放行" } else { "已拒绝拦截" };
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
                "[Bot:{}] {} Worker「{}」({}) 的请求：{}",
                self.profile.config.id,
                verdict,
                pending.worker_name,
                pending.worker_id,
                pending.title
            ),
        });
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

    /// 非阻塞投递一轮提示词：运行中走 `TurnQueues::push_steer`，空闲则后台驱动新回合（确保 `prompt_id >= 1` 以发出 `PromptFinished`）。
    async fn dispatch_raw_prompt(&mut self, text: String) {
        self.dispatch_raw_prompt_with_images(text, Vec::new()).await;
    }

    /// 非阻塞投递带可选图片附件的一轮提示词。
    async fn dispatch_raw_prompt_with_images(
        &mut self,
        text: String,
        images: Vec<ClientImagePayload>,
    ) {
        self.next_prompt_id = self.next_prompt_id.wrapping_add(1).max(1);
        let prompt_id = self.next_prompt_id;
        let mut content = Vec::with_capacity(images.len() + 1);
        for img in images {
            if !img.base64_data.trim().is_empty() {
                content.push(ContentBlock::Image {
                    mime_type: if img.mime_type.trim().is_empty() {
                        "image/png".to_owned()
                    } else {
                        img.mime_type
                    },
                    data: img.base64_data,
                });
            }
        }
        content.push(ContentBlock::Text { text });
        let entry = QueuedPromptEntry {
            prompt_id,
            message: LlmMessage::User {
                content,
                timestamp: Utc::now().timestamp_millis(),
            },
        };

        let mut guard = self.session.lock().await;
        if let Some(turn) = &guard.active_turn {
            turn.queues.push_steer(entry);
        } else {
            let (cancel_tx, cancel_rx) = watch::channel(false);
            let queues = Arc::new(TurnQueues::default());
            guard.active_turn = Some(ActiveTurnHandle {
                cancel_tx,
                queues: Arc::clone(&queues),
            });
            drop(guard);
            let rt = self.runtime.clone();
            let sess = Arc::clone(&self.session);
            tokio::spawn(async move {
                run_agent_turn(rt, sess, entry, queues, cancel_rx).await;
            });
        }
    }

    fn update_reply_route(&self, channel: &str, recipient: &str, context_token: Option<String>) {
        if let Ok(mut guard) = self.route_slot.lock() {
            guard.channel = channel.to_owned();
            guard.recipient = recipient.to_owned();
            guard.context_token = context_token;
        }
    }
}
