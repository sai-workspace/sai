//! 【内置内核】【压缩后异步记忆提炼驱动】在常规 L2 压缩（自动压缩 / 手动 `/compact`）落盘后，
//! 以完全隔离的单轮旁路请求（空工具面、独立系统提示词、关闭会话缓存键与推理思考）提炼
//! 项目级与全局级长期记忆，零阻断主对话、零污染主上下文 KV Cache。

use std::time::{Duration, Instant};

use serde_json::json;
use tokio::sync::watch;

use crate::acp::{AcpEvent, SessionUpdate};
use crate::kernel::ai::{
    CacheRetention, ContentBlock, LlmContext, LlmMessage, ModelSpec, StopReason, StreamOptions,
    ThinkingLevel,
};
use crate::kernel::session::generate_entry_id;
use crate::kernel::session::memory_distill::{
    DistilledMemoryApplied, MEMORY_DISTILL_SYSTEM_PROMPT, apply_memory_distill_plan,
    build_memory_distill_prompt, parse_memory_distill_response,
};
use crate::kernel::tools::memory::list_scoped_memory_summaries;
use crate::kernel::tools::memory_scope::{MemoryScope, resolve_project_memory_dir};

use super::loop_runner::LoopRuntime;

/// 单次旁路记忆提炼请求的硬超时上限，防止慢响应长期挂起后台协程。
const DISTILL_REQUEST_TIMEOUT: Duration = Duration::from_secs(25);

/// 触发提炼的压缩摘要最小有效字符长度，避免对空洞摘要发起无效调用。
const MIN_SUMMARY_CHARS: usize = 40;

/// ACP 时间线卡片中用于标识压缩后记忆提炼的工具名与类别。
pub const MEMORY_DISTILL_TOOL_KIND: &str = "memory_distill";

/// 【内置内核】【解析记忆提炼模型】按 `memory.model` > `title.model` > 当前会话激活模型 的优先级解析。
///
/// 参数:
/// - `runtime`: 内核共享运行时依赖
/// - `session_model`: 当前会话激活模型规格
///
/// 返回:
/// - 最终用于执行旁路提炼请求的 [`ModelSpec`]
pub fn resolve_distill_model(runtime: &LoopRuntime, session_model: &ModelSpec) -> ModelSpec {
    let mem_cfg = runtime.memory_distill_config();
    let title_cfg = runtime.session_title_config();
    let configured_key = mem_cfg.model.as_deref().or(title_cfg.model.as_deref());
    let Some(key) = configured_key else {
        return session_model.clone();
    };
    runtime
        .config
        .with_registry(|reg| reg.find_or_derive(key))
        .unwrap_or_else(|| session_model.clone())
}

/// 【内置内核】【压缩落盘后启动异步旁路记忆提炼】仅对主会话（非子 Worker）、非 Snip 急救裁剪、
/// 开启自动提炼配置且压缩摘要非空的场景后台启动；失败或无新增记忆时完全静默。
///
/// 参数:
/// - `runtime`: 内核共享运行时依赖
/// - `session_id`: 触发压缩的会话 ID
/// - `cwd`: 当前工作区目录
/// - `session_model`: 当前会话激活模型规格
/// - `summary`: L2 压缩产出的摘要正文
/// - `read_files`: 压缩区间涉及的读取文件列表
/// - `modified_files`: 压缩区间涉及的修改文件列表
/// - `is_snip`: 是否为 L4 零 LLM Snip 急救裁剪（为 `true` 时直接跳过）
#[allow(clippy::too_many_arguments)]
pub fn maybe_spawn_compaction_memory_distill(
    runtime: LoopRuntime,
    session_id: String,
    cwd: String,
    session_model: ModelSpec,
    summary: String,
    read_files: Vec<String>,
    modified_files: Vec<String>,
    is_snip: bool,
) {
    // 1. 过滤子 Worker、L4 Snip 急救、开关关闭或内容过短的摘要
    if runtime.worker_depth > 0 || is_snip {
        return;
    }
    let cfg = runtime.memory_distill_config();
    if !cfg.auto_distill_on_compaction {
        return;
    }
    if summary.trim().chars().count() < MIN_SUMMARY_CHARS {
        return;
    }

    let distill_model = resolve_distill_model(&runtime, &session_model);

    // 2. 启动独立后台协程，不持会话锁且不阻塞后续对话轮次
    tokio::spawn(async move {
        let started = Instant::now();
        let cwd_opt = (!cwd.trim().is_empty()).then_some(cwd.as_str());
        let project_label = cwd_opt
            .and_then(|c| resolve_project_memory_dir(&runtime.memories_dir, c))
            .map(|(id, _)| id.label);
        let existing_project = list_scoped_memory_summaries(
            &runtime.memories_dir,
            cwd_opt,
            Some(MemoryScope::Project),
        );
        let existing_global = list_scoped_memory_summaries(
            &runtime.memories_dir,
            cwd_opt,
            Some(MemoryScope::Global),
        );

        let prompt_text = build_memory_distill_prompt(
            &summary,
            &read_files,
            &modified_files,
            project_label.as_deref(),
            &existing_project,
            &existing_global,
        );

        let Ok(raw_output) = run_distill_llm_request(&runtime, &distill_model, prompt_text).await
        else {
            return;
        };
        let Ok(plan) = parse_memory_distill_response(&raw_output) else {
            return;
        };
        if plan.is_empty() {
            return;
        }

        let applied = apply_memory_distill_plan(&runtime.memories_dir, cwd_opt, &session_id, &plan);
        if applied.is_empty() {
            return;
        }

        emit_memory_distill_card(
            &runtime,
            &session_id,
            &distill_model.full_key(),
            &applied,
            started.elapsed().as_millis(),
        );
    });
}

