//! 【内置内核】【单工具执行与事件上报】封装单次工具的前置权限校验、`ToolContext` 构建、
//! 计划同步、执行调度以及 ACP `ToolCall` / `ToolCallUpdate` 状态事件广播。

use std::path::PathBuf;
use std::sync::Arc;

use serde_json::Value;
use tokio::sync::{Mutex as AsyncMutex, mpsc, watch};

use crate::acp::{
    AcpEvent, ElicitationField, ElicitationFieldKind, ElicitationRequest, PlanItem, SessionUpdate,
};
use crate::kernel::goal::runtime::GoalRuntimeHandle;
use crate::kernel::personal::BotExecutionGuard;
use crate::kernel::session::freehand::terminal;
use crate::kernel::tools::history::{
    HISTORY_READ_TOOL_NAME, HISTORY_SEARCH_TOOL_NAME, SessionHistoryHandle,
};
use crate::kernel::tools::im::{CONFIRM_SEND_FILE, ImFileRequest, SEND_FILE_TOOL_NAME};
use crate::kernel::tools::{
    KernelRuntimeBridge, KernelTool, ToolContext, ToolOutput, UserSteerSignal,
};

use super::BuiltinSession;
use super::hooks::{JevAuditContext, PreflightDecision, preflight_tool_call_with_audit};
use super::jev_bridge::build_recent_dialogue_summary;
use super::loop_runner::LoopRuntime;

/// 【个人助手】【执行许可】把预检时的权限和执行环境绑定到单次调用，插话不会改变已审命令的运行方式。
#[derive(Default)]
pub(super) struct ToolPermit {
    pub(super) write_scope: crate::kernel::tools::path_guard::WriteScope,
    pub(super) bot_guard: Option<Arc<BotExecutionGuard>>,
    pub(super) isolated_shell: bool,
}

/// 【内置内核】【会话态前置权限审批】读取最新会话权限状态并接入可选 Jev 审计执行前置校验，
/// 若用户勾选永久放行则立即写回 `always_allowed_kinds`。
///
/// 参数:
/// - `runtime`: 共享内核运行依赖
/// - `session`: 目标会话状态锁
/// - `session_id`: 当前会话 ID
/// - `call_id`: 本次工具调用 ID
/// - `tool`: 目标工具实现
/// - `args`: 工具入参 JSON
///
/// 返回:
/// - 本次调用的执行许可或拒绝原因。
pub(super) async fn run_preflight_with_session(
    runtime: &LoopRuntime,
    session: &Arc<AsyncMutex<BuiltinSession>>,
    session_id: &str,
    call_id: &str,
    tool: &dyn KernelTool,
    args: &Value,
) -> Result<ToolPermit, ToolOutput> {
    let (signals, mut permit) = {
        let guard = session.lock().await;
        let signals = guard
            .active_turn
            .as_ref()
            .filter(|_| guard.bot_guard.is_some())
            .map(|turn| {
                let queues = &turn.queues;
                let steer = UserSteerSignal::new(
                    queues.subscribe_user_steer(),
                    queues.has_pending_user_steer(),
                );
                (steer, turn.cancel_tx.subscribe())
            });
        let permit = ToolPermit {
            bot_guard: guard.bot_guard.clone(),
            ..Default::default()
        };
        (signals, permit)
    };
    let check = check_permission(
        runtime,
        session,
        session_id,
        call_id,
        tool,
        args,
        &mut permit,
    );
    let decision = if let Some((steer, cancel)) = signals {
        super::bot_execution::responsive(check, steer, cancel, std::time::Duration::from_secs(300))
            .await
            .map_err(ToolOutput::err_text)?
    } else {
        check.await
    };
    match decision {
        PreflightDecision::Allow { .. } => Ok(permit),
        PreflightDecision::Block(reason) => Err(ToolOutput::err_text(reason)),
        // 【个人助手】【审批回执】只确认申请已提交，实际执行使用独立调用编号
        PreflightDecision::Queued { item_id, reason } => Err(ToolOutput::ok_text(format!(
            "<bot-review id=\"{item_id}\" state=\"pending\"/> 审批已提交，操作尚未执行。{reason}。仅此操作待确认，其他工具仍可用。请勿重试或轮询，以对应编号的执行结果为准。"
        ))),
    }
}

