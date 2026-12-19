//! 【内置内核】【回合工具批执行器】负责 `max_tokens` 截断调用拦截、分段读写屏障并发调度、
//! 免审批工具与串行权限审批链解耦、按原调用序落盘 `ToolResult` 与 Goal 工具级增量入账。

use std::sync::Arc;

use serde_json::Value;
use tokio::sync::{Mutex as AsyncMutex, RwLock, oneshot, watch};
use tokio::task::JoinSet;

use crate::acp::{AcpEvent, SessionUpdate};
use crate::kernel::ai::{ContentBlock, LlmMessage};
use crate::kernel::goal::runtime::GoalRuntimeHandle;
use crate::kernel::session::freehand::FreehandTurnCollector;
use crate::kernel::session::freehand::turn_end::{commit_freehand_turn_end, report_failure};
use crate::kernel::tools::exposure::SessionToolVisibility;
use crate::kernel::tools::history::{
    HISTORY_READ_TOOL_NAME, HISTORY_SEARCH_TOOL_NAME, SessionHistoryHandle,
};
use crate::kernel::tools::router::{ResolvedToolCall, ToolRouter};
use crate::kernel::tools::{
    KernelRuntimeBridge, KernelTool, ToolExecutionMode, ToolOutput, UserSteerSignal,
};

use super::loop_runner::{LoopRuntime, persist_entry_best_effort};
use super::runtime_bridge::SessionRuntimeBridge;
use super::streamed_tools::StreamedReadPrefetcher;
use super::tool_events::{
    emit_tool_finish, emit_tool_start, run_approved_tool, run_preflight_with_session,
};
use super::{BuiltinSession, TurnQueues};

/// 已解析并可调度的单条工具调用项（区分协议名 `wire_name` 与实际执行工具名 `exec_name`）。
struct ScheduledCall {
    idx: usize,
    call_id: String,
    wire_name: String,
    exec_name: String,
    args: Value,
    tool: Arc<dyn KernelTool>,
}

/// 单条工具调用完成后的结果槽位：`(call_id, wire_name, exec_name, output)`。
type ToolSlotResult = (String, String, String, ToolOutput);

/// 按调用原序切分后的执行段：连续并行工具合并为共享读段，串行工具形成独占写屏障。
enum BatchSegment {
    Parallel(Vec<ScheduledCall>),
    Sequential(ScheduledCall),
}

/// 当输出因 `max_tokens` 截断时，拒绝执行所有参数可能残缺的工具调用并回传错误结果。
///
/// 参数:
/// - `runtime`: 共享内核运行依赖
/// - `session`: 目标会话状态锁
/// - `session_id`: 当前会话 ID
/// - `assistant_entry_id`: 本轮结果所属助手节点
/// - `tool_calls`: 本轮解析出的工具调用三元组 `(call_id, name, args)`
pub(super) async fn fail_truncated_tool_calls(
    runtime: &LoopRuntime,
    session: &Arc<AsyncMutex<BuiltinSession>>,
    session_id: &str,
    assistant_entry_id: &str,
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
        let entry = guard.append_input(
            LlmMessage::ToolResult {
                tool_call_id: call_id.clone(),
                tool_name: name.clone(),
                content: vec![ContentBlock::Text {
                    text: reason.into(),
                }],
                is_error: true,
                timestamp: now,
            },
            Some(assistant_entry_id),
        );
        persist_entry_best_effort(&runtime.store, guard.file_path.as_deref(), &entry);
    }
}

