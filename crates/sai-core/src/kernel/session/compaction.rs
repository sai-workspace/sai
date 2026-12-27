//! 【内置内核】【v2 共享前缀上下文压缩引擎】融合共享前缀零重构摘要（对标 Codex）、
//! v2 四节结构化检查点、增量检查点前缀保留、A1 红线审计、受控瞬时 Pin 与双重严格缩小门禁：
//! 1. 常规自动压缩与手动 `/compact` 优先复用主会话冻结 `system_prompt`、`tools` 与实时消息前缀，
//!    仅在末尾追加单条压缩指令，摘要请求本身直接命中前序 KV 缓存；
//! 2. 超限急救或共享前缀触顶时自动无缝降级为独立文本摘要模式（并保留 `Short` 缓存以加速 A1 重试）；
//! 3. 思考模型自适应推理强度 + 空摘要/误调工具降档保护 + 末条 `user` 第 2 文本块追加反馈保 KV 断点。

mod progress;

pub(crate) use progress::CompactionProgressSink;

use std::collections::BTreeSet;

use tokio::sync::watch;

use crate::acp::{PlanItem, ThreadGoal};
use crate::kernel::ai::{
    CacheRetention, ContentBlock, LlmClient, LlmContext, LlmMessage, ModelSpec, StopReason,
    StreamOptions, ThinkingLevel, ToolSchema,
};

use super::audit::{
    DeterministicConstraintLedger, audit_checkpoint_summary, format_pinned_source_rules,
    verify_strict_shrink,
};
use super::compaction_prompt::{
    COMPACTION_SYSTEM_PROMPT, CheckpointPrompt, checkpoint_body, compile_v2_checkpoint,
    detect_prefer_zh, render_checkpoint_preview_size, serialize_entries_for_summary,
};
use super::microcompact::{
    archived_range_metadata, collect_verbatim_user_anchors, extract_deterministic_tool_evidence,
};
use super::{
    SessionEntry, SessionEntryKind, SessionTree, estimate_fixed_prefix_tokens,
    estimate_message_tokens,
};

/// 自动与手动上下文压缩参数。
#[derive(Debug, Clone, Copy)]
pub struct CompactionSettings {
    /// 距离模型上下文窗口上限的预留安全空间（Token）
    pub reserve_tokens: u64,
    /// 压缩后优先完整保留的近期对话 Token 预算
    pub keep_recent_tokens: u64,
    /// 上下文占比达到该比例时触发自动压缩
    pub trigger_ratio: f64,
    /// 增量检查点最大叠加层数（达到上限后合并为一个干净检查点，对齐 Weave `cacheMaxCheckpoints = 4`）
    pub max_incremental_checkpoints: usize,
    /// 启用增量前缀保护时的最小净待压缩跨度（Token）
    pub min_incremental_savings_tokens: u64,
    /// 是否优先在已有检查点之后追加增量检查点以保住前置 KV Cache
    pub cache_preserve_prefix: bool,
}

impl Default for CompactionSettings {
    fn default() -> Self {
        Self {
            reserve_tokens: 16_384,
            keep_recent_tokens: 20_000,
            trigger_ratio: 0.80,
            max_incremental_checkpoints: 4,
            min_incremental_savings_tokens: 4_096,
            cache_preserve_prefix: true,
        }
    }
}

/// 传入压缩管线的运行期任务上下文（含共享前缀压缩所需主会话参数）。
#[derive(Debug, Clone, Default)]
pub struct CompactionRunContext<'a> {
    pub active_goal: Option<&'a ThreadGoal>,
    pub active_plan: &'a [PlanItem],
    pub session_thinking: ThinkingLevel,
    pub custom_instructions: Option<&'a str>,
    pub force_full_merge: bool,
    pub enforce_strict_shrink: bool,
    /// 主会话 ID（供共享前缀压缩透传 `prompt_cache_key`；独立回退时自动派生 `{sid}-compact`）
    pub session_id: Option<&'a str>,
    /// 主会话冻结的系统提示词（用于共享前缀压缩，为 `None` 时走独立回退模式）
    pub session_system_prompt: Option<&'a str>,
    /// 主会话静态工具 Schema（共享前缀压缩必须原样携带以保证 `tools + system` 字节一致）
    pub session_tools: &'a [ToolSchema],
    /// 主会话缓存保留档位（与主回合保持一致以复用同一 TTL 分片）
    pub session_cache_retention: CacheRetention,
    /// 是否允许优先尝试共享前缀压缩（超限急救 `force_compact_now` 设为 `false`）
    pub allow_cache_sharing: bool,
}

