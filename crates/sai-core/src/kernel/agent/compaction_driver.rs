//! 【内置内核】【前缀安全上下文压缩驱动】协调闲置 0-LLM 微压缩、大图滞回卸载、
//! 共享前缀 L2 自动压缩、超限紧急压缩与 L4 Snip 急救：
//! 1. 热缓存活跃回合中严禁触发 65%/80% 压力期微压缩，保持历史严格只追加；
//! 2. 闲置微压缩按模型 `CacheRetention` 动态选择冷窗阈值（`Short`=30m / `Long`=65m）；
//! 3. 自动 L2 压缩优先以共享主会话前缀模式执行，非增量全量压缩完成后自动重置运行期上下文基线。

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{Mutex as AsyncMutex, watch};

use crate::acp::{AcpEvent, SessionUpdate};
use crate::kernel::ai::CacheRetention;
use crate::kernel::session::compaction::{
    CompactionOutput, CompactionProgressSink, CompactionRunContext, run_compaction_with_progress,
    should_auto_compact,
};
use crate::kernel::session::microcompact::{
    DEFAULT_IDLE_MICROCOMPACT_MINUTES, LONG_CACHE_IDLE_MICROCOMPACT_MINUTES, MicroCompactMode,
    MicroCompactPlan, plan_all_images_offload, plan_image_only_offload, plan_microcompact,
};
use crate::kernel::session::{SessionEntryKind, estimate_fixed_prefix_tokens};

use super::BuiltinSession;
use super::jev_bridge::persist_tool_visibility;
use super::loop_runner::{LoopRuntime, persist_entry_best_effort};
use super::memory_distill_driver::maybe_spawn_compaction_memory_distill;
use super::runtime_context::capture_frozen_system_prompt_with_options;

/// 根据模型缓存保留档位返回闲置 0-LLM 微压缩的安全触发阈值（确保仅在缓存已冷时折叠）。
///
/// 参数:
/// - `retention`: 当前激活模型的 `CacheRetention` 档位
///
/// 返回:
/// - 闲置触发阈值时长（`Long` 为 65 分钟，其余档位为 30 分钟）
pub fn idle_microcompact_threshold(retention: CacheRetention) -> Duration {
    let mins = match retention {
        CacheRetention::Long => LONG_CACHE_IDLE_MICROCOMPACT_MINUTES,
        CacheRetention::Short | CacheRetention::None => DEFAULT_IDLE_MICROCOMPACT_MINUTES,
    };
    Duration::from_secs(mins * 60)
}

/// 确保会话已初始化并持久化冻结系统提示词快照。
///
/// 参数:
/// - `guard`: 已持有锁的会话状态可变引用
/// - `runtime`: 内核共享运行时依赖
///
/// 返回:
/// - 若本次调用新捕获并落盘快照返回 `true`，若沿用已有快照返回 `false`
pub fn ensure_frozen_system_prompt(guard: &mut BuiltinSession, runtime: &LoopRuntime) -> bool {
    guard.sync_agent_shell(runtime);
    if guard.frozen_system_prompt.is_some() {
        return false;
    }
    let direct_names = guard.tool_router.direct_names();
    let base_prompt = runtime.base_prompt();
    let instr_path = runtime.instruction_file();
    let mut frozen = capture_frozen_system_prompt_with_options(
        &guard.cwd,
        &direct_names,
        &guard.agent_shell,
        base_prompt.as_deref(),
        instr_path.as_deref(),
        &guard.skill_policy,
        guard.jev_routing_enabled,
    );
    if let Some(persona) = guard.bot_persona_prompt.as_deref()
        && !persona.trim().is_empty()
    {
        frozen.text.push_str("\n\n");
        frozen.text.push_str(persona);
    }
    let entry = guard.tree.append(SessionEntryKind::SystemPromptSnapshot {
        text: frozen.text.clone(),
        base_prompt_hash: frozen.base_prompt_hash.clone(),
        instruction_hash: frozen.instruction_hash.clone(),
        skills_hash: frozen.skills_hash.clone(),
    });
    persist_entry_best_effort(&runtime.store, guard.file_path.as_deref(), &entry);
    guard.frozen_system_prompt = Some(frozen);
    true
}