/// 【个人助手】【审批】接收环境、会话、工具和参数，写入本次许可并返回权限裁决。
async fn check_permission(
    runtime: &LoopRuntime,
    session: &Arc<AsyncMutex<BuiltinSession>>,
    session_id: &str,
    call_id: &str,
    tool: &dyn KernelTool,
    args: &Value,
    permit: &mut ToolPermit,
) -> PreflightDecision {
    let jev_cfg = runtime.jev_config();
    let evaluator = runtime.resolve_jev_evaluator();
    let bot_guard = &permit.bot_guard;
    let (mode, always_allowed, audit_enabled, cwd, recent_dialogue) = {
        let guard = session.lock().await;
        let want_audit = guard.jev_audit_enabled && evaluator.is_some();
        let dialogue = if want_audit {
            build_recent_dialogue_summary(&guard.tree, jev_cfg.routing.context_chars)
        } else {
            String::new()
        };
        (
            guard.mode,
            guard.always_allowed_kinds.clone(),
            want_audit,
            guard.cwd.clone(),
            dialogue,
        )
    };
    // 【内置内核】【外发审批】不向无通道或只读会话发起文件确认
    let file = if tool.name() == SEND_FILE_TOOL_NAME {
        if runtime.im_runtime.is_none() {
            return PreflightDecision::Block("当前会话没有可用的文件发送通道".into());
        }
        if mode == super::hooks::ExecutionMode::Plan {
            return PreflightDecision::Block("只读模式禁止发送文件".into());
        }
        match ImFileRequest::parse(args, cwd.as_ref()) {
            Ok(request) => Some(request),
            Err(error) => return PreflightDecision::Block(error.into()),
        }
    } else {
        None
    };
    if bot_guard.is_some()
        && mode == super::hooks::ExecutionMode::Plan
        && tool.effective_risk(args).is_mutating()
    {
        return PreflightDecision::Block("当前为只读模式，禁止修改或执行命令".into());
    }
    if let Some(bg) = bot_guard {
        use crate::kernel::personal::BotPreflightOutcome;
        match bg.preflight_at(cwd.as_ref(), session_id, tool, args) {
            BotPreflightOutcome::Allow => {
                // 【个人助手】【命令隔离】受限请求自动通过时只能使用隔离副本，显式批准走原命令
                permit.isolated_shell = tool.name() == "bash" && !bg.direct_shell(cwd.as_ref());
                return PreflightDecision::Allow {
                    remember_kind: None,
                };
            }
            BotPreflightOutcome::Deny(reason) => {
                return PreflightDecision::Block(reason);
            }
            BotPreflightOutcome::QueuedToInbox { item_id, reason } => {
                return PreflightDecision::Queued { item_id, reason };
            }
            BotPreflightOutcome::FallbackInteractive => {
                if let Some(file) = file {
                    return confirm_file_send(runtime, session_id, call_id, file).await;
                }
                // 【个人助手】【明确审批】按策略要求逐次确认，不能被会话的通用自动放行模式覆盖
                let request =
                    super::bot_approval::permission_request(session_id, call_id, tool, args);
                return if runtime.host.request_permission(request).await.as_deref()
                    == Some("allow_once")
                {
                    PreflightDecision::Allow {
                        remember_kind: None,
                    }
                } else {
                    PreflightDecision::Block("未获得本次操作的授权".into())
                };
            }
        }
    }
    // 【文件工具】【本次授权】只读会话不探测文件，Bot 沿用独立权限检查及默认工作区限制
    if mode != super::hooks::ExecutionMode::Plan {
        permit.write_scope = match super::write_permission::inspect(
            cwd.as_ref(),
            tool.name(),
            args,
            runtime.worker_depth,
        ) {
            Ok(scope) => scope,
            Err(reason) => return PreflightDecision::Block(reason),
        };
    }
    let mut effective_audit_cfg = jev_cfg.audit;
    effective_audit_cfg.enabled = audit_enabled;
    let jev_audit = evaluator
        .as_deref()
        .filter(|_| audit_enabled)
        .map(|eval| JevAuditContext {
            evaluator: eval,
            config: &effective_audit_cfg,
            cwd: &cwd,
            recent_dialogue: &recent_dialogue,
            event_tx: Some(&runtime.event_tx),
        });
    let decision = preflight_tool_call_with_audit(
        session_id,
        call_id,
        tool,
        args,
        mode,
        &always_allowed,
        runtime.host.as_ref(),
        jev_audit,
        permit.write_scope.external(),
    )
    .await;
    if let PreflightDecision::Allow {
        remember_kind: Some(ref kind),
    } = decision
    {
        session
            .lock()
            .await
            .always_allowed_kinds
            .insert(kind.clone());
    }
    decision
}

