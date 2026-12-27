//! 【内置内核】【会话树渲染、回放与估算辅助】负责历史时间线重建（`replay_updates`）、
//! `/tree` 分支概览、`/session` 统计摘要、检查点文本组装以及消息 Token 估算。

use std::collections::HashMap;

use crate::acp::{SessionUpdate, ThreadGoal, ToolImage};
use crate::kernel::agent::jev_bridge::is_internal_jev_preselect;
use crate::kernel::agent::jev_events::replay_preselect_tool_update;
use crate::kernel::agent::runtime_context::{
    is_internal_context_message, strip_internal_user_prefix,
};
use crate::kernel::ai::{ContentBlock, LlmMessage};
use crate::kernel::goal::steering::{is_goal_continuation_context, parse_continuation_turn_meta};

use super::background::BackgroundReplay;
use super::{SessionEntry, SessionEntryKind, SessionTitleSource, SessionTree};

/// 压缩检查点文本的固定开头前缀（供 Anthropic / OpenRouter 线协议精确定位检查点缓存断点）。
pub const COMPACTION_CHECKPOINT_PREFIX: &str =
    "This is an automatically generated checkpoint condensing an earlier span";

/// 判断一段文本是否为会话投影生成的压缩检查点块。
pub fn is_compaction_checkpoint_text(text: &str) -> bool {
    text.starts_with(COMPACTION_CHECKPOINT_PREFIX)
}

impl SessionTree {
    /// 统计当前分支上最新激活 `goal_id` 已产生的自动续跑回合次数（1-based，切换新目标时归零）。
    ///
    /// 返回:
    /// - 当前目标在激活路径上的自动续跑轮次计数
    pub(crate) fn active_goal_continuation_round(&self) -> u32 {
        let mut active_goal_id: Option<&str> = None;
        let mut round = 0u32;
        for entry in self.path_to_leaf() {
            match &entry.kind {
                SessionEntryKind::GoalSnapshot { goal } => {
                    let next_id = goal.as_ref().map(|g| g.goal_id.as_str());
                    if next_id != active_goal_id {
                        active_goal_id = next_id;
                        round = 0;
                    }
                }
                SessionEntryKind::Message {
                    message: LlmMessage::User { content, .. },
                } => {
                    let first_text = content.iter().find_map(|b| match b {
                        ContentBlock::Text { text } => Some(text.as_str()),
                        _ => None,
                    });
                    if first_text.is_some_and(is_goal_continuation_context) {
                        round = round.saturating_add(1);
                    }
                }
                _ => {}
            }
        }
        round
    }