/// 【内置内核】【回合工具批调度】按分段 `RwLock` 屏障并发执行工具批次，并按原调用序落盘全部结果。
///
/// 参数:
/// - `runtime`: 共享内核运行依赖
/// - `session`: 目标会话状态锁
/// - `session_id`: 当前会话 ID
/// - `router`: 本轮工具路由
/// - `prefetched`: 流式读取预取结果
/// - `turn_id`: 当前回合 ID
/// - `cwd`: 当前工作目录
/// - `assistant_entry_id`: 产生本轮调用的助手节点
/// - `fixed_prefix_tokens`: 本轮请求的固定前缀开销
/// - `tool_calls`: 助手本轮发出的工具调用列表
/// - `goal_runtime`: 可选 Goal 运行时句柄
/// - `history_handle`: 可选会话历史检索句柄
/// - `queues`: 当前回合插话与续跑队列
/// - `cancel`: 回合取消信号监听端
///
/// 返回:
/// - 若本批全部工具均要求提前终结回合则返回 `true`
#[allow(clippy::too_many_arguments)]
pub(super) async fn execute_tool_batch(
    runtime: &LoopRuntime,
    session: &Arc<AsyncMutex<BuiltinSession>>,
    router: &Arc<ToolRouter>,
    prefetched: &mut StreamedReadPrefetcher,
    session_id: &str,
    turn_id: &str,
    cwd: &str,
    assistant_entry_id: &str,
    fixed_prefix_tokens: u64,
    tool_calls: &[(String, String, Value)],
    goal_runtime: Option<&GoalRuntimeHandle>,
    history_handle: Option<&SessionHistoryHandle>,
    queues: &TurnQueues,
    cancel: watch::Receiver<bool>,
) -> bool {
    // 1. 读取当前会话工具可见性快照，解析网关解包与暴露面并切分并行/串行执行段
    let (visibility, is_bot) = {
        let state = session.lock().await;
        (state.tool_visibility.clone(), state.bot_guard.is_some())
    };
    let mut results: Vec<Option<ToolSlotResult>> = vec![None; tool_calls.len()];
    let segments = partition_tool_calls(
        runtime,
        router,
        &visibility,
        is_bot,
        session_id,
        tool_calls,
        &mut results,
    );

    // 2. 构建本批次共享控制面桥接与分段读写屏障锁
    let exec_gate = Arc::new(RwLock::new(()));
    let batch_steer_signal = UserSteerSignal::new(
        queues.subscribe_user_steer(),
        queues.has_pending_user_steer(),
    );
    let freehand_collector = Arc::new(AsyncMutex::new(FreehandTurnCollector::new(
        assistant_entry_id.to_string(),
        tool_calls.len(),
    )));
    let runtime_bridge: Arc<dyn KernelRuntimeBridge> = Arc::new(SessionRuntimeBridge {
        runtime: runtime.clone(),
        session: Arc::clone(session),
        router: Arc::clone(router),
        session_id: session_id.to_string(),
        turn_id: turn_id.to_string(),
        cwd: cwd.to_string(),
        goal_runtime: goal_runtime.cloned(),
        history_handle: history_handle.cloned(),
        cancel: cancel.clone(),
        user_steer: batch_steer_signal.clone(),
        approval_gate: Arc::new(AsyncMutex::new(())),
        freehand_collector: Arc::clone(&freehand_collector),
        fixed_prefix_tokens,
    });

    for (seg_idx, segment) in segments.into_iter().enumerate() {
        // 2.1 若前序执行段期间已触发取消或真实用户插话，则直接跳过后续尚未启动的整段调用
        if seg_idx > 0
            && let Some(skip_reason) = pending_segment_skip_reason(&cancel, &batch_steer_signal)
        {
            skip_segment_calls(runtime, session_id, segment, skip_reason, &mut results);
            continue;
        }

        match segment {
            BatchSegment::Parallel(calls) => {
                execute_parallel_segment(
                    runtime,
                    session,
                    prefetched,
                    session_id,
                    cwd,
                    calls,
                    goal_runtime,
                    history_handle,
                    &runtime_bridge,
                    &exec_gate,
                    &batch_steer_signal,
                    &cancel,
                    &mut results,
                )
                .await;
            }
            BatchSegment::Sequential(call) => {
                let (idx, call_id, wire_name, exec_name, out) = execute_sequential_call(
                    runtime,
                    session,
                    session_id,
                    cwd,
                    call,
                    goal_runtime,
                    history_handle,
                    &runtime_bridge,
                    &exec_gate,
                    &batch_steer_signal,
                    &cancel,
                )
                .await;
                results[idx] = Some((call_id, wire_name, exec_name, out));
            }
        }
    }

    // 3. 兜底补齐任何异常中止而缺失的结果槽位，确保每个 ToolCall 严格配对一条 ToolResult
    for (idx, (call_id, name, _)) in tool_calls.iter().enumerate() {
        if results[idx].is_none() {
            let fallback = ToolOutput::err_text("工具执行任务异常中止");
            emit_tool_finish(&runtime.event_tx, session_id, call_id, &fallback);
            results[idx] = Some((call_id.clone(), name.clone(), name.clone(), fallback));
        }
    }

    // 4. 严格按助手消息中的原始调用顺序与协议名 `wire_name` 写入 ToolResult（保障多协议回传一致）
    let now = chrono::Utc::now().timestamp_millis();
    let mut all_terminate = !results.is_empty();
    let mut tool_outcomes: Vec<(String, bool)> = Vec::with_capacity(results.len());
    let mut tool_result_entries = Vec::with_capacity(results.len());
    let collector = freehand_collector.lock().await.clone();
    {
        let mut guard = session.lock().await;
        if guard.tree.header.id != session_id
            || !guard
                .tree
                .path_to_leaf()
                .iter()
                .any(|e| e.id == assistant_entry_id)
        {
            let _ = runtime.event_tx.send(AcpEvent::Error(
                "【上下文自管理】【回合取消】会话分支已切换".into(),
            ));
            return true;
        }
        for item in results.into_iter().flatten() {
            let (call_id, wire_name, exec_name, out) = item;
            if !out.terminate {
                all_terminate = false;
            }
            tool_outcomes.push((exec_name, out.is_error));
            let entry = guard.append_input(
                LlmMessage::ToolResult {
                    tool_call_id: call_id,
                    tool_name: wire_name,
                    content: out.content,
                    is_error: out.is_error,
                    timestamp: now,
                },
                Some(assistant_entry_id),
            );
            persist_entry_best_effort(&runtime.store, guard.file_path.as_deref(), &entry);
            tool_result_entries.push(entry.id);
        }
        // 4.5 【上下文自管理】【提交批次】不释放会话锁，避免在写入结果和复核父链之间切换分支
        if let Err(reason) = commit_freehand_turn_end(
            runtime,
            &mut guard,
            session_id,
            &collector,
            &tool_result_entries,
            fixed_prefix_tokens,
            &cancel,
        ) {
            report_failure(runtime, &mut guard, &tool_result_entries, &reason);
        }
    }

    // 5. 释放会话锁后按序执行 Goal 工具级增量入账与预算截断 steering 注入（遵循锁序避免死锁）
    if let Some(gr) = goal_runtime {
        for (name, is_error) in tool_outcomes {
            gr.on_tool_finished_progress(turn_id, &name, is_error).await;
        }
    }
    all_terminate
}

