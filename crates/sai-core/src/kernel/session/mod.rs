//! 【内置内核】【树状会话模型】参考 pi 实现带 `id`/`parentId` 指针的树状会话数据结构，
//! 支持零拷贝原地分支切换（`/tree`）、分叉新会话（`/fork`）、压缩检查点回放与前缀一致性投影。

pub mod active_state;
pub mod audit;
mod background;
pub mod compaction;
pub mod compaction_prompt;
mod compaction_report;
mod effective;
pub mod jsonl_store;
pub mod memory_distill;
pub mod memory_distill_config;
mod metadata;
pub mod microcompact;
mod model_context;
pub mod projection;
pub mod render;
pub mod snip;
mod summary_guidance;
pub mod title;
pub mod title_config;
pub mod tool_preview;

#[cfg(test)]
pub use render::COMPACTION_CHECKPOINT_PREFIX;
pub use render::{
    estimate_fixed_prefix_tokens, estimate_message_tokens, is_compaction_checkpoint_text,
};

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::acp::{ThreadGoal, TurnMetrics};
use crate::kernel::ai::{ContentBlock, LlmMessage, ThinkingLevel};
use crate::kernel::tools::exposure::SessionToolVisibility;

/// JSONL 会话文件首行元信息头（v3 树状格式）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionHeader {
    #[serde(rename = "type")]
    pub record_type: String,
    #[serde(with = "jsonl_store::journal::version")]
    pub version: u32,
    pub id: String,
    pub timestamp: String,
    pub cwd: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_session: Option<String>,
}

/// 【会话管理】【输入来源】区分真人输入与后台唤醒，供会话回放与模型请求选择消息角色。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PromptSource {
    User,
    Background { call_id: String, name: String },
}

/// 树状会话中的单条持久化节点。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionEntry {
    pub id: String,
    pub parent_id: Option<String>,
    pub timestamp: String,
    /// 旧记录无此字段，按完整通知格式兼容回放
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) prompt_source: Option<PromptSource>,
    /// 仅用于请求回放，记录本轮内部提示应紧靠的图文消息
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) before_image: Option<String>,
    /// 仅用于有效快照，避免将模型摘要误当作用户原话
    #[serde(skip)]
    pub summarized: bool,
    /// 有效视图中局部摘要对应的原始消息，持久化来源由批次记录提供
    #[serde(skip)]
    pub source_ids: Vec<String>,
    #[serde(flatten)]
    pub kind: SessionEntryKind,
}

impl SessionEntry {
    /// 【会话管理】【助手用量】无参数，返回普通助手答复或静默压缩回合对应的唯一一份用量。
    pub(crate) fn assistant_usage(&self) -> Option<&crate::kernel::ai::LlmUsage> {
        match &self.kind {
            SessionEntryKind::Message {
                message: LlmMessage::Assistant(reply),
            } => Some(&reply.usage),
            _ => None,
        }
    }
}

/// 会话标题来源分类（保证手动命名优先级严格高于兜底占位与模型自动命名，杜绝异步竞态覆盖）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionTitleSource {
    /// 首条消息或目标文本的确定性占位截取（可被首轮模型自动命名升级替换）
    #[default]
    Fallback,
    /// 模型独立旁路请求自动生成的语义标题（永不覆盖 `Manual`）
    Auto,
    /// 用户通过 `/rename` 主动指定或确认重起的标题（最高优先级）
    Manual,
}

