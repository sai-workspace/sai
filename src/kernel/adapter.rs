//! 【内置内核】【ACP 事件协议适配层】将前端下发的全部 `AcpCommand` 调度至内置多会话运行时，
//! 并将内核流式输出、权限审批、表单提问、斜杠指令（`/compact`/`/tree`/`/fork`/`/session`）
//! 双向映射为标准 `AcpEvent`。

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use serde_json::Value;
use tokio::sync::{Mutex as AsyncMutex, mpsc, oneshot, watch};

use crate::acp::{
    AcpCommand, AcpEvent, ElicitationRequest, ImagePayload, PermissionRequest, PlanItem,
    SessionUpdate,
};

use super::BuiltinLaunchConfig;
use super::adapter_commands::{
    handle_kernel_slash_command, is_kernel_slash_command, kernel_slash_commands,
};
use super::agent::hooks::ExecutionMode;
use super::agent::loop_runner::{
    LoopRuntime, persist_entry_best_effort, run_agent_turn, run_agent_turn_with_options,
};
use super::agent::{ActiveTurnHandle, BuiltinSession, QueuedPromptEntry, TurnQueues};
use super::ai::{ContentBlock, LlmClient, LlmMessage, ThinkingLevel};
use super::config::ModelRegistry;
use super::config_store::save_model_context_limit;
use super::context_budget::parse_context_tokens;
use super::goal::runtime::GoalRuntimeHandle;
use super::session::compaction::CompactionSettings;
use super::session::jsonl_store::JsonlSessionStore;
use super::session::{SessionEntryKind, SessionTree};
use super::tools::background::{BackgroundTaskCompleted, BackgroundTaskManager};
use super::tools::file_lock::FileLockTable;
use super::tools::{BoxFuture, ElicitationAnswer, InteractiveHost, ToolRegistry};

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