/// 【内置内核】【工具批次切段】经 `ToolRouter` 解析暴露面与 `invoke_tool` 解包、广播初始卡片，
/// 并切分为并行段与串行屏障段。
fn partition_tool_calls(
    runtime: &LoopRuntime,
    router: &ToolRouter,
    visibility: &SessionToolVisibility,
    is_bot: bool,
    session_id: &str,
    tool_calls: &[(String, String, Value)],
    results: &mut [Option<ToolSlotResult>],
) -> Vec<BatchSegment> {
    let mut segments: Vec<BatchSegment> = Vec::new();
    for (idx, (call_id, wire_name, args)) in tool_calls.iter().enumerate() {
        let (resolved_wire, exec_name, exec_args, tool) =
            match router.resolve_call(wire_name, args, visibility) {
                ResolvedToolCall::Ready {
                    wire_name,
                    exec_name,
                    args,
                    tool,
                } => (wire_name, exec_name, args, tool),
                ResolvedToolCall::Rejected { message, .. } => {
                    let err_out = ToolOutput::err_text(message);
                    emit_tool_start(
                        &runtime.event_tx,
                        session_id,
                        call_id,
                        wire_name,
                        wire_name,
                        "other",
                        "failed",
                        args,
                        Some(err_out.display_output.clone()),
                    );
                    results[idx] = Some((
                        call_id.clone(),
                        wire_name.clone(),
                        wire_name.clone(),
                        err_out,
                    ));
                    continue;
                }
            };

        // 【个人助手】【审批分离】Bot 由实际执行入口发送开始事件
        if !is_bot {
            let title = tool.title_for_args(&exec_args);
            let kind = tool.acp_kind();
            emit_tool_start(
                &runtime.event_tx,
                session_id,
                call_id,
                &exec_name,
                &title,
                kind,
                "in_progress",
                &exec_args,
                None,
            );
        }

        let scheduled = ScheduledCall {
            idx,
            call_id: call_id.clone(),
            wire_name: resolved_wire,
            exec_name,
            args: exec_args,
            tool,
        };
        if scheduled.tool.execution_mode() == ToolExecutionMode::Sequential {
            segments.push(BatchSegment::Sequential(scheduled));
        } else if let Some(BatchSegment::Parallel(group)) = segments.last_mut() {
            group.push(scheduled);
        } else {
            segments.push(BatchSegment::Parallel(vec![scheduled]));
        }
    }
    segments
}

