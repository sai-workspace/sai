//! 【上下文自管理】【稳定编号】编号按全树追加顺序分配，标注与所属助手只在写入时确定。

use super::projection::{is_internal_user_message, is_skipped_assistant};
use crate::kernel::ai::{ContentBlock, LlmMessage};
use crate::kernel::session::{SessionEntry, SessionEntryKind as Kind, SessionTree};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Label {
    pub number: u64,
    pub version: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assistant: Option<u64>,
}

impl Label {
    /// 【上下文自管理】【分配编号】为 kind 中可寻址的消息分配 next 编号，内部消息返回空。
    pub(crate) fn allocate(kind: &Kind, next: &mut u64) -> Option<Self> {
        let Kind::Message { message } = kind else {
            return None;
        };
        if is_skipped_assistant(message) || is_internal_user_message(message) {
            return None;
        }
        let number = *next;
        *next = next.saturating_add(1);
        Some(Self {
            number,
            version: 0,
            assistant: None,
        })
    }

    /// 【上下文自管理】【标注副本】只在首次发送启用标注时为 message 副本加前缀，不修改助手内容，无返回值。
    pub(crate) fn annotate(&self, message: &mut LlmMessage) {
        if self.version != 1 {
            return;
        }
        let content = match message {
            LlmMessage::User { content, .. } => content,
            LlmMessage::ToolResult { content, .. } => {
                // 【上下文自管理】【图片来源】仅当前版本的工具图片携带来源，协议适配器使用清洗后的调用编号
                for block in &mut *content {
                    if let ContentBlock::Image { mime_type, data } = block {
                        *block = ContentBlock::ToolImage {
                            mime_type: std::mem::take(mime_type),
                            data: std::mem::take(data),
                        };
                    }
                }
                content
            }
            LlmMessage::Assistant(_) => return,
        };
        let owner = self
            .assistant
            .map(|id| format!(" assistant:{id}"))
            .unwrap_or_default();
        content.insert(
            0,
            ContentBlock::Text {
                text: format!("[ctx:{}{owner}]\n", self.number),
            },
        );
    }
}

impl SessionTree {
    /// 【上下文自管理】【历史映射】按完整 entries 的写入顺序恢复旧消息编号，不开启历史标注，返回下一编号。
    pub(crate) fn restore_labels(entries: &mut [SessionEntry]) -> u64 {
        let mut next = 1;
        for entry in entries {
            if let Some(label) = &entry.ctx {
                next = next.max(label.number.saturating_add(1));
            } else {
                entry.ctx = Label::allocate(&entry.kind, &mut next);
            }
        }
        next
    }

    /// 【上下文自管理】【消息归属】写入 message，按 enabled 固定版本；工具使用执行器提供的 owner 原始 ID，返回待落盘节点。
    pub(crate) fn append_model_message(
        &mut self,
        message: LlmMessage,
        enabled: bool,
        owner: Option<&str>,
    ) -> SessionEntry {
        // 1. 【上下文自管理】【绑定助手】普通回复只由下一条用户输入携带；运行期增量不消费这次关联
        let assistant = match &message {
            LlmMessage::ToolResult { .. } => owner
                .and_then(|id| self.index_by_id.get(id))
                .and_then(|&i| self.entries[i].ctx.as_ref())
                .map(|l| l.number),
            LlmMessage::User { .. } if enabled && !is_internal_user_message(&message) => {
                self.last_reply_number()
            }
            _ => None,
        };
        // 2. 【上下文自管理】【固定标注】内存节点与交给持久层的副本必须完全一致
        let mut entry = self.append(Kind::Message { message });
        if let Some(label) = &mut entry.ctx {
            label.version = u8::from(enabled);
            label.assistant = assistant;
            self.entries.last_mut().unwrap().ctx = Some(label.clone());
        }
        entry
    }

    /// 【上下文自管理】【普通回复】无参数，沿当前父链跳过元数据，返回尚未随用户输入发送的普通助手编号。
    fn last_reply_number(&self) -> Option<u64> {
        let mut parent = self.leaf_id.as_deref();
        while let Some(id) = parent {
            let entry = &self.entries[*self.index_by_id.get(id)?];
            if matches!(entry.kind, Kind::Compaction { .. }) {
                return None;
            }
            if let Some(label) = &entry.ctx {
                return matches!(&entry.kind,Kind::Message{message:LlmMessage::Assistant(a)} if a.tool_calls().is_empty()).then_some(label.number);
            }
            parent = entry.parent_id.as_deref();
        }
        None
    }
}
