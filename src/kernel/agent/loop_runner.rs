//! 【内置内核】【双层 Agent Loop】参考 pi `agent-loop.ts` 实现外层 `followUp` 循环 +
//! 内层工具执行与 `steer` 插话循环、自动上下文压缩、截断工具调用保护以及并发/串行工具调度。

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::Value;
use tokio::sync::{Mutex as AsyncMutex, mpsc, watch};
use tokio::task::JoinSet;

use crate::acp::{AcpEvent, PlanItem, SessionUpdate, ThreadGoalStatus};
use crate::kernel::ai::{
    CacheRetention, ContentBlock, LlmClient, LlmContext, LlmMessage, LlmUsage, StopReason,
    StreamDelta, StreamOptions,
};
use crate::kernel::goal::accounting::{
    ActiveGoalStopReason, BudgetLimitedGoalDisposition, is_usage_limit_error,
};
use crate::kernel::goal::runtime::GoalRuntimeHandle;
use crate::kernel::session::compaction::{
    CompactionOutput, CompactionRunContext, CompactionSettings, is_context_overflow_error,
    run_compaction_with_context, should_auto_compact,
};
use crate::kernel::session::jsonl_store::JsonlSessionStore;
use crate::kernel::session::microcompact::{
    DEFAULT_IDLE_MICROCOMPACT_MINUTES, MicroCompactMode, PRESSURE_MICROCOMPACT_RATIO,
    build_emergency_snip_compaction, plan_image_only_offload, plan_microcompact,
};
use crate::kernel::session::{SessionEntry, SessionEntryKind, generate_entry_id};
use crate::kernel::tools::background::BackgroundTaskManager;
use crate::kernel::tools::file_lock::FileLockTable;
use crate::kernel::tools::history::{
    HISTORY_READ_TOOL_NAME, HISTORY_SEARCH_TOOL_NAME, SessionHistoryHandle,
};
use crate::kernel::tools::{
    InteractiveHost, KernelTool, ToolContext, ToolExecutionMode, ToolOutput, ToolRegistry,
};

use super::hooks::{PreflightDecision, preflight_tool_call};
use super::prompt::build_system_prompt;
use super::{BuiltinSession, QueuedPromptEntry, TurnQueues};

/// 驱动单个内置回合所需的全部共享依赖。
#[derive(Clone)]
pub struct LoopRuntime {
    pub llm: Arc<dyn LlmClient>,
    pub tools: Arc<ToolRegistry>,
    pub host: Arc<dyn InteractiveHost>,
    pub file_locks: Arc<FileLockTable>,
    pub background_tasks: BackgroundTaskManager,
    pub store: Option<JsonlSessionStore>,
    pub event_tx: mpsc::UnboundedSender<AcpEvent>,
    pub extra_env: Vec<(String, String)>,
    pub compaction: CompactionSettings,
    /// 可选显式配置的单个指令文件路径（未配置时不读取任何指令文件）
    pub instruction_file: Option<PathBuf>,
}

/// 【内置内核】【执行双层 Agent 回合】处理一次用户输入、多轮工具调用、运行中插话与自动压缩，
/// 并在结束时结算全部在途 `prompt_id`。
///
/// 参数:
/// - `runtime`: 共享内核运行依赖
/// - `session`: 目标会话共享状态锁
/// - `initial_prompt`: 首条用户输入（含 `prompt_id`）
/// - `queues`: 共享 `steer`/`follow_up` 双队列
/// - `cancel`: 回合取消监听通道
pub async fn run_agent_turn(
    runtime: LoopRuntime,
    session: Arc<AsyncMutex<BuiltinSession>>,
    initial_prompt: QueuedPromptEntry,
    queues: Arc<TurnQueues>,
    cancel: watch::Receiver<bool>,
) {
    run_agent_turn_with_options(runtime, session, initial_prompt, queues, cancel, false).await;
}

