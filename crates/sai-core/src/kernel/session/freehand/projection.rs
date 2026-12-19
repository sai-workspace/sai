//! 【上下文自管理】【会话分支投影与校验引擎】统一计算 `SessionTree` 激活分支的上下文投影，
//! 叠加 `MicroCompact` 与 `ContextEdit` 非破坏层，并提供 `shorten` 内容保序重写、
//! `drop` 原子组解析、严格角色交替校验与 `handoff` 保留起点校验。

use std::collections::{HashMap, HashSet};

use crate::kernel::agent::runtime_context::is_internal_context_message;
use crate::kernel::ai::{ContentBlock, LlmMessage, StopReason};
use crate::kernel::session::{
    SessionEntry, SessionEntryKind, SessionTree, microcompact, render, tool_preview,
};

use super::{IMAGE_EQUIV_CHARS, SUMMARY_MARK};

/// 投影到 LLM 上下文中的单条分支记录（同时保留源节点 ID 与可编辑属性）。
#[derive(Debug, Clone)]
pub struct ProjectedBranchEntry {
    /// 源会话树节点 ID（合并检查点链时为最新 `Compaction` 节点 ID）
    pub entry_id: String,
    /// 叠加 `MicroCompact` 与 `ContextEdit` 后的最终消息对象
    pub message: LlmMessage,
    /// 是否允许被 `context_freehand` 选中执行 `shorten` / `drop` / `handoff(id)`
    pub editable: bool,
    /// 仅在模型请求副本中追加的固定状态行
    pub meter: Option<String>,
    pub label: Option<super::labels::Label>,
    /// 是否为压缩/交接检查点摘要消息（只读，归档需通过 `handoff`）
    pub is_compaction: bool,
    /// 是否为内核运行期内部上下文注入消息（如 `<runtime-context>`，只读保护）
    pub is_internal: bool,
}

impl ProjectedBranchEntry {
    /// 【上下文自管理】【请求副本】无参数，返回附带固定状态行但不改写存储内容的消息。
    pub fn into_model_message(mut self) -> LlmMessage {
        if let Some(label) = self.label {
            label.annotate(&mut self.message);
        }
        if let Some(text) = self.meter
            && let LlmMessage::ToolResult { content, .. } = &mut self.message
        {
            content.push(ContentBlock::Text { text });
        }
        self.message
    }
}

/// 可被 FreeHand 编辑或索引的活跃消息项。
#[derive(Debug, Clone)]
pub struct EditableEntry {
    pub id: String,
    pub message: LlmMessage,
}

/// 已不在当前上下文中但仍保留在当前分支上的归档消息项（供 `inspect archived=true` 与 `recall`）。
#[derive(Debug, Clone)]
pub struct ArchivedEntry {
    pub id: String,
    pub label: String,
    pub content: Vec<ContentBlock>,
}