/// 单次上下文压缩产出的摘要、归档区间与文件足迹结果。
#[derive(Debug, Clone)]
pub struct CompactionOutput {
    pub summary: String,
    pub first_kept_entry_id: Option<String>,
    pub tokens_before: u64,
    pub read_files: Vec<String>,
    pub modified_files: Vec<String>,
    /// 是否为保留旧检查点前缀的增量检查点
    pub incremental: bool,
    /// 本次被折叠归档的起始消息节点 ID（供 `history_search` / `history_read` 定位）
    pub archived_from_id: Option<String>,
    /// 本次被折叠归档的结束消息节点 ID
    pub archived_to_id: Option<String>,
    /// 是否由 L4 零 LLM Snip 急救生成
    pub is_snip: bool,
    /// A1 审计触发受控瞬时 Pin 兜底补回的规则条数
    pub audit_pinned_count: usize,
}

/// v2 第 4 节近期关键原话锚点默认预算（对齐 Weave v0.8.0：`4 条 / 960 tok / 6144 B / 单条 2304 B`）。
const VERBATIM_MAX_MESSAGES: usize = 4;
const VERBATIM_MAX_TOKENS: u64 = 960;
const VERBATIM_MAX_TOTAL_BYTES: usize = 6_144;
const VERBATIM_MAX_SINGLE_BYTES: usize = 2_304;
/// 摘要输出最大 Token 上限（8192，防止思考模型耗尽 4096 额度吐空摘要）。
const SUMMARY_MAX_OUTPUT_TOKENS: u32 = 8_192;
/// 摘要失败/审计硬冲突/空摘要的最大重试次数（总计最多 1 + 2 = 3 次尝试）。
const MAX_SUMMARY_RETRIES: usize = 2;

/// 【上下文压缩】【触发线】根据有效窗口 context_window 和配置 settings 返回自动压缩阈值，零窗口返回零。
pub fn auto_compact_threshold(context_window: u64, settings: CompactionSettings) -> u64 {
    let ratio = (context_window as f64 * settings.trigger_ratio) as u64;
    ratio
        .min(context_window.saturating_sub(settings.reserve_tokens))
        .max(context_window / 2)
}

/// 判断当前上下文 Token 估算值是否达到自动压缩阈值。
pub fn should_auto_compact(
    estimated_tokens: u64,
    context_window: u64,
    settings: CompactionSettings,
) -> bool {
    context_window > 0 && estimated_tokens >= auto_compact_threshold(context_window, settings)
}

/// 判断模型返回的错误信息是否属于上下文长度超限（用于触发紧急压缩或独立摘要回退）。
pub fn is_context_overflow_error(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("context_length_exceeded")
        || lower.contains("maximum context length")
        || lower.contains("prompt is too long")
        || lower.contains("too many tokens")
        || lower.contains("exceeds the context")
        || lower.contains("context window")
        || lower.contains("input is too long")
        || lower.contains("tokens exceed")
        || lower.contains("413")
}