/// 【内置内核】【外发审批】通过 `runtime` 向会话 `session_id` 展示调用 `call_id` 的文件请求 `file`，返回本次审批结果。
async fn confirm_file_send(
    runtime: &LoopRuntime,
    session_id: &str,
    call_id: &str,
    file: ImFileRequest,
) -> PreflightDecision {
    // 1. 【内置内核】【外发审批】展示实际路径和随附文字，默认拒绝
    let mut message = format!("待发送文件：{}", file.path.display());
    if let Some(caption) = file.caption {
        message.push_str(&format!("\n随附说明：{caption}"));
    }
    let request = ElicitationRequest {
        rpc_id: Value::String(format!("send_file_{call_id}")),
        session_id: session_id.to_owned(),
        elicitation_id: call_id.to_owned(),
        mode: "form".into(),
        message,
        url: None,
        fields: vec![ElicitationField {
            key: CONFIRM_SEND_FILE.into(),
            title: "允许将此文件发送到当前会话吗？".into(),
            description: String::new(),
            required: true,
            kind: ElicitationFieldKind::Boolean { default: false },
            other_key: None,
            other_title: String::new(),
        }],
    };

    // 2. 【内置内核】【外发审批】仅接受本次明确的肯定答复
    if let Some(answer) = runtime.host.request_elicitation(request).await
        && answer.action == "accept"
        && answer
            .content
            .as_ref()
            .and_then(|v| v[CONFIRM_SEND_FILE].as_bool())
            == Some(true)
    {
        PreflightDecision::Allow {
            remember_kind: None,
        }
    } else {
        PreflightDecision::Block("未获确认，文件未发送".into())
    }
}

