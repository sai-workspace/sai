//! 【内置内核】【ACP 事件协议适配层】将前端下发的全部 `AcpCommand` 调度至内置多会话运行时，
//! 并将内核流式输出、权限审批、表单提问、斜杠指令（`/compact`/`/tree`/`/fork`/`/session`）
//! 双向映射为标准 `AcpEvent`。

use std::collections::HashMap;
use std::sync::Arc;

use tokio::sync::{Mutex as AsyncMutex, mpsc, watch};

use crate::acp::{AcpCommand, AcpEvent, ImagePayload, SessionUpdate};

use super::BuiltinLaunchConfig;
use super::adapter_commands::{
    handle_kernel_slash_command, is_kernel_slash_command, kernel_slash_commands,
};
pub use super::adapter_host::AdapterHost;
use super::agent::hooks::ExecutionMode;
use super::agent::loop_runner::{
    LoopRuntime, persist_entry_best_effort, run_agent_turn, run_agent_turn_with_options,
};
use super::agent::runtime_config::SharedRuntimeConfig;
use super::agent::{ActiveTurnHandle, BuiltinSession, QueuedPromptEntry, TurnQueues};
use super::ai::{ContentBlock, LlmClient, LlmMessage, ThinkingLevel};
use super::config::ModelRegistry;
use super::config_store::save_model_context_limit;
use super::context_budget::parse_context_tokens;
use super::goal::runtime::GoalRuntimeHandle;
use super::jev::JevEvaluator;
use super::session::compaction::CompactionSettings;
use super::session::jsonl_store::JsonlSessionStore;
use super::session::{SessionEntryKind, SessionTree};
use super::tools::ToolRegistry;
use super::tools::background::{BackgroundTaskCompleted, BackgroundTaskManager};
use super::tools::file_lock::FileLockTable;

/// 【内置内核】【主调度协程】循环处理来自前端的 `AcpCommand` 并协调多个并行内置会话。
///
/// 参数:
/// - `default_cwd`: 初始默认工作目录
/// - `extra_env`: 注入给内置 `bash` 工具的环境变量列表
/// - `launch`: 启动覆盖配置
/// - `llm`: 底层流式模型客户端（生产为 `HttpLlmClient`，单测可注入桩客户端）
/// - `cmd_rx`: 上游命令接收通道
/// - `event_tx`: 向上游回报 `AcpEvent` 的发送通道
#[allow(dead_code)]
pub async fn run_builtin_kernel(
    default_cwd: String,
    extra_env: Vec<(String, String)>,
    launch: BuiltinLaunchConfig,
    llm: Arc<dyn LlmClient>,
    cmd_rx: mpsc::UnboundedReceiver<AcpCommand>,
    event_tx: mpsc::UnboundedSender<AcpEvent>,
) {
    run_builtin_kernel_with_clients(default_cwd, extra_env, launch, llm, None, cmd_rx, event_tx)
        .await;
}

