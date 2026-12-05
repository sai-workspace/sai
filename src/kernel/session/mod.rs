//! 【内置内核】【树状会话模型】参考 pi 实现带 `id`/`parentId` 指针的树状会话数据结构，
//! 支持零拷贝原地分支切换（`/tree`）、分叉新会话（`/fork`）、压缩检查点回放与历史时间线重建。

pub mod audit;
pub mod compaction;
pub mod jsonl_store;
pub mod microcompact;
pub mod tool_preview;

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::acp::{SessionUpdate, ThreadGoal, ToolImage};
use crate::kernel::ai::{ContentBlock, LlmMessage, ThinkingLevel};

/// JSONL 会话文件首行元信息头（v3 树状格式）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionHeader {
    #[serde(rename = "type")]
    pub record_type: String,
    pub version: u32,
    pub id: String,
    pub timestamp: String,
    pub cwd: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_session: Option<String>,
}

/// 树状会话中的单条持久化节点。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionEntry {
    pub id: String,
    pub parent_id: Option<String>,
    pub timestamp: String,
    #[serde(flatten)]
    pub kind: SessionEntryKind,
}

/// 会话节点具体负载类型。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SessionEntryKind {
    Message {
        message: LlmMessage,
    },
    ModelChange {
        provider: String,
        #[serde(rename = "modelId")]
        model_id: String,
    },
    ThinkingLevelChange {
        level: ThinkingLevel,
    },
    Compaction {
        summary: String,
        #[serde(default, rename = "firstKeptEntryId")]
        first_kept_entry_id: Option<String>,
        #[serde(default, rename = "tokensBefore")]
        tokens_before: u64,
        #[serde(default, rename = "readFiles")]
        read_files: Vec<String>,
        #[serde(default, rename = "modifiedFiles")]
        modified_files: Vec<String>,
        /// 是否为保留旧检查点前缀的增量检查点（保 KV Cache）
        #[serde(default)]
        incremental: bool,
        /// 本次归档覆盖的起始消息节点 ID
        #[serde(default, rename = "archivedFromId", skip_serializing_if = "Option::is_none")]
        archived_from_id: Option<String>,
        /// 本次归档覆盖的结束消息节点 ID
        #[serde(default, rename = "archivedToId", skip_serializing_if = "Option::is_none")]
        archived_to_id: Option<String>,
        /// 是否为 L4 零 LLM Snip 急救检查点
        #[serde(default, rename = "isSnip")]
        is_snip: bool,
    },
    /// 滞回 Stage-1 零 LLM 冻结微压缩叠加层（不改写原始消息，仅在投影时折叠旧工具输出与卸载旧图片）
    MicroCompact {
        #[serde(default, rename = "foldedToolResults")]
        folded_tool_results: HashMap<String, String>,
        #[serde(default, rename = "offloadedImageEntries")]
        offloaded_image_entries: Vec<String>,
        #[serde(default, rename = "tokensSaved")]
        tokens_saved: u64,
        #[serde(default)]
        reason: String,
    },
    SessionInfo {
        title: String,
    },
    Leaf {
        #[serde(rename = "targetId")]
        target_id: Option<String>,
    },
    /// 会话级长程目标（Goal）状态快照（支持 `/tree` 回溯与 `/fork` 继承）
    GoalSnapshot {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        goal: Option<ThreadGoal>,
    },
}

/// 从根到当前激活叶节点投影出的 LLM 上下文快照。
#[derive(Debug, Clone)]
pub struct BuiltSessionContext {
    pub messages: Vec<LlmMessage>,
    pub model: Option<(String, String)>,
    pub thinking: Option<ThinkingLevel>,
    pub title: Option<String>,
    pub goal: Option<ThreadGoal>,
    pub total_cost_usd: f64,
    pub message_count: usize,
}

/// 内存中的树状会话状态机。
#[derive(Debug, Clone)]
pub struct SessionTree {
    pub header: SessionHeader,
    pub entries: Vec<SessionEntry>,
    index_by_id: HashMap<String, usize>,
    pub leaf_id: Option<String>,
}