/// 【内置内核】【执行已放行工具】更新召回计数与最新计划缓存，构建上下文运行工具并推送终态事件。
///
/// 参数:
/// - `runtime`: 共享内核运行依赖
/// - `session`: 目标会话状态锁
/// - `session_id`: 当前会话 ID
/// - `cwd`: 当前工作目录
/// - `call_id`: 本次工具调用 ID
/// - `name`: 工具名称
/// - `args`: 工具入参 JSON
/// - `tool`: 目标工具实现
/// - `permit`: 本次预检的权限快照
/// - `goal_runtime`: 可选 Goal 运行时句柄
/// - `history_handle`: 可选会话历史检索句柄
/// - `runtime_bridge`: 可选会话控制面桥接
/// - `user_steer`: 绑定当前执行起点的插话监听句柄
/// - `cancel`: 回合取消信号监听端
///
/// 返回:
/// - `ToolOutput`
#[allow(clippy::too_many_arguments)]
pub(super) async fn run_approved_tool(
    runtime: &LoopRuntime,
    session: &Arc<AsyncMutex<BuiltinSession>>,
    session_id: &str,
    cwd: &str,
    call_id: &str,
    name: &str,
    args: Value,
    tool: Arc<dyn KernelTool>,
    permit: ToolPermit,
    goal_runtime: Option<GoalRuntimeHandle>,
    history_handle: Option<SessionHistoryHandle>,
    runtime_bridge: Option<Arc<dyn KernelRuntimeBridge>>,
    user_steer: UserSteerSignal,
    cancel: watch::Receiver<bool>,
) -> ToolOutput {
    if name != HISTORY_SEARCH_TOOL_NAME
        && name != HISTORY_READ_TOOL_NAME
        && let Some(ref hh) = history_handle
    {
        hh.recall_tracker().record_non_history_tool();
    }
    if name == "update_plan" {
        capture_latest_plan(session, &args).await;
    }
    let ToolPermit {
        bot_guard,
        isolated_shell,
        write_scope,
    } = permit;
    if !write_scope.external().is_empty() {
        let state = session.lock().await;
        if state.bot_guard.is_some() || state.mode == super::hooks::ExecutionMode::Plan {
            let out = ToolOutput::err_text("会话权限已变化，已取消工作区外写入");
            emit_tool_finish(&runtime.event_tx, session_id, call_id, &out);
            return out;
        }
    }
    if matches!(name, "bot_self" | "bot_items") {
        // 【个人助手】【复核绑定】等待审批或排队期间若已解绑或切换，旧工具不得继续使用其捕获的档案
        let state = session.lock().await;
        let current = bot_guard
            .as_ref()
            .is_some_and(|g| g.owner_request && state.active_bot_id.as_ref() == Some(&g.bot_id))
            && state
                .tool_router
                .get(name)
                .is_some_and(|entry| Arc::ptr_eq(&entry.tool, &tool));
        if !current {
            let out = ToolOutput::err_text("Bot 绑定或权限已变化，请重新发起操作");
            emit_tool_finish(&runtime.event_tx, session_id, call_id, &out);
            return out;
        }
    }
    // 【个人助手】【开始执行】只有通过预检的 Bot 调用才显示工具卡，异步批准后也从这里开始
    let final_write = terminal::is_write(name, &args);
    if bot_guard.is_some() && !final_write {
        emit_tool_start(
            &runtime.event_tx,
            session_id,
            call_id,
            name,
            &tool.title_for_args(&args),
            tool.acp_kind(),
            "in_progress",
            &args,
            None,
        );
    }
    let mut ctx = build_tool_context(
        runtime,
        session_id,
        cwd,
        call_id,
        goal_runtime,
        history_handle,
        runtime_bridge,
        Some(user_steer),
        cancel,
    );
    ctx.write_scope = write_scope;
    if let Some(ref bg) = bot_guard {
        if name == "worker"
            && let Some(bridge) = ctx.worker_bridge.take()
        {
            let readonly = session.lock().await.mode == super::hooks::ExecutionMode::Plan;
            ctx.worker_bridge = Some(Arc::new(
                crate::kernel::personal::worker_access::ScopedWorkers {
                    bridge,
                    guard: Arc::clone(bg),
                    parent: session_id.to_owned(),
                    cwd: ctx.cwd.clone(),
                    readonly,
                },
            ));
        }
        for (k, v) in bg.resolve_injected_env() {
            if !ctx.extra_env.iter().any(|(ek, _)| ek == &k) {
                ctx.extra_env.push((k, v));
            }
        }
    }
    if name == "worker"
        && bot_guard.is_none()
        && let Some(bridge) = ctx.worker_bridge.take()
    {
        // 1. 【子代理】【读取授权】从派发会话读取当前权限，避免共享宿主沿用其他标签的启动模式
        use crate::worker::bridge::{SessionPermissions, SessionWorkers};
        let parent = session.lock().await;
        ctx.worker_bridge = Some(Arc::new(SessionWorkers {
            bridge,
            permissions: SessionPermissions {
                mode: parent.mode,
                allowed_kinds: parent.always_allowed_kinds.clone(),
            },
        }));
    }
    let update_profile = name == "bot_self" && tool.effective_risk(&args).is_mutating();
    // 【个人助手】【搜索托管】独立恢复的审批没有回合桥接，仍由审批流程接收执行结果
    let can_handoff = bot_guard.is_none() || ctx.runtime_bridge.is_some();
    let mut out = if can_handoff
        && crate::kernel::tools::background::BackgroundTaskManager::supports_search(name, call_id)
    {
        // 【后台托管】【独立取消】外层等待负责前台取消，移交后检索只跟随后台任务的生命周期
        let (lifetime, independent) = watch::channel(false);
        let cancel = std::mem::replace(&mut ctx.cancel, independent);
        let steer = ctx.user_steer.take().expect("工具执行已绑定插话监听");
        let search_tool = Arc::clone(&tool);
        let search_guard = bot_guard.clone();
        let id = call_id.to_owned();
        let input = args.clone();
        runtime
            .background_tasks
            .wait_search(
                session_id,
                call_id,
                tool.as_ref(),
                args,
                ctx.cwd.clone(),
                cancel,
                steer,
                Box::pin(async move {
                    let _lifetime = lifetime;
                    let search = search_tool.execute(&id, input, ctx);
                    let Some(guard) = search_guard else {
                        return search.await;
                    };
                    // 【个人助手】【搜索回报】后台日志和完成通知写入前脱敏，移交不重置原执行时限
                    let mut result =
                        tokio::time::timeout(std::time::Duration::from_secs(30), search)
                            .await
                            .unwrap_or_else(|_| {
                                ToolOutput::err_text("操作等待超时，请检查状态，勿重复提交")
                            });
                    guard.redact_tool_output(&mut result);
                    result
                }),
            )
            .await
    } else if bot_guard.is_some() {
        super::bot_execution::execute(tool.as_ref(), call_id, args, ctx, isolated_shell).await
    } else {
        if name == "bash"
            && !call_id.contains("__cm_")
            && let Some(manager) = ctx.background_tasks.as_mut()
        {
            manager.manual_shell = true;
        }
        tool.execute(call_id, args, ctx).await
    };
    if let Some(ref bg) = bot_guard {
        if update_profile
            && !out.is_error
            && crate::kernel::personal::session_binding::refresh_after_edit(session, bg)
                .await
                .is_err()
        {
            out = ToolOutput::ok_text("档案已保存，当前会话刷新失败，请重新连接，勿重复写入");
        }
        bg.redact_tool_output(&mut out);
    }
    // 【上下文自管理】【时间线】成功写入只更新上下文用量，失败时显示错误并交给模型处理
    if !final_write {
        emit_tool_finish(&runtime.event_tx, session_id, call_id, &out);
    } else if out.is_error {
        emit_tool_start(
            &runtime.event_tx,
            session_id,
            call_id,
            name,
            "上下文压缩失败",
            "other",
            "failed",
            &Value::Null,
            Some(out.display_output.clone()),
        );
    }
    out
}