/// 在当前路径中查找安全切分点（保证工具调用与对应工具结果不被拆散；单轮超长工具链支持按 Assistant 边界回退切分）。
pub fn find_safe_cut_index(path: &[&SessionEntry], keep_recent_tokens: u64) -> Option<usize> {
    let start_after = path
        .iter()
        .rposition(|e| matches!(e.kind, SessionEntryKind::Compaction { .. }))
        .map_or(0, |i| i + 1);

    let mut kept_tokens = 0u64;
    // 【上下文压缩】【切分边界】通知占用上下文预算，但不会开始新的用户回合
    let user_turn = |index: usize| {
        let entry = path[index];
        matches!(
            entry.kind,
            SessionEntryKind::Message {
                message: LlmMessage::User { .. }
            }
        ) && !entry.is_background_notification()
    };
    let mut user_candidate: Option<usize> = None;
    let mut assistant_candidate: Option<usize> = None;

    for idx in (start_after..path.len()).rev() {
        let SessionEntryKind::Message { message } = &path[idx].kind else {
            continue;
        };
        kept_tokens = kept_tokens.saturating_add(estimate_message_tokens(message));
        if kept_tokens >= keep_recent_tokens {
            if user_turn(idx) {
                user_candidate = Some(idx);
                break;
            }
            // 在 Assistant 边界切分可保证 Assistant(ToolCall) 与其后的 ToolResult 成对保留不被割裂
            if assistant_candidate.is_none() && matches!(message, LlmMessage::Assistant(_)) {
                assistant_candidate = Some(idx);
            }
        }
    }

    let has_earlier = |cut_idx: usize| {
        path[start_after..cut_idx]
            .iter()
            .any(|e| matches!(e.kind, SessionEntryKind::Message { .. }))
    };

    // 1. 优先使用预算达标的 User 边界
    if let Some(cut_idx) = user_candidate
        && has_earlier(cut_idx)
    {
        return Some(cut_idx);
    }
    // 2. 若尾部总 Token 未超过保留预算，手动压缩时退化为保留最后一条 User 回合
    if let Some(last_user) = (start_after..path.len()).rev().find(|&i| user_turn(i))
        && has_earlier(last_user)
    {
        return Some(last_user);
    }
    // 3. 单轮超长工具循环兜底：无更早 User 边界时，按 Assistant 边界安全切分，避免自动压缩失效
    if let Some(cut_idx) = assistant_candidate
        && has_earlier(cut_idx)
    {
        return Some(cut_idx);
    }
    if let Some(last_asst) = (start_after..path.len()).rev().find(|&i| {
        matches!(
            path[i].kind,
            SessionEntryKind::Message {
                message: LlmMessage::Assistant(_)
            }
        )
    }) {
        let earlier_msg_count = path[start_after..last_asst]
            .iter()
            .filter(|e| matches!(e.kind, SessionEntryKind::Message { .. }))
            .count();
        if earlier_msg_count >= 2 {
            return Some(last_asst);
        }
    }
    None
}