/// 【内置内核】【并行段并发执行】在共享读锁下并发运行整段并行工具，自动认领流式预读句柄，
/// 免审批只读工具直通执行，可变工具通过单次令牌链严格按原序审批并在审批完成后立刻交棒。
#[allow(clippy::too_many_arguments)]
async fn execute_parallel_segment(
    runtime: &LoopRuntime,
    session: &Arc<AsyncMutex<BuiltinSession>>,
    prefetched: &mut StreamedReadPrefetcher,
    session_id: &str,
    cwd: &str,
    calls: Vec<ScheduledCall>,
    goal_runtime: Option<&GoalRuntimeHandle>,
    history_handle: Option<&SessionHistoryHandle>,
    runtime_bridge: &Arc<dyn KernelRuntimeBridge>,
    exec_gate: &Arc<RwLock<()>>,
    batch_steer_signal: &UserSteerSignal,
    cancel: &watch::Receiver<bool>,
    results: &mut [Option<ToolSlotResult>],
) {
    let mut join_set: JoinSet<(usize, String, String, String, ToolOutput)> = JoinSet::new();
    let mut prev_approval_rx: Option<oneshot::Receiver<()>> = None;

    let is_bot = session.lock().await.bot_guard.is_some();
    for call in calls {
        // 1. 【个人助手】【并行工具】所有 Bot 工具都需要检查目录和出站权限，仅串行化前置判断
        let prefetched_read = prefetched.take(&call.call_id);
        let needs_approval_chain =
            prefetched_read.is_none() && (is_bot || call.tool.risk().is_mutating());
        let (wait_rx, next_tx) = if needs_approval_chain {
            let wait = prev_approval_rx.take();
            let (tx, rx) = oneshot::channel::<()>();
            prev_approval_rx = Some(rx);
            (wait, Some(tx))
        } else {
            (None, None)
        };

        let rt = runtime.clone();
        let session_c = Arc::clone(session);
        let sid = session_id.to_string();
        let cwd_s = cwd.to_string();
        let gr_c = goal_runtime.cloned();
        let hh_c = history_handle.cloned();
        let bridge_c = Arc::clone(runtime_bridge);
        let gate_c = Arc::clone(exec_gate);
        let mut steer_c = batch_steer_signal.clone();
        let mut cancel_c = cancel.clone();

        join_set.spawn(async move {
            let ScheduledCall {
                idx,
                call_id,
                wire_name,
                exec_name,
                args,
                tool,
            } = call;

            // 2. 命中流式前导只读预执行句柄时直接认领结果，跳过重复执行
            if let Some(pre) = prefetched_read {
                if *cancel_c.borrow() {
                    let cancelled = ToolOutput::err_text("工具调用已取消");
                    emit_tool_finish(&rt.event_tx, &sid, &call_id, &cancelled);
                    return (idx, call_id, wire_name, exec_name, cancelled);
                }
                let _read_guard = gate_c.clone().read_owned().await;
                let output = if pre.is_search() {
                    // 【后台托管】【预读认领】只等待已有任务，异常或取消时不重新执行检索
                    Some(
                        rt.background_tasks
                            .wait_search(
                                &sid,
                                &call_id,
                                tool.as_ref(),
                                args.clone(),
                                cwd_s.clone().into(),
                                cancel_c.clone(),
                                steer_c.clone(),
                                Box::pin(async move {
                                    pre.await_output()
                                        .await
                                        .unwrap_or_else(|| ToolOutput::err_text("检索预执行中止"))
                                }),
                            )
                            .await,
                    )
                } else {
                    pre.await_output().await
                };
                if let Some(out) = output {
                    if exec_name != HISTORY_SEARCH_TOOL_NAME
                        && exec_name != HISTORY_READ_TOOL_NAME
                        && let Some(ref hh) = hh_c
                    {
                        hh.recall_tracker().record_non_history_tool();
                    }
                    emit_tool_finish(&rt.event_tx, &sid, &call_id, &out);
                    return (idx, call_id, wire_name, exec_name, out);
                }
            }

            // 3. 若需排队审批，先等待前一个可变工具完成审批并检查是否被取消或收到实时插话
            if let Some(rx) = wait_rx {
                if !wait_approval_turn(rx, &mut cancel_c).await {
                    drop(next_tx);
                    let cancelled = ToolOutput::err_text("工具调用已取消");
                    emit_tool_finish(&rt.event_tx, &sid, &call_id, &cancelled);
                    return (idx, call_id, wire_name, exec_name, cancelled);
                }
                if steer_c.has_new_steer() {
                    drop(next_tx);
                    let skipped = ToolOutput::err_text(
                        "Skipped because the user sent a live steering message.",
                    );
                    emit_tool_finish(&rt.event_tx, &sid, &call_id, &skipped);
                    return (idx, call_id, wire_name, exec_name, skipped);
                }
            }

            // 4. 可变工具执行前置权限审批，并在写入 always_allowed 后立即交棒给下一个待审工具
            let permit = if needs_approval_chain {
                if *cancel_c.borrow() {
                    drop(next_tx);
                    let cancelled = ToolOutput::err_text("工具调用已取消");
                    emit_tool_finish(&rt.event_tx, &sid, &call_id, &cancelled);
                    return (idx, call_id, wire_name, exec_name, cancelled);
                }
                let decision = run_preflight_with_session(
                    &rt,
                    &session_c,
                    &sid,
                    &call_id,
                    tool.as_ref(),
                    &args,
                )
                .await;
                if let Some(tx) = next_tx {
                    let _ = tx.send(());
                }
                match decision {
                    Ok(permit) => permit,
                    Err(blocked) => {
                        if blocked.is_error {
                            emit_tool_finish(&rt.event_tx, &sid, &call_id, &blocked);
                        }
                        return (idx, call_id, wire_name, exec_name, blocked);
                    }
                }
            } else {
                Default::default()
            };

            // 5. 在共享读锁下运行已放行工具（审批等待期到达的插话转为短宽限基线，避免误杀刚获批的短命令）
            if *cancel_c.borrow() {
                let cancelled = ToolOutput::err_text("工具调用已取消");
                emit_tool_finish(&rt.event_tx, &sid, &call_id, &cancelled);
                return (idx, call_id, wire_name, exec_name, cancelled);
            }
            let _read_guard = gate_c.read_owned().await;
            steer_c.rebase_to_current();
            let out = run_approved_tool(
                &rt,
                &session_c,
                &sid,
                &cwd_s,
                &call_id,
                &exec_name,
                args,
                tool,
                permit,
                gr_c,
                hh_c,
                Some(bridge_c),
                steer_c,
                cancel_c,
            )
            .await;
            (idx, call_id, wire_name, exec_name, out)
        });
    }

    // 6. 收集整段并发结果（JoinSet 析构时会自动中止任何未完成子任务，防止孤儿任务泄露）
    while let Some(joined) = join_set.join_next().await {
        if let Ok((idx, call_id, wire_name, exec_name, out)) = joined {
            results[idx] = Some((call_id, wire_name, exec_name, out));
        }
    }
}

