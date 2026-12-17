//! 【Personal Agent】【常驻持久化 BotActor】为单个在线 Bot 维护：
//! 1. 唯一持久化 `BuiltinSession`（固定落盘于 `bots/<id>/session.jsonl`，重启无缝续接上下文）；
//! 2. 统一 `WorkerHostBridge` 挂载与 Worker 完工/审批事件订阅过滤；
//! 3. 实时事件双向投影至 `SessionHub`（`bot_<id>`），保证 WeChat / TUI / Winc / 手机多端同屏。

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use anyhow::Result;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex as AsyncMutex, broadcast, mpsc, oneshot};

use sai_core::acp::{AcpEvent, ElicitationRequest, PermissionRequest, PlanItem, SessionUpdate};
use sai_core::kernel::BuiltinLaunchConfig;
use sai_core::kernel::agent::BuiltinSession;
use sai_core::kernel::agent::hooks::ExecutionMode;
use sai_core::kernel::agent::loop_runner::LoopRuntime;
use sai_core::kernel::agent::runtime_config::SharedRuntimeConfig;
use sai_core::kernel::ai::LlmClient;
use sai_core::kernel::personal::{
    AutomationKind, BotProfile, BotRoleMode, BotRuntimeScheduler, apply_bot_to_session_with_tools,
};
use sai_core::kernel::session::SessionTree;
use sai_core::kernel::session::compaction::CompactionSettings;
use sai_core::kernel::session::jsonl_store::JsonlSessionStore;
use sai_core::kernel::tools::background::{BackgroundTaskCompleted, BackgroundTaskManager};
use sai_core::kernel::tools::file_lock::FileLockTable;
use sai_core::kernel::tools::im::{
    ImFileChannel, ImFileKind, ImFileReceipt, ImFileRequest, ImOutboundRuntime,
};
use sai_core::kernel::tools::web::WebRuntime;
use sai_core::kernel::tools::{ElicitationAnswer, InteractiveHost, ToolRegistry};
use sai_core::worker::runtime::WorkerRuntimeEvent;

use crate::hub::SessionHub;
use crate::hub::bot_hooks::bot_session_key;
use crate::protocol::stream::ClientSessionCommand;

use super::bot_actor_loop::{ActorCmd, BotActorLoopState, ReplyRoute, run_actor_loop};
use super::bot_elicitation::{
    ElicitationWaitGuard, PendingBotElicitationStore, format_elicitation_im_card,
    is_file_confirmation,
};
use super::bot_mailbox::{CircuitBreakerState, DeliveryLedger, IdempotencyRing};
use super::worker_bridge::UnifiedWorkerBridge;

/// 发往常驻 `BotActor` 的入站用户消息载荷（统一来自 WeChat / TUI / Winc / 手机 / HTTP）。
#[derive(Debug, Clone)]
pub struct BotInboundMessage {
    /// 来源通道标识（`"wechat"` / `"tui"` / `"winc"` / `"mobile"` / `"system"`）
    pub channel: String,
    /// 发送者标识（用于 `who_can_ask` 校验与定向回复）
    pub sender_id: String,
    /// 外部通道会话上下文令牌（如微信 `context_token`）
    pub context_token: Option<String>,
    /// 用户消息正文
    pub text: String,
    /// 可选幂等去重键（防 IM 重推）
    pub dedup_key: Option<String>,
    /// 是否由本机所有者本人发起
    pub is_local_owner: bool,
}

/// `BotActor` 向外部渠道（微信 / 手机推送 / 控制面）发布的出站事件。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BotOutboundEvent {
    /// 收到消息后的即时回执（运行中插话或排队确认，零阻塞）
    InstantAck {
        bot_id: String,
        channel: String,
        recipient: String,
        context_token: Option<String>,
        text: String,
    },
    /// Bot 主回合生成的回复或 Worker 完工汇总
    Reply {
        bot_id: String,
        channel: String,
        recipient: String,
        context_token: Option<String>,
        text: String,
    },
    /// 发往当前会话的文件，媒体类型与事件标签分开编码
    File {
        bot_id: String,
        channel: String,
        recipient: String,
        context_token: Option<String>,
        path: PathBuf,
        caption: Option<String>,
        #[serde(rename = "media_kind")]
        kind: ImFileKind,
    },
    /// Worker 触发的待人工审批卡片（已附带自然语言/快捷回复提示）
    ApprovalCard {
        bot_id: String,
        worker_id: String,
        worker_name: String,
        channel: String,
        recipient: String,
        context_token: Option<String>,
        text: String,
    },
}