impl SessionTree {
    /// 创建一个全新的空白树状会话。
    ///
    /// 参数:
    /// - `cwd`: 会话工作目录
    /// - `parent_session`: 可选源会话 ID（`/fork` 时记录血缘）
    ///
    /// 返回:
    /// - 初始化后的 `SessionTree`
    pub fn new(cwd: String, parent_session: Option<String>) -> Self {
        let header = SessionHeader {
            record_type: "session".into(),
            version: 3,
            id: generate_session_id(),
            timestamp: chrono::Utc::now().to_rfc3339(),
            cwd,
            parent_session,
        };
        Self {
            header,
            entries: Vec::new(),
            index_by_id: HashMap::new(),
            leaf_id: None,
        }
    }

    /// 从已解析的 JSONL 头部与节点列表重建内存树并恢复最后激活叶指针。
    ///
    /// 参数:
    /// - `header`: 会话头
    /// - `entries`: 按写入顺序排列的节点列表
    ///
    /// 返回:
    /// - 重建完成的 `SessionTree`
    pub fn from_parts(header: SessionHeader, entries: Vec<SessionEntry>) -> Self {
        let mut index_by_id = HashMap::with_capacity(entries.len());
        let mut leaf_id: Option<String> = None;
        for (idx, entry) in entries.iter().enumerate() {
            index_by_id.insert(entry.id.clone(), idx);
            match &entry.kind {
                SessionEntryKind::Leaf { target_id } => {
                    leaf_id = target_id.clone();
                }
                SessionEntryKind::SessionInfo { .. } => {}
                _ => {
                    leaf_id = Some(entry.id.clone());
                }
            }
        }
        Self {
            header,
            entries,
            index_by_id,
            leaf_id,
        }
    }

    /// 向当前激活叶节点下追加一条新记录并返回已落盘结构。
    ///
    /// 参数:
    /// - `kind`: 节点业务负载
    ///
    /// 返回:
    /// - 新生成的 `SessionEntry`
    pub fn append(&mut self, kind: SessionEntryKind) -> SessionEntry {
        let entry = SessionEntry {
            id: generate_entry_id(),
            parent_id: self.leaf_id.clone(),
            timestamp: chrono::Utc::now().to_rfc3339(),
            kind,
        };
        let advances_leaf = !matches!(
            entry.kind,
            SessionEntryKind::SessionInfo { .. } | SessionEntryKind::Leaf { .. }
        );
        let idx = self.entries.len();
        self.index_by_id.insert(entry.id.clone(), idx);
        if advances_leaf {
            self.leaf_id = Some(entry.id.clone());
        }
        self.entries.push(entry.clone());
        entry
    }

    /// 切换当前激活叶指针到指定历史节点（支持前缀匹配 ID），并追加一条 `Leaf` 记录。
    ///
    /// 参数:
    /// - `target_prefix`: 目标节点完整 ID 或前缀；为 `"root"` 时回到空根
    ///
    /// 返回:
    /// - 成功时返回新追加的 `Leaf` 记录
    pub fn navigate_to(&mut self, target_prefix: &str) -> Result<SessionEntry, String> {
        let trimmed = target_prefix.trim();
        if trimmed.eq_ignore_ascii_case("root") {
            self.leaf_id = None;
            return Ok(self.append(SessionEntryKind::Leaf { target_id: None }));
        }
        let target_id = self.resolve_entry_id(trimmed)?;
        self.leaf_id = Some(target_id.clone());
        Ok(self.append(SessionEntryKind::Leaf {
            target_id: Some(target_id),
        }))
    }

    /// 根据前缀或完整 ID 唯一解析节点 ID。
    pub fn resolve_entry_id(&self, query: &str) -> Result<String, String> {
        if self.index_by_id.contains_key(query) {
            return Ok(query.to_string());
        }
        let matches: Vec<&str> = self
            .entries
            .iter()
            .filter(|e| !matches!(e.kind, SessionEntryKind::Leaf { .. }))
            .map(|e| e.id.as_str())
            .filter(|id| id.starts_with(query))
            .collect();
        match matches.len() {
            1 => Ok(matches[0].to_string()),
            0 => Err(format!("未找到匹配节点 ID: {query}")),
            n => Err(format!("前缀 `{query}` 匹配到 {n} 个节点，请提供更长前缀")),
        }
    }

    /// 返回从根到当前 `leaf_id` 的有序节点路径（不含孤立分支与 `Leaf` 跳转标记）。
    pub fn path_to_leaf(&self) -> Vec<&SessionEntry> {
        self.path_to(self.leaf_id.as_deref())
    }