/// 【内置内核】【主调度协程】循环处理来自前端的 `AcpCommand` 并协调多个并行内置会话。
///
/// 参数:
/// - `default_cwd`: 初始默认工作目录
/// - `extra_env`: 注入给内置 `bash` 工具的环境变量列表
/// - `launch`: 启动覆盖配置
/// - `llm`: 底层流式模型客户端（生产为 `HttpLlmClient`，单测可注入桩客户端）
/// - `cmd_rx`: 上游命令接收通道
/// - `event_tx`: 向上游回报 `AcpEvent` 的发送通道
pub async fn run_builtin_kernel(
    default_cwd: String,
    extra_env: Vec<(String, String)>,
    launch: BuiltinLaunchConfig,
    llm: Arc<dyn LlmClient>,
    mut cmd_rx: mpsc::UnboundedReceiver<AcpCommand>,
    event_tx: mpsc::UnboundedSender<AcpEvent>,
) {
    let mut registry = ModelRegistry::load(&launch);
    let default_mode = launch.default_mode.unwrap_or(ExecutionMode::Default);
    let tools = Arc::new(ToolRegistry::default_coding_tools());
    let host = Arc::new(AdapterHost::new(event_tx.clone()));
    let file_locks = Arc::new(FileLockTable::default());
    let (bg_done_tx, mut bg_done_rx) = mpsc::unbounded_channel::<BackgroundTaskCompleted>();
    let background_tasks = BackgroundTaskManager::new(event_tx.clone(), bg_done_tx);
    let (goal_idle_tx, mut goal_idle_rx) = mpsc::unbounded_channel::<String>();
    let store = (!launch.ephemeral).then(|| {
        let root = launch
            .sessions_dir
            .clone()
            .unwrap_or_else(crate::paths::kernel_sessions_dir);
        JsonlSessionStore::new(root)
    });

    let instruction_file = launch
        .instruction_file
        .clone()
        .or_else(|| registry.instruction_file().map(std::path::PathBuf::from))
        .or_else(|| launch.fallback_instruction_file.clone());

    let runtime = LoopRuntime {
        llm,
        tools,
        host: host.clone(),
        file_locks,
        background_tasks: background_tasks.clone(),
        store: store.clone(),
        event_tx: event_tx.clone(),
        extra_env,
        compaction: CompactionSettings::default(),
        instruction_file,
    };

    let mut sessions: HashMap<String, Arc<AsyncMutex<BuiltinSession>>> = HashMap::new();

    // 1. 启动后立即完成握手通知，前端随即下发 NewSession / LoadSession
    let _ = event_tx.send(AcpEvent::Initialized {
        agent_name: "sai-kernel".into(),
        agent_version: env!("CARGO_PKG_VERSION").into(),
    });

    // 2. 非阻塞分派每条协议命令与后台任务完成唤醒事件（长耗时 LLM 回合交由独立 tokio::spawn 执行）
    loop {
        let cmd = tokio::select! {
            next = cmd_rx.recv() => match next {
                Some(c) => c,
                None => break,
            },
            Some(done) = bg_done_rx.recv() => {
                if let Some(sess) = sessions.get(&done.session_id).cloned() {
                    let entry = QueuedPromptEntry {
                        prompt_id: 0,
                        message: build_user_llm_message(done.format_wakeup_prompt(), Vec::new()),
                    };
                    let mut guard = sess.lock().await;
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
                        let rt = runtime.clone();
                        tokio::spawn(async move {
                            run_agent_turn(rt, sess, entry, queues, cancel_rx).await;
                        });
                    }
                }
                continue;
            }
            Some(idle_sid) = goal_idle_rx.recv() => {
                if let Some(sess) = sessions.get(&idle_sid).cloned() {
                    let goal_rt = { sess.lock().await.goal_runtime.clone() };
                    if let Some(gr) = goal_rt
                        && let Some((entry, queues, cancel_rx)) =
                            gr.try_admit_idle_continuation(true).await
                    {
                        let rt = runtime.clone();
                        tokio::spawn(async move {
                            run_agent_turn_with_options(rt, sess, entry, queues, cancel_rx, true)
                                .await;
                        });
                    }
                }
                continue;
            }
        };
        match cmd {
            AcpCommand::Shutdown => {
                for sess in sessions.values() {
                    let guard = sess.lock().await;
                    let sid = guard.tree.header.id.clone();
                    guard.cancel_active_turn();
                    host.cancel_session_waiters(&sid);
                }
                break;
            }
            AcpCommand::NewSession { cwd } => {
                let eff_cwd = if cwd.trim().is_empty() {
                    default_cwd.clone()
                } else {
                    cwd
                };
                let tree = SessionTree::new(eff_cwd.clone(), None);
                let sid = tree.header.id.clone();
                let file_path = store.as_ref().and_then(|s| s.create(&tree).ok());
                let model = registry.default_model();
                let thinking = model.clamp_thinking(registry.default_thinking());
                let sess = Arc::new(AsyncMutex::new(BuiltinSession::with_mode(
                    tree,
                    file_path,
                    eff_cwd,
                    model.clone(),
                    thinking,
                    default_mode,
                )));
                let goal_rt = GoalRuntimeHandle::new(
                    sid.clone(),
                    Arc::clone(&sess),
                    store.clone(),
                    event_tx.clone(),
                    goal_idle_tx.clone(),
                );
                let hist_handle =
                    super::tools::history::SessionHistoryHandle::new(Arc::clone(&sess));
                {
                    let mut g = sess.lock().await;
                    g.goal_runtime = Some(goal_rt);
                    g.history_handle = Some(hist_handle);
                }
                sessions.insert(sid.clone(), sess);
                emit_session_ready_bundle(
                    &event_tx,
                    &registry,
                    &sid,
                    &model,
                    thinking,
                    default_mode.as_str(),
                    false,
                );
            }
            AcpCommand::LoadSession { session_id, cwd } => {
                if let Some(existing) = sessions.get(&session_id).cloned() {
                    let (model, thinking, mode_str, updates) = {
                        let guard = existing.lock().await;
                        (
                            guard.model.clone(),
                            guard.thinking,
                            guard.mode.as_str().to_string(),
                            guard.tree.replay_updates(),
                        )
                    };
                    for update in updates {
                        let _ = event_tx.send(AcpEvent::Update {
                            session_id: session_id.clone(),
                            update,
                        });
                    }
                    emit_session_ready_bundle(
                        &event_tx, &registry, &session_id, &model, thinking, &mode_str, true,
                    );
                    continue;
                }
                let Some(st) = &store else {
                    let _ = event_tx.send(AcpEvent::Error(format!(
                        "当前为临时会话模式，无法加载历史会话 `{session_id}`"
                    )));
                    continue;
                };
                match st.load(&session_id, Some(&cwd)) {
                    Ok((path, tree)) => {
                        let real_sid = tree.header.id.clone();
                        let eff_cwd = if tree.header.cwd.is_empty() {
                            cwd
                        } else {
                            tree.header.cwd.clone()
                        };
                        let ctx = tree.build_context();
                        let model = ctx
                            .model
                            .as_ref()
                            .and_then(|(p, m)| registry.find_or_derive(&format!("{p}/{m}")))
                            .unwrap_or_else(|| registry.default_model());
                        let thinking = model.clamp_thinking(
                            ctx.thinking.unwrap_or_else(|| registry.default_thinking()),
                        );
                        let updates = tree.replay_updates();
                        let est_used = tree.estimate_context_tokens();
                        let sess = Arc::new(AsyncMutex::new(BuiltinSession::with_mode(
                            tree,
                            Some(path),
                            eff_cwd,
                            model.clone(),
                            thinking,
                            default_mode,
                        )));
                        let goal_rt = GoalRuntimeHandle::new(
                            real_sid.clone(),
                            Arc::clone(&sess),
                            store.clone(),
                            event_tx.clone(),
                            goal_idle_tx.clone(),
                        );
                        let hist_handle =
                            super::tools::history::SessionHistoryHandle::new(Arc::clone(&sess));
                        {
                            let mut g = sess.lock().await;
                            g.goal_runtime = Some(goal_rt.clone());
                            g.history_handle = Some(hist_handle);
                        }
                        goal_rt.restore_after_resume().await;
                        sessions.insert(real_sid.clone(), sess);
                        for update in updates {
                            let _ = event_tx.send(AcpEvent::Update {
                                session_id: real_sid.clone(),
                                update,
                            });
                        }
                        if est_used > 0 {
                            let _ = event_tx.send(AcpEvent::Update {
                                session_id: real_sid.clone(),
                                update: SessionUpdate::Usage {
                                    used: est_used,
                                    size: model.effective_context_window(),
                                },
                            });
                        }
                        emit_session_ready_bundle(
                            &event_tx,
                            &registry,
                            &real_sid,
                            &model,
                            thinking,
                            default_mode.as_str(),
                            true,
                        );
                    }
                    Err(err) => {
                        let _ = event_tx.send(AcpEvent::Error(format!("恢复会话失败: {err}")));
                    }
                }
            }
            AcpCommand::ListSessions { cwd } => {
                let list = store
                    .as_ref()
                    .map(|s| s.list(cwd.as_deref()))
                    .unwrap_or_default();
                let _ = event_tx.send(AcpEvent::SessionsListed(list));
            }
            AcpCommand::Prompt {
                prompt_id,
                session_id,
                text,
                images,
            } => {
                let Some(sess) = sessions.get(&session_id).cloned() else {
                    let _ = event_tx.send(AcpEvent::PromptRejected {
                        prompt_id,
                        message: format!("未找到内置会话 `{session_id}`"),
                    });
                    continue;
                };

                // 拦截内核专属斜杠指令（/compact、/tree、/fork、/session）
                if images.is_empty() && is_kernel_slash_command(&text) {
                    let rt = runtime.clone();
                    let sid = session_id.clone();
                    let store_c = store.clone();
                    tokio::spawn(async move {
                        handle_kernel_slash_command(rt, sess, store_c, sid, prompt_id, text).await;
                    });
                    continue;
                }

                let user_msg = build_user_llm_message(text, images);
                let entry = QueuedPromptEntry {
                    prompt_id,
                    message: user_msg,
                };

                // 若该会话已有在途回合，走原生 steer 插话队列；否则立即拉起新回合任务
                let mut guard = sess.lock().await;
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
                    let rt = runtime.clone();
                    tokio::spawn(async move {
                        run_agent_turn(rt, sess, entry, queues, cancel_rx).await;
                    });
                }
            }
            AcpCommand::Cancel { session_id } => {
                if let Some(sess) = sessions.get(&session_id) {
                    let guard = sess.lock().await;
                    if let Some(gr) = &guard.goal_runtime {
                        gr.accounting().set_continuation_deferred(true);
                    }
                    guard.cancel_active_turn();
                }
                host.cancel_session_waiters(&session_id);
            }
            AcpCommand::GoalOp { session_id, op } => {
                if let Some(sess) = sessions.get(&session_id).cloned() {
                    let goal_rt = { sess.lock().await.goal_runtime.clone() };
                    if let Some(gr) = goal_rt {
                        let tx = event_tx.clone();
                        tokio::spawn(async move {
                            if let Err(err) = gr.apply_external_goal_op(op).await {
                                let _ = tx.send(AcpEvent::Error(err));
                            }
                        });
                    }
                }
            }
            AcpCommand::SetConfigOption {
                session_id,
                config_id,
                value,
            } => {
                let Some(sess) = sessions.get(&session_id) else {
                    continue;
                };
                let mut guard = sess.lock().await;
                let mut updated = false;
                if config_id == "__reload_models__" {
                    // /connect 保存新供应商后原地热重载 models.json，不丢失当前会话上下文
                    registry = ModelRegistry::load(&launch);
                    let target = (!value.trim().is_empty())
                        .then(|| registry.find_or_derive(&value))
                        .flatten()
                        .unwrap_or_else(|| registry.default_model());
                    guard.model = target.clone();
                    guard.thinking = guard.model.clamp_thinking(guard.thinking);
                    let entry = guard.tree.append(SessionEntryKind::ModelChange {
                        provider: target.provider,
                        model_id: target.id,
                    });
                    persist_entry_best_effort(&store, guard.file_path.as_deref(), &entry);
                    let est = guard.tree.estimate_context_tokens();
                    if est > 0 {
                        let _ = event_tx.send(AcpEvent::Update {
                            session_id: session_id.clone(),
                            update: SessionUpdate::Usage {
                                used: est,
                                size: guard.model.effective_context_window(),
                            },
                        });
                    }
                    updated = true;
                } else if config_id == "model" {
                    if let Some(new_model) = registry.find_or_derive(&value) {
                        guard.model = new_model.clone();
                        guard.thinking = guard.model.clamp_thinking(guard.thinking);
                        let entry = guard.tree.append(SessionEntryKind::ModelChange {
                            provider: new_model.provider,
                            model_id: new_model.id,
                        });
                        persist_entry_best_effort(&store, guard.file_path.as_deref(), &entry);
                        let est = guard.tree.estimate_context_tokens();
                        if est > 0 {
                            let _ = event_tx.send(AcpEvent::Update {
                                session_id: session_id.clone(),
                                update: SessionUpdate::Usage {
                                    used: est,
                                    size: guard.model.effective_context_window(),
                                },
                            });
                        }
                        updated = true;
                    } else {
                        let _ = event_tx.send(AcpEvent::Error(format!(
                            "内置内核未找到模型: {value}"
                        )));
                    }
                } else if config_id == "thought_level" || config_id == "reasoning_effort" {
                    if let Some(lvl) = ThinkingLevel::parse(&value) {
                        let clamped = guard.model.clamp_thinking(lvl);
                        guard.thinking = clamped;
                        let entry = guard
                            .tree
                            .append(SessionEntryKind::ThinkingLevelChange { level: clamped });
                        persist_entry_best_effort(&store, guard.file_path.as_deref(), &entry);
                        updated = true;
                    }
                } else if config_id == "context_limit" || config_id == "context" {
                    match parse_context_tokens(&value) {
                        Ok(limit) => {
                            guard.model.context_limit = limit;
                            let full_key = guard.model.full_key();
                            registry.set_context_limit(&full_key, limit);
                            let save_path = launch.models_path.clone().or_else(|| {
                                (!launch.ephemeral)
                                    .then(crate::paths::kernel_models_path)
                                    .flatten()
                            });
                            if let Some(path) = save_path {
                                let _ = save_model_context_limit(
                                    &path,
                                    &guard.model.provider,
                                    &guard.model.id,
                                    limit,
                                );
                            }
                            let est = guard.tree.estimate_context_tokens();
                            let _ = event_tx.send(AcpEvent::Update {
                                session_id: session_id.clone(),
                                update: SessionUpdate::Usage {
                                    used: est,
                                    size: guard.model.effective_context_window(),
                                },
                            });
                            updated = true;
                        }
                        Err(err) => {
                            let _ = event_tx.send(AcpEvent::Error(err));
                        }
                    }
                } else if config_id == "mode"
                    && let Some(m) = ExecutionMode::parse(&value)
                {
                    guard.mode = m;
                    let _ = event_tx.send(AcpEvent::Update {
                        session_id: session_id.clone(),
                        update: SessionUpdate::CurrentMode(m.as_str().into()),
                    });
                    updated = true;
                }
                if updated {
                    let opts = registry.build_config_options(
                        &guard.model,
                        guard.thinking,
                        guard.mode.as_str(),
                    );
                    let _ = event_tx.send(AcpEvent::ConfigUpdated(opts));
                }
            }
            AcpCommand::SetMode {
                session_id,
                mode_id,
            } => {
                if let Some(sess) = sessions.get(&session_id)
                    && let Some(m) = ExecutionMode::parse(&mode_id)
                {
                    let mut guard = sess.lock().await;
                    guard.mode = m;
                    let _ = event_tx.send(AcpEvent::Update {
                        session_id: session_id.clone(),
                        update: SessionUpdate::CurrentMode(m.as_str().into()),
                    });
                    let opts = registry.build_config_options(
                        &guard.model,
                        guard.thinking,
                        guard.mode.as_str(),
                    );
                    let _ = event_tx.send(AcpEvent::ConfigUpdated(opts));
                }
            }
            AcpCommand::AnswerPermission { rpc_id, option_id } => {
                host.resolve_permission(&rpc_id, option_id);
            }
            AcpCommand::AnswerElicitation {
                rpc_id,
                action,
                content,
            } => {
                host.resolve_elicitation(&rpc_id, action, content);
            }
        }
    }

    // 退出内核前强杀全部仍在运行的后台任务进程树，避免孤儿进程残留
    background_tasks.stop_all().await;
}