/// 执行单次隔离的记忆提炼模型流式请求（无工具、关闭缓存键、关闭思考、25 秒硬超时）。
async fn run_distill_llm_request(
    runtime: &LoopRuntime,
    model: &ModelSpec,
    prompt_text: String,
) -> Result<String, String> {
    let eff_thinking = model.clamp_thinking(ThinkingLevel::Off);
    let max_tokens = 1024u32.min(model.max_tokens.max(256));
    let llm_ctx = LlmContext {
        system_prompt: MEMORY_DISTILL_SYSTEM_PROMPT.to_string(),
        messages: vec![LlmMessage::User {
            content: vec![ContentBlock::Text { text: prompt_text }],
            timestamp: chrono::Utc::now().timestamp_millis(),
        }],
        tools: Vec::new(),
    };
    let stream_opts = StreamOptions {
        thinking_level: eff_thinking,
        max_tokens: Some(max_tokens),
        temperature: Some(0.1),
        session_id: None,
        cache_retention: CacheRetention::None,
        api_key: None,
    };
    let (_cancel_tx, cancel_rx) = watch::channel(false);

    let response = tokio::time::timeout(
        DISTILL_REQUEST_TIMEOUT,
        runtime
            .llm
            .stream(model, &llm_ctx, &stream_opts, None, cancel_rx),
    )
    .await
    .map_err(|_| "记忆提炼模型请求超时（25s）".to_string())?;

    if matches!(response.stop_reason, StopReason::Aborted | StopReason::Error) {
        return Err(response
            .error_message
            .unwrap_or_else(|| "记忆提炼模型返回错误".into()));
    }
    let raw = response.joined_text();
    if raw.trim().is_empty() {
        return Err("记忆提炼模型返回空文本".into());
    }
    Ok(raw)
}

/// 仅当实际写入或更新了至少一条记忆时，向前端时间线发送紧凑可展开回执卡片。
fn emit_memory_distill_card(
    runtime: &LoopRuntime,
    session_id: &str,
    model_key: &str,
    applied: &[DistilledMemoryApplied],
    elapsed_ms: u128,
) {
    let proj_count = applied
        .iter()
        .filter(|a| a.scope == MemoryScope::Project)
        .count();
    let glob_count = applied
        .iter()
        .filter(|a| a.scope == MemoryScope::Global)
        .count();

    let mut summary_parts = Vec::new();
    if proj_count > 0 {
        summary_parts.push(format!("项目 +{proj_count}"));
    }
    if glob_count > 0 {
        summary_parts.push(format!("全局 +{glob_count}"));
    }
    let title = format!(
        "压缩记忆提炼 · {} ({elapsed_ms}ms)",
        summary_parts.join(" · ")
    );

    let mut lines = vec![format!(
        "模型: {model_key} | 耗时: {elapsed_ms}ms | 更新 {} 条记忆（输入 `/memory` 可管理与修改）",
        applied.len()
    )];
    for item in applied {
        let mode = if item.append { "追加" } else { "写入" };
        lines.push(format!(
            "  [{}] {} ({mode}) -> {}",
            item.scope.label_zh(),
            item.name,
            item.path.display()
        ));
    }

    let _ = runtime.event_tx.send(AcpEvent::Update {
        session_id: session_id.to_string(),
        update: SessionUpdate::ToolCall {
            call_id: format!("mem-distill-{}", generate_entry_id()),
            name: MEMORY_DISTILL_TOOL_KIND.into(),
            title,
            kind: "other".into(),
            status: "completed".into(),
            raw_input: Some(json!({
                "model": model_key,
                "projectCount": proj_count,
                "globalCount": glob_count,
            })),
            output: Some(lines.join("\n")),
            diffs: Vec::new(),
            images: Vec::new(),
        },
    });
}