/// 运行中单个 `BotActor` 的可序列化状态快照（供 `sai bot status` 与 Winc/TUI 展示）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BotRuntimeStatus {
    pub bot_id: String,
    pub name: String,
    pub session_id: String,
    pub role_mode: BotRoleMode,
    pub online: bool,
    pub paused: bool,
    pub auto_start: bool,
    pub auto_connect_im: bool,
    pub active_workers: usize,
    pub pending_approvals: usize,
    pub session_entries: usize,
    pub started_at: DateTime<Utc>,
}

/// 启动单个 `BotActor` 所需的共享依赖集合。
pub struct BotActorDeps {
    pub profile: BotProfile,
    pub scheduler: BotRuntimeScheduler,
    pub hub: Arc<SessionHub>,
    pub worker_bridge: UnifiedWorkerBridge,
    pub llm: Arc<dyn LlmClient>,
    pub launch: BuiltinLaunchConfig,
    pub default_cwd: PathBuf,
    pub outbound_tx: broadcast::Sender<BotOutboundEvent>,
    /// 入站短窗防抖合批时长（生产默认 450ms，集成测试可设为 0ms）
    pub debounce_ms: u64,
}

/// 运行中 `BotActor` 的轻量控制句柄。
#[derive(Clone)]
pub struct BotActorHandle {
    bot_id: String,
    session_id: String,
    cmd_tx: mpsc::UnboundedSender<ActorCmd>,
}

impl BotActorHandle {
    /// 启动一个常驻持久化 `BotActor` 并完成磁盘历史恢复、协调器策略挂载与 `SessionHub` 注册。
    ///
    /// 参数:
    /// - `deps`: Actor 运行所需依赖与配置
    ///
    /// 返回:
    /// - 启动完成的 [`BotActorHandle`]
    pub fn spawn(deps: BotActorDeps) -> Result<Self> {
        let bot_id = deps.profile.config.id.clone();
        let session_id = bot_session_key(&bot_id);
        let cwd = deps
            .profile
            .config
            .workspaces
            .first()
            .cloned()
            .unwrap_or_else(|| deps.default_cwd.clone());
        let cwd_str = cwd.to_string_lossy().into_owned();

        // 1. 打开或初始化固定路径持久化主会话 `bots/<id>/session.jsonl`
        let session_path = deps.scheduler.bots.bot_session_path(&bot_id)?;
        let (mut tree, loaded_existing) = if session_path.is_file() {
            (JsonlSessionStore::load_file(&session_path)?, true)
        } else {
            (SessionTree::new(cwd_str.clone(), None), false)
        };
        tree.header.id = session_id.clone();
        if !loaded_existing {
            JsonlSessionStore::create_at_path(&session_path, &tree)?;
        }

        // 2. 装配内核配置、工具注册表与协调器分权策略（selfDeny 仅作用于当前 Bot 主会话）
        let mut launch_for_bot = deps.launch.clone();
        if let Some(m) = deps
            .profile
            .config
            .model
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            launch_for_bot.model = Some(m.to_owned());
        }
        let shared_cfg = SharedRuntimeConfig::new(launch_for_bot);
        let (model, thinking) = shared_cfg.with_registry(|reg| {
            let m = reg.default_model();
            let t = m.clamp_thinking(reg.default_thinking());
            (m, t)
        });
        let tools = Arc::new(ToolRegistry::default_coding_tools());
        let mut session = BuiltinSession::with_runtime_policy(
            tree,
            Some(session_path),
            cwd_str.clone(),
            model,
            thinking,
            ExecutionMode::Default,
            &tools,
            shared_cfg.tool_policy(),
            shared_cfg.skill_policy(),
            false,
            false,
        );
        apply_bot_to_session_with_tools(
            &mut session,
            &deps.scheduler,
            Some(&bot_id),
            AutomationKind::Routine,
            None,
            false,
            &tools,
        )?;
        session.auto_title_attempted = true;

