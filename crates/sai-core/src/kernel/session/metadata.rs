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

impl super::SessionTree {
    /// 【会话管理】【查询目标】沿当前分支返回最近的目标快照，清除记录阻止恢复旧目标。
    pub(crate) fn current_goal(&self) -> Option<crate::acp::ThreadGoal> {
        let mut cursor = self.leaf_id.as_deref();
        // 1. 【会话管理】【遍历父链】最多访问节点总数次，防止损坏的历史形成环
        for _ in 0..self.entries.len() {
            let entry = &self.entries[*self.index_by_id.get(cursor?)?];
            if let SessionEntryKind::GoalSnapshot { goal } = &entry.kind {
                return goal.clone();
            }
            cursor = entry.parent_id.as_deref();
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::{ThreadGoal, ThreadGoalStatus};
    use crate::kernel::session::SessionTree;

    /// 【会话管理】【分支目标】清除目标后不应恢复旧值，切换分支应与完整投影结果相同。
    #[test]
    fn goal_lookup_tracks_clears_and_branches() {
        let mut tree = SessionTree::new("/test".into(), None);
        let goal = ThreadGoal {
            goal_id: "test".into(),
            objective: "测试".into(),
            status: ThreadGoalStatus::Active,
            token_budget: None,
            tokens_used: 0,
            time_used_seconds: 0,
            created_at: 0,
            updated_at: 0,
            wake_at: None,
            wake_reason: None,
            continuation: Default::default(),
        };
        let start = tree.append(SessionEntryKind::GoalSnapshot { goal: Some(goal) });
        tree.append(SessionEntryKind::GoalSnapshot { goal: None });
        assert!(tree.current_goal().is_none());
        tree.navigate_to(&start.id).unwrap();
        assert_eq!(tree.current_goal(), tree.build_context().goal);
        assert_eq!(tree.current_goal().unwrap().goal_id, "test");
    }
}