    /// 返回从根到任意指定节点的有序路径。
    pub fn path_to(&self, target_id: Option<&str>) -> Vec<&SessionEntry> {
        let mut chain = Vec::new();
        let mut visited = HashSet::new();
        let mut cursor = target_id;
        while let Some(id) = cursor {
            if !visited.insert(id) {
                break;
            }
            let Some(&idx) = self.index_by_id.get(id) else {
                break;
            };
            let entry = &self.entries[idx];
            chain.push(entry);
            cursor = entry.parent_id.as_deref();
        }
        chain.reverse();
        chain
    }

    /// 按当前路径投影出可供 LLM 直接消费的上下文（自动尊重最新一次 `Compaction` 检查点）。
    pub fn build_context(&self) -> BuiltSessionContext {
        let path = self.path_to_leaf();
        let mut model: Option<(String, String)> = None;
        let mut thinking: Option<ThinkingLevel> = None;
        let mut title: Option<String> = None;
        let mut goal: Option<ThreadGoal> = None;
        let mut total_cost_usd = 0.0;
        let mut message_count = 0usize;

        // 1. 提取路径上的模型、思考等级、费用与最新压缩点索引
        let mut latest_compaction_idx: Option<usize> = None;
        let mut latest_full_compaction_idx: Option<usize> = None;
        for (idx, entry) in path.iter().enumerate() {
            match &entry.kind {
                SessionEntryKind::ModelChange { provider, model_id } => {
                    model = Some((provider.clone(), model_id.clone()));
                }
                SessionEntryKind::ThinkingLevelChange { level } => {
                    thinking = Some(*level);
                }
                SessionEntryKind::Message { message } => {
                    message_count += 1;
                    if let LlmMessage::Assistant(asst) = message {
                        model = Some((asst.provider.clone(), asst.model.clone()));
                        total_cost_usd += asst.usage.cost_usd;
                    }
                }
                SessionEntryKind::Compaction { incremental, .. } => {
                    latest_compaction_idx = Some(idx);
                    if !incremental {
                        latest_full_compaction_idx = Some(idx);
                    }
                }
                SessionEntryKind::MicroCompact { .. } => {}
                SessionEntryKind::SessionInfo { title: t } => {
                    if !t.trim().is_empty() {
                        title = Some(t.trim().to_string());
                    }
                }
                SessionEntryKind::Leaf { .. } => {}
                SessionEntryKind::GoalSnapshot { goal: g } => {
                    goal = g.clone();
                }
            }
        }
        if title.is_none() {
            for entry in self.entries.iter().rev() {
                if let SessionEntryKind::SessionInfo { title: t } = &entry.kind
                    && !t.trim().is_empty()
                {
                    title = Some(t.trim().to_string());
                    break;
                }
            }
        }

        // 2. 收集活跃区段内累积的 MicroCompact 折叠映射与图片卸载表（仅投影期生效，不改写原文）
        let mc_start = latest_compaction_idx.map_or(0, |i| i + 1);
        let mut folded_tools: HashMap<&str, &str> = HashMap::new();
        let mut offloaded_images: HashSet<&str> = HashSet::new();
        for entry in &path[mc_start..] {
            if let SessionEntryKind::MicroCompact {
                folded_tool_results,
                offloaded_image_entries,
                ..
            } = &entry.kind
            {
                for (cid, repl) in folded_tool_results {
                    folded_tools.insert(cid.as_str(), repl.as_str());
                }
                for eid in offloaded_image_entries {
                    offloaded_images.insert(eid.as_str());
                }
            }
        }

        let project_entry_message = |entry: &SessionEntry, msg: &LlmMessage| -> LlmMessage {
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
            projected
        };

        // 3. 若存在压缩检查点，按顺序拼接活跃检查点链（增量检查点拆为独立块保留前缀稳定性），
        //    再仅保留最新检查点 `firstKept` 之后的尾部消息
        let mut messages = Vec::new();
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
                    let (block_text, ts) = build_compaction_block_text(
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
                messages.push(LlmMessage::User {
                    content: checkpoint_blocks,
                    timestamp: checkpoint_ts,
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
                        {
                            messages.push(project_entry_message(entry, message));
                        }
                    }
                }
                for entry in &path[comp_idx + 1..] {
                    if let SessionEntryKind::Message { message } = &entry.kind {
                        messages.push(project_entry_message(entry, message));
                    }
                }
            }
        } else {
            for entry in &path {
                if let SessionEntryKind::Message { message } = &entry.kind {
                    messages.push(project_entry_message(entry, message));
                }
            }
        }

