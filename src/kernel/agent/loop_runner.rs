//! 【内置内核】【双层 Agent Loop】参考 pi `agent-loop.ts` 实现外层 `followUp` 循环 +
//! 内层工具执行与 `steer` 插话循环、自动上下文压缩、截断工具调用保护以及并发/串行工具调度。

use std::path::PathBuf;
use std::sync::Arc;

use serde_json::Value;
use tokio::sync::{Mutex as AsyncMutex, mpsc, watch};
use tokio::task::JoinSet;

use crate::acp::{AcpEvent, SessionUpdate};
use crate::kernel::ai::{
    CacheRetention, ContentBlock, LlmClient, LlmContext, LlmMessage, LlmUsage, StopReason,
    StreamDelta, StreamOptions,
};
use crate::kernel::session::compaction::{CompactionSettings, run_compaction, should_auto_compact};
use crate::kernel::session::jsonl_store::JsonlSessionStore;
use crate::kernel::session::{SessionEntry, SessionEntryKind};
use crate::kernel::tools::background::BackgroundTaskManager;
use crate::kernel::tools::file_lock::FileLockTable;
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
    let mut settled_prompt_ids: Vec<u64> = vec![initial_prompt.prompt_id];
    let mut total_usage = LlmUsage::default();
    let mut final_stop_reason = "end_turn".to_string();

    // 1. 持久化首条用户消息并在首次对话时推导会话标题
    let session_id = {
        let mut guard = session.lock().await;
        let sid = guard.tree.header.id.clone();
        let had_title = !guard.tree.derived_title().is_empty();
        let entry = guard.tree.append(SessionEntryKind::Message {
            message: initial_prompt.message,
        });
        persist_entry_best_effort(&runtime.store, guard.file_path.as_deref(), &entry);
        if !had_title {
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
        sid
    };

    let mut pending_messages: Vec<QueuedPromptEntry> = queues.drain_steering();

    // 2. 外层循环：无工具调用且无插话时检查 follow-up 队列，支持无缝续跑
    'outer: loop {
        let mut has_more_tool_calls = true;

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

            // 3.5 记录助手消息、汇总用量并上报上下文窗口占用
            total_usage.accumulate(&assistant_msg.usage);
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
                final_stop_reason = "error".into();
                let err_text = assistant_msg
                    .error_message
                    .clone()
                    .unwrap_or_else(|| "模型调用发生未知错误".into());
                let _ = runtime.event_tx.send(AcpEvent::Error(err_text));
                break 'outer;
            }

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
                        &cwd,
                        &tool_calls,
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
async fn execute_tool_batch(
    runtime: &LoopRuntime,
    session: &Arc<AsyncMutex<BuiltinSession>>,
    session_id: &str,
    cwd: &str,
    tool_calls: &[(String, String, Value)],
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
                    let ctx = build_tool_context(runtime, session_id, cwd, &call_id, cancel.clone());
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
                    let rt = runtime.clone();
                    let sid = session_id.to_string();
                    let cwd_s = cwd.to_string();
                    let cancel_c = cancel.clone();
                    join_set.spawn(async move {
                        let ctx = build_tool_context(&rt, &sid, &cwd_s, &call_id, cancel_c);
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
    let mut guard = session.lock().await;
    for item in results.into_iter().flatten() {
        let (call_id, name, out) = item;
        if !out.terminate {
            all_terminate = false;
        }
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
    all_terminate
}

fn build_tool_context(
    runtime: &LoopRuntime,
    session_id: &str,
    cwd: &str,
    call_id: &str,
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
    }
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

async fn maybe_auto_compact(
    runtime: &LoopRuntime,
    session: &Arc<AsyncMutex<BuiltinSession>>,
    session_id: &str,
    cancel: watch::Receiver<bool>,
) {
    let (should, model, tree_snapshot) = {
        let guard = session.lock().await;
        let est = guard.tree.estimate_context_tokens();
        let eff_window = guard.model.effective_context_window();
        let flag = should_auto_compact(est, eff_window, runtime.compaction);
        (flag, guard.model.clone(), flag.then(|| guard.tree.clone()))
    };
    let (true, Some(snapshot)) = (should, tree_snapshot) else {
        return;
    };
    if let Ok(output) = run_compaction(
        runtime.llm.as_ref(),
        &model,
        &snapshot,
        runtime.compaction,
        None,
        cancel,
    )
    .await
    {
        let mut guard = session.lock().await;
        let entry = guard.tree.append(SessionEntryKind::Compaction {
            summary: output.summary,
            first_kept_entry_id: output.first_kept_entry_id,
            tokens_before: output.tokens_before,
            read_files: output.read_files,
            modified_files: output.modified_files,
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