/// 【内置内核】【带自定义客户端的主调度协程】支持同时注入 `LlmClient` 与可选 `JevEvaluator` 桩客户端。
#[allow(clippy::too_many_arguments)]
pub async fn run_builtin_kernel_with_clients(
    default_cwd: String,
    extra_env: Vec<(String, String)>,
    launch: BuiltinLaunchConfig,
    llm: Arc<dyn LlmClient>,
    jev_evaluator: Option<Arc<dyn JevEvaluator>>,
    mut cmd_rx: mpsc::UnboundedReceiver<AcpCommand>,
    event_tx: mpsc::UnboundedSender<AcpEvent>,
) {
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
    let memories_dir = launch
        .memories_dir
        .clone()
        .unwrap_or_else(crate::paths::kernel_memories_dir);
    let worker_bridge = launch.worker_bridge.clone();
    let worker_depth = launch.worker_depth;
    let config = SharedRuntimeConfig::new(launch);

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
        config,
        jev_evaluator,
        memories_dir,
        worker_bridge,
        worker_depth,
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
                    let (sid, cm) = {
                        let guard = sess.lock().await;
                        let sid = guard.tree.header.id.clone();
                        guard.cancel_active_turn();
                        (sid, guard.code_mode.clone())
                    };
                    host.cancel_session_waiters(&sid);
                    cm.shutdown_all().await;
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
                let (model, thinking) = runtime.config.with_registry(|reg| {
                    let m = reg.default_model();
                    let t = m.clamp_thinking(reg.default_thinking());
                    (m, t)
                });
                let jev_cfg = runtime.jev_config();
                let sess = Arc::new(AsyncMutex::new(BuiltinSession::with_runtime_policy(
                    tree,
                    file_path,
                    eff_cwd,
                    model.clone(),
                    thinking,
                    default_mode,
                    &runtime.tools,
                    runtime.tool_policy(),
                    runtime.skill_policy(),
                    jev_cfg.routing.enabled,
                    jev_cfg.audit.enabled,
                )));
                let goal_rt = GoalRuntimeHandle::new(
                    sid.clone(),
                    Arc::clone(&sess),
                    Arc::clone(&runtime.tools),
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
                runtime.config.with_registry(|reg| {
                    emit_session_ready_bundle(
                        &event_tx,
                        reg,
                        &sid,
                        &model,
                        thinking,
                        default_mode.as_str(),
                        false,
                    );
                });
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
                    runtime.config.with_registry(|reg| {
                        emit_session_ready_bundle(
                            &event_tx, reg, &session_id, &model, thinking, &mode_str, true,
                        );
                    });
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
                        let (model, thinking) = runtime.config.with_registry(|reg| {
                            let m = ctx
                                .model
                                .as_ref()
                                .and_then(|(p, m)| reg.find_or_derive(&format!("{p}/{m}")))
                                .unwrap_or_else(|| reg.default_model());
                            let t = m.clamp_thinking(
                                ctx.thinking.unwrap_or_else(|| reg.default_thinking()),
                            );
                            (m, t)
                        });
                        let updates = tree.replay_updates();
                        let est_used = tree.estimate_context_tokens();
                        let jev_cfg = runtime.jev_config();
                        let sess = Arc::new(AsyncMutex::new(BuiltinSession::with_runtime_policy(
                            tree,
                            Some(path),
                            eff_cwd,
                            model.clone(),
                            thinking,
                            default_mode,
                            &runtime.tools,
                            runtime.tool_policy(),
                            runtime.skill_policy(),
                            jev_cfg.routing.enabled,
                            jev_cfg.audit.enabled,
                        )));
                        let goal_rt = GoalRuntimeHandle::new(
                            real_sid.clone(),
                            Arc::clone(&sess),
                            Arc::clone(&runtime.tools),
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
                        runtime.config.with_registry(|reg| {
                            emit_session_ready_bundle(
                                &event_tx,
                                reg,
                                &real_sid,
                                &model,
                                thinking,
                                default_mode.as_str(),
                                true,
                            );
                        });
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
            AcpCommand::InspectSystemPrompt { session_id } => {
                if let Some(sess) = sessions.get(&session_id).cloned() {
                    let rt = runtime.clone();
                    let tx = event_tx.clone();
                    tokio::spawn(async move {
                        let guard = sess.lock().await;
                        let snap = super::adapter_prompt_inspect::build_system_prompt_snapshot(
                            &guard, &rt,
                        );
                        let _ = tx.send(AcpEvent::SystemPromptSnapshot(snap));
                    });
                } else {
                    let _ = event_tx.send(AcpEvent::Error(format!(
                        "未找到内置会话 `{session_id}`，无法导出系统提示词"
                    )));
                }
            }
            AcpCommand::InspectSessionTree { session_id } => {
                if let Some(sess) = sessions.get(&session_id).cloned() {
                    let tx = event_tx.clone();
                    tokio::spawn(async move {
                        let guard = sess.lock().await;
                        let snap = super::adapter_tree_cmds::build_session_tree_snapshot(&guard);
                        let _ = tx.send(AcpEvent::SessionTreeSnapshot(snap));
                    });
                } else {
                    let _ = event_tx.send(AcpEvent::Error(format!(
                        "未找到内置会话 `{session_id}`，无法导出会话分支树"
                    )));
                }
            }
            AcpCommand::NavigateSessionTree {
                session_id,
                target_id,
            } => {
                if let Some(sess) = sessions.get(&session_id).cloned() {
                    let rt = runtime.clone();
                    let st = store.clone();
                    let tx = event_tx.clone();
                    tokio::spawn(async move {
                        let mut guard = sess.lock().await;
                        match super::adapter_tree_cmds::navigate_session_tree_in_place(
                            &mut guard,
                            &rt,
                            &st,
                            &session_id,
                            &target_id,
                        ) {
                            Ok(nav) => {
                                let _ = tx.send(AcpEvent::SessionTreeNavigated(nav));
                            }
                            Err(err) => {
                                let _ = tx.send(AcpEvent::Error(format!("分支切换失败：{err}")));
                            }
                        }
                    });
                } else {
                    let _ = event_tx.send(AcpEvent::Error(format!(
                        "未找到内置会话 `{session_id}`，无法切换分支"
                    )));
                }
            }
            AcpCommand::ForkSessionFromNode {
                session_id,
                target_id,
            } => {
                if let Some(sess) = sessions.get(&session_id).cloned() {
                    let st = store.clone();
                    let tx = event_tx.clone();
                    tokio::spawn(async move {
                        let guard = sess.lock().await;
                        match super::adapter_tree_cmds::fork_session_from_node(
                            &guard,
                            &st,
                            target_id.as_deref(),
                        ) {
                            Ok((forked_id, path, list)) => {
                                let _ = tx.send(AcpEvent::SessionsListed(list));
                                let _ = tx.send(AcpEvent::Update {
                                    session_id,
                                    update: SessionUpdate::AgentMessageChunk(format!(
                                        "已从指定节点分叉生成新会话 `{forked_id}`（已落盘至 {}），可执行 `/resume` 切换进入。",
                                        path.display()
                                    )),
                                });
                            }
                            Err(err) => {
                                let _ = tx.send(AcpEvent::Error(format!("分叉失败：{err}")));
                            }
                        }
                    });
                } else {
                    let _ = event_tx.send(AcpEvent::Error(format!(
                        "未找到内置会话 `{session_id}`，无法分叉会话"
                    )));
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
                    // /connect 保存新供应商后原地热重载共享配置，不丢失当前会话上下文
                    let _ = runtime.config.reload_from_disk(false);
                    let target = runtime.config.with_registry(|reg| {
                        (!value.trim().is_empty())
                            .then(|| reg.find_or_derive(&value))
                            .flatten()
                            .unwrap_or_else(|| reg.default_model())
                    });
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
                } else if config_id == "__reload_skills__" {
                    // TUI `/skills` 更新 `models.json` 后原地热刷新技能暴露策略，不改动激活模型
                    let _ = runtime.config.reload_from_disk(false);
                    guard.skill_policy = runtime.skill_policy();
                    guard.pending_disk_context_refresh = true;
                } else if config_id == "__reload_jev__" {
                    // TUI `/jev` 更新 `models.json` 后原地热同步 Jev 路由/审计开关并重建工具路由器
                    let _ = runtime.config.reload_from_disk(false);
                    let jev_cfg = runtime.jev_config();
                    guard.jev_routing_enabled = jev_cfg.routing.enabled;
                    guard.jev_audit_enabled = jev_cfg.audit.enabled;
                    guard.rebuild_tool_router(&runtime.tools);
                    guard.pending_disk_context_refresh = true;
                } else if config_id == "model" {
                    let found = runtime.config.with_registry(|reg| reg.find_or_derive(&value));
                    if let Some(new_model) = found {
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
                            runtime.config.with_registry_mut(|reg| {
                                reg.set_context_limit(&full_key, limit);
                            });
                            let launch_ref = runtime.config.launch();
                            let save_path = launch_ref.models_path.clone().or_else(|| {
                                (!launch_ref.ephemeral)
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
                    let opts = runtime.config.with_registry(|reg| {
                        reg.build_config_options(
                            &guard.model,
                            guard.thinking,
                            guard.mode.as_str(),
                        )
                    });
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
                    let opts = runtime.config.with_registry(|reg| {
                        reg.build_config_options(
                            &guard.model,
                            guard.thinking,
                            guard.mode.as_str(),
                        )
                    });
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
