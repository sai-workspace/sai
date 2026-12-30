//! 【上下文压缩】【手动请求】独立管理 `/compact` 的时序、取消和结果回执。

use std::sync::Arc;

use tokio::sync::{Mutex, watch};
use tokio::task::JoinSet;

use crate::acp::AcpEvent;
use crate::kernel::adapter_commands::finish_kernel_slash;
use crate::kernel::agent::BuiltinSession;
use crate::kernel::agent::compaction_driver::{
    commit_compaction_output, ensure_frozen_system_prompt,
};
use crate::kernel::agent::loop_runner::LoopRuntime;
use crate::kernel::session::active_state::resolve_active_plan;
use crate::kernel::session::compaction::{
    CompactionProgressSink, CompactionRunContext, run_compaction_with_progress,
};
use crate::kernel::session::estimate_fixed_prefix_tokens;

/// 【上下文压缩】【识别命令】从 text 解析 `/compact`，命中时返回可为空的摘要要求，其他指令返回空。
pub(super) fn instructions(text: &str) -> Option<&str> {
    let mut parts = text.trim().splitn(2, char::is_whitespace);
    (parts.next()? == "/compact").then(|| parts.next().unwrap_or_default().trim())
}

/// 【上下文压缩】【分派手动请求】在派生任务前为 session 登记取消信号，按 prompt_id 结算请求。
/// tasks 持有会话摘要任务，runtime 提供模型和更新通道；参数 instructions 是用户补充要求，无返回值。
pub(super) async fn dispatch(
    tasks: &mut JoinSet<()>,
    runtime: &LoopRuntime,
    session: Arc<Mutex<BuiltinSession>>,
    session_id: String,
    prompt_id: u64,
    instructions: &str,
) {
    let mut guard = session.lock().await;
    if guard.manual_compaction_cancel.is_some() || guard.active_turn.is_some() {
        let _ = runtime.event_tx.send(AcpEvent::PromptRejected {
            prompt_id,
            message: "请在当前回合或压缩请求结束后再压缩".into(),
        });
        return;
    }
    let (cancel_tx, cancel) = watch::channel(false);
    guard.manual_compaction_cancel = Some(cancel_tx);
    drop(guard);
    tasks.spawn(run(
        runtime.clone(),
        session,
        session_id,
        prompt_id,
        instructions.to_owned(),
        cancel,
    ));
}

/// 【上下文压缩】【结算手动请求】用 runtime、session 和 instructions 生成摘要，关闭 prompt_id 并释放取消句柄。
/// cancel 表示用户已中断；已提交结果仍返回成功回执，未提交的取消请求不输出正文，无返回值。
async fn run(
    runtime: LoopRuntime,
    session: Arc<Mutex<BuiltinSession>>,
    session_id: String,
    prompt_id: u64,
    instructions: String,
    cancel: watch::Receiver<bool>,
) {
    // 【上下文压缩】【手动回执】保留预览直到正式回复就绪，避免校验或等待会话锁时界面清空
    let mut progress = CompactionProgressSink::new(&session_id, &runtime.event_tx);
    let result = compact(&runtime, &session, &instructions, &cancel, &mut progress).await;
    let mut guard = session.lock().await;
    if result.is_ok() {
        progress.manual_committed();
    }
    drop(progress);
    guard.manual_compaction_cancel = None;
    if guard.has_goal
        && let Some(gr) = &guard.goal_runtime
    {
        gr.notify_idle();
    }
    match result {
        Ok(reply) => finish_kernel_slash(&runtime, prompt_id, session_id, reply),
        Err(_) if *cancel.borrow() => {
            let _ = runtime.event_tx.send(AcpEvent::PromptFinished {
                prompt_id,
                stop_reason: "cancelled".into(),
                usage: None,
            });
        }
        Err(err) => finish_kernel_slash(
            &runtime,
            prompt_id,
            session_id,
            format!("上下文压缩未执行：{err}"),
        ),
    }
}

/// 【上下文压缩】【执行手动请求】按 session 快照和 instructions 通过 runtime 请求模型，受 cancel 控制。
/// 通过 progress 转发当前会话摘要，成功返回展示用回执，失败返回未提交原因。
async fn compact(
    runtime: &LoopRuntime,
    session: &Arc<Mutex<BuiltinSession>>,
    instructions: &str,
    cancel: &watch::Receiver<bool>,
    progress: &mut CompactionProgressSink<'_>,
) -> Result<String, String> {
    let session_id = progress.session_id;
    // 1. 冻结摘要所用的分支和前缀，网络请求期间不持会话锁
    let (model, thinking, frozen_sp, tools, fixed_prefix_tokens, snapshot, goal, plan) = {
        let mut guard = session.lock().await;
        if *cancel.borrow() {
            return Err("上下文压缩已取消".into());
        }
        ensure_frozen_system_prompt(&mut guard, runtime);
        let tools = guard.request_tools(runtime);
        let frozen_sp = guard
            .frozen_system_prompt
            .as_ref()
            .map(|frozen| frozen.text.clone())
            .unwrap_or_default();
        let fixed_prefix_tokens = estimate_fixed_prefix_tokens(&frozen_sp, &tools);
        (
            guard.model.clone(),
            guard.thinking,
            frozen_sp,
            tools,
            fixed_prefix_tokens,
            guard.tree.clone(),
            guard.tree.current_goal(),
            resolve_active_plan(&guard.tree, &guard.latest_plan),
        )
    };

    // 2. 只在生成摘要期间转发预览，后续以通过审计的检查点为准
    let run_ctx = CompactionRunContext {
        active_goal: goal.as_ref(),
        active_plan: &plan,
        session_thinking: thinking,
        custom_instructions: (!instructions.is_empty()).then_some(instructions),
        force_full_merge: false,
        enforce_strict_shrink: false,
        session_id: Some(session_id),
        session_system_prompt: Some(&frozen_sp),
        session_tools: &tools,
        session_cache_retention: model.cache_retention,
        allow_cache_sharing: true,
    };
    let output = run_compaction_with_progress(
        runtime.llm.as_ref(),
        &model,
        &snapshot,
        runtime.compaction,
        &run_ctx,
        cancel.clone(),
        Some(progress),
    )
    .await?;
    let before = output.tokens_before;
    let mode_tag = if output.incremental {
        "增量保前缀"
    } else {
        "全量合并"
    };
    let pin_note = if output.audit_pinned_count > 0 {
        format!(" · A1 Pin 兜底 {} 条", output.audit_pinned_count)
    } else {
        String::new()
    };
    let summary = output.summary.clone();
    let after = commit_compaction_output(
        runtime,
        session,
        session_id,
        &snapshot,
        output,
        fixed_prefix_tokens,
        cancel,
    )
    .await
    .ok_or_else(|| "会话或分支已变化".to_owned())?;
    Ok(format!(
        "上下文压缩完成（{mode_tag}{pin_note}）：约 {before} tokens -> ~{after} tokens。\n\n{summary}"
    ))
}