/// 【内置内核】【带目标续跑标记执行双层 Agent 回合】支持普通用户回合与 Goal 自动续跑回合（`is_auto_goal_turn = true`）。
pub async fn run_agent_turn_with_options(
    runtime: LoopRuntime,
    session: Arc<AsyncMutex<BuiltinSession>>,
    initial_prompt: QueuedPromptEntry,
    queues: Arc<TurnQueues>,
    cancel: watch::Receiver<bool>,
    is_auto_goal_turn: bool,
) {
    let mut settled_prompt_ids: Vec<u64> = vec![initial_prompt.prompt_id];
    let mut total_usage = LlmUsage::default();
    let mut final_stop_reason = "end_turn".to_string();
    let turn_id = format!("turn-{}", generate_entry_id());

    // 1. 持久化首条用户消息并在首次对话时推导会话标题，同时检查超期闲置 0-LLM 微压缩与初始化 Goal 基线
    let (session_id, goal_runtime, history_handle, initial_mode, initial_goal, was_idle_expired) = {
        let mut guard = session.lock().await;
        let idle_expired = guard.last_activity_at.elapsed()
            >= Duration::from_secs(DEFAULT_IDLE_MICROCOMPACT_MINUTES * 60);
        guard.last_activity_at = Instant::now();
        let sid = guard.tree.header.id.clone();
        let had_title = !guard.tree.derived_title().is_empty();
        let entry = guard.tree.append(SessionEntryKind::Message {
            message: initial_prompt.message,
        });
        persist_entry_best_effort(&runtime.store, guard.file_path.as_deref(), &entry);
        if !had_title && !is_auto_goal_turn {
            let derived = guard.tree.derived_title();
            if !derived.is_empty() {
                let info_entry = guard.tree.append(SessionEntryKind::SessionInfo {
                    title: derived.clone(),
                });
                persist_entry_best_effort(&runtime.store, guard.file_path.as_deref(), &info_entry);
                let _ = runtime.event_tx.send(AcpEvent::Update {
                    session_id: sid.clone(),
                    update: SessionUpdate::SessionTitle(derived),
                });
            }
        }
        (
            sid,
            guard.goal_runtime.clone(),
            guard.history_handle.clone(),
            guard.mode,
            guard.tree.build_context().goal,
            idle_expired,
        )
    };
    if let Some(hh) = &history_handle {
        hh.recall_tracker().reset_turn();
    }
    if was_idle_expired {
        maybe_idle_microcompact(&runtime, &session, &session_id).await;
    }

    // 1.5 Goal 回合开始钩子（对标 Codex `on_turn_start`：Plan 模式暂停计费，Active/BudgetLimited 绑定本回合）
    if let Some(gr) = &goal_runtime {
        let accounting = gr.accounting();
        if let Ok(_permit) = accounting.turn_start_permit().await {
            accounting.start_turn(&turn_id, initial_mode, &total_usage, is_auto_goal_turn);
            if initial_mode == super::hooks::ExecutionMode::Plan {
                accounting.clear_current_turn_goal();
            } else if let Some(goal) = initial_goal
                && matches!(
                    goal.status,
                    ThreadGoalStatus::Active | ThreadGoalStatus::BudgetLimited
                )
            {
                accounting.mark_turn_goal_active(&turn_id, goal.goal_id);
            }
        }
    }

    let mut pending_messages: Vec<QueuedPromptEntry> = queues.drain_steering();

    // 2. 外层循环：无工具调用且无插话时检查 follow-up 队列，支持无缝续跑
    'outer: loop {
        let mut has_more_tool_calls = true;
        let mut overflow_compacted = false;

        // 3. 内层循环：持续推进工具调用与中途 steer 插话
        while has_more_tool_calls || !pending_messages.is_empty() {
            if *cancel.borrow() {
                final_stop_reason = "cancelled".into();
                break 'outer;
            }

            // 3.1 注入中途插话或后续消息至会话历史
            if !pending_messages.is_empty() {
                let mut guard = session.lock().await;
                for item in pending_messages.drain(..) {
                    settled_prompt_ids.push(item.prompt_id);
                    let entry = guard.tree.append(SessionEntryKind::Message {
                        message: item.message,
                    });
                    persist_entry_best_effort(&runtime.store, guard.file_path.as_deref(), &entry);
                }
            }

            // 3.2 在发起 LLM 调用前检查是否达到自动压缩阈值
            maybe_auto_compact(&runtime, &session, &session_id, cancel.clone()).await;
            if *cancel.borrow() {
                final_stop_reason = "cancelled".into();
                break 'outer;
            }

            // 3.3 拍取本轮快照（模型、思考等级、模式、工作目录、上下文消息）
            let (model, thinking, cwd, context_messages, context_window, mode) = {
                let guard = session.lock().await;
                let built = guard.tree.build_context();
                (
                    guard.model.clone(),
                    guard.thinking,
                    guard.cwd.clone(),
                    built.messages,
                    guard.model.effective_context_window(),
                    guard.mode,
                )
            };
            let system_prompt = build_system_prompt(
                &cwd,
                &runtime.tools.names(),
                mode,
                runtime.instruction_file.as_deref(),
            );
            let llm_ctx = LlmContext {
                system_prompt,
                messages: context_messages,
                tools: runtime.tools.schemas(),
            };
            let effective_thinking = model.clamp_thinking(thinking);
            let stream_opts = StreamOptions {
                thinking_level: effective_thinking,
                max_tokens: Some(model.max_tokens),
                temperature: None,
                session_id: Some(session_id.clone()),
                cache_retention: CacheRetention::Short,
                api_key: None,
            };

            // 3.4 启动流式增量转发任务并调用 LLM
            let (delta_tx, mut delta_rx) = mpsc::unbounded_channel::<StreamDelta>();
            let fwd_tx = runtime.event_tx.clone();
            let fwd_sid = session_id.clone();
            let fwd_task = tokio::spawn(async move {
                while let Some(delta) = delta_rx.recv().await {
                    let update = match delta {
                        StreamDelta::Text(t) => SessionUpdate::AgentMessageChunk(t),
                        StreamDelta::Thinking(t) => SessionUpdate::AgentThoughtChunk(t),
                        StreamDelta::ToolCallStart { .. } => continue,
                    };
                    let _ = fwd_tx.send(AcpEvent::Update {
                        session_id: fwd_sid.clone(),
                        update,
                    });
                }
            });

            let assistant_msg = runtime
                .llm
                .stream(&model, &llm_ctx, &stream_opts, Some(delta_tx), cancel.clone())
                .await;
            let _ = fwd_task.await;

            // 3.5 记录助手消息、汇总用量、更新 Goal 账本并上报上下文窗口占用
            total_usage.accumulate(&assistant_msg.usage);
            if let Some(gr) = &goal_runtime {
                let accounting = gr.accounting();
                let _ = accounting.record_token_usage(&turn_id, &total_usage);
                let has_non_empty = !assistant_msg.joined_text().trim().is_empty()
                    || assistant_msg.content.iter().any(|b| {
                        matches!(b, ContentBlock::Thinking { thinking, .. } if !thinking.trim().is_empty())
                    });
                accounting.record_assistant_step(
                    &turn_id,
                    has_non_empty,
                    !assistant_msg.tool_calls().is_empty(),
                );
            }
            let used_ctx = assistant_msg.usage.context_tokens();
            {
                let mut guard = session.lock().await;
                let entry = guard.tree.append(SessionEntryKind::Message {
                    message: LlmMessage::Assistant(assistant_msg.clone()),
                });
                persist_entry_best_effort(&runtime.store, guard.file_path.as_deref(), &entry);
                let reported_used = if used_ctx > 0 {
                    used_ctx
                } else {
                    guard.tree.estimate_context_tokens()
                };
                let _ = runtime.event_tx.send(AcpEvent::Update {
                    session_id: session_id.clone(),
                    update: SessionUpdate::Usage {
                        used: reported_used,
                        size: context_window,
                    },
                });
            }

            // 3.6 处理错误或取消终止
            if assistant_msg.stop_reason == StopReason::Aborted || *cancel.borrow() {
                final_stop_reason = "cancelled".into();
                break 'outer;
            }
            if assistant_msg.stop_reason == StopReason::Error {
                let err_text = assistant_msg
                    .error_message
                    .clone()
                    .unwrap_or_else(|| "模型调用发生未知错误".into());
                // 若因单次上下文超限被接口拒收，自动触发一次紧急压缩并重试（避免长程目标中途夭折）
                if !overflow_compacted
                    && is_context_overflow_error(&err_text)
                    && force_compact_now(&runtime, &session, &session_id, cancel.clone()).await
                {
                    overflow_compacted = true;
                    has_more_tool_calls = true;
                    continue;
                }
                final_stop_reason = "error".into();
                if let Some(gr) = &goal_runtime {
                    let stop_reason = if is_usage_limit_error(&err_text) {
                        ActiveGoalStopReason::UsageLimit
                    } else {
                        ActiveGoalStopReason::TurnError
                    };
                    let _ = gr.stop_active_goal_for_turn(&turn_id, stop_reason).await;
                }
                let _ = runtime.event_tx.send(AcpEvent::Error(err_text));
                break 'outer;
            }
            overflow_compacted = false;

            // 3.7 执行工具调用批次（若存在）
            let tool_calls = assistant_msg.tool_calls();
            has_more_tool_calls = false;
            if !tool_calls.is_empty() {
                let batch_terminate = if assistant_msg.stop_reason == StopReason::Length {
                    fail_truncated_tool_calls(&runtime, &session, &session_id, &tool_calls).await;
                    false
                } else {
                    execute_tool_batch(
                        &runtime,
                        &session,
                        &session_id,
                        &turn_id,
                        &cwd,
                        &tool_calls,
                        goal_runtime.as_ref(),
                        history_handle.as_ref(),
                        cancel.clone(),
                    )
                    .await
                };
                has_more_tool_calls = !batch_terminate;
            } else {
                final_stop_reason = assistant_msg.stop_reason.as_acp_str().into();
            }

            if *cancel.borrow() {
                final_stop_reason = "cancelled".into();
                break 'outer;
            }

            // 3.8 拉取本轮工具执行期间用户发来的 steer 插话
            pending_messages = queues.drain_steering();
        }

        let follow_ups = queues.drain_follow_up();
        if !follow_ups.is_empty() {
            pending_messages = follow_ups;
            continue 'outer;
        }

        // 4. 在会话锁内原子检查队列是否仍有竞态到达的新消息；彻底清空后再释放 active_turn
        let mut guard = session.lock().await;
        if !*cancel.borrow() && !queues.is_empty() {
            let mut late = queues.drain_steering();
            late.extend(queues.drain_follow_up());
            if !late.is_empty() {
                drop(guard);
                pending_messages = late;
                continue 'outer;
            }
        }
        guard.active_turn = None;
        break 'outer;
    }

    // 兜底确保非正常跳出外层循环（如取消/错误）时也清理在途句柄
    {
        let mut guard = session.lock().await;
        guard.active_turn = None;
    }

    // 5. Goal 回合收尾：按取消/报错/正常结束执行熔断检查、进度落盘与空闲续跑唤醒
    if let Some(gr) = &goal_runtime {
        let accounting = gr.accounting();
        if final_stop_reason == "cancelled" || *cancel.borrow() {
            let _ = gr
                .account_active_goal_progress(&turn_id, BudgetLimitedGoalDisposition::ClearActive)
                .await;
            accounting.interrupt_turn(&turn_id);
        } else if final_stop_reason == "error" {
            accounting.finish_turn(&turn_id);
        } else {
            if let Some(expected_goal_id) = accounting.execution_failure_goal(&turn_id) {
                let _ = gr
                    .stop_active_goal_for_turn(
                        &turn_id,
                        ActiveGoalStopReason::ExecutionUnavailable { expected_goal_id },
                    )
                    .await;
            }
            let _ = gr
                .stop_active_goal_for_turn(&turn_id, ActiveGoalStopReason::EmptyResponse)
                .await;
            let _ = gr
                .account_active_goal_progress(&turn_id, BudgetLimitedGoalDisposition::ClearActive)
                .await;
            accounting.finish_turn(&turn_id);
            gr.notify_idle();
        }
    }
    let usage_opt = (total_usage.total_tokens > 0).then(|| total_usage.to_turn_usage());
    // 仅对真实用户提交的 prompt_id (> 0) 下发 PromptFinished；后台完成唤醒回合 (0) 由前端异步续答自然收尾
    let real_prompt_ids: Vec<u64> = settled_prompt_ids
        .into_iter()
        .filter(|&pid| pid > 0)
        .collect();
    let last_idx = real_prompt_ids.len().saturating_sub(1);
    for (idx, pid) in real_prompt_ids.into_iter().enumerate() {
        let _ = runtime.event_tx.send(AcpEvent::PromptFinished {
            prompt_id: pid,
            stop_reason: final_stop_reason.clone(),
            usage: if idx == last_idx {
                usage_opt.clone()
            } else {
                None
            },
        });
    }
}