/// 【上下文自管理】【统一构建分支投影】综合最新 `Compaction` 检查点链、`MicroCompact` 叠加层与
/// `ContextEdit` 叠加层，生成权威的活跃上下文序列（供 `SessionTree::build_context` 与 FreeHand 共用）。
///
/// 参数:
/// - `tree`: 当前会话树只读引用
///
/// 返回:
/// - 按时间顺序排列的 [`ProjectedBranchEntry`] 列表
pub fn project_branch_entries(tree: &SessionTree) -> Vec<ProjectedBranchEntry> {
    let path = tree.path_to_leaf();
    if path.is_empty() {
        return Vec::new();
    }

    // 1. 定位最新压缩检查点与最近一次非增量全量检查点索引
    let mut latest_compaction_idx: Option<usize> = None;
    let mut latest_full_compaction_idx: Option<usize> = None;
    for (idx, entry) in path.iter().enumerate() {
        if let SessionEntryKind::Compaction { incremental, .. } = &entry.kind {
            latest_compaction_idx = Some(idx);
            if !incremental {
                latest_full_compaction_idx = Some(idx);
            }
        }
    }

    // 2. 从与 microcompact 对齐的活跃起点收集 MicroCompact 与 ContextEdit 叠加层（后者按时间后写覆盖先写）
    let span_start = microcompact::active_span_start_after_compaction(&path);
    let mut folded_tools: HashMap<&str, &str> = HashMap::new();
    let mut offloaded_images: HashSet<&str> = HashSet::new();
    let mut meters = HashMap::new();
    let mut context_edits: HashMap<&str, Option<&[ContentBlock]>> = HashMap::new();
    for entry in &path[span_start..] {
        match &entry.kind {
            SessionEntryKind::MicroCompact {
                folded_tool_results,
                offloaded_image_entries,
                ..
            } => {
                for (cid, repl) in folded_tool_results {
                    folded_tools.insert(cid.as_str(), repl.as_str());
                }
                for eid in offloaded_image_entries {
                    offloaded_images.insert(eid.as_str());
                }
            }
            // 【上下文自管理】【旧状态尺】只读取内核追加的末尾状态块，绝不回写旧正文或图片
            SessionEntryKind::ContextEdit {
                target_id,
                kind,
                replacement,
            } if kind == super::CONTEXT_EDIT_KIND_STATUS => {
                if let Some(ContentBlock::Text { text }) =
                    replacement.as_deref().and_then(|b| b.last())
                    && text.starts_with("[context_freehand] turn ")
                {
                    meters.insert(target_id.as_str(), text.as_str());
                }
            }
            SessionEntryKind::ContextEdit {
                target_id,
                replacement,
                ..
            } => {
                context_edits.insert(target_id.as_str(), replacement.as_deref());
            }
            _ => {}
        }
    }

    // 3. 单条消息叠加投影器：若被 ContextEdit 置为 None 则整条省略，否则应用改写/微压缩层
    let project_entry = |entry: &SessionEntry, msg: &LlmMessage| -> Option<ProjectedBranchEntry> {
        if let Some(None) = context_edits.get(entry.id.as_str()) {
            return None;
        }
        let mut projected = match msg {
            LlmMessage::ToolResult {
                tool_call_id,
                tool_name,
                is_error,
                timestamp,
                ..
            } if folded_tools.contains_key(tool_call_id.as_str()) => {
                let repl = folded_tools[tool_call_id.as_str()];
                LlmMessage::ToolResult {
                    tool_call_id: tool_call_id.clone(),
                    tool_name: tool_name.clone(),
                    content: vec![ContentBlock::Text {
                        text: repl.to_string(),
                    }],
                    is_error: *is_error,
                    timestamp: *timestamp,
                }
            }
            other => other.clone(),
        };
        if offloaded_images.contains(entry.id.as_str()) {
            projected = tool_preview::offload_images_in_message(&entry.id, &projected);
        }
        if let Some(Some(blocks)) = context_edits.get(entry.id.as_str()) {
            replace_message_content(&mut projected, blocks.to_vec());
        }
        let is_internal = is_internal_user_message(&projected);
        let editable = !is_internal && !is_skipped_assistant(&projected);
        Some(ProjectedBranchEntry {
            entry_id: entry.id.clone(),
            message: projected,
            editable,
            label: entry.ctx.clone(),
            meter: meters.get(entry.id.as_str()).map(|s| s.to_string()),
            is_compaction: false,
            is_internal,
        })
    };

    // 4. 组装检查点摘要块 + 保留区间消息 + 检查点后新增消息（或无检查点时的全路径消息）
    let mut out = Vec::new();
    if let Some(comp_idx) = latest_compaction_idx {
        let chain_start = latest_full_compaction_idx.unwrap_or(0);
        let mut checkpoint_blocks: Vec<ContentBlock> = Vec::new();
        let mut checkpoint_ts = chrono::Utc::now().timestamp_millis();
        for entry in &path[chain_start..=comp_idx] {
            if let SessionEntryKind::Compaction {
                summary,
                read_files,
                modified_files,
                ..
            } = &entry.kind
            {
                let (block_text, ts) = render::build_compaction_block_text(
                    summary,
                    read_files,
                    modified_files,
                    &entry.timestamp,
                );
                checkpoint_blocks.push(ContentBlock::Text { text: block_text });
                checkpoint_ts = ts;
            }
        }
        if !checkpoint_blocks.is_empty() {
            out.push(ProjectedBranchEntry {
                entry_id: path[comp_idx].id.clone(),
                message: LlmMessage::User {
                    content: checkpoint_blocks,
                    timestamp: checkpoint_ts,
                },
                editable: false,
                meter: None,
                label: None,
                is_compaction: true,
                is_internal: false,
            });
        }
        if let SessionEntryKind::Compaction {
            first_kept_entry_id,
            ..
        } = &path[comp_idx].kind
        {
            if let Some(first_id) = first_kept_entry_id {
                let mut started = false;
                for entry in &path[..comp_idx] {
                    if entry.id == *first_id {
                        started = true;
                    }
                    if started
                        && let SessionEntryKind::Message { message } = &entry.kind
                        && let Some(item) = project_entry(entry, message)
                    {
                        out.push(item);
                    }
                }
            }
            for entry in &path[comp_idx + 1..] {
                if let SessionEntryKind::Message { message } = &entry.kind
                    && let Some(item) = project_entry(entry, message)
                {
                    out.push(item);
                }
            }
        }
    } else {
        for entry in &path {
            if let SessionEntryKind::Message { message } = &entry.kind
                && let Some(item) = project_entry(entry, message)
            {
                out.push(item);
            }
        }
    }
    out
}