/// 会话节点具体负载类型。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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
    /// 首轮冻结的静态系统提示词快照（持久化后 `/resume` 可严格复原相同前缀）
    SystemPromptSnapshot {
        text: String,
        #[serde(
            default,
            rename = "basePromptHash",
            skip_serializing_if = "Option::is_none"
        )]
        base_prompt_hash: Option<String>,
        #[serde(
            default,
            rename = "instructionHash",
            skip_serializing_if = "Option::is_none"
        )]
        instruction_hash: Option<String>,
        #[serde(
            default,
            rename = "skillsHash",
            skip_serializing_if = "Option::is_none"
        )]
        skills_hash: Option<String>,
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
        #[serde(
            default,
            rename = "archivedFromId",
            skip_serializing_if = "Option::is_none"
        )]
        archived_from_id: Option<String>,
        /// 本次归档覆盖的结束消息节点 ID
        #[serde(
            default,
            rename = "archivedToId",
            skip_serializing_if = "Option::is_none"
        )]
        archived_to_id: Option<String>,
        /// 是否为 L4 零 LLM Snip 急救检查点
        #[serde(default, rename = "isSnip")]
        is_snip: bool,
    },
    /// 旧版 FreeHand 上下文叠加编辑（仅保留历史会话反序列化兼容，不再参与投影）
    ContextEdit {
        #[serde(rename = "targetId")]
        target_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        replacement: Option<Vec<ContentBlock>>,
        #[serde(default)]
        kind: String,
    },
    /// 闲置/紧急/大图滞回微压缩叠加层（不改写原始消息，仅在投影时折叠旧工具输出与卸载旧图片）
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
        /// 标题来源标记（兼容旧版 JSONL：缺失时按兼容历史标题处理）
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source: Option<SessionTitleSource>,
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
    /// 已完成模型回合的展示统计，不进入后续模型上下文。
    TurnMetrics {
        metrics: TurnMetrics,
    },
    /// 会话级延迟工具与技能可见性快照（支持 `/resume` / `/tree` / `/fork` 无损还原）
    ToolVisibility {
        #[serde(default)]
        visibility: SessionToolVisibility,
    },
}

/// 【会话管理】【模型与等级】当前分支中最后一次记录的供应商、模型 ID 和思考等级。
#[derive(Default)]
pub struct SessionModelSelection {
    pub model: Option<(String, String)>,
    pub thinking: Option<ThinkingLevel>,
}