/// 组装传给工具实现的运行上下文，绑定流式输出增量回调、记忆目录与会话控制面桥接。
#[allow(clippy::too_many_arguments)]
pub(super) fn build_tool_context(
    runtime: &LoopRuntime,
    session_id: &str,
    cwd: &str,
    call_id: &str,
    goal_runtime: Option<GoalRuntimeHandle>,
    session_history: Option<SessionHistoryHandle>,
    runtime_bridge: Option<Arc<dyn KernelRuntimeBridge>>,
    user_steer: Option<UserSteerSignal>,
    cancel: watch::Receiver<bool>,
) -> ToolContext {
    let tx = runtime.event_tx.clone();
    let sid = session_id.to_string();
    let cid = call_id.to_string();
    let on_output_delta: Arc<dyn Fn(String) + Send + Sync> = Arc::new(move |chunk: String| {
        if !chunk.is_empty() {
            let _ = tx.send(AcpEvent::Update {
                session_id: sid.clone(),
                update: SessionUpdate::ToolCallOutputDelta {
                    call_id: cid.clone(),
                    chunk,
                },
            });
        }
    });
    ToolContext {
        session_id: session_id.to_string(),
        cwd: PathBuf::from(cwd),
        write_scope: Default::default(),
        extra_env: runtime.extra_env.clone(),
        file_locks: Arc::clone(&runtime.file_locks),
        cancel,
        user_steer,
        on_output_delta,
        host: Arc::clone(&runtime.host),
        background_tasks: Some(runtime.background_tasks.clone()),
        goal_runtime,
        session_history,
        memories_dir: Some(runtime.memories_dir.clone()),
        runtime_bridge,
        worker_bridge: runtime.worker_bridge.clone(),
        web_runtime: Some(Arc::clone(&runtime.web_runtime)),
        im_runtime: runtime.im_runtime.clone(),
        worker_depth: runtime.worker_depth,
    }
}

/// 从 `update_plan` 工具参数中同步提取并缓存当前最新任务清单。
async fn capture_latest_plan(session: &Arc<AsyncMutex<BuiltinSession>>, args: &Value) {
    let Some(arr) = args["items"].as_array() else {
        return;
    };
    let items: Vec<PlanItem> = arr
        .iter()
        .filter_map(|v| {
            let content = v["content"].as_str()?.trim();
            if content.is_empty() {
                return None;
            }
            let status = v["status"].as_str().unwrap_or("pending").to_string();
            Some(PlanItem {
                content: content.to_string(),
                status,
            })
        })
        .collect();
    session.lock().await.latest_plan = items;
}

/// 广播工具调用初始卡片事件至前端时间线。
#[allow(clippy::too_many_arguments)]
pub(super) fn emit_tool_start(
    tx: &mpsc::UnboundedSender<AcpEvent>,
    session_id: &str,
    call_id: &str,
    name: &str,
    title: &str,
    kind: &str,
    status: &str,
    args: &Value,
    output: Option<String>,
) {
    let _ = tx.send(AcpEvent::Update {
        session_id: session_id.to_string(),
        update: SessionUpdate::ToolCall {
            call_id: call_id.to_string(),
            name: name.to_string(),
            title: title.to_string(),
            kind: kind.to_string(),
            status: status.to_string(),
            raw_input: Some(args.clone()),
            output,
            diffs: Vec::new(),
            images: Vec::new(),
        },
    });
}

/// 广播工具执行完成或转后台后的状态更新事件至前端时间线。
pub(super) fn emit_tool_finish(
    tx: &mpsc::UnboundedSender<AcpEvent>,
    session_id: &str,
    call_id: &str,
    out: &ToolOutput,
) {
    // 【后台托管】【事件顺序】托管器已在接管时发布运行状态，此处重复发布会覆盖快速完成的终态
    if out.keep_open {
        return;
    }
    let status = if out.is_error { "failed" } else { "completed" };
    let _ = tx.send(AcpEvent::Update {
        session_id: session_id.to_string(),
        update: SessionUpdate::ToolCallUpdate {
            call_id: call_id.to_string(),
            name: None,
            title: None,
            kind: None,
            status: Some(status.into()),
            raw_input: None,
            output: Some(out.display_output.clone()),
            diffs: out.diffs.clone(),
            images: out.images.clone(),
        },
    });
}