/// 【内置内核】【串行屏障执行】在独占写锁下隔离执行单条串行工具（如 `ask_user` / `create_goal` / `update_goal`）。
#[allow(clippy::too_many_arguments)]
async fn execute_sequential_call(
    runtime: &LoopRuntime,
    session: &Arc<AsyncMutex<BuiltinSession>>,
    session_id: &str,
    cwd: &str,
    call: ScheduledCall,
    goal_runtime: Option<&GoalRuntimeHandle>,
    history_handle: Option<&SessionHistoryHandle>,
    runtime_bridge: &Arc<dyn KernelRuntimeBridge>,
    exec_gate: &Arc<RwLock<()>>,
    batch_steer_signal: &UserSteerSignal,
    cancel: &watch::Receiver<bool>,
) -> (usize, String, String, String, ToolOutput) {
    let ScheduledCall {
        idx,
        call_id,
        wire_name,
        exec_name,
        args,
        tool,
    } = call;

    // 1. 持独占写锁确保与前后并发段完全隔离
    let _write_guard = exec_gate.clone().write_owned().await;

    // 2. 启动前复检取消与实时插话状态
    if *cancel.borrow() {
        let cancelled = ToolOutput::err_text("工具调用已取消");
        emit_tool_finish(&runtime.event_tx, session_id, &call_id, &cancelled);
        return (idx, call_id, wire_name, exec_name, cancelled);
    }
    if batch_steer_signal.has_new_steer() {
        let skipped =
            ToolOutput::err_text("Skipped because the user sent a live steering message.");
        emit_tool_finish(&runtime.event_tx, session_id, &call_id, &skipped);
        return (idx, call_id, wire_name, exec_name, skipped);
    }

    // 3. 执行前置权限审批并在通过后运行工具
    let decision =
        run_preflight_with_session(runtime, session, session_id, &call_id, tool.as_ref(), &args)
            .await;
    let permit = match decision {
        Ok(permit) => permit,
        Err(blocked) => {
            if blocked.is_error {
                emit_tool_finish(&runtime.event_tx, session_id, &call_id, &blocked);
            }
            return (idx, call_id, wire_name, exec_name, blocked);
        }
    };

    let mut tool_steer = batch_steer_signal.clone();
    tool_steer.rebase_to_current();
    let out = run_approved_tool(
        runtime,
        session,
        session_id,
        cwd,
        &call_id,
        &exec_name,
        args,
        tool,
        permit,
        goal_runtime.cloned(),
        history_handle.cloned(),
        Some(Arc::clone(runtime_bridge)),
        tool_steer,
        cancel.clone(),
    )
    .await;
    (idx, call_id, wire_name, exec_name, out)
}