/// 从待压缩路径节点及上次压缩检查点中累积提取读过与改过的文件清单。
pub fn extract_file_operations(entries: &[&SessionEntry]) -> (Vec<String>, Vec<String>) {
    let mut read_set: BTreeSet<String> = BTreeSet::new();
    let mut modified_set: BTreeSet<String> = BTreeSet::new();

    for entry in entries {
        match &entry.kind {
            SessionEntryKind::Compaction {
                read_files,
                modified_files,
                ..
            } => {
                for f in read_files {
                    read_set.insert(f.clone());
                }
                for f in modified_files {
                    modified_set.insert(f.clone());
                }
            }
            SessionEntryKind::Message {
                message: LlmMessage::Assistant(asst),
            } => {
                for (_, name, args) in asst.tool_calls() {
                    let Some(path) = args["path"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    else {
                        continue;
                    };
                    match name.as_str() {
                        "read" => {
                            read_set.insert(path.to_string());
                        }
                        "edit" | "write" => {
                            modified_set.insert(path.to_string());
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }

    // 已经修改过的文件不再重复出现在只读列表中
    let read_only: Vec<String> = read_set
        .into_iter()
        .filter(|f| !modified_set.contains(f))
        .collect();
    let modified: Vec<String> = modified_set.into_iter().collect();
    (read_only, modified)
}

/// 【内置内核】【执行 v2 上下文压缩】支持共享主会话前缀缓存、Goal/Plan 感知、增量检查点前缀保留、
/// 引擎确定性填充第 4 节原话、A1 红线审计、受控瞬时 Pin、思考降档重试与双重严格缩小门禁。
///
/// 参数:
/// - `llm`: 模型流式客户端
/// - `model`: 当前模型规格
/// - `tree`: 待压缩的会话树快照
/// - `settings`: 压缩阈值与保留预算参数
/// - `run_ctx`: 运行期任务与共享前缀上下文
/// - `cancel`: 取消监听信号
///
/// 返回:
/// - 成功时返回结构化 `CompactionOutput`，失败或无需压缩时返回说明文本
pub async fn run_compaction_with_context(
    llm: &dyn LlmClient,
    model: &ModelSpec,
    tree: &SessionTree,
    settings: CompactionSettings,
    run_ctx: &CompactionRunContext<'_>,
    cancel: watch::Receiver<bool>,
) -> Result<CompactionOutput, String> {
    run_compaction_with_progress(llm, model, tree, settings, run_ctx, cancel, None).await
}

/// 【上下文压缩】【带进度执行】压缩 tree，按 run_ctx 请求 llm；progress 存在时实时转发候选正文。
/// 保留原有 cancel 语义，返回通过校验的检查点或错误说明。
pub(crate) async fn run_compaction_with_progress(
    llm: &dyn LlmClient,
    model: &ModelSpec,
    tree: &SessionTree,
    settings: CompactionSettings,
    run_ctx: &CompactionRunContext<'_>,
    cancel: watch::Receiver<bool>,
    mut progress: Option<&mut CompactionProgressSink<'_>>,
) -> Result<CompactionOutput, String> {
    let effective = tree.effective_entries();
    let path: Vec<_> = effective.iter().collect();
    let recall = super::effective::recall_hint();
    let fixed_prefix_tokens = run_ctx.session_system_prompt.map_or(0, |sp| {
        estimate_fixed_prefix_tokens(sp, run_ctx.session_tools)
    });
    let tokens_before = tree.estimate_context_tokens_with_overhead(fixed_prefix_tokens);
    let Some(cut_idx) = find_safe_cut_index(&path, settings.keep_recent_tokens) else {
        return Err("当前会话历史较短，暂无需压缩".into());
    };

    // 1. 决定“增量追加检查点”还是“全量合并旧检查点”（保 KV Cache 前缀）
    let (span_start, incremental, prior_summaries) =
        select_incremental_or_merge_span(&path, cut_idx, settings, run_ctx.force_full_merge);
    let span = &path[span_start..cut_idx];

    let covered = if incremental { span } else { &path[..cut_idx] };
    let (source_reads, source_modifications) = extract_file_operations(covered);
    let tool_evidence = extract_deterministic_tool_evidence(span);
    let (active, ledger) = DeterministicConstraintLedger::for_compaction(tree, &path, covered);
    let anchors = collect_verbatim_user_anchors(
        &active.anchors(span),
        VERBATIM_MAX_MESSAGES,
        VERBATIM_MAX_TOKENS,
        VERBATIM_MAX_TOTAL_BYTES,
        VERBATIM_MAX_SINGLE_BYTES,
    );
    let (archived_from_id, archived_to_id, archived_msg_count) = archived_range_metadata(span);
    let (shadowed_tokens, shadowed_bytes) = measure_shadowed_span(span, &prior_summaries);

    // 2. 【上下文压缩】【摘要规范】按实际覆盖范围决定详略，独立回退才序列化历史，保留尾段不进入独立请求
    if prior_summaries.is_empty()
        && !span
            .iter()
            .any(|entry| super::compaction_prompt::has_summary_source(entry))
    {
        return Err("未找到可供摘要的历史对话内容".into());
    }
    // 【上下文压缩】【语言回溯】通知连续到达时，沿切分点之前的原始分支查找最近的用户语言
    let prefer_zh = detect_prefer_zh(
        &tree.path_to(path[cut_idx].parent_id.as_deref()),
        run_ctx.active_goal,
    );
    // 优先从会话树回溯最近成功更新的任务清单，确保外部调用方遗漏缓存时也能保留 Todo 状态
    let resolved_plan = super::active_state::resolve_active_plan(tree, run_ctx.active_plan);
    let active_plan = resolved_plan.as_slice();
    let prompt = CheckpointPrompt {
        active_goal: run_ctx.active_goal,
        active_plan,
        tool_evidence: &tool_evidence,
        custom_instructions: run_ctx.custom_instructions,
        incremental,
        prefer_zh,
        covered_tokens: shadowed_tokens,
    };
    let base_session_messages =
        if run_ctx.allow_cache_sharing && run_ctx.session_system_prompt.is_some() {
            tree.model_messages()
        } else {
            Vec::new()
        };
    let mut shared = (!base_session_messages.is_empty()).then(|| prompt.shared(&path[cut_idx..]));
    let standalone = std::cell::LazyCell::new(|| {
        let transcript = serialize_entries_for_summary(span);
        prompt.standalone(&prior_summaries, &transcript)
    });

    // 3. 优先以共享主会话前缀模式执行摘要（命中前序 KV 缓存）；超限或误调工具时无缝回退独立模式
    let mut effort = if shared.is_some() {
        initial_cache_sharing_thinking(model, run_ctx.session_thinking)
    } else {
        initial_standalone_thinking(model, run_ctx.session_thinking)
    };
    let mut feedback_block: Option<String> = None;
    let mut last_err = String::from("生成压缩摘要失败");
    let mut attempt = 0usize;

    while attempt <= MAX_SUMMARY_RETRIES {
        if *cancel.borrow() {
            return Err("上下文压缩已取消".into());
        }
        let mut content_blocks = vec![ContentBlock::Text {
            text: shared.as_ref().unwrap_or_else(|| &standalone).clone(),
        }];
        if let Some(fb) = &feedback_block {
            content_blocks.push(ContentBlock::Text { text: fb.clone() });
        }
        let trailing_user = LlmMessage::User {
            content: content_blocks,
            timestamp: chrono::Utc::now().timestamp_millis(),
        };

        let (ctx, opts) = if shared.is_some() {
            let mut messages = base_session_messages.clone();
            messages.push(trailing_user);
            (
                LlmContext {
                    system_prompt: run_ctx
                        .session_system_prompt
                        .unwrap_or_default()
                        .to_string(),
                    messages,
                    tools: run_ctx.session_tools.to_vec(),
                },
                StreamOptions {
                    thinking_level: effort,
                    max_tokens: Some(SUMMARY_MAX_OUTPUT_TOKENS),
                    temperature: None,
                    session_id: run_ctx.session_id.map(str::to_string),
                    cache_retention: run_ctx.session_cache_retention,
                    api_key: None,
                },
            )
        } else {
            let standalone_retention = if run_ctx.session_cache_retention == CacheRetention::None {
                CacheRetention::None
            } else {
                CacheRetention::Short
            };
            (
                LlmContext {
                    system_prompt: COMPACTION_SYSTEM_PROMPT.into(),
                    messages: vec![trailing_user],
                    tools: Vec::new(),
                },
                StreamOptions {
                    thinking_level: effort,
                    max_tokens: Some(SUMMARY_MAX_OUTPUT_TOKENS),
                    temperature: Some(0.2),
                    session_id: run_ctx.session_id.map(|s| format!("{s}-compact")),
                    cache_retention: standalone_retention,
                    api_key: None,
                },
            )
        };

        let resp = match progress.as_deref_mut() {
            Some(sink) => sink.stream(llm, model, &ctx, &opts, cancel.clone()).await,
            None => llm.stream(model, &ctx, &opts, None, cancel.clone()).await,
        };
        if *cancel.borrow() || resp.stop_reason == StopReason::Aborted {
            return Err("上下文压缩已取消".into());
        }
        // 3.1 【上下文压缩】【完整性检查】即使带有正文，误调工具、截断或只有引擎占位节的响应也不能覆盖历史
        let tool_use = resp.stop_reason == StopReason::ToolUse || !resp.tool_calls().is_empty();
        let raw_summary = resp.joined_text();
        let invalid = match resp.stop_reason {
            StopReason::Error => Some(
                resp.error_message
                    .unwrap_or_else(|| "生成压缩摘要失败".into()),
            ),
            _ if tool_use => Some("压缩摘要包含工具调用".into()),
            StopReason::Length => {
                feedback_block = Some("Output was truncated. Shorten sections 1–3, retain exact constraints and finish all sections. Use no tools.".into());
                Some("压缩摘要因达到输出上限而截断".into())
            }
            _ if checkpoint_body(&raw_summary).is_empty() => Some("模型返回了空的压缩摘要".into()),
            _ => None,
        };
        if let Some(reason) = invalid {
            last_err = reason;
            // 3.2 【上下文压缩】【回退隔离】仅切换一次，给无工具请求保留重试额度，不复用失败的尾部反馈
            if shared.is_some() && (tool_use || is_context_overflow_error(&last_err)) {
                shared = None;
                effort = initial_standalone_thinking(model, run_ctx.session_thinking);
                feedback_block = None;
                continue;
            }
            if attempt < MAX_SUMMARY_RETRIES {
                effort = downgrade_thinking(effort);
                attempt += 1;
                continue;
            }
            return Err(last_err);
        }

        // 4. 统一编译 v2 四节检查点：引擎确定性填入第 4 节原话锚点 + 确定性工具证据 + 归档指针
        let compiled_core = compile_v2_checkpoint(
            &raw_summary,
            &anchors,
            &tool_evidence,
            run_ctx.active_goal,
            active_plan,
            prefer_zh,
        );

        // 5. 执行 A1 确定性机器级红线审计
        let audit = audit_checkpoint_summary(&ledger, &compiled_core);
        if audit.has_hard_violations() {
            last_err = format!(
                "A1 审计拦截硬约束冲突：{}",
                audit.hard_violations.join("; ")
            );
            if attempt < MAX_SUMMARY_RETRIES {
                feedback_block = Some(format!(
                    "Previous checkpoint failed deterministic constraint audit:\n- {}\n\
                     Fix every listed violation accurately without altering explicit user flags/parameters \
                     or fabricating unverified user approval. Keep the exact 4-section format.",
                    audit.hard_violations.join("\n- ")
                ));
                attempt += 1;
                continue;
            }
            return Err(last_err);
        }

        // 6. 非冲突覆盖遗漏直接走受控瞬时 `<pinned-source-rules>` 兜底，不浪费额外重试
        let (final_with_pin, pinned_count) = if let Some((pin_block, cnt)) =
            format_pinned_source_rules(&audit.missing_rules_for_pin)
        {
            (format!("{compiled_core}\n\n{pin_block}"), cnt)
        } else {
            (compiled_core, 0)
        };

        // 7. 拼接紧凑归档指针并执行双重严格缩小门禁（优先精简文件清单/指针，绝不反向压缩）
        let archive_footer = match (&archived_from_id, &archived_to_id) {
            (Some(from), Some(to)) => Some(format!(
                "History archive: entries `{from}`..`{to}` ({archived_msg_count} messages archived; \
                 use {recall} if exact earlier wording or logs are needed)."
            )),
            _ => None,
        };

        let mut candidate_summary = match &archive_footer {
            Some(line) => format!("{final_with_pin}\n\n{line}"),
            None => final_with_pin.clone(),
        };

        // 7.1 【上下文压缩】【重试隔离】只精简本次候选的文件清单，下一次生成仍从完整证据开始
        let (mut read_files, mut modified_files) =
            (source_reads.clone(), source_modifications.clone());
        if run_ctx.enforce_strict_shrink && shadowed_tokens > 0 && shadowed_bytes > 0 {
            let full_rendered =
                render_checkpoint_preview_size(&candidate_summary, &read_files, &modified_files);
            if !verify_strict_shrink(&full_rendered, shadowed_tokens, shadowed_bytes) {
                read_files.clear();
                let trimmed_rendered = render_checkpoint_preview_size(
                    &candidate_summary,
                    &read_files,
                    &modified_files,
                );
                if !verify_strict_shrink(&trimmed_rendered, shadowed_tokens, shadowed_bytes) {
                    modified_files.clear();
                    candidate_summary = final_with_pin;
                    if !verify_strict_shrink(&candidate_summary, shadowed_tokens, shadowed_bytes) {
                        last_err = format!(
                            "SUMMARY_NOT_SMALLER: 压缩检查点未严格小于原跨度（shadowed ~{shadowed_tokens} tok / {shadowed_bytes} B）"
                        );
                        if attempt < MAX_SUMMARY_RETRIES {
                            feedback_block = Some(
                                "Previous checkpoint was not strictly smaller than the compacted span. \
                                 Make sections 1–3 much more concise while preserving all hard constraints and paths."
                                    .into(),
                            );
                            attempt += 1;
                            continue;
                        }
                        return Err(last_err);
                    }
                }
            }
        }

        let first_kept_entry_id = path.get(cut_idx).map(|e| e.id.clone());
        return Ok(CompactionOutput {
            summary: candidate_summary,
            first_kept_entry_id,
            tokens_before,
            read_files,
            modified_files,
            incremental,
            archived_from_id,
            archived_to_id,
            is_snip: false,
            audit_pinned_count: pinned_count,
        });
    }

    Err(last_err)
}

/// 决定本次压缩是“在最新检查点之后增量追加”（保前置 KV Cache）还是“合并旧检查点”。
fn select_incremental_or_merge_span<'a>(
    path: &[&'a SessionEntry],
    cut_idx: usize,
    settings: CompactionSettings,
    force_full_merge: bool,
) -> (usize, bool, Vec<&'a str>) {
    let mut base_full_idx: Option<usize> = None;
    for (i, e) in path[..cut_idx].iter().enumerate() {
        if let SessionEntryKind::Compaction { incremental, .. } = &e.kind
            && !incremental
        {
            base_full_idx = Some(i);
        }
    }
    let search_from = base_full_idx.unwrap_or(0);
    let mut active_comp_indices: Vec<usize> = Vec::new();
    let mut prior_summaries: Vec<&'a str> = Vec::new();
    for (i, e) in path[search_from..cut_idx].iter().enumerate() {
        let abs = search_from + i;
        if let SessionEntryKind::Compaction { summary, .. } = &e.kind {
            active_comp_indices.push(abs);
            prior_summaries.push(summary.as_str());
        }
    }

    if settings.cache_preserve_prefix
        && !force_full_merge
        && !active_comp_indices.is_empty()
        && active_comp_indices.len() < settings.max_incremental_checkpoints
    {
        let last_comp_idx = *active_comp_indices.last().unwrap();
        let incr_start = last_comp_idx + 1;
        let incr_tokens: u64 = path[incr_start..cut_idx]
            .iter()
            .filter_map(|e| match &e.kind {
                SessionEntryKind::Message { message } => Some(estimate_message_tokens(message)),
                _ => None,
            })
            .sum();
        if incr_tokens >= settings.min_incremental_savings_tokens {
            return (incr_start, true, Vec::new());
        }
    }

    let merge_msg_start = active_comp_indices.last().map_or(0, |&i| i + 1);
    (merge_msg_start, false, prior_summaries)
}

fn measure_shadowed_span(span: &[&SessionEntry], prior_summaries: &[&str]) -> (u64, usize) {
    let mut tokens = 0u64;
    let mut bytes = 0usize;
    for s in prior_summaries {
        bytes = bytes.saturating_add(s.len());
        tokens = tokens.saturating_add((s.len() as u64 / 4).max(1));
    }
    for e in span {
        if let SessionEntryKind::Message { message } = &e.kind {
            tokens = tokens.saturating_add(estimate_message_tokens(message));
            bytes = bytes.saturating_add(estimate_message_bytes(message));
        }
    }
    (tokens, bytes)
}

fn estimate_message_bytes(msg: &LlmMessage) -> usize {
    let blocks: &[ContentBlock] = match msg {
        LlmMessage::User { content, .. } | LlmMessage::ToolResult { content, .. } => content,
        LlmMessage::Assistant(asst) => &asst.content,
    };
    blocks
        .iter()
        .map(|b| match b {
            ContentBlock::Text { text } => text.len(),
            ContentBlock::BackgroundNotice { .. } => 0,
            ContentBlock::Thinking { thinking, .. } => thinking.len(),
            ContentBlock::OpaqueReasoning { data, summary, .. } => {
                summary.as_ref().map_or(0, String::len).max(data.len() / 2)
            }
            ContentBlock::Image { .. } | ContentBlock::ToolImage { .. } => 4_800,
            ContentBlock::ToolCall {
                name,
                arguments,
                raw_arguments,
                ..
            } => {
                let arg_len = raw_arguments
                    .as_ref()
                    .map(String::len)
                    .unwrap_or_else(|| serde_json::to_string(arguments).map_or(2, |s| s.len()));
                name.len() + arg_len + 16
            }
        })
        .sum()
}

/// 共享前缀压缩沿用主会话的思考强度配置，确保与上游已缓存前缀的推理参数严格一致。
fn initial_cache_sharing_thinking(
    model: &ModelSpec,
    session_thinking: ThinkingLevel,
) -> ThinkingLevel {
    if !model.reasoning || session_thinking == ThinkingLevel::Off {
        return ThinkingLevel::Off;
    }
    model.clamp_thinking(session_thinking)
}

/// 独立摘要回退模式统一压低至 `Low`（不再沿用高档思考白烧额度，未开思考保持 `Off`）。
fn initial_standalone_thinking(
    model: &ModelSpec,
    session_thinking: ThinkingLevel,
) -> ThinkingLevel {
    if !model.reasoning || session_thinking == ThinkingLevel::Off {
        return ThinkingLevel::Off;
    }
    model.clamp_thinking(ThinkingLevel::Low)
}

/// 摘要为空或推理强度不受支持时的逐级降档策略。
fn downgrade_thinking(level: ThinkingLevel) -> ThinkingLevel {
    match level {
        ThinkingLevel::Max | ThinkingLevel::XHigh | ThinkingLevel::High | ThinkingLevel::Medium => {
            ThinkingLevel::Low
        }
        ThinkingLevel::Low => ThinkingLevel::Minimal,
        ThinkingLevel::Minimal | ThinkingLevel::Off => ThinkingLevel::Off,
    }
}