/// 替换一条 `LlmMessage` 的内容块列表（保留助手模型元数据、用量与工具调用配对标识）。
fn replace_message_content(message: &mut LlmMessage, replacement: Vec<ContentBlock>) {
    match message {
        LlmMessage::User { content, .. } => *content = replacement,
        LlmMessage::Assistant(asst) => asst.content = replacement,
        LlmMessage::ToolResult { content, .. } => *content = replacement,
    }
}

/// 判断助手消息是否属于因错误或取消中止的跳过消息（转换阶段不会被上游视作有效对话轮次）。
///
/// 参数:
/// - `msg`: 待检测消息
///
/// 返回:
/// - 处于 `Error` 或 `Aborted` 终止态的助手消息返回 `true`
pub fn is_skipped_assistant(msg: &LlmMessage) -> bool {
    matches!(
        msg,
        LlmMessage::Assistant(asst)
            if matches!(asst.stop_reason, StopReason::Error | StopReason::Aborted)
    )
}

/// 判断用户消息是否属于内核自动注入的只读运行期内部上下文消息（如 `<runtime-context>`）。
///
/// 参数:
/// - `msg`: 待检测消息
///
/// 返回:
/// - 属于只读内部注入消息返回 `true`
pub fn is_internal_user_message(msg: &LlmMessage) -> bool {
    let LlmMessage::User { content, .. } = msg else {
        return false;
    };
    if content
        .iter()
        .any(|b| matches!(b, ContentBlock::Image { .. }))
    {
        return false;
    }
    let text = content
        .iter()
        .filter_map(|b| match b {
            ContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    !text.trim().is_empty() && is_internal_context_message(&text)
}

/// 判断内容块是否为带签名或不透明加密的受保护推理块（`shorten` 时必须原样保留）。
///
/// 参数:
/// - `block`: 内容块引用
///
/// 返回:
/// - 需要原样保留返回 `true`
pub fn is_protected_thinking(block: &ContentBlock) -> bool {
    match block {
        ContentBlock::Thinking { signature, .. } => {
            signature.as_deref().is_some_and(|s| !s.trim().is_empty())
        }
        ContentBlock::OpaqueReasoning { .. } => true,
        _ => false,
    }
}

/// 判断一条消息是否实际发送给模型上游（排除已跳过的错误/取消助手消息）。
pub fn is_sent_message(msg: &LlmMessage) -> bool {
    !is_skipped_assistant(msg)
}

/// 判断一条消息在严格角色交替约束下是否属于用户侧（`User` 与 `ToolResult` 均归属用户侧）。
pub fn is_user_like(msg: &LlmMessage) -> bool {
    !matches!(msg, LlmMessage::Assistant(_))
}

/// 提取任意 `LlmMessage` 的底层内容块切片。
pub fn message_content(msg: &LlmMessage) -> &[ContentBlock] {
    match msg {
        LlmMessage::User { content, .. } => content,
        LlmMessage::Assistant(asst) => &asst.content,
        LlmMessage::ToolResult { content, .. } => content,
    }
}

/// 返回消息在 `inspect` 与状态报告中的可读角色标签（`user` / `assistant` / `tool <name>`）。
pub fn message_role_label(msg: &LlmMessage) -> String {
    match msg {
        LlmMessage::User { .. } => "user".into(),
        LlmMessage::Assistant(_) => "assistant".into(),
        LlmMessage::ToolResult { tool_name, .. } => format!("tool {tool_name}"),
    }
}

/// 将内容块序列渲染为面向模型的纯文本（供 `inspect` 预览与 `recall` 分页阅读）。
///
/// 参数:
/// - `blocks`: 内容块切片
///
/// 返回:
/// - 拼接后的可读纯文本
pub fn render_blocks(blocks: &[ContentBlock]) -> String {
    let mut parts = Vec::new();
    for block in blocks {
        match block {
            ContentBlock::Text { text } if !text.is_empty() => parts.push(text.clone()),
            ContentBlock::Thinking { thinking, .. } if !thinking.is_empty() => {
                parts.push(thinking.clone())
            }
            ContentBlock::OpaqueReasoning { summary, .. } => {
                if let Some(s) = summary.as_deref().filter(|s| !s.is_empty()) {
                    parts.push(s.to_string());
                } else {
                    parts.push("[opaque_reasoning]".to_string());
                }
            }
            ContentBlock::ToolCall {
                name, arguments, ..
            } => {
                let args_json = serde_json::to_string(arguments).unwrap_or_else(|_| "{}".into());
                parts.push(format!("[tool call {name} {args_json}]"));
            }
            ContentBlock::Image { .. } => parts.push("[image]".to_string()),
            _ => {}
        }
    }
    parts.join("\n")
}

/// 计算内容块序列的字符规模（可选仅统计 `shorten` 可替换部分，剔除 `ToolCall` 与签名推理块）。
///
/// 参数:
/// - `blocks`: 内容块切片
/// - `replaceable_only`: 为 `true` 时仅计入可被 `shorten` 替换的文本、图片与无签名思考块
///
/// 返回:
/// - 估算字符数（按 Unicode 字符数计数，图片按 `IMAGE_EQUIV_CHARS` 折算）
pub fn content_size(blocks: &[ContentBlock], replaceable_only: bool) -> usize {
    let mut total = 0usize;
    for block in blocks {
        match block {
            ContentBlock::Text { text } => total += text.chars().count(),
            ContentBlock::Image { .. } => total += IMAGE_EQUIV_CHARS,
            ContentBlock::Thinking { thinking, .. } => {
                if !replaceable_only || !is_protected_thinking(block) {
                    total += thinking.chars().count();
                }
            }
            ContentBlock::OpaqueReasoning { data, summary, .. } => {
                if !replaceable_only {
                    total += summary.as_deref().map_or(0, |s| s.chars().count()) + (data.len() / 2);
                }
            }
            ContentBlock::ToolCall {
                name,
                arguments,
                raw_arguments,
                ..
            } => {
                if !replaceable_only {
                    let arg_len = raw_arguments
                        .as_deref()
                        .map(|s| s.chars().count())
                        .unwrap_or_else(|| {
                            serde_json::to_string(arguments).map_or(2, |s| s.chars().count())
                        });
                    total += name.chars().count() + arg_len;
                }
            }
        }
    }
    total
}

/// 构造 `shorten` 替换摘要的标准带标记文本。
///
/// 参数:
/// - `id`: 目标节点 ID
/// - `summary`: 模型撰写的摘要正文
///
/// 返回:
/// - 带 `[context_freehand summary of <id>; use recall for the original]` 头的完整文本
pub fn replacement_text(id: &str, summary: &str) -> String {
    format!("{SUMMARY_MARK}{id}; use recall for the original]\n{summary}")
}

/// 【上下文自管理】【构造 shorten 替换块】为目标消息生成保留工具配对与受保护推理块的替换内容序列。
///
/// 参数:
/// - `message`: 目标活跃消息
/// - `id`: 目标节点 ID
/// - `summary`: 替换摘要正文
///
/// 返回:
/// - 替换后的 `Vec<ContentBlock>`
pub fn shortened_blocks(message: &LlmMessage, id: &str, summary: &str) -> Vec<ContentBlock> {
    let text = replacement_text(id, summary);
    let LlmMessage::Assistant(asst) = message else {
        return vec![ContentBlock::Text { text }];
    };

    // 1. 按原始块顺序保留签名 Thinking、OpaqueReasoning 与 ToolCall，首次遇到文本或工具调用前插入摘要
    let mut placed = false;
    let mut blocks = Vec::new();
    for block in &asst.content {
        match block {
            ContentBlock::Thinking { .. } => {
                if is_protected_thinking(block) {
                    blocks.push(block.clone());
                }
            }
            ContentBlock::OpaqueReasoning { .. } => {
                blocks.push(block.clone());
            }
            ContentBlock::Text { .. } => {
                if !placed {
                    blocks.push(ContentBlock::Text { text: text.clone() });
                    placed = true;
                }
            }
            ContentBlock::ToolCall { .. } => {
                if !placed {
                    blocks.push(ContentBlock::Text { text: text.clone() });
                    placed = true;
                }
                blocks.push(block.clone());
            }
            ContentBlock::Image { .. } => {}
        }
    }
    if !placed {
        blocks.push(ContentBlock::Text { text });
    }
    blocks
}

/// 从分支投影中提取所有可被 FreeHand 编辑的活跃消息。
pub fn editable_entries(projected: &[ProjectedBranchEntry]) -> Vec<EditableEntry> {
    projected
        .iter()
        .filter(|entry| entry.editable)
        .map(|entry| EditableEntry {
            id: entry.entry_id.clone(),
            message: entry.message.clone(),
        })
        .collect()
}

/// 列出当前分支上已被移除或被压缩/交接归档、不再进入模型上下文的原始消息条目。
///
/// 参数:
/// - `branch`: 根到叶的会话树路径
/// - `visible`: 当前活跃可编辑消息的节点 ID 集合
/// - `busy`: 当前在途回合占用的节点 ID 集合
///
/// 返回:
/// - 按时间升序排列的 [`ArchivedEntry`] 列表
pub fn archived_entries(
    branch: &[&SessionEntry],
    visible: &HashSet<String>,
    busy: &HashSet<String>,
) -> Vec<ArchivedEntry> {
    let mut out = Vec::new();
    for entry in branch {
        if visible.contains(&entry.id) || busy.contains(&entry.id) {
            continue;
        }
        let SessionEntryKind::Message { message } = &entry.kind else {
            continue;
        };
        if is_internal_user_message(message) || is_skipped_assistant(message) {
            continue;
        }
        out.push(ArchivedEntry {
            id: entry.id.clone(),
            label: message_role_label(message),
            content: message_content(message).to_vec(),
        });
    }
    out
}

/// 汇总当前上下文中不可直接编辑的只读块（压缩检查点摘要与内部运行期上下文），供 `inspect` 与 `/freehand status` 展示。
///
/// 参数:
/// - `projected`: 完整分支投影
///
/// 返回:
/// - 存在只读块时返回一行说明文本，否则返回 `None`
pub fn read_only_summary(projected: &[ProjectedBranchEntry]) -> Option<String> {
    let mut parts = Vec::new();
    for entry in projected {
        if entry.is_compaction {
            let chars = content_size(message_content(&entry.message), false);
            parts.push(format!("compactionSummary ({chars} chars)"));
        } else if entry.is_internal {
            let chars = content_size(message_content(&entry.message), false);
            parts.push(format!("runtimeContext ({chars} chars)"));
        }
    }
    (!parts.is_empty()).then(|| {
        format!(
            "Read-only in context (archive via handoff): {}",
            parts.join(", ")
        )
    })
}

/// 在当前分支路径上按精确 ID 查找可供 `recall` 无损回读的原始消息（排除只读内部上下文）。
///
/// 参数:
/// - `tree`: 当前会话树
/// - `id`: 目标节点完整 ID
///
/// 返回:
/// - 命中可读原始消息返回 `Some(&LlmMessage)`，否则返回 `None`
pub fn source_message_for_recall<'a>(tree: &'a SessionTree, id: &str) -> Option<&'a LlmMessage> {
    tree.path_to_leaf().into_iter().find_map(|entry| {
        if entry.id != id {
            return None;
        }
        let SessionEntryKind::Message { message } = &entry.kind else {
            return None;
        };
        if is_internal_user_message(message) {
            return None;
        }
        Some(message)
    })
}