/// 当输出因 `max_tokens` 截断时，拒绝执行所有参数可能残缺的工具调用并回传错误结果。
async fn fail_truncated_tool_calls(
    runtime: &LoopRuntime,
    session: &Arc<AsyncMutex<BuiltinSession>>,
    session_id: &str,
    tool_calls: &[(String, String, Value)],
) {
    let reason = "Tool call skipped because the assistant response was truncated by max_tokens. Retry with smaller tool arguments.";
    let now = chrono::Utc::now().timestamp_millis();
    let mut guard = session.lock().await;
    for (call_id, name, args) in tool_calls {
        let _ = runtime.event_tx.send(AcpEvent::Update {
            session_id: session_id.to_string(),
            update: SessionUpdate::ToolCall {
                call_id: call_id.clone(),
                name: name.clone(),
                title: name.clone(),
                kind: "other".into(),
                status: "failed".into(),
                raw_input: Some(args.clone()),
                output: Some(reason.into()),
                diffs: Vec::new(),
                images: Vec::new(),
            },
        });
        let entry = guard.tree.append(SessionEntryKind::Message {
            message: LlmMessage::ToolResult {
                tool_call_id: call_id.clone(),
                tool_name: name.clone(),
                content: vec![ContentBlock::Text {
                    text: reason.into(),
                }],
                is_error: true,
                timestamp: now,
            },
        });
        persist_entry_best_effort(&runtime.store, guard.file_path.as_deref(), &entry);
    }
}

