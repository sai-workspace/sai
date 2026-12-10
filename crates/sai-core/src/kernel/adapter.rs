//! 【内置内核】【ACP 事件协议适配层】将前端下发的全部 `AcpCommand` 调度至内置多会话运行时，
//! 并将内核流式输出、权限审批、表单提问、斜杠指令（`/compact`/`/tree`/`/fork`/`/session`）
//! 双向映射为标准 `AcpEvent`。

use std::collections::HashMap;
use std::sync::Arc;

use tokio::sync::{Mutex as AsyncMutex, mpsc, watch};

use crate::acp::{AcpCommand, AcpEvent, SessionUpdate};

use super::BuiltinLaunchConfig;
use super::adapter_commands::{handle_kernel_slash_command, is_kernel_slash_command};
pub use super::adapter_host::AdapterHost;
use super::adapter_prompt_inspect::{build_user_llm_message, emit_session_ready_bundle};
use super::agent::hooks::ExecutionMode;
use super::agent::loop_runner::{
    LoopRuntime, persist_entry_best_effort, run_agent_turn, run_agent_turn_with_options,
};
use super::agent::runtime_config::SharedRuntimeConfig;
use super::agent::{ActiveTurnHandle, BuiltinSession, QueuedPromptEntry, TurnQueues};
use super::ai::{LlmClient, ThinkingLevel};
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
    let default_parent_session = launch
        .parent_session_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let custom_web_runtime = launch.web_runtime.clone();
    let default_bot_id = launch.default_bot_id.clone();
    let personal_scheduler = match launch.personal_root.clone() {
        Some(root) => super::personal::BotRuntimeScheduler::new(
            super::personal::BotStore::new(root.join("bots")),
            super::personal::InboxStore::new(root.join("inbox.json")),
            super::personal::SecretsBroker::new(root.join("secrets.vault.json")),
        ),
        None => super::personal::BotRuntimeScheduler::default_scheduler(),
    };
    let config = SharedRuntimeConfig::new(launch);
    let web_runtime = custom_web_runtime.unwrap_or_else(|| {
        Arc::new(crate::kernel::tools::web::WebRuntime::from_shared_config(
            config.clone(),
        ))
    });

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
        web_runtime,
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
                        let mut guard = sess.lock().await;
                        let sid = guard.tree.header.id.clone();
                        guard.cancel_active_turn();
                        guard.cancel_pending_title();
                        guard.cancel_pending_btw();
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
                let tree = SessionTree::new(eff_cwd.clone(), default_parent_session.clone());
                let sid = tree.header.id.clone();
                // 延迟至首条实质消息或目标写入时再创建 JSONL 文件，避免空会话污染磁盘与历史列表
                let file_path = None;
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
                    if let Some(ref bot_id) = default_bot_id
                        && let Err(err) = super::personal::apply_bot_to_session(
                            &mut g,
                            &personal_scheduler,
                            Some(bot_id),
                            super::personal::AutomationKind::Routine,
                            None,
                            false,
                        )
                    {
                        let _ = event_tx.send(AcpEvent::Error(format!(
                            "启动绑定默认 Bot `{bot_id}` 失败：{err}"
                        )));
                    }
                }
                let effective_mode = sess.lock().await.mode.as_str().to_owned();
                sessions.insert(sid.clone(), sess);
                runtime.config.with_registry(|reg| {
                    emit_session_ready_bundle(
                        &event_tx,
                        reg,
                        &sid,
                        &model,
                        thinking,
                        &effective_mode,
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
            AcpCommand::AskBtw { btw_id, session_id, question } => {
                if let Some(sess) = sessions.get(&session_id).cloned() {
                    super::agent::btw_driver::spawn_btw_request(runtime.clone(), sess, session_id, btw_id, question);
                } else {
                    let _ = event_tx.send(AcpEvent::BtwFinished {
                        btw_id, session_id, usage: None, error: Some("当前内置会话尚未就绪，无法发起旁路追问".into()), cancelled: false,
                    });
                }
            }
            AcpCommand::CancelBtw { btw_id, session_id } => {
                if let Some(sess) = sessions.get(&session_id).cloned() {
                    tokio::spawn(async move {
                        super::agent::btw_driver::cancel_btw_request(&sess, btw_id).await;
                    });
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
                if config_id == "__bind_bot__" {
                    let req_bot = value.trim();
                    let target = (!req_bot.is_empty()).then_some(req_bot);
                    match super::personal::apply_bot_to_session_with_tools(
                        &mut guard,
                        &personal_scheduler,
                        target,
                        super::personal::AutomationKind::Routine,
                        None,
                        false,
                        &runtime.tools,
                    ) {
                        Ok(Some(profile)) => {
                            let mode_str = guard.mode.as_str().to_owned();
                            let _ = event_tx.send(AcpEvent::Update {
                                session_id: session_id.clone(),
                                update: SessionUpdate::CurrentMode(mode_str),
                            });
                            let _ = event_tx.send(AcpEvent::Update {
                                session_id: session_id.clone(),
                                update: SessionUpdate::SessionTitle(format!(
                                    "Bot: {}",
                                    profile.config.name
                                )),
                            });
                            updated = true;
                        }
                        Ok(None) => {
                            updated = true;
                        }
                        Err(err) => {
                            let _ = event_tx.send(AcpEvent::Error(format!(
                                "切换 Personal Bot 失败：{err}"
                            )));
                        }
                    }
                } else if config_id == "__reload_models__" {
                    // /connect 保存新供应商后原地热重载共享配置，不丢失当前会话上下文
                    let _ = runtime.config.reload_from_disk(false);
                    let target = runtime.config.with_registry(|reg| {
                        (!value.trim().is_empty())
                            .then(|| reg.find_or_derive(&value))
                            .flatten()
                            .unwrap_or_else(|| reg.default_model())
                    });
                    super::adapter_prompt_inspect::apply_session_model_switch(
                        &runtime,
                        &store,
                        &event_tx,
                        &session_id,
                        &mut guard,
                        target,
                        !value.trim().is_empty(),
                    );
                    updated = true;
                } else if super::adapter_prompt_inspect::apply_runtime_reload_option(
                    &config_id,
                    &mut guard,
                    &runtime,
                ) {
                    // 磁盘配置原地热重载（skills / jev / prompt / tools）；切回 Direct 时清理活跃 JS Cell
                    if config_id == "__reload_tools__"
                        && guard.tool_policy.mode == super::tools::exposure::ToolMode::Direct
                    {
                        let cm = guard.code_mode.clone();
                        drop(guard);
                        cm.shutdown_all().await;
                        continue;
                    }
                } else if config_id == "model" {
                    let found = runtime.config.with_registry(|reg| reg.find_or_derive(&value));
                    if let Some(new_model) = found {
                        super::adapter_prompt_inspect::apply_session_model_switch(
                            &runtime,
                            &store,
                            &event_tx,
                            &session_id,
                            &mut guard,
                            new_model,
                            true,
                        );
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
                            if let Some(path) =
                                super::adapter_prompt_inspect::resolve_models_save_path(&runtime)
                            {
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
                } else if super::adapter_prompt_inspect::apply_session_title_option(
                    &config_id,
                    &value,
                    &runtime,
                    &event_tx,
                ) {
                    // `auto_title` / `title_model` 已在辅助函数内更新内存配置并持久化至 `models.json`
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