        // 3. 构造非阻塞事件泵与 LoopRuntime（挂载统一 WorkerHostBridge、交互提问宿主与本地 JSONL 持久化）
        let (event_tx, mut event_rx) = mpsc::unbounded_channel::<AcpEvent>();
        let (bg_tx, mut bg_rx) = mpsc::unbounded_channel::<BackgroundTaskCompleted>();
        let route_slot = Arc::new(Mutex::new(ReplyRoute {
            channel: "system".into(),
            ..ReplyRoute::default()
        }));
        let pending_elicitations = PendingBotElicitationStore::default();
        let host: Arc<dyn InteractiveHost> = Arc::new(BotActorHost {
            bot_id: bot_id.clone(),
            session_id: session_id.clone(),
            hub: Arc::clone(&deps.hub),
            outbound_tx: deps.outbound_tx.clone(),
            route_slot: Arc::clone(&route_slot),
            pending_elicitations: pending_elicitations.clone(),
        });
        let web_runtime = Arc::new(WebRuntime::from_shared_config(shared_cfg.clone()));
        let file_channel = WechatFileChannel {
            bot_id: bot_id.clone(),
            route_slot: Arc::clone(&route_slot),
            outbound_tx: deps.outbound_tx.clone(),
        };
        let bot_dir = deps.scheduler.bots.bot_dir(&bot_id)?;
        let runtime = LoopRuntime {
            llm: Arc::clone(&deps.llm),
            tools,
            host,
            file_locks: Arc::new(FileLockTable::default()),
            background_tasks: BackgroundTaskManager::new(event_tx.clone(), bg_tx),
            store: Some(JsonlSessionStore::new(bot_dir.clone())),
            event_tx,
            extra_env: Vec::new(),
            compaction: CompactionSettings::default(),
            config: shared_cfg,
            jev_evaluator: None,
            memories_dir: deps
                .launch
                .memories_dir
                .clone()
                .unwrap_or_else(sai_core::paths::kernel_memories_dir),
            worker_bridge: Some(Arc::new(deps.worker_bridge.clone())),
            web_runtime,
            im_runtime: Some(Arc::new(ImOutboundRuntime::new(Arc::new(file_channel)))),
            worker_depth: 0,
        };

        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel::<ActorCmd>();
        let (hub_cmd_tx, mut hub_cmd_rx) = mpsc::unbounded_channel::<ClientSessionCommand>();

        // 4. 注册为 SessionHub 唯一真源会话（支持 WeChat / TUI / Winc / 手机多端同屏）并水合持久化历史与配置
        let replay_updates = if loaded_existing {
            session.tree.replay_updates()
        } else {
            Vec::new()
        };
        deps.hub
            .load_bot_history(&session_id, &bot_dir, Some(&replay_updates))?;
        let initial_mode = session.mode.as_str().to_owned();
        let initial_opts = super::bot_settings::options(&runtime, &session);
        let est_used = session.tree.estimate_context_tokens();
        let ctx_window = session.model.effective_context_window();
        let initial_model_label = session.model.name.clone();
        deps.hub.register_bot_session(
            session_id.clone(),
            deps.profile.config.name.clone(),
            cwd_str,
            Some(initial_model_label.clone()),
            hub_cmd_tx,
        );
        deps.hub.push.configure_bot(
            &session_id,
            Some(deps.profile.config.preferences.notifications),
        );
        deps.hub.hydrate_bot_session_state(
            &session_id,
            &replay_updates,
            initial_opts,
            Some(initial_mode),
            Some(initial_model_label),
            est_used,
            ctx_window,
        );

        // 5. 启动 Hub 控制指令桥接协程
        let cmd_tx_hub = cmd_tx.clone();
        tokio::spawn(async move {
            while let Some(c) = hub_cmd_rx.recv().await {
                if cmd_tx_hub.send(ActorCmd::HubCmd(c)).is_err() {
                    break;
                }
            }
        });