/// 等待前一个可变工具释放审批权，并在等待期间响应回合取消信号。
///
/// 参数:
/// - `rx`: 上一待审工具的审批交棒接收端
/// - `cancel`: 回合取消信号监听端
///
/// 返回:
/// - 若未取消并成功轮到当前工具审批则返回 `true`，已取消则返回 `false`
async fn wait_approval_turn(
    mut rx: oneshot::Receiver<()>,
    cancel: &mut watch::Receiver<bool>,
) -> bool {
    loop {
        if *cancel.borrow() {
            return false;
        }
        tokio::select! {
            biased;
            res = cancel.changed() => {
                if res.is_err() {
                    let _ = rx.await;
                    return !*cancel.borrow();
                }
            }
            _ = &mut rx => return !*cancel.borrow(),
        }
    }
}

/// 判断后续执行段是否应因取消或实时用户插话而整段跳过。
///
/// 参数:
/// - `cancel`: 回合取消信号监听端
/// - `batch_steer_signal`: 批次级用户插话监听句柄
///
/// 返回:
/// - 若需跳过则返回原因文案，否则返回 `None`
fn pending_segment_skip_reason(
    cancel: &watch::Receiver<bool>,
    batch_steer_signal: &UserSteerSignal,
) -> Option<&'static str> {
    if *cancel.borrow() {
        Some("工具调用已取消")
    } else if batch_steer_signal.has_new_steer() {
        Some("Skipped because the user sent a live steering message.")
    } else {
        None
    }
}

/// 将整段尚未启动的工具调用统一标记为跳过失败并回写结果槽位。
///
/// 参数:
/// - `runtime`: 共享内核运行依赖
/// - `session_id`: 当前会话 ID
/// - `segment`: 待跳过的执行段
/// - `reason`: 跳过原因文本
/// - `results`: 预分配的结果槽位表
fn skip_segment_calls(
    runtime: &LoopRuntime,
    session_id: &str,
    segment: BatchSegment,
    reason: &str,
    results: &mut [Option<ToolSlotResult>],
) {
    let calls = match segment {
        BatchSegment::Parallel(list) => list,
        BatchSegment::Sequential(one) => vec![one],
    };
    for call in calls {
        let skipped = ToolOutput::err_text(reason);
        emit_tool_finish(&runtime.event_tx, session_id, &call.call_id, &skipped);
        results[call.idx] = Some((call.call_id, call.wire_name, call.exec_name, skipped));
    }
}