impl SessionModelSelection {
    /// 【会话管理】【读取选择】沿 path 逆序查找模型和思考等级，返回分支选择，跳过无关正文。
    fn from_path(path: &[&SessionEntry]) -> Self {
        let mut selection = Self::default();
        for entry in path.iter().rev() {
            match &entry.kind {
                SessionEntryKind::ModelChange { provider, model_id }
                    if selection.model.is_none() =>
                {
                    selection.model = Some((provider.clone(), model_id.clone()));
                }
                SessionEntryKind::Message {
                    message: LlmMessage::Assistant(asst),
                } if selection.model.is_none() => {
                    selection.model = Some((asst.provider.clone(), asst.model.clone()));
                }
                SessionEntryKind::ThinkingLevelChange { level } if selection.thinking.is_none() => {
                    selection.thinking = Some(*level);
                }
                _ => continue,
            }
            if selection.model.is_some() && selection.thinking.is_some() {
                break;
            }
        }
        selection
    }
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
        self.append_with_source(kind, None)
    }

    /// 【会话管理】【写入来源】将 kind 与可选输入来源 source 一起写入当前分支，返回待持久化的节点。
    pub(crate) fn append_with_source(
        &mut self,
        kind: SessionEntryKind,
        source: Option<PromptSource>,
    ) -> SessionEntry {
        let entry = SessionEntry {
            id: generate_entry_id(),
            prompt_source: source,
            before_image: None,
            summarized: false,
            source_ids: Vec::new(),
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

    /// 判断当前激活分支路径上是否已发生过至少一次上下文压缩（L2/L4 `Compaction` 或 0-LLM `MicroCompact`）。
    ///
    /// 返回:
    /// - 已存在压缩或微压缩记录返回 `true`，全新未压缩会话返回 `false`
    pub fn has_compaction_history(&self) -> bool {
        self.path_to_leaf().iter().any(|entry| {
            matches!(
                entry.kind,
                SessionEntryKind::Compaction { .. } | SessionEntryKind::MicroCompact { .. }
            )
        })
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

    /// 【会话管理】【读取选择】返回当前分支的模型和思考等级，无需重建模型消息或解码图片。
    pub fn model_selection(&self) -> SessionModelSelection {
        SessionModelSelection::from_path(&self.path_to_leaf())
    }

    /// 按当前路径投影出可供 LLM 直接消费的上下文（自动尊重最新一次 `Compaction` 检查点，
    /// 并对齐 `first_kept_entry_id` 起点收集 `MicroCompact` 叠加层，杜绝已折叠输出与大图复活）。
    pub fn build_context(&self) -> BuiltSessionContext {
        let path = self.path_to_leaf();
        let SessionModelSelection { model, thinking } = SessionModelSelection::from_path(&path);
        let mut title: Option<String> = None;
        let mut goal: Option<ThreadGoal> = None;
        let mut total_cost_usd = 0.0;
        let mut message_count = 0usize;

        // 1. 提取路径上的模型、思考等级、费用与消息计数
        for entry in &path {
            if let Some(usage) = entry.assistant_usage() {
                total_cost_usd += usage.cost_usd;
            }
            match &entry.kind {
                SessionEntryKind::Message { .. } => message_count += 1,
                SessionEntryKind::ModelChange { .. }
                | SessionEntryKind::ThinkingLevelChange { .. }
                | SessionEntryKind::Compaction { .. }
                | SessionEntryKind::MicroCompact { .. }
                | SessionEntryKind::ContextEdit { .. }
                | SessionEntryKind::SystemPromptSnapshot { .. }
                | SessionEntryKind::ToolVisibility { .. }
                | SessionEntryKind::Leaf { .. }
                | SessionEntryKind::TurnMetrics { .. } => {}
                SessionEntryKind::SessionInfo { title: t, .. } => {
                    if !t.trim().is_empty() {
                        title = Some(t.trim().to_string());
                    }
                }
                SessionEntryKind::GoalSnapshot { goal: g } => {
                    goal = g.clone();
                }
            }
        }
        // 统一按 Manual > Auto > Fallback 优先级回填最终展示标题，避免异步回写顺序影响结果
        let resolved_title = self.explicit_title();
        if resolved_title.is_some() {
            title = resolved_title;
        }

        // 2. 委托统一分支投影引擎生成最终上下文消息序列（含 Compaction、MicroCompact 与 ContextEdit 叠加层）
        let messages = projection::project_branch_entries(self)
            .into_iter()
            .map(|item| item.message)
            .collect();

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

    /// 估算当前上下文 Token 占用（兼容无前缀参数调用，内部委托 `estimate_context_tokens_with_overhead(0)`）。
    pub fn estimate_context_tokens(&self) -> u64 {
        self.estimate_context_tokens_with_overhead(0)
    }

    /// 估算当前上下文 Token 占用（含固定系统提示词与工具 Schema 开销，杜绝屏障后估算断崖）。
    ///
    /// 参数:
    /// - `fixed_prefix_tokens`: 冻结系统提示词与静态工具定义的估算 Token 开销
    ///
    /// 返回:
    /// - 估算的总上下文 Token 数
    pub fn estimate_context_tokens_with_overhead(&self, fixed_prefix_tokens: u64) -> u64 {
        let path = self.path_to_leaf();
        let latest_barrier_idx = path.iter().rposition(|e| {
            matches!(
                e.kind,
                SessionEntryKind::Compaction { .. } | SessionEntryKind::MicroCompact { .. }
            )
        });

        // 1. 仅在最新压缩/微压缩屏障之后检索带真实 usage 的助手消息（已包含 system + tools）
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
            // 2. 【会话管理】【估算增量】用量基准在最后一个压缩屏障之后，后续消息无需再次投影
            let trailing: u64 = path[usage_idx + 1..]
                .iter()
                .filter_map(|entry| match &entry.kind {
                    SessionEntryKind::Message { message } => Some(estimate_message_tokens(message)),
                    _ => None,
                })
                .sum();
            return base_tokens.saturating_add(trailing);
        }

        // 3. 【会话管理】【估算全量】未压缩时直接借用消息，存在压缩屏障时保持投影语义
        let msg_tokens: u64 = if latest_barrier_idx.is_none() {
            path.iter()
                .filter_map(|entry| match &entry.kind {
                    SessionEntryKind::Message { message } => Some(estimate_message_tokens(message)),
                    _ => None,
                })
                .sum()
        } else {
            projection::project_branch_entries(self)
                .iter()
                .map(|item| estimate_message_tokens(&item.message))
                .sum()
        };
        if msg_tokens == 0 {
            0
        } else {
            msg_tokens.saturating_add(fixed_prefix_tokens)
        }
    }

    /// 从指定节点（或当前叶节点）分叉出一棵独立的新 `SessionTree`（供 `/fork` 使用）。
    pub fn fork_from(&self, target_prefix: Option<&str>, cwd: String) -> Result<Self, String> {
        let target_id = match target_prefix.map(str::trim).filter(|s| !s.is_empty()) {
            Some(q) => Some(self.resolve_entry_id(q)?),
            None => self.leaf_id.clone(),
        };
        let path = self.path_to(target_id.as_deref());
        // 【上下文自管理】【分叉】继承可达节点的原始身份，检查点和编辑引用不能重新编号
        let mut header = Self::new(cwd, Some(self.header.id.clone())).header;
        header.version = self.header.version;
        let forked = Self::from_parts(header, path.into_iter().cloned().collect());
        Ok(forked)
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