        // 6. 启动 AcpEvent 投影与出站回复分发协程
        let hub_ev = Arc::clone(&deps.hub);
        let out_tx_ev = deps.outbound_tx.clone();
        let secrets_ev = deps.scheduler.secrets.clone();
        let route_ev = Arc::clone(&route_slot);
        let sid_ev = session_id.clone();
        let bid_ev = bot_id.clone();
        tokio::spawn(async move {
            let mut turn_text = String::new();
            while let Some(ev) = event_rx.recv().await {
                // 【个人助手】【消息同步】输入和模型输出共用事件序列，聊天历史仅记录可见正文和附件标签
                if let AcpEvent::Update {
                    update: SessionUpdate::UserMessageChunk { text, images, .. },
                    ..
                } = ev
                {
                    let labels = images
                        .iter()
                        .enumerate()
                        .map(|(i, img)| {
                            let mime = img.mime_type.as_deref().unwrap_or("image/png");
                            format!("图片#{} ({mime})", i + 1)
                        })
                        .collect();
                    hub_ev.ingest_bot_user_prompt(&sid_ev, text, labels);
                    continue;
                }
                hub_ev.ingest_bot_event(&sid_ev, &ev);
                match &ev {
                    AcpEvent::Error(_) => turn_text.clear(),
                    AcpEvent::Update {
                        update: SessionUpdate::AgentMessageChunk(chunk),
                        ..
                    } => {
                        turn_text.push_str(chunk);
                    }
                    AcpEvent::PromptFinished { stop_reason, .. } if stop_reason == "cancelled" => {
                        turn_text.clear();
                    }
                    AcpEvent::PromptFinished { .. } => {
                        let raw = std::mem::take(&mut turn_text);
                        let clean = secrets_ev.redact_output(raw.trim());
                        if !clean.is_empty() {
                            let route = route_ev.lock().map(|g| g.clone()).unwrap_or_default();
                            let _ = out_tx_ev.send(BotOutboundEvent::Reply {
                                bot_id: bid_ev.clone(),
                                channel: route.channel,
                                recipient: route.recipient,
                                context_token: route.context_token,
                                text: clean,
                            });
                        }
                    }
                    AcpEvent::PromptRejected { message, .. } => {
                        turn_text.clear();
                        let route = route_ev.lock().map(|g| g.clone()).unwrap_or_default();
                        let _ = out_tx_ev.send(BotOutboundEvent::Reply {
                            bot_id: bid_ev.clone(),
                            channel: route.channel,
                            recipient: route.recipient,
                            context_token: route.context_token,
                            text: format!("本轮执行被拒绝: {message}"),
                        });
                    }
                    _ => {}
                }
            }
        });

        // 7. 订阅 WorkerRuntimeEvent 并过滤属于本 Bot 的完工/审批事件
        let mut worker_ev_rx = deps.worker_bridge.subscribe_events();
        let cmd_tx_worker = cmd_tx.clone();
        let sid_worker = session_id.clone();
        let wb_for_filter = deps.worker_bridge.clone();
        tokio::spawn(async move {
            while let Ok(ev) = worker_ev_rx.recv().await {
                let belongs = match &ev {
                    WorkerRuntimeEvent::TurnFinished {
                        parent_session_id, ..
                    } => parent_session_id.eq_ignore_ascii_case(&sid_worker),
                    WorkerRuntimeEvent::PermissionRequested { worker_id, .. } => wb_for_filter
                        .list_worker_summaries(Some(&sid_worker))
                        .iter()
                        .any(|w| w.worker_id == *worker_id),
                    WorkerRuntimeEvent::SnapshotsChanged(_) => false,
                };
                if belongs && cmd_tx_worker.send(ActorCmd::WorkerEvent(ev)).is_err() {
                    break;
                }
            }
        });

        // 8. 启动非阻塞 BotActor 主事件循环
        let session_arc = Arc::new(AsyncMutex::new(session));
        let runtime_dir = deps.scheduler.bots.bot_runtime_dir(&bot_id)?;
        let ledger = DeliveryLedger::load(runtime_dir.join("deliveries.json"));
        let actor_state = BotActorLoopState {
            bots: deps.scheduler.bots.clone(),
            reviews: super::bot_reviews::BotReviews::start(
                deps.scheduler.clone(),
                deps.profile.config.clone(),
                session_id.clone(),
                session_arc.clone(),
                runtime.clone(),
                deps.hub.clone(),
            ),
            profile: deps.profile,
            session_id: session_id.clone(),
            session: session_arc,
            runtime,
            hub: deps.hub,
            worker_bridge: deps.worker_bridge,
            outbound_tx: deps.outbound_tx,
            route_slot,
            dedup: IdempotencyRing::new(256),
            ledger,
            breaker: CircuitBreakerState::default(),
            pending_approvals: HashMap::new(),
            completed_worker_reviews: HashMap::new(),
            worker_inbox: deps.scheduler.inbox.clone(),
            worker_redactor: deps.scheduler.secrets.clone(),
            pending_elicitations,
            paused: false,
            started_at: Utc::now(),
            turns: Default::default(),
            debounce_ms: deps.debounce_ms,
        };
        tokio::spawn(async move {
            run_actor_loop(actor_state, cmd_rx, &mut bg_rx).await;
        });