/// 串行执行工具前置审批，再按工具并发策略并行或串行运行，并按原调用顺序落盘全部结果。
#[allow(clippy::too_many_arguments)]
async fn execute_tool_batch(
    runtime: &LoopRuntime,
    session: &Arc<AsyncMutex<BuiltinSession>>,
    session_id: &str,
    turn_id: &str,
    cwd: &str,
    tool_calls: &[(String, String, Value)],
    goal_runtime: Option<&GoalRuntimeHandle>,
    history_handle: Option<&SessionHistoryHandle>,
    cancel: watch::Receiver<bool>,
) -> bool {
    enum PreparedCall {
        Immediate(ToolOutput),
        Ready(Arc<dyn KernelTool>),
    }

    let mut prepared: Vec<(usize, String, String, Value, PreparedCall)> =
        Vec::with_capacity(tool_calls.len());
    let mut force_sequential = false;

    // 1. 串行预检：查找工具、校验模式与权限审批（保证弹窗按顺序弹出不冲突）
    for (idx, (call_id, name, args)) in tool_calls.iter().enumerate() {
        let Some(tool) = runtime.tools.get(name) else {
            let err_out = ToolOutput::err_text(format!("未知工具: {name}"));
            emit_tool_start(
                &runtime.event_tx,
                session_id,
                call_id,
                name,
                name,
                "other",
                "failed",
                args,
                Some(err_out.display_output.clone()),
            );
            prepared.push((
                idx,
                call_id.clone(),
                name.clone(),
                args.clone(),
                PreparedCall::Immediate(err_out),
            ));
            continue;
        };

        if tool.execution_mode() == ToolExecutionMode::Sequential {
            force_sequential = true;
        }
        let title = tool.title_for_args(args);
        let kind = tool.risk().acp_kind();
        emit_tool_start(
            &runtime.event_tx,
            session_id,
            call_id,
            name,
            &title,
            kind,
            "in_progress",
            args,
            None,
        );

        let (mode, always_allowed) = {
            let guard = session.lock().await;
            (guard.mode, guard.always_allowed_kinds.clone())
        };
        match preflight_tool_call(
            session_id,
            call_id,
            tool.as_ref(),
            args,
            mode,
            &always_allowed,
            runtime.host.as_ref(),
        )
        .await
        {
            PreflightDecision::Allow { remember_kind } => {
                if let Some(k) = remember_kind {
                    session.lock().await.always_allowed_kinds.insert(k);
                }
                prepared.push((
                    idx,
                    call_id.clone(),
                    name.clone(),
                    args.clone(),
                    PreparedCall::Ready(tool),
                ));
            }
            PreflightDecision::Block(reason) => {
                let blocked = ToolOutput::err_text(reason);
                emit_tool_finish(&runtime.event_tx, session_id, call_id, &blocked);
                prepared.push((
                    idx,
                    call_id.clone(),
                    name.clone(),
                    args.clone(),
                    PreparedCall::Immediate(blocked),
                ));
            }
        }
    }

    // 2. 执行所有通过预检的工具（允许并行时通过 JoinSet 并发运行）
    let mut results: Vec<Option<(String, String, ToolOutput)>> = vec![None; tool_calls.len()];
    if force_sequential {
        for (idx, call_id, name, args, state) in prepared {
            let out = match state {
                PreparedCall::Immediate(o) => o,
                PreparedCall::Ready(tool) => {
                    if name != HISTORY_SEARCH_TOOL_NAME && name != HISTORY_READ_TOOL_NAME {
                        if let Some(hh) = history_handle {
                            hh.recall_tracker().record_non_history_tool();
                        }
                    }
                    if name == "update_plan" {
                        capture_latest_plan(session, &args).await;
                    }
                    let ctx = build_tool_context(
                        runtime,
                        session_id,
                        cwd,
                        &call_id,
                        goal_runtime.cloned(),
                        history_handle.cloned(),
                        cancel.clone(),
                    );
                    let o = tool.execute(&call_id, args, ctx).await;
                    emit_tool_finish(&runtime.event_tx, session_id, &call_id, &o);
                    o
                }
            };
            results[idx] = Some((call_id, name, out));
        }
    } else {
        let mut join_set: JoinSet<(usize, String, String, ToolOutput)> = JoinSet::new();
        for (idx, call_id, name, args, state) in prepared {
            match state {
                PreparedCall::Immediate(o) => {
                    results[idx] = Some((call_id, name, o));
                }
                PreparedCall::Ready(tool) => {
                    if name != HISTORY_SEARCH_TOOL_NAME && name != HISTORY_READ_TOOL_NAME {
                        if let Some(hh) = history_handle {
                            hh.recall_tracker().record_non_history_tool();
                        }
                    }
                    if name == "update_plan" {
                        capture_latest_plan(session, &args).await;
                    }
                    let rt = runtime.clone();
                    let sid = session_id.to_string();
                    let cwd_s = cwd.to_string();
                    let gr_c = goal_runtime.cloned();
                    let hh_c = history_handle.cloned();
                    let cancel_c = cancel.clone();
                    join_set.spawn(async move {
                        let ctx = build_tool_context(
                            &rt, &sid, &cwd_s, &call_id, gr_c, hh_c, cancel_c,
                        );
                        let o = tool.execute(&call_id, args, ctx).await;
                        emit_tool_finish(&rt.event_tx, &sid, &call_id, &o);
                        (idx, call_id, name, o)
                    });
                }
            }
        }
        while let Some(joined) = join_set.join_next().await {
            if let Ok((idx, call_id, name, out)) = joined {
                results[idx] = Some((call_id, name, out));
            }
        }
    }

    // 3. 严格按助手消息中的原始调用顺序写入 ToolResult，保证上下文与协议顺序一致
    let now = chrono::Utc::now().timestamp_millis();
    let mut all_terminate = !results.is_empty();
    let mut tool_outcomes: Vec<(String, bool)> = Vec::with_capacity(results.len());
    {
        let mut guard = session.lock().await;
        for item in results.into_iter().flatten() {
            let (call_id, name, out) = item;
            if !out.terminate {
                all_terminate = false;
            }
            tool_outcomes.push((name.clone(), out.is_error));
            let entry = guard.tree.append(SessionEntryKind::Message {
                message: LlmMessage::ToolResult {
                    tool_call_id: call_id,
                    tool_name: name,
                    content: out.content,
                    is_error: out.is_error,
                    timestamp: now,
                },
            });
            persist_entry_best_effort(&runtime.store, guard.file_path.as_deref(), &entry);
        }
    }
    // 释放会话锁后按序执行 Goal 工具级增量入账与预算截断 steering 注入（遵循锁序避免死锁）
    if let Some(gr) = goal_runtime {
        for (name, is_error) in tool_outcomes {
            gr.on_tool_finished_progress(turn_id, &name, is_error).await;
        }
    }
    all_terminate
}