    /// 将当前激活路径还原为一组 `SessionUpdate`，用于 `LoadSession` 时在 TUI 重建对话时间线。
    pub fn replay_updates(&self) -> Vec<SessionUpdate> {
        let mut updates = Vec::new();
        let ctx = self.build_context();
        if let Some(title) = ctx.title {
            updates.push(SessionUpdate::SessionTitle(title));
        }
        updates.push(SessionUpdate::GoalUpdated(ctx.goal));

        // 1. 先索引全部工具结果，便于回放 Assistant 的 ToolCall 时附带终态输出
        let mut tool_results: HashMap<&str, (String, bool)> = HashMap::new();
        let path = self.path_to_leaf();
        for entry in &path {
            if let SessionEntryKind::Message {
                message:
                    LlmMessage::ToolResult {
                        tool_call_id,
                        content,
                        is_error,
                        ..
                    },
            } = &entry.kind
            {
                let text = content
                    .iter()
                    .filter_map(|b| match b {
                        ContentBlock::Text { text } => Some(text.as_str()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                tool_results.insert(tool_call_id.as_str(), (text, *is_error));
            }
        }

        // 2. 按时间顺序还原可见消息：将 `<goal-context kind="continuation">` 还原为每轮起点标记，跳过其余内部注入块
        let mut background = BackgroundReplay::default();
        let mut active_goal: Option<&ThreadGoal> = None;
        let mut active_goal_id: Option<&str> = None;
        let mut goal_round = 0u32;
        for entry in &path {
            if let SessionEntryKind::GoalSnapshot { goal } = &entry.kind {
                let next_id = goal.as_ref().map(|g| g.goal_id.as_str());
                if next_id != active_goal_id {
                    active_goal_id = next_id;
                    goal_round = 0;
                }
                active_goal = goal.as_ref();
                continue;
            }
            if matches!(
                entry.kind,
                SessionEntryKind::Compaction { .. } | SessionEntryKind::MicroCompact { .. }
            ) {
                updates.push(SessionUpdate::ContextCompacted);
                continue;
            }
            if let SessionEntryKind::TurnMetrics { metrics } = &entry.kind {
                updates.push(SessionUpdate::TurnMetrics(metrics.clone()));
                continue;
            }
            let SessionEntryKind::Message { message } = &entry.kind else {
                continue;
            };
            match message {
                LlmMessage::User { content, .. } => {
                    if let Some(notice) = entry.background_notice() {
                        background.finish(entry, notice, &mut updates);
                        continue;
                    }
                    let mut text = String::new();
                    let mut images = Vec::new();
                    for block in content {
                        match block {
                            ContentBlock::Text { text: t } => {
                                if !text.is_empty() {
                                    text.push('\n');
                                }
                                text.push_str(t);
                            }
                            ContentBlock::Image { mime_type, data } => {
                                images.push(ToolImage {
                                    path: None,
                                    mime_type: Some(mime_type.clone()),
                                    base64_data: Some(data.clone()),
                                });
                            }
                            _ => {}
                        }
                    }
                    if images.is_empty() && is_internal_jev_preselect(&text) {
                        if let Some(jev_update) = replay_preselect_tool_update(&entry.id, &text) {
                            updates.push(jev_update);
                        }
                        continue;
                    }
                    if images.is_empty()
                        && let Some(meta) = parse_continuation_turn_meta(&text)
                    {
                        goal_round = goal_round.saturating_add(1);
                        let objective = if !meta.objective.is_empty() {
                            meta.objective
                        } else {
                            active_goal.map(|g| g.objective.clone()).unwrap_or_default()
                        };
                        let token_budget = meta
                            .token_budget
                            .or_else(|| active_goal.and_then(|g| g.token_budget));
                        updates.push(SessionUpdate::GoalTurnStarted {
                            round: goal_round,
                            objective,
                            tokens_used: meta.tokens_used,
                            token_budget,
                            time_used_seconds: meta.time_used_seconds,
                        });
                        continue;
                    }
                    if images.is_empty() && is_internal_context_message(&text) {
                        continue;
                    }
                    let visible = strip_internal_user_prefix(&text);
                    if visible.is_empty() && images.is_empty() {
                        continue;
                    }
                    let final_text = if visible.len() == text.len() {
                        text
                    } else {
                        visible.to_owned()
                    };
                    updates.push(SessionUpdate::UserMessageChunk {
                        sent_at_ms: chrono::DateTime::parse_from_rfc3339(&entry.timestamp)
                            .ok()
                            .map(|time| time.timestamp_millis()),
                        text: final_text,
                        images,
                    });
                }
                LlmMessage::Assistant(asst) => {
                    for block in &asst.content {
                        match block {
                            ContentBlock::Thinking { thinking, .. } if !thinking.is_empty() => {
                                updates.push(SessionUpdate::AgentThoughtChunk(thinking.clone()));
                            }
                            ContentBlock::OpaqueReasoning {
                                summary: Some(s), ..
                            } if !s.is_empty() => {
                                updates.push(SessionUpdate::AgentThoughtChunk(s.clone()));
                            }
                            ContentBlock::Text { text } if !text.is_empty() => {
                                updates.push(SessionUpdate::AgentMessageChunk(text.clone()));
                            }
                            ContentBlock::ToolCall {
                                id,
                                name,
                                arguments,
                                ..
                            } => {
                                let (out, failed) = tool_results
                                    .get(id.as_str())
                                    .cloned()
                                    .unwrap_or_else(|| (String::new(), false));
                                // 【个人助手】【审批回放】申请回执不生成命令执行记录，兼容旧版回执
                                if out.starts_with("<bot-review id=")
                                    || (failed && out.starts_with("操作尚未执行，审批单 ny-"))
                                {
                                    continue;
                                }
                                background.register(id, name, &out, updates.len());
                                updates.push(SessionUpdate::ToolCall {
                                    call_id: id.clone(),
                                    name: name.clone(),
                                    title: name.clone(),
                                    kind: infer_kind_from_tool_name(name).into(),
                                    status: if failed { "failed" } else { "completed" }.into(),
                                    raw_input: Some(arguments.clone()),
                                    output: (!out.is_empty()).then_some(out),
                                    diffs: Vec::new(),
                                    images: Vec::new(),
                                });
                            }
                            _ => {}
                        }
                    }
                }
                LlmMessage::ToolResult { .. } => {}
            }
        }
        updates
    }

    /// 渲染可读的会话分支树概览（用于 `/tree` 指令，对内部元数据与系统上下文节点透明穿透父指针）。
    pub fn render_tree_outline(&self) -> String {
        let mut skipped_parent: HashMap<&str, Option<&str>> = HashMap::new();
        for entry in &self.entries {
            if is_tree_internal_entry(entry) {
                skipped_parent.insert(entry.id.as_str(), entry.parent_id.as_deref());
            }
        }
        let mut children: HashMap<Option<&str>, Vec<&SessionEntry>> = HashMap::new();
        for entry in &self.entries {
            if matches!(
                entry.kind,
                SessionEntryKind::Leaf { .. } | SessionEntryKind::SessionInfo { .. }
            ) || is_tree_internal_entry(entry)
            {
                continue;
            }
            let mut parent = entry.parent_id.as_deref();
            while let Some(pid) = parent {
                if let Some(&grandparent) = skipped_parent.get(pid) {
                    parent = grandparent;
                } else {
                    break;
                }
            }
            children.entry(parent).or_default().push(entry);
        }
        if children.is_empty() {
            return "当前会话暂无历史节点。".into();
        }
        let mut lines = vec![format!(
            "会话树 #{}（使用 `/tree <节点ID前缀>` 切换分支，`/fork [节点ID]` 分叉新会话）：",
            &self.header.id[..self.header.id.len().min(8)]
        )];
        render_branch_nodes(None, "", &children, self.leaf_id.as_deref(), &mut lines);
        lines.join("\n")
    }

    /// 生成会话概要信息文本（用于 `/session` 指令，含压缩遥测与 KV Cache 命中率）。
    pub fn stats_summary(&self, file_path: Option<&std::path::Path>) -> String {
        let ctx = self.build_context();
        let est_tokens = self.estimate_context_tokens();
        let path = self.path_to_leaf();
        let mut micro_count = 0usize;
        let mut micro_saved = 0u64;
        let mut comp_count = 0usize;
        let mut incr_count = 0usize;
        let mut total_cache_read = 0u64;
        let mut total_input_all = 0u64;
        for e in &path {
            if let Some(usage) = e.assistant_usage() {
                let denom = usage
                    .input
                    .saturating_add(usage.cache_read)
                    .saturating_add(usage.cache_write);
                total_cache_read = total_cache_read.saturating_add(usage.cache_read);
                total_input_all = total_input_all.saturating_add(denom);
            }
            match &e.kind {
                SessionEntryKind::MicroCompact { tokens_saved, .. } => {
                    micro_count += 1;
                    micro_saved = micro_saved.saturating_add(*tokens_saved);
                }
                SessionEntryKind::Compaction { incremental, .. } => {
                    comp_count += 1;
                    if *incremental {
                        incr_count += 1;
                    }
                }
                _ => {}
            }
        }
        let cache_hit_str = if total_input_all > 0 {
            format!(
                "{:.1}%",
                (total_cache_read as f64 / total_input_all as f64) * 100.0
            )
        } else {
            "N/A".into()
        };
        let path_str = file_path
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| {
                if self.has_substantive_content() {
                    "(内存临时会话，未落盘)".into()
                } else {
                    "(未发送消息，待首条消息时落盘)".into()
                }
            });
        format!(
            "会话 ID: {}\n工作目录: {}\n持久化路径: {}\n树节点总数: {}（当前分支消息: {}）\n估算上下文占用: ~{} tokens\n压缩统计: L1 微压缩 {} 次（累计省 ~{} tok）· L2 检查点 {} 次（增量 {} 次）· KV 缓存命中率 {}\n累计估算费用: ${:.4}",
            self.header.id,
            self.header.cwd,
            path_str,
            self.entries.len(),
            ctx.message_count,
            est_tokens,
            micro_count,
            micro_saved,
            comp_count,
            incr_count,
            cache_hit_str,
            ctx.total_cost_usd
        )
    }

    /// 判断会话树是否已包含至少一条实质内容（真实用户/助手消息、压缩检查点或长程目标），
    /// 用于避免仅初始化或仅切换配置项的空草稿会话被当作历史会话展示。
    ///
    /// 返回:
    /// - 包含实质对话或目标内容返回 `true`，否则返回 `false`
    pub fn has_substantive_content(&self) -> bool {
        self.entries.iter().any(|entry| match &entry.kind {
            SessionEntryKind::Message { message } => match message {
                LlmMessage::User { content, .. } => {
                    if entry.background_notice().is_some() {
                        return false;
                    }
                    let has_image = content
                        .iter()
                        .any(|b| matches!(b, ContentBlock::Image { .. }));
                    if has_image {
                        return true;
                    }
                    let text = content
                        .iter()
                        .filter_map(|b| match b {
                            ContentBlock::Text { text } => Some(text.as_str()),
                            _ => None,
                        })
                        .collect::<Vec<_>>()
                        .join("\n");
                    !text.trim().is_empty() && !is_internal_context_message(&text)
                }
                LlmMessage::Assistant(_) | LlmMessage::ToolResult { .. } => true,
            },
            SessionEntryKind::Compaction { .. }
            | SessionEntryKind::GoalSnapshot { goal: Some(_) } => true,
            SessionEntryKind::SessionInfo { title, .. } if !title.trim().is_empty() => true,
            _ => false,
        })
    }

    /// 判断会话树是否已经存在用户手动命名或确认重起的标题（`Manual`）。
    ///
    /// 返回:
    /// - 存在非空手动标题返回 `true`
    pub fn has_manual_title(&self) -> bool {
        self.entries.iter().any(|entry| {
            matches!(
                &entry.kind,
                SessionEntryKind::SessionInfo {
                    title,
                    source: Some(SessionTitleSource::Manual),
                } if !title.trim().is_empty()
            )
        })
    }

    /// 判断会话树是否已拥有模型自动命名或用户手动命名的稳定标题（用于决定是否跳过自动命名）。
    ///
    /// 返回:
    /// - 存在 `Auto` 或 `Manual` 来源的非空标题返回 `true`
    pub fn has_ai_or_manual_title(&self) -> bool {
        self.entries.iter().any(|entry| {
            matches!(
                &entry.kind,
                SessionEntryKind::SessionInfo {
                    title,
                    source: Some(SessionTitleSource::Auto | SessionTitleSource::Manual),
                } if !title.trim().is_empty()
            )
        })
    }

    /// 按 `Manual > Auto > Fallback/旧版无来源` 的严格优先级提取已记录的显式会话标题。
    ///
    /// 返回:
    /// - 命中非空标题返回 `Some(String)`，否则返回 `None`
    pub fn explicit_title(&self) -> Option<String> {
        for entry in self.entries.iter().rev() {
            if let SessionEntryKind::SessionInfo {
                title,
                source: Some(SessionTitleSource::Manual),
            } = &entry.kind
                && !title.trim().is_empty()
            {
                return Some(title.trim().to_string());
            }
        }
        for entry in self.entries.iter().rev() {
            if let SessionEntryKind::SessionInfo {
                title,
                source: Some(SessionTitleSource::Auto),
            } = &entry.kind
                && !title.trim().is_empty()
            {
                return Some(title.trim().to_string());
            }
        }
        for entry in self.entries.iter().rev() {
            if let SessionEntryKind::SessionInfo { title, .. } = &entry.kind
                && !title.trim().is_empty()
            {
                return Some(title.trim().to_string());
            }
        }
        None
    }

    /// 提取用于会话列表展示的首选标题（优先级：手动标题 > 模型自动标题 > 兜底占位 > 首条真实用户消息摘要）。
    pub fn derived_title(&self) -> String {
        if let Some(explicit) = self.explicit_title() {
            return explicit;
        }
        for entry in &self.entries {
            if let SessionEntryKind::Message {
                message: LlmMessage::User { content, .. },
            } = &entry.kind
            {
                if entry.background_notice().is_some() {
                    continue;
                }
                for b in content {
                    if let ContentBlock::Text { text } = b {
                        if is_internal_context_message(text) {
                            continue;
                        }
                        let clean = strip_internal_user_prefix(text);
                        let fallback = super::title::build_fallback_title(clean);
                        if !fallback.is_empty() {
                            return fallback;
                        }
                    }
                }
            }
        }
        String::new()
    }
}

fn render_branch_nodes(
    parent: Option<&str>,
    prefix: &str,
    children: &HashMap<Option<&str>, Vec<&SessionEntry>>,
    active_leaf: Option<&str>,
    out: &mut Vec<String>,
) {
    let Some(list) = children.get(&parent) else {
        return;
    };
    for (i, entry) in list.iter().enumerate() {
        let is_last = i + 1 == list.len();
        let connector = if is_last { "└─ " } else { "├─ " };
        let short_id = &entry.id[..entry.id.len().min(8)];
        let active_tag = if active_leaf == Some(entry.id.as_str()) {
            " [active]"
        } else {
            ""
        };
        let label = summarize_entry_label(entry);
        out.push(format!("{prefix}{connector}{short_id} {label}{active_tag}"));
        let next_prefix = format!("{prefix}{}", if is_last { "   " } else { "│  " });
        render_branch_nodes(Some(&entry.id), &next_prefix, children, active_leaf, out);
    }
}

/// 判断会话树节点是否属于对用户隐藏的内部快照或运行期上下文注入消息（父指针应透明穿透）。
pub(crate) fn is_tree_internal_entry(entry: &SessionEntry) -> bool {
    match &entry.kind {
        SessionEntryKind::SystemPromptSnapshot { .. }
        | SessionEntryKind::ToolVisibility { .. }
        | SessionEntryKind::ContextEdit { .. } => true,
        SessionEntryKind::Message { message } => {
            entry.background_notice().is_some()
                || super::projection::is_internal_user_message(message)
        }
        _ => false,
    }
}

fn summarize_entry_label(entry: &SessionEntry) -> String {
    match &entry.kind {
        SessionEntryKind::Message { message } => match message {
            LlmMessage::User { content, .. } => {
                let text = content
                    .iter()
                    .filter_map(|b| match b {
                        ContentBlock::Text { text } => Some(text.as_str()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join(" ");
                format!("user: {}", preview_single_line(&text, 44))
            }
            LlmMessage::Assistant(asst) => {
                let calls = asst.tool_calls().len();
                let text = preview_single_line(&asst.joined_text(), 40);
                if calls > 0 && text.is_empty() {
                    format!("assistant: [{calls} tool call(s)]")
                } else if calls > 0 {
                    format!("assistant: {text} (+{calls} tools)")
                } else {
                    format!("assistant: {text}")
                }
            }
            LlmMessage::ToolResult {
                tool_name,
                is_error,
                ..
            } => {
                let st = if *is_error { "err" } else { "ok" };
                format!("tool({tool_name}): {st}")
            }
        },
        SessionEntryKind::Compaction {
            tokens_before,
            incremental,
            is_snip,
            ..
        } => {
            let tag = if *is_snip {
                "snip"
            } else if *incremental {
                "compaction+incr"
            } else {
                "compaction"
            };
            format!("[{tag} before ~{tokens_before} tokens]")
        }
        SessionEntryKind::ContextEdit { .. } => "[legacy context_edit ignored]".into(),
        SessionEntryKind::MicroCompact {
            folded_tool_results,
            offloaded_image_entries,
            tokens_saved,
            reason,
        } => {
            format!(
                "[microcompact:{reason} folded={} imgs={} saved=~{} tok]",
                folded_tool_results.len(),
                offloaded_image_entries.len(),
                tokens_saved
            )
        }
        SessionEntryKind::ModelChange { provider, model_id } => {
            format!("[model -> {provider}/{model_id}]")
        }
        SessionEntryKind::ThinkingLevelChange { level } => {
            format!("[thinking -> {}]", level.as_str())
        }
        SessionEntryKind::SessionInfo { title, .. } => format!("[title: {title}]"),
        SessionEntryKind::SystemPromptSnapshot { .. } => "[system_prompt frozen]".into(),
        SessionEntryKind::ToolVisibility { visibility } => format!(
            "[tool_visibility tools={} skills={}]",
            visibility.loaded_tools.len(),
            visibility.loaded_skills.len()
        ),
        SessionEntryKind::Leaf { .. } => "[leaf]".into(),
        SessionEntryKind::GoalSnapshot { goal: Some(g) } => {
            format!(
                "[goal {}] {}",
                g.status.display_label(),
                preview_single_line(&g.objective, 48)
            )
        }
        SessionEntryKind::GoalSnapshot { goal: None } => "[goal cleared]".into(),
        SessionEntryKind::TurnMetrics { .. } => "turn metrics".into(),
    }
}

fn preview_single_line(text: &str, max_chars: usize) -> String {
    let joined = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out: String = joined.chars().take(max_chars).collect();
    if joined.chars().count() > max_chars {
        out.push('…');
    }
    out
}

/// 组装单个压缩检查点块的确定性正文与时间戳。
pub(super) fn build_compaction_block_text(
    summary: &str,
    read_files: &[String],
    modified_files: &[String],
    ts_rfc3339: &str,
) -> (String, i64) {
    let mut text = format!(
        "{COMPACTION_CHECKPOINT_PREFIX} of the conversation to free up context. \
         Treat captured constraints, decisions, and identifiers as established conversation background, \
         but treat file existence, deliverable paths, and external workspace status as point-in-time historical snapshots—verify current disk state before asserting deliverables exist or editing files. \
         Continue the task directly from the messages that follow without acknowledging this checkpoint.\n\n<summary>\n{summary}\n</summary>"
    );
    if !read_files.is_empty() {
        text.push_str("\n\n<read-files>\n");
        text.push_str(&read_files.join("\n"));
        text.push_str("\n</read-files>");
    }
    if !modified_files.is_empty() {
        text.push_str("\n\n<modified-files>\n");
        text.push_str(&modified_files.join("\n"));
        text.push_str("\n</modified-files>");
    }
    let ts = chrono::DateTime::parse_from_rfc3339(ts_rfc3339)
        .map(|d| d.timestamp_millis())
        .unwrap_or_else(|_| chrono::Utc::now().timestamp_millis());
    (text, ts)
}

/// 粗略估算单条消息占用的 Token 数（约 4 字节/字符对应 1 Token，图片按固定预算估算）。
pub fn estimate_message_tokens(msg: &LlmMessage) -> u64 {
    let chars: usize = match msg {
        LlmMessage::User { content, .. } => content.iter().map(estimate_block_chars).sum(),
        LlmMessage::Assistant(asst) => asst.content.iter().map(estimate_block_chars).sum(),
        LlmMessage::ToolResult { content, .. } => content.iter().map(estimate_block_chars).sum(),
    };
    (chars as u64 / 4).max(1)
}

/// 估算冻结系统提示词与静态工具 Schema 清单的固定前缀 Token 开销（避免屏障后回退估算出现断崖）。
pub fn estimate_fixed_prefix_tokens(
    system_prompt: &str,
    tools: &[crate::kernel::ai::ToolSchema],
) -> u64 {
    let tools_bytes: usize = tools
        .iter()
        .map(|t| {
            t.name.len()
                + t.description.len()
                + serde_json::to_string(&t.parameters).map_or(2, |s| s.len())
                + 32
        })
        .sum();
    ((system_prompt.len() + tools_bytes) as u64 / 4).max(1)
}

fn estimate_block_chars(block: &ContentBlock) -> usize {
    match block {
        ContentBlock::Text { text } => text.len(),
        ContentBlock::BackgroundNotice { .. } => 0,
        ContentBlock::Thinking { thinking, .. } => thinking.len(),
        ContentBlock::OpaqueReasoning { data, summary, .. } => {
            summary.as_deref().map_or(0, str::len) + (data.len() / 2)
        }
        ContentBlock::Image { .. } | ContentBlock::ToolImage { .. } => 4_800,
        ContentBlock::ToolCall {
            name,
            arguments,
            raw_arguments,
            ..
        } => {
            let arg_len = raw_arguments
                .as_deref()
                .map(str::len)
                .unwrap_or_else(|| serde_json::to_string(arguments).map_or(2, |s| s.len()));
            name.len() + arg_len + 16
        }
    }
}

pub(super) fn infer_kind_from_tool_name(name: &str) -> &'static str {
    match name {
        "read" | "ls" => "read",
        "grep" | "find" | "web_search" => "search",
        "web_fetch" => "fetch",
        "edit" => "edit",
        "write" => "write",
        "bash" => "execute",
        "exec" | "wait" => "code_mode",
        _ => "other",
    }
}