        Ok(Self {
            bot_id,
            session_id,
            cmd_tx,
        })
    }

    /// 返回 Bot 标识。
    pub fn bot_id(&self) -> &str {
        &self.bot_id
    }

    /// 返回对应的 `SessionHub` 规范会话键（`bot_<id>`）。
    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    /// 非阻塞投递一条入站用户消息。
    pub fn send_inbound(&self, msg: BotInboundMessage) -> bool {
        self.cmd_tx.send(ActorCmd::Inbound(msg)).is_ok()
    }

    /// 非阻塞投递一条外部合成的 Worker 事件（如崩溃恢复对账通知）。
    pub fn inject_worker_event(&self, ev: WorkerRuntimeEvent) -> bool {
        self.cmd_tx.send(ActorCmd::WorkerEvent(ev)).is_ok()
    }

    /// 【Personal Agent】【轮次中汇报投递】非阻塞向父 Bot 投递来自 `sai bot report` 的实时进展/提问/阻塞。
    ///
    /// 参数:
    /// - `worker_id`: 上报方 Worker ID
    /// - `worker_name`: 上报方展示名称
    /// - `kind`: 上报类别（`progress` / `question` / `blocker` / `done` / `error`）
    /// - `message`: 已脱敏的汇报正文
    /// - `changed_files`: 可选改动文件列表
    /// - `artifact_path`: 可选产物路径
    /// - `recent_user_messages`: 用户直接接管该 Worker 时发出的近期人工消息列表
    ///
    /// 返回:
    /// - 成功投递返回 `true`
    #[allow(clippy::too_many_arguments)]
    pub fn report_worker_mid_turn(
        &self,
        worker_id: String,
        worker_name: String,
        kind: String,
        message: String,
        changed_files: Vec<String>,
        artifact_path: Option<String>,
        recent_user_messages: Vec<String>,
    ) -> bool {
        self.cmd_tx
            .send(ActorCmd::WorkerMidTurnReport {
                worker_id,
                worker_name,
                kind,
                message,
                changed_files,
                artifact_path,
                recent_user_messages,
            })
            .is_ok()
    }

    /// 放行或拒绝指定 Worker 挂起的权限审批。
    pub fn answer_worker_approval(
        &self,
        worker_id: String,
        allow: bool,
        option_id: Option<String>,
    ) -> bool {
        self.cmd_tx
            .send(ActorCmd::AnswerApproval {
                worker_id,
                allow,
                option_id,
            })
            .is_ok()
    }

    /// 【网页对话】【投递审批】接收带有任务和请求编号的答复，返回是否成功投递。
    pub(super) fn submit_approval(
        &self,
        answer: super::bot_worker_approval::CheckedApproval,
    ) -> bool {
        self.cmd_tx.send(ActorCmd::CheckedApproval(answer)).is_ok()
    }

    /// 暂停或恢复该 Bot 消费外部入站消息。
    pub fn set_paused(&self, paused: bool) -> bool {
        self.cmd_tx.send(ActorCmd::SetPaused(paused)).is_ok()
    }

    /// 查询当前实时运行状态快照。
    pub async fn status(&self) -> Option<BotRuntimeStatus> {
        let (tx, rx) = oneshot::channel();
        if self.cmd_tx.send(ActorCmd::QueryStatus(tx)).is_err() {
            return None;
        }
        tokio::time::timeout(std::time::Duration::from_secs(2), rx)
            .await
            .ok()?
            .ok()
    }

    /// 优雅关闭该 BotActor（保留磁盘 `session.jsonl` 与记忆文件）。
    pub fn shutdown(&self) {
        let _ = self.cmd_tx.send(ActorCmd::Shutdown);
    }
}

/// 【个人助手】【微信文件外发】绑定当前 Bot 的回复路由和出站队列。
struct WechatFileChannel {
    bot_id: String,
    route_slot: Arc<Mutex<ReplyRoute>>,
    outbound_tx: broadcast::Sender<BotOutboundEvent>,
}