fn build_tool_context(
    runtime: &LoopRuntime,
    session_id: &str,
    cwd: &str,
    call_id: &str,
    goal_runtime: Option<GoalRuntimeHandle>,
    session_history: Option<SessionHistoryHandle>,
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
        extra_env: runtime.extra_env.clone(),
        file_locks: Arc::clone(&runtime.file_locks),
        cancel,
        on_output_delta,
        host: Arc::clone(&runtime.host),
        background_tasks: Some(runtime.background_tasks.clone()),
        goal_runtime,
        session_history,
    }
}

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

#[allow(clippy::too_many_arguments)]
fn emit_tool_start(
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

fn emit_tool_finish(
    tx: &mpsc::UnboundedSender<AcpEvent>,
    session_id: &str,
    call_id: &str,
    out: &ToolOutput,
) {
    let status = if out.keep_open {
        "in_progress"
    } else if out.is_error {
        "failed"
    } else {
        "completed"
    };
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

/// 超期闲置恢复窗口：上游 KV Cache 大概率已失效，先执行一次 0-LLM 轻压缩（去重 + 折叠 >2000 字旧输出）。
async fn maybe_idle_microcompact(
    runtime: &LoopRuntime,
    session: &Arc<AsyncMutex<BuiltinSession>>,
    session_id: &str,
) {
    let plan = {
        let guard = session.lock().await;
        let eff_window = guard.model.effective_context_window();
        plan_microcompact(&guard.tree, &guard.cwd, eff_window, MicroCompactMode::Idle, false)
    };
    if let Some(p) = plan {
        commit_microcompact(runtime, session, session_id, p).await;
    }
}

/// 【四层 Cache-First + Goal-Aware 自动上下文压缩入口】
/// 1. 双水位图片卸载（>16MiB 或 >24 张图片 -> 批量保留最新 6 张热图）；
/// 2. 滞回 Stage-1 零 LLM 微压缩（~65%+ 压力期达净回收门禁，或 >=80% 时直接压回线内跳过摘要）；
/// 3. L2 Goal/Plan 感知 v2 四节增量/合并 LLM 压缩（含 A1 红线审计 + 瞬时 Pin + 双重缩小门禁）；
/// 4. L4 零 LLM Snip 急救安全网（当 L2 在高危水位失败/超时时保底恢复，绝不卡死）。
async fn maybe_auto_compact(
    runtime: &LoopRuntime,
    session: &Arc<AsyncMutex<BuiltinSession>>,
    session_id: &str,
    cancel: watch::Receiver<bool>,
) {
    // Stage 0: 常态双水位图片卸载（多模态对话防图片爆窗）
    let img_plan = {
        let guard = session.lock().await;
        plan_image_only_offload(&guard.tree)
    };
    if let Some(p) = img_plan {
        commit_microcompact(runtime, session, session_id, p).await;
    }

    // Stage 1: 滞回零 LLM 压力微压缩（去重 + 6 级高熵结构索引卡片 + 工作集防震荡）
    let stage1_plan = {
        let guard = session.lock().await;
        let est = guard.tree.estimate_context_tokens();
        let eff_window = guard.model.effective_context_window();
        let at_auto = should_auto_compact(est, eff_window, runtime.compaction);
        let at_pressure = eff_window > 0
            && est >= (eff_window as f64 * PRESSURE_MICROCOMPACT_RATIO) as u64;
        if at_auto || at_pressure {
            plan_microcompact(
                &guard.tree,
                &guard.cwd,
                eff_window,
                MicroCompactMode::Pressure,
                at_auto,
            )
        } else {
            None
        }
    };
    if let Some(p) = stage1_plan {
        commit_microcompact(runtime, session, session_id, p).await;
    }

    // Stage 2: 重新实测可见上下文，若已降至自动压缩线以下直接跳过 LLM 摘要
    let (should, est_after_s1, eff_window, model, thinking, snapshot, active_goal, active_plan) = {
        let guard = session.lock().await;
        let est = guard.tree.estimate_context_tokens();
        let eff = guard.model.effective_context_window();
        let flag = should_auto_compact(est, eff, runtime.compaction);
        let built_goal = flag.then(|| guard.tree.build_context().goal).flatten();
        (
            flag,
            est,
            eff,
            guard.model.clone(),
            guard.thinking,
            flag.then(|| guard.tree.clone()),
            built_goal,
            if flag {
                guard.latest_plan.clone()
            } else {
                Vec::new()
            },
        )
    };
    let (true, Some(snapshot)) = (should, snapshot) else {
        return;
    };

    let run_ctx = CompactionRunContext {
        active_goal: active_goal.as_ref(),
        active_plan: &active_plan,
        session_thinking: thinking,
        custom_instructions: None,
        force_full_merge: false,
        enforce_strict_shrink: true,
    };

    match run_compaction_with_context(
        runtime.llm.as_ref(),
        &model,
        &snapshot,
        runtime.compaction,
        &run_ctx,
        cancel,
    )
    .await
    {
        Ok(output) => {
            commit_compaction_output(runtime, session, session_id, output).await;
        }
        Err(_) => {
            // Stage 4: 若逼近硬上限且 L2 摘要失败/被拒，降级到 0-LLM Snip 急救保底
            let near_ceiling = eff_window > 0
                && est_after_s1 >= eff_window.saturating_sub(runtime.compaction.reserve_tokens);
            if near_ceiling
                && let Ok(snip_out) = build_emergency_snip_compaction(
                    &snapshot,
                    active_goal.as_ref(),
                    runtime.compaction.keep_recent_tokens,
                )
            {
                commit_compaction_output(runtime, session, session_id, snip_out).await;
            }
        }
    }
}

/// 当请求因上下文长度超限报错时，按 Emergency Microcompact -> Aggressive L2 -> L4 零 LLM Snip 顺序紧急压缩恢复。
async fn force_compact_now(
    runtime: &LoopRuntime,
    session: &Arc<AsyncMutex<BuiltinSession>>,
    session_id: &str,
    cancel: watch::Receiver<bool>,
) -> bool {
    // 1. 先尝试 0-LLM 紧急微压缩释放工具结果与图片，避免摘要请求自己也爆窗
    let em_plan = {
        let guard = session.lock().await;
        let eff = guard.model.effective_context_window();
        plan_microcompact(&guard.tree, &guard.cwd, eff, MicroCompactMode::Emergency, true)
    };
    let mut compacted_anything = false;
    if let Some(p) = em_plan {
        commit_microcompact(runtime, session, session_id, p).await;
        compacted_anything = true;
    }

    let (model, thinking, snapshot, active_goal, active_plan) = {
        let guard = session.lock().await;
        let goal = guard.tree.build_context().goal;
        (
            guard.model.clone(),
            guard.thinking,
            guard.tree.clone(),
            goal,
            guard.latest_plan.clone(),
        )
    };

    let mut aggressive = runtime.compaction;
    aggressive.keep_recent_tokens = aggressive.keep_recent_tokens.min(8_192);
    let run_ctx = CompactionRunContext {
        active_goal: active_goal.as_ref(),
        active_plan: &active_plan,
        session_thinking: thinking,
        custom_instructions: None,
        force_full_merge: true,
        enforce_strict_shrink: true,
    };

    if let Ok(output) = run_compaction_with_context(
        runtime.llm.as_ref(),
        &model,
        &snapshot,
        aggressive,
        &run_ctx,
        cancel,
    )
    .await
    {
        commit_compaction_output(runtime, session, session_id, output).await;
        return true;
    }

    // 2. 若 LLM 紧急摘要亦失败/超限，无条件回落 L4 零 LLM Snip 急救裁剪
    if let Ok(snip_out) = build_emergency_snip_compaction(
        &snapshot,
        active_goal.as_ref(),
        aggressive.keep_recent_tokens,
    ) {
        commit_compaction_output(runtime, session, session_id, snip_out).await;
        return true;
    }

    compacted_anything
}

async fn commit_microcompact(
    runtime: &LoopRuntime,
    session: &Arc<AsyncMutex<BuiltinSession>>,
    session_id: &str,
    plan: crate::kernel::session::microcompact::MicroCompactPlan,
) {
    if plan.is_empty() {
        return;
    }
    let reason_detail = format!(
        "{}(dedupe={},cards={},ws_pin={})",
        plan.reason,
        plan.deduped_count,
        plan.card_folded_count,
        plan.working_set_pinned.len()
    );
    let mut guard = session.lock().await;
    let entry = guard.tree.append(SessionEntryKind::MicroCompact {
        folded_tool_results: plan.folded_tool_results,
        offloaded_image_entries: plan.offloaded_image_entries,
        tokens_saved: plan.estimated_tokens_saved,
        reason: reason_detail,
    });
    persist_entry_best_effort(&runtime.store, guard.file_path.as_deref(), &entry);
    let new_est = guard.tree.estimate_context_tokens();
    let _ = runtime.event_tx.send(AcpEvent::Update {
        session_id: session_id.to_string(),
        update: SessionUpdate::Usage {
            used: new_est,
            size: guard.model.effective_context_window(),
        },
    });
}

async fn commit_compaction_output(
    runtime: &LoopRuntime,
    session: &Arc<AsyncMutex<BuiltinSession>>,
    session_id: &str,
    output: CompactionOutput,
) {
    let mut guard = session.lock().await;
    let entry = guard.tree.append(SessionEntryKind::Compaction {
        summary: output.summary,
        first_kept_entry_id: output.first_kept_entry_id,
        tokens_before: output.tokens_before,
        read_files: output.read_files,
        modified_files: output.modified_files,
        incremental: output.incremental,
        archived_from_id: output.archived_from_id,
        archived_to_id: output.archived_to_id,
        is_snip: output.is_snip,
    });
    persist_entry_best_effort(&runtime.store, guard.file_path.as_deref(), &entry);
    let new_est = guard.tree.estimate_context_tokens();
    let _ = runtime.event_tx.send(AcpEvent::Update {
        session_id: session_id.to_string(),
        update: SessionUpdate::Usage {
            used: new_est,
            size: guard.model.effective_context_window(),
        },
    });
}

/// 尽最大努力追加持久化节点（内存临时会话无文件路径时静默跳过）。
pub fn persist_entry_best_effort(
    store: &Option<JsonlSessionStore>,
    file_path: Option<&std::path::Path>,
    entry: &SessionEntry,
) {
    if let (Some(st), Some(path)) = (store, file_path) {
        let _ = st.append(path, entry);
    }
}