/// 估算当前会话固定前缀（冻结系统提示词 + 顶层直接暴露工具 Schema）的 Token 开销。
pub fn current_fixed_prefix_tokens(guard: &BuiltinSession, runtime: &LoopRuntime) -> u64 {
    let sp = guard
        .frozen_system_prompt
        .as_ref()
        .map(|f| f.text.as_str())
        .unwrap_or("");
    estimate_fixed_prefix_tokens(sp, &guard.request_tools(runtime))
}

/// 超期闲置恢复窗口：上游 KV Cache 已过期失效，执行一次 0-LLM 轻压缩（去重 + 折叠旧工具输出）。
pub async fn maybe_idle_microcompact(
    runtime: &LoopRuntime,
    session: &Arc<AsyncMutex<BuiltinSession>>,
    session_id: &str,
) {
    let mut guard = session.lock().await;
    if guard.tree.header.id != session_id {
        return;
    }
    if let Some(plan) = plan_microcompact(
        &guard.tree,
        &guard.cwd,
        guard.model.effective_context_window(),
        MicroCompactMode::Idle,
        false,
    ) {
        apply_microcompact(runtime, &mut guard, session_id, plan);
    }
}

/// 【内置内核】【前缀安全自动上下文压缩入口】
/// 1. Stage 0：仅超硬顶（>16 MiB 或 >24 张图片）时按 8 MiB 低水位滞回批量卸载旧图；
/// 2. 热缓存活跃期严禁执行压力微压缩，避免改写历史消息前缀击穿 KV Cache；
/// 3. Stage 2：达到自动压缩阈值时以共享主会话前缀模式执行 v2 L2 压缩（命中前序 KV 缓存）；
/// 4. Stage 4：逼近硬上限且 L2 失败时降级 0-LLM Snip 急救保底。
pub async fn maybe_auto_compact(
    runtime: &LoopRuntime,
    session: &Arc<AsyncMutex<BuiltinSession>>,
    session_id: &str,
    cancel: watch::Receiver<bool>,
) {
    // 1. 【上下文压缩】【图片卸载】在取得摘要快照的同一把锁内规划并提交
    // 2. Stage 2：结合固定前缀开销判定是否达到自动压缩线，避免热缓存期间过早改写历史
    let (
        should,
        est_tokens,
        fixed_prefix_tokens,
        eff_window,
        model,
        thinking,
        frozen_sp,
        tools,
        snapshot,
        active_goal,
        active_plan,
    ) = {
        let mut guard = session.lock().await;
        if *cancel.borrow() || guard.tree.header.id != session_id {
            return;
        }
        if let Some(plan) = plan_image_only_offload(&guard.tree) {
            apply_microcompact(runtime, &mut guard, session_id, plan);
        }
        ensure_frozen_system_prompt(&mut guard, runtime);
        let direct_tools = guard.request_tools(runtime);
        let sp = guard
            .frozen_system_prompt
            .as_ref()
            .map(|f| f.text.clone())
            .unwrap_or_default();
        let prefix_tok = estimate_fixed_prefix_tokens(&sp, &direct_tools);
        let est = guard.tree.estimate_context_tokens_with_overhead(prefix_tok);
        let eff = guard.model.effective_context_window();
        let flag = should_auto_compact(est, eff, runtime.compaction);
        let built_goal = flag.then(|| guard.tree.current_goal()).flatten();
        (
            flag,
            est,
            prefix_tok,
            eff,
            guard.model.clone(),
            guard.thinking,
            sp,
            direct_tools,
            flag.then(|| guard.tree.clone()),
            built_goal,
            if flag {
                crate::kernel::session::active_state::resolve_active_plan(
                    &guard.tree,
                    &guard.latest_plan,
                )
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
        session_id: Some(session_id),
        session_system_prompt: Some(&frozen_sp),
        session_tools: &tools,
        session_cache_retention: model.cache_retention,
        allow_cache_sharing: true,
    };

    let mut progress = CompactionProgressSink::new(session_id, &runtime.event_tx);
    match run_compaction_with_progress(
        runtime.llm.as_ref(),
        &model,
        &snapshot,
        runtime.compaction,
        &run_ctx,
        cancel.clone(),
        Some(&mut progress),
    )
    .await
    {
        Ok(output) => {
            commit_automatic_summary(
                runtime,
                session,
                &snapshot,
                output,
                fixed_prefix_tokens,
                &cancel,
                progress,
            )
            .await;
        }
        Err(_) => {
            // 3. Stage 4：逼近硬上限且 L2 摘要失败/被拒时降级 0-LLM Snip 急救保底
            let near_ceiling = eff_window > 0
                && est_tokens >= eff_window.saturating_sub(runtime.compaction.reserve_tokens);
            if near_ceiling
                && let Ok(snip_out) = crate::kernel::session::snip::build_snip(
                    &snapshot,
                    active_goal.as_ref(),
                    &active_plan,
                    runtime.compaction.keep_recent_tokens,
                )
            {
                commit_compaction_output(
                    runtime,
                    session,
                    session_id,
                    &snapshot,
                    snip_out,
                    fixed_prefix_tokens,
                    &cancel,
                )
                .await;
            }
        }
    }
}

/// 当上游返回上下文长度超限报错时，按 Emergency MicroCompact -> 独立强压缩 L2 -> L4 Snip 顺序紧急恢复。
pub async fn force_compact_now(
    runtime: &LoopRuntime,
    session: &Arc<AsyncMutex<BuiltinSession>>,
    session_id: &str,
    cancel: watch::Receiver<bool>,
) -> bool {
    // 1. 先执行 0-LLM 紧急微压缩释放冗余工具输出与图片，为后续独立摘要腾出空间
    let compacted_anything = {
        let mut guard = session.lock().await;
        if *cancel.borrow() || guard.tree.header.id != session_id {
            return false;
        }
        let eff = guard.model.effective_context_window();
        plan_microcompact(
            &guard.tree,
            &guard.cwd,
            eff,
            MicroCompactMode::Emergency,
            true,
        )
        .is_some_and(|plan| apply_microcompact(runtime, &mut guard, session_id, plan))
    };

    let (
        model,
        thinking,
        frozen_sp,
        tools,
        fixed_prefix_tokens,
        snapshot,
        active_goal,
        active_plan,
    ) = {
        let mut guard = session.lock().await;
        ensure_frozen_system_prompt(&mut guard, runtime);
        let direct_tools = guard.request_tools(runtime);
        let sp = guard
            .frozen_system_prompt
            .as_ref()
            .map(|f| f.text.clone())
            .unwrap_or_default();
        let prefix_tok = estimate_fixed_prefix_tokens(&sp, &direct_tools);
        let goal = guard.tree.current_goal();
        (
            guard.model.clone(),
            guard.thinking,
            sp,
            direct_tools,
            prefix_tok,
            guard.tree.clone(),
            goal,
            crate::kernel::session::active_state::resolve_active_plan(
                &guard.tree,
                &guard.latest_plan,
            ),
        )
    };

    // 2. 上下文已爆窗时直接走独立强压缩回退（禁用共享前缀，防止二次爆窗）
    let mut aggressive = runtime.compaction;
    aggressive.keep_recent_tokens = aggressive.keep_recent_tokens.min(8_192);
    let run_ctx = CompactionRunContext {
        active_goal: active_goal.as_ref(),
        active_plan: &active_plan,
        session_thinking: thinking,
        custom_instructions: None,
        force_full_merge: true,
        enforce_strict_shrink: true,
        session_id: Some(session_id),
        session_system_prompt: Some(&frozen_sp),
        session_tools: &tools,
        session_cache_retention: model.cache_retention,
        allow_cache_sharing: false,
    };

    let mut progress = CompactionProgressSink::new(session_id, &runtime.event_tx);
    if let Ok(output) = run_compaction_with_progress(
        runtime.llm.as_ref(),
        &model,
        &snapshot,
        aggressive,
        &run_ctx,
        cancel.clone(),
        Some(&mut progress),
    )
    .await
    {
        return commit_automatic_summary(
            runtime,
            session,
            &snapshot,
            output,
            fixed_prefix_tokens,
            &cancel,
            progress,
        )
        .await;
    }

    // 3. 若独立 L2 紧急摘要亦失败/超限，无条件回落 L4 零 LLM Snip 急救裁剪
    if let Ok(snip_out) = crate::kernel::session::snip::build_snip(
        &snapshot,
        active_goal.as_ref(),
        &active_plan,
        aggressive.keep_recent_tokens,
    ) {
        return commit_compaction_output(
            runtime,
            session,
            session_id,
            &snapshot,
            snip_out,
            fixed_prefix_tokens,
            &cancel,
        )
        .await
        .is_some();
    }

    compacted_anything
}

/// 遭遇疑似图片超限/不支持触发的 HTTP 400 报错时，将活跃上下文中所有历史图片卸载为文本指针以便重试恢复。
///
/// 参数:
/// - `runtime`: 内核共享运行时
/// - `session`: 当前会话互斥句柄
/// - `session_id`: 会话 ID
///
/// 返回:
/// - 实际卸载了至少一个图片节点时返回 `true`
pub async fn offload_images_for_error_recovery(
    runtime: &LoopRuntime,
    session: &Arc<AsyncMutex<BuiltinSession>>,
    session_id: &str,
) -> bool {
    let mut guard = session.lock().await;
    if guard.tree.header.id != session_id {
        return false;
    }
    plan_all_images_offload(&guard.tree)
        .is_some_and(|plan| apply_microcompact(runtime, &mut guard, session_id, plan))
}

/// 持久化微压缩叠加层并向前端上报包含固定前缀开销的上下文占用。
pub async fn commit_microcompact(
    runtime: &LoopRuntime,
    session: &Arc<AsyncMutex<BuiltinSession>>,
    session_id: &str,
    plan: MicroCompactPlan,
) {
    let mut guard = session.lock().await;
    apply_microcompact(runtime, &mut guard, session_id, plan);
}

/// 【上下文压缩】【通知客户端】通过 runtime 向 session_id 发送已提交记录 entry 和用量 used、窗口 size，无返回值。
fn publish_compaction(
    runtime: &LoopRuntime,
    session_id: &str,
    entry: &SessionEntryKind,
    used: u64,
    size: u64,
) {
    // 【上下文压缩】【实时提交】模型摘要由带编号的候选或手动回执接管，避免重复发送正文
    let details = runtime.config.launch().compaction_reports
        && !matches!(entry, SessionEntryKind::Compaction { is_snip: false, .. });
    for update in [
        entry.compaction_update(details),
        SessionUpdate::Usage { used, size },
    ] {
        let _ = runtime.event_tx.send(AcpEvent::Update {
            session_id: session_id.to_owned(),
            update,
        });
    }
}

/// 【上下文压缩】【微压缩提交】在 guard 持锁期间按 session_id 写入 plan，使用 runtime 通知客户端，返回是否生效。
fn apply_microcompact(
    runtime: &LoopRuntime,
    guard: &mut BuiltinSession,
    session_id: &str,
    plan: MicroCompactPlan,
) -> bool {
    if plan.is_empty() {
        return false;
    }
    let reason_detail = format!(
        "{}(dedupe={},cards={},ws_pin={})",
        plan.reason,
        plan.deduped_count,
        plan.card_folded_count,
        plan.working_set_pinned.len()
    );
    let entry = guard.tree.append(SessionEntryKind::MicroCompact {
        folded_tool_results: plan.folded_tool_results,
        offloaded_image_entries: plan.offloaded_image_entries,
        tokens_saved: plan.estimated_tokens_saved,
        reason: reason_detail,
    });
    persist_entry_best_effort(&runtime.store, guard.file_path.as_deref(), &entry);
    // 首轮微压缩落盘后自动同步压缩态并注入上下文回查工具（history_search / history_read）
    guard.sync_compaction_state(&runtime.tools);
    let fixed_prefix_tokens = current_fixed_prefix_tokens(guard, runtime);
    let new_est = guard
        .tree
        .estimate_context_tokens_with_overhead(fixed_prefix_tokens);
    publish_compaction(
        runtime,
        session_id,
        &entry.kind,
        new_est,
        guard.model.effective_context_window(),
    );
    true
}

/// 【上下文压缩】【自动提交】用 runtime 和 session 复核 snapshot 与 cancel，按 fixed_prefix_tokens 计入用量。
/// 提交 output 后通过 progress 发送模型撰写的正文，返回是否成功，手动请求由命令回执接管。
async fn commit_automatic_summary(
    runtime: &LoopRuntime,
    session: &Arc<AsyncMutex<BuiltinSession>>,
    snapshot: &crate::kernel::session::SessionTree,
    output: CompactionOutput,
    fixed_prefix_tokens: u64,
    cancel: &watch::Receiver<bool>,
    mut progress: CompactionProgressSink<'_>,
) -> bool {
    // 1. 【上下文压缩】【预览范围】跳过内核重建的用户原话、任务状态与归档指针
    let body =
        crate::kernel::session::compaction_prompt::checkpoint_body(&output.summary).to_owned();
    let committed = commit_compaction_output(
        runtime,
        session,
        progress.session_id,
        snapshot,
        output,
        fixed_prefix_tokens,
        cancel,
    )
    .await
    .is_some();
    // 2. 【上下文压缩】【确认提交】取消或分支变化时只撤销草稿，不把失败候选附到压缩标记上
    if committed {
        progress.committed(body);
    }
    committed
}

/// 【上下文压缩】【提交摘要】按 runtime、session 和 session_id 复核 snapshot 与 cancel，写入 output 并计入 fixed_prefix_tokens，返回最终用量，过期或取消返回空。
pub async fn commit_compaction_output(
    runtime: &LoopRuntime,
    session: &Arc<AsyncMutex<BuiltinSession>>,
    session_id: &str,
    snapshot: &crate::kernel::session::SessionTree,
    output: CompactionOutput,
    fixed_prefix_tokens: u64,
    cancel: &watch::Receiver<bool>,
) -> Option<u64> {
    let distill_summary = output.summary.clone();
    let distill_read_files = output.read_files.clone();
    let distill_modified_files = output.modified_files.clone();
    let distill_is_snip = output.is_snip;

    let (cwd, model, active_bot_id, used) = {
        let mut guard = session.lock().await;
        // 1. 【上下文压缩】【提交复核】导航离开后又回到原叶也会留下记录，过期结果不得进入当前分支
        if *cancel.borrow()
            || guard.tree.header.id != session_id
            || guard.tree.header.id != snapshot.header.id
            || guard.tree.leaf_id != snapshot.leaf_id
            || guard.tree.entries != snapshot.entries
            || output.first_kept_entry_id.as_ref().is_some_and(|id| {
                !crate::kernel::session::projection::project_branch_entries(&guard.tree)
                    .iter()
                    .any(|e| !e.is_compaction && e.entry_id == *id)
            })
        {
            return None;
        }
        // 2. 【上下文压缩】【发布检查点】复核通过后才追加并通知客户端
        let is_full_compaction = !output.incremental;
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
        // 首轮压缩落盘后自动注入上下文回查工具（history_search / history_read）
        let router_changed = guard.sync_compaction_state(&runtime.tools);
        if is_full_compaction {
            guard.runtime_context.initialized = false;
            guard.tool_visibility.reset_after_full_compaction();
            persist_tool_visibility(&mut guard, runtime);
        }
        let effective_prefix = if router_changed {
            current_fixed_prefix_tokens(&guard, runtime)
        } else {
            fixed_prefix_tokens
        };
        let new_est = guard
            .tree
            .estimate_context_tokens_with_overhead(effective_prefix);
        publish_compaction(
            runtime,
            session_id,
            &entry.kind,
            new_est,
            guard.model.effective_context_window(),
        );
        (
            guard.cwd.clone(),
            guard.model.clone(),
            guard.active_bot_id.clone(),
            new_est,
        )
    };

    // 常驻个人 Bot 压缩落盘时自动执行 Pre-Compaction Memory Flush，把检查点摘要落入当日分片日记
    if !distill_is_snip && let Some(bot_id) = active_bot_id {
        let note = crate::kernel::personal::format_pre_compaction_memory_note(
            &distill_summary,
            &distill_read_files,
            &distill_modified_files,
        );
        let _ = crate::kernel::personal::BotStore::default_store()
            .append_daily_memory_note(&bot_id, &note);
    }

    // 常规 L2 压缩落盘释放会话锁后，异步旁路提炼项目与全局记忆（L4 Snip 自动跳过）
    maybe_spawn_compaction_memory_distill(
        runtime.clone(),
        session_id.to_string(),
        cwd,
        model,
        distill_summary,
        distill_read_files,
        distill_modified_files,
        distill_is_snip,
    );
    Some(used)
}