impl ImFileChannel for WechatFileChannel {
    /// 【个人助手】【微信文件外发】校验本地文件请求 `request` 并入队，返回排队回执或可公开的错误。
    fn push_file(
        &self,
        request: ImFileRequest,
    ) -> sai_core::kernel::tools::BoxFuture<'_, Result<ImFileReceipt, String>> {
        Box::pin(async move {
            // 1. 【个人助手】【微信文件外发】固定绝对路径，避免独立守护进程按自己的目录解析
            let path = std::path::absolute(&request.path).map_err(|_| "无法解析文件路径")?;
            let meta = tokio::fs::metadata(&path)
                .await
                .map_err(|_| "文件不存在或不可访问")?;
            if !meta.is_file() {
                return Err("待发送路径必须是普通文件".into());
            }

            // 2. 【个人助手】【微信文件外发】入队时再次核对本轮路由，禁止回退到最近联系人
            let route = self.route_slot.lock().map_err(|_| "无法读取当前会话")?;
            if !route.files_enabled
                || route.channel != "wechat"
                || route.recipient.trim().is_empty()
            {
                return Err("当前回合没有可用的微信文件接收人".into());
            }
            self.outbound_tx
                .send(BotOutboundEvent::File {
                    bot_id: self.bot_id.clone(),
                    channel: route.channel.clone(),
                    recipient: route.recipient.clone(),
                    context_token: route.context_token.clone(),
                    path,
                    caption: request.caption,
                    kind: request.kind,
                })
                .map_err(|_| "微信文件发送通道未连接")?;
            Ok(ImFileReceipt::Queued)
        })
    }
}

/// 常驻 `BotActor` 内部交互宿主：
/// - 预检未授权的工具通过跨端表单逐次确认；
/// - `ask_user` 结构化提问通过 `SessionHub` 实时广播至 Winc/TUI/手机端，并在微信会话中同步投递可读卡片，
///   阻塞等待用户提交或取消（支持中途取消自动清理）。
struct BotActorHost {
    bot_id: String,
    session_id: String,
    hub: Arc<SessionHub>,
    outbound_tx: broadcast::Sender<BotOutboundEvent>,
    route_slot: Arc<Mutex<ReplyRoute>>,
    pending_elicitations: PendingBotElicitationStore,
}

impl InteractiveHost for BotActorHost {
    /// 【个人助手】【执行审批】接收本次工具请求，返回一次性放行或拒绝。
    fn request_permission<'a>(
        &'a self,
        req: PermissionRequest,
    ) -> sai_core::kernel::tools::BoxFuture<'a, Option<String>> {
        // 【个人助手】【执行审批】复用可撤销的跨端表单，拒绝、超时与插话都不放行
        let form = super::bot_elicitation::permission_form(req);
        Box::pin(async move {
            let answer = self.request_elicitation(form).await?;
            (answer.action == "accept"
                && answer.content?[super::bot_elicitation::CONFIRM_TOOL] == true)
                .then(|| "allow_once".to_owned())
        })
    }

    /// 【个人助手】【发起提问】登记表单 `req` 并转交当前会话，返回等待用户答复或取消的任务。
    fn request_elicitation<'a>(
        &'a self,
        mut req: ElicitationRequest,
    ) -> sai_core::kernel::tools::BoxFuture<'a, Option<ElicitationAnswer>> {
        // 1. 【个人助手】【外发审批】路由核对和提问登记共用同一把锁，防止切换接收人时遗漏撤销
        let Ok(route) = self.route_slot.lock() else {
            return Box::pin(async { None });
        };
        let file_confirmation = is_file_confirmation(&req);
        if file_confirmation && (!route.files_enabled || self.outbound_tx.receiver_count() == 0) {
            return Box::pin(async { None });
        }
        req.session_id = self.session_id.clone();
        let (request_id, rx) = self.pending_elicitations.register(req.clone());
        let mut guard = ElicitationWaitGuard::new(
            self.pending_elicitations.clone(),
            Arc::clone(&self.hub),
            self.session_id.clone(),
            request_id,
        );
        self.hub.ingest_bot_event(
            &self.session_id,
            &AcpEvent::ElicitationRequested(req.clone()),
        );

        // 2. 【个人助手】【发起提问】文件确认卡入队失败时立即撤销等待
        if route.channel == "wechat" {
            let sent = self.outbound_tx.send(BotOutboundEvent::Reply {
                bot_id: self.bot_id.clone(),
                channel: route.channel.clone(),
                recipient: route.recipient.clone(),
                context_token: route.context_token.clone(),
                text: format_elicitation_im_card(&self.bot_id, &req),
            });
            if file_confirmation && sent.is_err() {
                return Box::pin(async { None });
            }
        }
        drop(route);
        Box::pin(async move {
            let answer = match rx.await {
                Ok(ans) => Some(ans),
                Err(_) => Some(ElicitationAnswer {
                    action: "cancel".to_owned(),
                    content: None,
                }),
            };
            guard.disarm();
            answer
        })
    }

    fn update_plan(&self, _session_id: &str, _items: Vec<PlanItem>) {}
}