fn emit_session_ready_bundle(
    event_tx: &mpsc::UnboundedSender<AcpEvent>,
    registry: &ModelRegistry,
    session_id: &str,
    model: &super::ai::ModelSpec,
    thinking: ThinkingLevel,
    mode_str: &str,
    is_load: bool,
) {
    let config_options = registry.build_config_options(model, thinking, mode_str);
    let _ = event_tx.send(AcpEvent::SessionReady {
        session_id: session_id.to_string(),
        config_options,
        modes: ExecutionMode::all_mode_infos(),
        current_mode: Some(mode_str.to_string()),
        current_model_name: Some(model.name.clone()),
        tier: Some(model.provider.clone()),
        is_load,
    });
    let _ = event_tx.send(AcpEvent::Update {
        session_id: session_id.to_string(),
        update: SessionUpdate::AvailableCommands(kernel_slash_commands()),
    });
}

fn build_user_llm_message(text: String, images: Vec<ImagePayload>) -> LlmMessage {
    let mut blocks = Vec::with_capacity(images.len() + 1);
    if !text.trim().is_empty() || images.is_empty() {
        blocks.push(ContentBlock::Text { text });
    }
    for img in images {
        blocks.push(ContentBlock::Image {
            mime_type: img.mime_type,
            data: img.base64_data,
        });
    }
    LlmMessage::User {
        content: blocks,
        timestamp: chrono::Utc::now().timestamp_millis(),
    }
}

fn rpc_id_key(val: &Value) -> String {
    match val {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}
