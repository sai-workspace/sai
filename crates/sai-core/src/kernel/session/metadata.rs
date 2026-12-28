//! 【会话存储】【列表语义】内存会话与磁盘摘要共用内容判定和标题规则。

use super::{SessionEntry, SessionEntryKind, SessionTitleSource};
use crate::kernel::agent::runtime_context::{
    is_internal_context_message, strip_internal_user_prefix,
};
use crate::kernel::ai::{ContentBlock, LlmMessage};

impl SessionEntry {
    /// 【会话存储】【判断有效内容】检查当前记录，返回是否应在历史列表中展示所属会话。
    pub(super) fn is_substantive(&self) -> bool {
        match &self.kind {
            SessionEntryKind::Message {
                message: LlmMessage::User { content, .. },
            } => {
                if self.background_notice().is_some() {
                    return false;
                }
                if content
                    .iter()
                    .any(|b| matches!(b, ContentBlock::Image { .. }))
                {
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
            SessionEntryKind::Message { .. }
            | SessionEntryKind::Compaction { .. }
            | SessionEntryKind::GoalSnapshot { goal: Some(_) } => true,
            SessionEntryKind::SessionInfo { title, .. } => !title.trim().is_empty(),
            _ => false,
        }
    }

    /// 【会话存储】【显式标题】返回当前记录的标题优先级和去除首尾空白的标题，空标题返回空值。
    pub(super) fn title_candidate(&self) -> Option<(u8, &str)> {
        let SessionEntryKind::SessionInfo { title, source } = &self.kind else {
            return None;
        };
        let priority = match source {
            Some(SessionTitleSource::Manual) => 3,
            Some(SessionTitleSource::Auto) => 2,
            _ => 1,
        };
        let title = title.trim();
        (!title.is_empty()).then_some((priority, title))
    }

    /// 【会话存储】【推导标题】从当前用户消息提取首个可用标题，忽略内部消息和后台通知。
    pub(super) fn fallback_title(&self) -> Option<String> {
        let SessionEntryKind::Message {
            message: LlmMessage::User { content, .. },
        } = &self.kind
        else {
            return None;
        };
        if self.background_notice().is_some() {
            return None;
        }
        content.iter().find_map(|block| {
            let ContentBlock::Text { text } = block else {
                return None;
            };
            if is_internal_context_message(text) {
                return None;
            }
            let title = super::title::build_fallback_title(strip_internal_user_prefix(text));
            (!title.is_empty()).then_some(title)
        })
    }
}
