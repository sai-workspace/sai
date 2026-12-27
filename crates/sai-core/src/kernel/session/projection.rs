//! 【上下文压缩】【会话分支投影】统一计算 `SessionTree` 激活分支的上下文投影，
//! 叠加 `Compaction` 检查点链与 `MicroCompact` 非破坏层。

use std::collections::HashSet;

use crate::kernel::agent::runtime_context::is_internal_context_message;
use crate::kernel::ai::{ContentBlock, LlmMessage, StopReason};
use crate::kernel::session::{
    PromptSource, SessionEntry, SessionEntryKind as Kind, SessionTree, render, tool_preview,
};

/// 投影到 LLM 上下文中的单条分支记录。
#[derive(Debug, Clone)]
pub struct ProjectedBranchEntry {
    /// 源会话树节点 ID（合并检查点链时为最新 `Compaction` 节点 ID）
    pub entry_id: String,
    /// 叠加压缩与微压缩后的最终消息对象
    pub message: LlmMessage,
    /// 是否为压缩检查点摘要消息
    pub is_compaction: bool,
    /// 是否为内核运行期内部上下文注入消息
    pub is_internal: bool,
    /// 明确记录了后台来源的节点，旧版无来源正文不得提升权限
    is_background: bool,
    /// 兼容摘要状态标记（普通压缩路径恒为 `false`）
    pub shortened: bool,
    /// 归档来源消息 ID 列表
    pub sources: Vec<String>,
}

impl ProjectedBranchEntry {
    /// 【后台任务】【模型请求】将当前节点转换为模型消息，来源标记只存在于请求副本中。
    pub fn into_model_message(mut self) -> LlmMessage {
        if self.is_background
            && let LlmMessage::User { content, .. } = &mut self.message
            && matches!(content.as_slice(), [ContentBlock::Text { .. }])
        {
            content.push(ContentBlock::BackgroundNotice {
                entry_id: self.entry_id,
            });
        }
        self.message
    }
}

/// 统一构建分支投影：应用最新 `Compaction` 检查点链与 `MicroCompact` 叠加层。
pub fn project_branch_entries(tree: &SessionTree) -> Vec<ProjectedBranchEntry> {
    let mut rows = Vec::new();
    for entry in tree.path_to_leaf() {
        match &entry.kind {
            Kind::Message { message } => {
                let internal = is_internal_user_message(message);
                rows.push(ProjectedBranchEntry {
                    entry_id: entry.id.clone(),
                    message: message.clone(),
                    is_internal: internal,
                    is_background: matches!(
                        entry.prompt_source,
                        Some(PromptSource::Background { .. })
                    ),
                    is_compaction: false,
                    sources: vec![],
                    shortened: false,
                });
            }
            Kind::Compaction {
                summary,
                first_kept_entry_id,
                read_files,
                modified_files,
                incremental,
                ..
            } => {
                let (text, timestamp) = render::build_compaction_block_text(
                    summary,
                    read_files,
                    modified_files,
                    &entry.timestamp,
                );
                checkpoint(
                    &mut rows,
                    entry,
                    first_kept_entry_id.as_deref(),
                    *incremental,
                    text,
                    timestamp,
                );
            }
            Kind::MicroCompact {
                folded_tool_results,
                offloaded_image_entries,
                ..
            } => {
                let images: HashSet<_> = offloaded_image_entries.iter().collect();
                for row in &mut rows {
                    if let LlmMessage::ToolResult {
                        tool_call_id,
                        content,
                        ..
                    } = &mut row.message
                        && let Some(text) = folded_tool_results.get(tool_call_id)
                    {
                        *content = vec![ContentBlock::Text { text: text.clone() }];
                    }
                    if images.contains(&row.entry_id) {
                        row.message =
                            tool_preview::offload_images_in_message(&row.entry_id, &row.message);
                    }
                }
            }
            // 旧版 FreeHand `ContextEdit` 记录已废弃，仅保持历史会话可反序列化并忽略其内容
            Kind::ContextEdit { .. } => {}
            _ => {}
        }
    }
    rows
}

fn checkpoint(
    rows: &mut Vec<ProjectedBranchEntry>,
    entry: &SessionEntry,
    keep: Option<&str>,
    incremental: bool,
    text: String,
    timestamp: i64,
) {
    let mut blocks = vec![];
    if incremental
        && let Some(ProjectedBranchEntry {
            is_compaction: true,
            message: LlmMessage::User { content, .. },
            ..
        }) = rows.first_mut()
    {
        blocks = std::mem::take(content);
    }
    blocks.push(ContentBlock::Text { text });
    let start = keep
        .and_then(|k| rows.iter().position(|r| r.entry_id == k))
        .unwrap_or(rows.len());
    let mut sources = Vec::new();
    for row in &rows[..start] {
        if row.sources.is_empty() && matches!(row.message, LlmMessage::User { .. }) {
            sources.push(row.entry_id.clone());
        }
        sources.extend(row.sources.iter().cloned());
    }
    rows.drain(..start);
    rows.insert(
        0,
        ProjectedBranchEntry {
            entry_id: entry.id.clone(),
            message: LlmMessage::User {
                content: blocks,
                timestamp,
            },
            is_compaction: true,
            is_internal: false,
            is_background: false,
            sources,
            shortened: false,
        },
    );
}

/// 判断助手消息是否属于因错误或取消中止的跳过消息。
pub fn is_skipped_assistant(msg: &LlmMessage) -> bool {
    matches!(
        msg,
        LlmMessage::Assistant(asst)
            if matches!(asst.stop_reason, StopReason::Error | StopReason::Aborted)
    )
}

/// 判断用户消息是否属于内核自动注入的只读运行期内部上下文消息。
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

/// 判断一条消息是否实际发送给模型上游。
pub fn is_sent_message(msg: &LlmMessage) -> bool {
    !is_skipped_assistant(msg)
}