        BuiltSessionContext {
            messages,
            model,
            thinking,
            title,
            goal,
            total_cost_usd,
            message_count,
        }
    }

    /// 估算当前上下文 Token 占用（仅采信最新 `Compaction`/`MicroCompact` 屏障之后的真实助手用量作基准，避免沿用压缩前旧值）。
    pub fn estimate_context_tokens(&self) -> u64 {
        let path = self.path_to_leaf();
        let latest_barrier_idx = path.iter().rposition(|e| {
            matches!(
                e.kind,
                SessionEntryKind::Compaction { .. } | SessionEntryKind::MicroCompact { .. }
            )
        });

        // 1. 仅在最新压缩/微压缩屏障之后检索带真实 usage 的助手消息，防止旧 usage 污染当前估算
        let post_barrier_start = latest_barrier_idx.map_or(0, |i| i + 1);
        let mut last_post_comp_usage: Option<(usize, u64)> = None;
        for (idx, entry) in path.iter().enumerate().skip(post_barrier_start).rev() {
            if let SessionEntryKind::Message {
                message: LlmMessage::Assistant(asst),
            } = &entry.kind
            {
                let used = asst.usage.context_tokens();
                if used > 0 {
                    last_post_comp_usage = Some((idx, used));
                    break;
                }
            }
        }

        if let Some((usage_idx, base_tokens)) = last_post_comp_usage {
            let trailing: u64 = path[usage_idx + 1..]
                .iter()
                .filter_map(|e| match &e.kind {
                    SessionEntryKind::Message { message } => Some(estimate_message_tokens(message)),
                    _ => None,
                })
                .sum();
            return base_tokens.saturating_add(trailing);
        }

        // 2. 尚无压缩后助手真实用量时，按投影出的当前上下文全量估算
        let ctx = self.build_context();
        ctx.messages.iter().map(estimate_message_tokens).sum()
    }

    /// 从指定节点（或当前叶节点）分叉出一棵独立的新 `SessionTree`（供 `/fork` 使用）。
    pub fn fork_from(&self, target_prefix: Option<&str>, cwd: String) -> Result<Self, String> {
        let target_id = match target_prefix.map(str::trim).filter(|s| !s.is_empty()) {
            Some(q) => Some(self.resolve_entry_id(q)?),
            None => self.leaf_id.clone(),
        };
        let path = self.path_to(target_id.as_deref());
        let mut forked = Self::new(cwd, Some(self.header.id.clone()));
        for entry in path {
            if !matches!(entry.kind, SessionEntryKind::Leaf { .. }) {
                forked.append(entry.kind.clone());
            }
        }
        Ok(forked)
    }

    /// 将当前激活路径还原为一组 `SessionUpdate`，用于 `LoadSession` 时在 TUI 重建对话时间线。
    pub fn replay_updates(&self) -> Vec<SessionUpdate> {
        let mut updates = Vec::new();
        let ctx = self.build_context();
        if let Some(title) = ctx.title {
            updates.push(SessionUpdate::SessionTitle(title));
        }
        updates.push(SessionUpdate::GoalUpdated(ctx.goal));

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

        for entry in &path {
            let SessionEntryKind::Message { message } = &entry.kind else {
                continue;
            };
            match message {
                LlmMessage::User { content, .. } => {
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
                    if images.is_empty()
                        && crate::kernel::goal::steering::is_internal_goal_context(&text)
                    {
                        continue;
                    }
                    updates.push(SessionUpdate::UserMessageChunk { text, images });
                }
                LlmMessage::Assistant(asst) => {
                    for block in &asst.content {
                        match block {
                            ContentBlock::Thinking { thinking, .. } if !thinking.is_empty() => {
                                updates.push(SessionUpdate::AgentThoughtChunk(thinking.clone()));
                            }
                            ContentBlock::Text { text } if !text.is_empty() => {
                                updates.push(SessionUpdate::AgentMessageChunk(text.clone()));
                            }
                            ContentBlock::ToolCall {
                                id,
                                name,
                                arguments,
                            } => {
                                let (out, failed) = tool_results
                                    .get(id.as_str())
                                    .cloned()
                                    .unwrap_or_else(|| (String::new(), false));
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

    /// 渲染可读的会话分支树概览（用于 `/tree` 指令）。
    pub fn render_tree_outline(&self) -> String {
        let mut children: HashMap<Option<&str>, Vec<&SessionEntry>> = HashMap::new();
        for entry in &self.entries {
            if matches!(
                entry.kind,
                SessionEntryKind::Leaf { .. } | SessionEntryKind::SessionInfo { .. }
            ) {
                continue;
            }
            children
                .entry(entry.parent_id.as_deref())
                .or_default()
                .push(entry);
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
                SessionEntryKind::Message {
                    message: LlmMessage::Assistant(asst),
                } => {
                    let denom = asst
                        .usage
                        .input
                        .saturating_add(asst.usage.cache_read)
                        .saturating_add(asst.usage.cache_write);
                    if denom > 0 {
                        total_cache_read = total_cache_read.saturating_add(asst.usage.cache_read);
                        total_input_all = total_input_all.saturating_add(denom);
                    }
                }
                _ => {}
            }
        }
        let cache_hit_str = if total_input_all > 0 {
            format!("{:.1}%", (total_cache_read as f64 / total_input_all as f64) * 100.0)
        } else {
            "N/A".into()
        };
        let path_str = file_path
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "(内存临时会话，未落盘)".into());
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

    /// 提取用于会话列表展示的首选标题（优先显式标题，其次首条用户消息摘要）。
    pub fn derived_title(&self) -> String {
        for entry in self.entries.iter().rev() {
            if let SessionEntryKind::SessionInfo { title } = &entry.kind
                && !title.trim().is_empty()
            {
                return title.trim().to_string();
            }
        }
        for entry in &self.entries {
            if let SessionEntryKind::Message {
                message: LlmMessage::User { content, .. },
            } = &entry.kind
            {
                for b in content {
                    if let ContentBlock::Text { text } = b {
                        let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
                        if !line.is_empty() {
                            let mut s: String = line.chars().take(48).collect();
                            if line.chars().count() > 48 {
                                s.push('…');
                            }
                            return s;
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
        SessionEntryKind::SessionInfo { title } => format!("[title: {title}]"),
        SessionEntryKind::Leaf { .. } => "[leaf]".into(),
        SessionEntryKind::GoalSnapshot { goal: Some(g) } => {
            format!(
                "[goal {}] {}",
                g.status.display_label(),
                preview_single_line(&g.objective, 48)
            )
        }
        SessionEntryKind::GoalSnapshot { goal: None } => "[goal cleared]".into(),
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

fn build_compaction_block_text(
    summary: &str,
    read_files: &[String],
    modified_files: &[String],
    ts_rfc3339: &str,
) -> (String, i64) {
    let mut text = format!(
        "This is an automatically generated checkpoint condensing an earlier span of the conversation to free up context. \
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

fn estimate_block_chars(block: &ContentBlock) -> usize {
    match block {
        ContentBlock::Text { text } => text.len(),
        ContentBlock::Thinking { thinking, .. } => thinking.len(),
        ContentBlock::Image { .. } => 4800,
        ContentBlock::ToolCall {
            name, arguments, ..
        } => {
            let arg_len = serde_json::to_string(arguments)
                .map_or(2, |s| s.len());
            name.len() + arg_len + 16
        }
    }
}

fn infer_kind_from_tool_name(name: &str) -> &'static str {
    match name {
        "read" | "ls" => "read",
        "grep" | "find" => "search",
        "edit" => "edit",
        "write" => "write",
        "bash" => "execute",
        _ => "other",
    }
}

/// 生成全局唯一会话 ID（时间前缀 + 随机十六进制后缀）。
pub fn generate_session_id() -> String {
    let ts = chrono::Utc::now().timestamp_millis();
    let r1: u32 = rand::random();
    let r2: u32 = rand::random();
    format!("sai-{ts:x}-{r1:08x}{r2:04x}")
}

/// 生成树节点短唯一 ID（12 位十六进制）。
pub fn generate_entry_id() -> String {
    let a: u32 = rand::random();
    let b: u16 = rand::random();
    format!("{a:08x}{b:04x}")
}

/// 构造给测试或日志使用的简化 JSON 对象辅助。
#[allow(dead_code)]
pub fn empty_json_obj() -> serde_json::Value {
    json!({})
}
