//! 【内置内核】【双层 Agent Loop】实现外层 `followUp` 循环 + 内层工具执行与 `steer` 插话循环、
//! 冻结静态系统提示词与尾部 `<runtime-context>` 增量注入、精准闲置心跳维护以及回合结算。

use std::sync::Arc;

use tokio::sync::{Mutex as AsyncMutex, mpsc, watch};

use crate::acp::{AcpEvent, SessionUpdate, ThreadGoalStatus};
use crate::kernel::ai::{
    ContentBlock, LlmContext, LlmMessage, LlmUsage, StopReason, StreamDelta, StreamOptions,
};
use crate::kernel::goal::accounting::{
    ActiveGoalStopReason, BudgetLimitedGoalDisposition, is_usage_limit_error,
};
use crate::kernel::session::compaction::is_context_overflow_error;
use crate::kernel::session::jsonl_store::JsonlSessionStore;
use crate::kernel::session::microcompact::is_image_request_error;
use crate::kernel::session::title::build_fallback_title;
use crate::kernel::session::{
    SessionEntry, SessionEntryKind, SessionTitleSource, estimate_fixed_prefix_tokens,
    generate_entry_id,
};
use crate::kernel::tools::UserSteerSignal;

use super::compaction_driver::{
    ensure_frozen_system_prompt, force_compact_now, idle_microcompact_threshold,
    maybe_auto_compact, maybe_idle_microcompact, offload_images_for_error_recovery,
};
use super::jev_bridge::run_turn_jev_preselect;
pub use super::loop_runtime::LoopRuntime;
use super::runtime_context::{RuntimeToolGuides, diff_runtime_context_message_with_options};
use super::streamed_tools::StreamedReadPrefetcher;
use super::title_driver::maybe_spawn_auto_title;
use super::tool_executor::{execute_tool_batch, fail_truncated_tool_calls};
use super::{BuiltinSession, QueuedPromptEntry, TurnQueues};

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
///
/// 参数:
/// - `runtime`: 共享内核运行依赖
/// - `session`: 目标会话共享状态锁
/// - `initial_prompt`: 首条用户输入或目标续跑指令
/// - `queues`: 共享 `steer`/`follow_up` 双队列
/// - `cancel`: 回合取消监听通道
/// - `is_auto_goal_turn`: 是否为系统触发的长程目标自动续跑回合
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

    let initial_user_text = extract_user_message_text(&initial_prompt.message);
    let mut has_user_images = contains_user_images(&initial_prompt.message);

    // 1. 判定真实闲置冷窗、冻结静态系统提示词、尾部注入运行期差异并落盘首条用户消息
    let (
        session_id,
        goal_runtime,
        history_handle,
        initial_mode,
        initial_goal,
        was_idle_expired,
        turn_router,
        bot_turn,
    ) = {
        let mut guard = session.lock().await;
        let idle_threshold = idle_microcompact_threshold(guard.model.cache_retention);
        let idle_expired = guard.idle_elapsed() >= idle_threshold;
        guard.touch_activity();

        let just_captured = ensure_frozen_system_prompt(&mut guard, &runtime);
        let frozen = guard
            .frozen_system_prompt
            .clone()
            .expect("frozen system prompt initialized");
        let cwd_snap = guard.cwd.clone();
        let mode_snap = guard.mode;
        let skill_policy_snap = guard.skill_policy.clone();
        let jev_routing_snap = guard.jev_routing_enabled;
        let tool_guides = RuntimeToolGuides {
            history_recall_exposed: guard.has_exposed_history_recall_tools(),
            goal_tools_exposed: guard.has_exposed_goal_tools(),
            code_mode_catalog: guard.tool_router.code_mode_catalog_snapshot().clone(),
        };
        let base_prompt = runtime.base_prompt();
        let instr_path = runtime.instruction_file();
        if let Some(ctx_msg) = diff_runtime_context_message_with_options(
            &mut guard.runtime_context,
            &frozen,
            &cwd_snap,
            mode_snap,
            base_prompt.as_deref(),
            instr_path.as_deref(),
            !just_captured,
            &skill_policy_snap,
            jev_routing_snap,
            tool_guides,
        ) {
            let ctx_entry = guard
                .tree
                .append(SessionEntryKind::Message { message: ctx_msg });
            persist_entry_best_effort(&runtime.store, guard.file_path.as_deref(), &ctx_entry);
        }

        let sid = guard.tree.header.id.clone();
        let had_title = !guard.tree.derived_title().is_empty();
        let entry = guard.tree.append(SessionEntryKind::Message {
            message: initial_prompt.message,
        });
        let just_materialized = persist_substantive_entry(&runtime.store, &mut guard, &entry);
        if !had_title && !is_auto_goal_turn {
            let fallback = build_fallback_title(&initial_user_text);
            let derived = if fallback.is_empty() {
                guard.tree.derived_title()
            } else {
                fallback
            };
            if !derived.is_empty() {
                let info_entry = guard.tree.append(SessionEntryKind::SessionInfo {
                    title: derived.clone(),
                    source: Some(SessionTitleSource::Fallback),
                });
                persist_entry_best_effort(&runtime.store, guard.file_path.as_deref(), &info_entry);
                let _ = runtime.event_tx.send(AcpEvent::Update {
                    session_id: sid.clone(),
                    update: SessionUpdate::SessionTitle(derived),
                });
            }
        }
        if just_materialized && let Some(st) = &runtime.store {
            let _ = runtime.event_tx.send(AcpEvent::SessionsListed(st.list(None)));
        }
        let goal_snap = guard.tree.build_context().goal;
        // 1.1 若本回合为 Goal 自动续跑，立即向前端广播带轮次号与进度的起点标记，避免多轮执行混成一团
        if is_auto_goal_turn && let Some(goal) = goal_snap.as_ref() {
            let round = guard.tree.active_goal_continuation_round().max(1);
            let _ = runtime.event_tx.send(AcpEvent::Update {
                session_id: sid.clone(),
                update: SessionUpdate::GoalTurnStarted {
                    round,
                    objective: goal.objective.clone(),
                    tokens_used: goal.tokens_used,
                    token_budget: goal.token_budget,
                    time_used_seconds: goal.time_used_seconds,
                },
            });
        }
        (
            sid,
            guard.goal_runtime.clone(),
            guard.history_handle.clone(),
            guard.mode,
            goal_snap,
            idle_expired,
            Arc::clone(&guard.tool_router),
            guard.bot_guard.is_some(),
        )
    };
    if let Some(hh) = &history_handle {
        hh.recall_tracker().reset_turn();
    }
    if was_idle_expired {
        maybe_idle_microcompact(&runtime, &session, &session_id).await;
    }

    // 1.5 真人回合起点执行 Jev 语义前导预选（同步向前端广播卡片，结果以尾部 `<jev-preselect>` 注入）
    if !is_auto_goal_turn
        && !initial_user_text.trim().is_empty()
        && let Some(preselect_msg) = super::bot_execution::prepare(run_turn_jev_preselect(
            &runtime,
            &session,
            &session_id,
            &turn_router,
            &initial_user_text,
        ), bot_turn, &queues, &cancel)
        .await
    {
        let mut guard = session.lock().await;
        let pre_entry = guard.tree.append(SessionEntryKind::Message {
            message: preselect_msg,
        });
        persist_entry_best_effort(&runtime.store, guard.file_path.as_deref(), &pre_entry);
    }

    // 2. Goal 回合开始钩子（Plan 模式暂停计费，Active/BudgetLimited 绑定本回合）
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

    // 3. 外层循环：无工具调用且无插话时检查 follow-up 队列，支持无缝续跑
    'outer: loop {
        let mut has_more_tool_calls = true;
        let mut overflow_compacted = false;
        let mut image_recovery_attempted = false;

        // 4. 内层循环：持续推进工具调用与中途 steer 插话
        while has_more_tool_calls || !pending_messages.is_empty() {
            if *cancel.borrow() {
                final_stop_reason = "cancelled".into();
                break 'outer;
            }

            // 4.1 注入中途插话或后续消息至会话历史尾部
            if !pending_messages.is_empty() {
                let mut guard = session.lock().await;
                for item in pending_messages.drain(..) {
                    has_user_images |= contains_user_images(&item.message);
                    settled_prompt_ids.push(item.prompt_id);
                    let entry = guard.tree.append(SessionEntryKind::Message {
                        message: item.message,
                    });
                    persist_entry_best_effort(&runtime.store, guard.file_path.as_deref(), &entry);
                }
            }

            // 4.2 在发起 LLM 调用前检查大图滞回卸载与共享前缀自动压缩阈值
            super::bot_execution::prepare(
                maybe_auto_compact(&runtime, &session, &session_id, cancel.clone()),
                bot_turn, &queues, &cancel,
            ).await;
            if *cancel.borrow() {
                final_stop_reason = "cancelled".into();
                break 'outer;
            }

            // 4.3 拍取本轮只读快照（冻结 system_prompt 与顶层 direct_schemas 恒定；仅在尾部追加差异）
            let (
                model,
                thinking,
                cwd,
                system_prompt,
                context_messages,
                context_window,
                router,
                visibility_snap,
                bot_run_profile,
            ) = {
                let mut guard = session.lock().await;
                ensure_frozen_system_prompt(&mut guard, &runtime);
                let frozen = guard
                    .frozen_system_prompt
                    .clone()
                    .expect("frozen system prompt initialized");
                let cwd_snap = guard.cwd.clone();
                let mode_snap = guard.mode;
                let skill_policy_snap = guard.skill_policy.clone();
                let jev_routing_snap = guard.jev_routing_enabled;
                let tool_guides = RuntimeToolGuides {
                    history_recall_exposed: guard.has_exposed_history_recall_tools(),
                    goal_tools_exposed: guard.has_exposed_goal_tools(),
                    code_mode_catalog: guard.tool_router.code_mode_catalog_snapshot().clone(),
                };
                let force_disk_check = std::mem::take(&mut guard.pending_disk_context_refresh);
                let base_prompt = runtime.base_prompt();
                let instr_path = runtime.instruction_file();
                if let Some(delta_msg) = diff_runtime_context_message_with_options(
                    &mut guard.runtime_context,
                    &frozen,
                    &cwd_snap,
                    mode_snap,
                    base_prompt.as_deref(),
                    instr_path.as_deref(),
                    force_disk_check,
                    &skill_policy_snap,
                    jev_routing_snap,
                    tool_guides,
                ) {
                    let delta_entry = guard.tree.append(SessionEntryKind::Message {
                        message: delta_msg,
                    });
                    persist_entry_best_effort(
                        &runtime.store,
                        guard.file_path.as_deref(),
                        &delta_entry,
                    );
                }
                let built = guard.tree.build_context();
                (
                    guard.model.clone(),
                    guard.thinking,
                    cwd_snap,
                    frozen.text,
                    built.messages,
                    guard.model.effective_context_window(),
                    Arc::clone(&guard.tool_router),
                    guard.tool_visibility.clone(),
                    guard.bot_guard.as_ref().map(|g| g.run_profile()),
                )
            };
            // 【内置内核】【图文输入】禁止把当前用户的附件静默降级成文本占位符
            if has_user_images && !model.supports_images {
                final_stop_reason = "error".into();
                let _ = runtime.event_tx.send(AcpEvent::Error(format!(
                    "模型 {} 当前配置仅支持文字。请切换到支持图片输入的模型后重新发送图片。",
                    model.full_key()
                )));
                break 'outer;
            }
            let tools_schema = match bot_run_profile {
                Some(crate::kernel::personal::BotRunProfile::MemoryUpkeepToolFree) => Vec::new(),
                Some(crate::kernel::personal::BotRunProfile::LookAroundReadOnly) => router
                    .direct_schemas()
                    .into_iter()
                    .filter(|s| {
                        runtime.tools.get(&s.name).is_some_and(|t| {
                            crate::kernel::personal::BotRunProfile::LookAroundReadOnly
                                .allows_tool_risk(t.risk())
                        })
                    })
                    .collect(),
                _ => router.direct_schemas(),
            };
            let fixed_prefix_tokens = estimate_fixed_prefix_tokens(&system_prompt, &tools_schema);
            let mut llm_ctx = LlmContext {
                system_prompt,
                messages: context_messages,
                tools: tools_schema,
            };
            if bot_turn && has_user_images {
                super::bot_execution::keep_image_prompt_last(&mut llm_ctx.messages);
            }
            let effective_thinking = model.clamp_thinking(thinking);
            let stream_opts = StreamOptions {
                thinking_level: effective_thinking,
                max_tokens: Some(model.max_tokens),
                temperature: None,
                session_id: Some(session_id.clone()),
                cache_retention: model.cache_retention,
                api_key: None,
            };

            // 4.4 启动流式增量转发任务（同步对前导纯只读并行工具发起零副作用预执行）并调用 LLM
            let (delta_tx, mut delta_rx) = mpsc::unbounded_channel::<StreamDelta>();
            let fwd_rt = runtime.clone();
            let fwd_router = Arc::clone(&router);
            let fwd_sid = session_id.clone();
            let fwd_cwd = cwd.clone();
            let fwd_goal = goal_runtime.clone();
            let fwd_hist = history_handle.clone();
            let fwd_steer =
                UserSteerSignal::new(queues.subscribe_user_steer(), queues.has_pending_user_steer());
            let fwd_cancel = cancel.clone();
            let is_bot = bot_run_profile.is_some();
            let stream_steer = fwd_steer.clone();
            let mut fwd_task = tokio::spawn(async move {
                let mut prefetcher = StreamedReadPrefetcher::default();
                while let Some(delta) = delta_rx.recv().await {
                    if is_bot && fwd_steer.has_new_steer() {
                        break;
                    }
                    let update = match delta {
                        StreamDelta::Text(t) => SessionUpdate::AgentMessageChunk(t),
                        StreamDelta::Thinking(t) => SessionUpdate::AgentThoughtChunk(t),
                        StreamDelta::ToolCallStart { .. } => continue,
                        StreamDelta::ToolCallReady {
                            id,
                            name,
                            arguments,
                        } => {
                            // 【个人助手】【执行工具】Bot 统一经过权限校验与插话调度，禁止提前执行
                            if is_bot {
                                continue;
                            }
                            prefetcher.on_tool_call_ready(
                                id,
                                name,
                                arguments,
                                &fwd_rt,
                                &fwd_router,
                                &visibility_snap,
                                &fwd_sid,
                                &fwd_cwd,
                                fwd_goal.clone(),
                                fwd_hist.clone(),
                                Some(fwd_steer.clone()),
                                fwd_cancel.clone(),
                            );
                            continue;
                        }
                    };
                    let _ = fwd_rt.event_tx.send(AcpEvent::Update {
                        session_id: fwd_sid.clone(),
                        update,
                    });
                }
                prefetcher
            });

            let stream = runtime.llm.stream(
                &model, &llm_ctx, &stream_opts, Some(delta_tx), cancel.clone(),
            );
            let assistant_msg = if is_bot {
                match super::bot_execution::stream(stream, stream_steer, cancel.clone()).await {
                    Ok(message) => message,
                    Err(reason) => {
                        fwd_task.abort();
                        if *cancel.borrow() {
                            final_stop_reason = "cancelled".into();
                            break 'outer;
                        }
                        pending_messages = queues.drain_steering();
                        if !pending_messages.is_empty() {
                            continue;
                        }
                        final_stop_reason = "error".into();
                        let _ = runtime.event_tx.send(AcpEvent::Error(reason.into()));
                        break 'outer;
                    }
                }
            } else {
                stream.await
            };
            // 【个人助手】【结束流】防止异常供应商保留发送端而使回合永远无法结束
            let mut prefetcher = if is_bot {
                match tokio::time::timeout(std::time::Duration::from_secs(1), &mut fwd_task).await {
                    Ok(result) => result.unwrap_or_default(),
                    Err(_) => {
                        fwd_task.abort();
                        StreamedReadPrefetcher::default()
                    }
                }
            } else {
                fwd_task.await.unwrap_or_default()
            };

            // 4.5 刷新真实 LLM 活动时间、持久化助手消息、更新 Goal 账本并上报上下文占用
            total_usage.accumulate(&assistant_msg.usage);
            if let Some(gr) = &goal_runtime {
                let accounting = gr.accounting();
                let _ = accounting.record_token_usage(&turn_id, &total_usage);
                let has_non_empty = !assistant_msg.joined_text().trim().is_empty()
                    || assistant_msg.content.iter().any(|b| {
                        matches!(b, ContentBlock::Thinking { thinking, .. } if !thinking.trim().is_empty())
                            || matches!(b, ContentBlock::OpaqueReasoning { data, .. } if !data.is_empty())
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
                guard.touch_activity();
                let entry = guard.tree.append(SessionEntryKind::Message {
                    message: LlmMessage::Assistant(assistant_msg.clone()),
                });
                persist_entry_best_effort(&runtime.store, guard.file_path.as_deref(), &entry);
                let reported_used = if used_ctx > 0 {
                    used_ctx
                } else {
                    guard
                        .tree
                        .estimate_context_tokens_with_overhead(fixed_prefix_tokens)
                };
                let _ = runtime.event_tx.send(AcpEvent::Update {
                    session_id: session_id.clone(),
                    update: SessionUpdate::Usage {
                        used: reported_used,
                        size: context_window,
                    },
                });
            }

            // 4.6 处理错误或取消终止（上下文超限时自动触发一次紧急压缩并重试）
            if assistant_msg.stop_reason == StopReason::Aborted || *cancel.borrow() {
                final_stop_reason = "cancelled".into();
                break 'outer;
            }
            if assistant_msg.stop_reason == StopReason::Error {
                let err_text = assistant_msg
                    .error_message
                    .clone()
                    .unwrap_or_else(|| "模型调用发生未知错误".into());
                if !overflow_compacted
                    && is_context_overflow_error(&err_text)
                    && super::bot_execution::prepare(
                        force_compact_now(&runtime, &session, &session_id, cancel.clone()),
                        bot_turn, &queues, &cancel,
                    ).await
                {
                    overflow_compacted = true;
                    has_more_tool_calls = true;
                    continue;
                }
                // 【内置内核】【图片异常】仅在当前回合没有图片输入时才允许移除历史图片重试
                if !has_user_images && !image_recovery_attempted
                    && is_image_request_error(&err_text)
                    && offload_images_for_error_recovery(&runtime, &session, &session_id).await
                {
                    image_recovery_attempted = true;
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
            image_recovery_attempted = false;

            // 4.7 执行工具调用批次（若截断则立刻丢弃预执行缓存并中止未完成任务）
            let tool_calls = assistant_msg.tool_calls();
            has_more_tool_calls = false;
            if !tool_calls.is_empty() {
                let batch_terminate = if assistant_msg.stop_reason == StopReason::Length {
                    drop(prefetcher);
                    fail_truncated_tool_calls(&runtime, &session, &session_id, &tool_calls).await;
                    false
                } else {
                    execute_tool_batch(
                        &runtime,
                        &session,
                        &router,
                        &mut prefetcher,
                        &session_id,
                        &turn_id,
                        &cwd,
                        &tool_calls,
                        goal_runtime.as_ref(),
                        history_handle.as_ref(),
                        &queues,
                        cancel.clone(),
                    )
                    .await
                };
                has_more_tool_calls = !batch_terminate;
            } else {
                drop(prefetcher);
                final_stop_reason = assistant_msg.stop_reason.as_acp_str().into();
            }

            if *cancel.borrow() {
                final_stop_reason = "cancelled".into();
                break 'outer;
            }

            // 4.8 提取本轮工具执行期间到达的 steer 插话
            pending_messages = queues.drain_steering();
        }

        let follow_ups = queues.drain_follow_up();
        if !follow_ups.is_empty() {
            pending_messages = follow_ups;
            continue 'outer;
        }

        // 5. 在会话锁内原子检查竞态队列并释放 active_turn，同时刷新收尾活动时间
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
        guard.touch_activity();
        guard.active_turn = None;
        break 'outer;
    }

    // 兜底确保非正常跳出外层循环（取消/错误）时也清理在途句柄并刷新时间戳
    {
        let mut guard = session.lock().await;
        if guard.active_turn.as_ref().is_some_and(|t| Arc::ptr_eq(&t.queues, &queues)) {
            guard.touch_activity();
            guard.active_turn = None;
        }
    }

    // 6. Goal 回合收尾与在途 prompt_id 结算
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

    // 7. 首轮正常结束且存在非空助手正文时，在后台独立旁路任务中异步生成语义会话标题（零污染主 KV Cache）
    if !is_auto_goal_turn
        && final_stop_reason != "cancelled"
        && final_stop_reason != "error"
        && !*cancel.borrow()
    {
        maybe_spawn_auto_title(runtime, session, session_id).await;
    }
}

/// 提取 `LlmMessage::User` 中的纯文本段落，供回合起点 Jev 路由使用。
fn extract_user_message_text(msg: &LlmMessage) -> String {
    match msg {
        LlmMessage::User { content, .. } => content
            .iter()
            .filter_map(|b| match b {
                ContentBlock::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// 【内置内核】【实质内容延迟落盘】当会话尚未在磁盘建档（`file_path` 为空）且收到首条实质消息
/// 或目标时，一次性将完整会话头与前期累积的配置节点写入新 JSONL 文件；若已落盘则按常规增量追加。
///
/// 参数:
/// - `store`: 可选持久化会话仓库（临时模式为 `None`）
/// - `session`: 目标内置会话可变引用
/// - `entry`: 刚刚追加进 `session.tree` 的实质节点
///
/// 返回:
/// - 若本次调用首次在磁盘创建了会话文件返回 `true`，其余情况返回 `false`
pub fn persist_substantive_entry(
    store: &Option<JsonlSessionStore>,
    session: &mut BuiltinSession,
    entry: &SessionEntry,
) -> bool {
    let Some(st) = store else {
        return false;
    };
    if let Some(path) = session.file_path.as_deref() {
        let _ = st.append(path, entry);
        return false;
    }
    if let Ok(path) = st.create(&session.tree) {
        session.file_path = Some(path);
        return true;
    }
    false
}

/// 尽最大努力追加持久化节点（内存临时会话或尚未发送首条消息的草稿会话无文件路径时静默跳过）。
pub fn persist_entry_best_effort(
    store: &Option<JsonlSessionStore>,
    file_path: Option<&std::path::Path>,
    entry: &SessionEntry,
) {
    if let (Some(st), Some(path)) = (store, file_path) {
        let _ = st.append(path, entry);
    }
}

/// 【内置内核】【检查附件】返回用户消息 message 是否包含真实图片块
fn contains_user_images(message: &LlmMessage) -> bool {
    matches!(message, LlmMessage::User { content, .. }
        if content.iter().any(|block| matches!(block, ContentBlock::Image { .. })))
}
