//! 【会话管理】【请求顺序】为图文输入绑定本轮路由提示，主请求、摘要及旁路提问重放同一消息顺序。

use super::projection::{ProjectedBranchEntry, is_internal_user_message, project_branch_entries};
use super::{SessionEntry, SessionEntryKind as Kind, SessionTree};
use crate::kernel::ai::{ContentBlock, LlmMessage};

impl SessionTree {
    /// 【个人助手】【图文顺序】按 before_image 决定是否将内部 message 绑定到本轮图片，返回待落盘的新增记录。
    pub(crate) fn append_context_hint(
        &mut self,
        message: LlmMessage,
        before_image: bool,
    ) -> SessionEntry {
        let target = if before_image && is_internal_user_message(&message) {
            self.trailing_image()
        } else {
            None
        };
        let mut entry = self.append(Kind::Message { message });
        if let Some(id) = target {
            entry.before_image = Some(id);
            self.entries
                .last_mut()
                .unwrap()
                .before_image
                .clone_from(&entry.before_image);
        }
        entry
    }

    /// 【个人助手】【图文归属】无参数，沿当前父链跳过元数据和同组提示，返回紧邻的图文消息编号。
    fn trailing_image(&self) -> Option<String> {
        let mut parent = self.leaf_id.as_ref();
        while let Some(id) = parent {
            let entry = &self.entries[*self.index_by_id.get(id)?];
            match &entry.kind {
                Kind::Message {
                    message: LlmMessage::User { content, .. },
                } if content
                    .iter()
                    .any(|block| matches!(block, ContentBlock::Image { .. })) =>
                {
                    return Some(id.clone());
                }
                Kind::Message { .. } => return entry.before_image.clone(),
                Kind::Compaction { .. } => return None,
                _ => parent = entry.parent_id.as_ref(),
            }
        }
        None
    }

    /// 【个人助手】【请求顺序】根据当前树的图文绑定原地调整 rows，供模型请求和缓存预览共用，无返回值。
    pub(super) fn order_model_rows(&self, rows: &mut [ProjectedBranchEntry]) {
        // 【个人助手】【固定顺序】只移动明确绑定且目标仍相邻的内部提示，后续追加和开关切换不重新判断
        for i in 1..rows.len() {
            if rows[i].is_internal
                && let Some(&index) = self.index_by_id.get(&rows[i].entry_id)
                && self.entries[index].before_image.as_ref() == Some(&rows[i - 1].entry_id)
            {
                rows.swap(i - 1, i);
            }
        }
    }

    /// 【会话管理】【模型请求】无参数，返回附带固定标注和状态的消息副本，原树与客户端回放保持原顺序。
    pub(crate) fn model_messages(&self) -> Vec<LlmMessage> {
        let mut rows = project_branch_entries(self);
        self.order_model_rows(&mut rows);
        // 【上下文自管理】【请求标注】按原始节点身份渲染，重排不改变标签及其所属助手
        rows.into_iter()
            .map(|item| item.into_model_message())
            .collect()
    }
}

/// 【个人助手】【图文重放】无参数，验证连续内部消息、追加回复、恢复、分叉和普通用户追问不改变已发送的顺序，无返回值。
#[test]
fn image_prompt_follows_routing_hints_but_not_later_questions() {
    use crate::kernel::ai::{AssistantMessage, LlmUsage, StopReason};
    fn user_msg(text: &str) -> LlmMessage {
        LlmMessage::User {
            content: vec![ContentBlock::Text { text: text.into() }],
            timestamp: 1,
        }
    }
    fn asst_msg(content: Vec<ContentBlock>, stop_reason: StopReason) -> LlmMessage {
        LlmMessage::Assistant(AssistantMessage {
            content,
            api: crate::kernel::ai::WireApi::OpenAiCompletions,
            provider: "test".into(),
            model: "test".into(),
            usage: LlmUsage::default(),
            stop_reason,
            error_message: None,
            timestamp: 1,
        })
    }
    let image = LlmMessage::User {
        content: vec![ContentBlock::Image {
            mime_type: "image/png".into(),
            data: "AQID".into(),
        }],
        timestamp: 1,
    };
    let route = user_msg("<jev-preselect>tips</jev-preselect>");
    let delta = user_msg("<runtime-context>catalog</runtime-context>");
    for _enabled in [false, true] {
        let mut tree = SessionTree::new("/tmp".into(), None);
        tree.append(Kind::Message {
            message: image.clone(),
        });
        tree.append_context_hint(route.clone(), true);
        tree.append_context_hint(delta.clone(), true);
        let first = tree.model_messages();
        assert_eq!(first[..2], [route.clone(), delta.clone()]);
        assert!(
            matches!(&first[2],LlmMessage::User{content,..} if matches!(content.last(),Some(ContentBlock::Image{..})))
        );
        assert_eq!(tree.build_context().messages[0], image);
        tree.append(Kind::Message {
            message: asst_msg(
                vec![ContentBlock::Text {
                    text: "done".into(),
                }],
                StopReason::Stop,
            ),
        });
        tree.append(Kind::Message {
            message: user_msg("follow"),
        });
        tree.append_context_hint(delta.clone(), true);
        assert!(tree.model_messages().starts_with(&first));
        assert_eq!(tree.model_messages().last(), Some(&delta));
        let entries = serde_json::from_slice(&serde_json::to_vec(&tree.entries).unwrap()).unwrap();
        let restored = SessionTree::from_parts(tree.header.clone(), entries);
        assert_eq!(restored.model_messages(), tree.model_messages());
        assert_eq!(
            tree.fork_from(None, "/tmp".into())
                .unwrap()
                .model_messages(),
            tree.model_messages()
        );
    }
    let mut ordinary = SessionTree::new("/tmp".into(), None);
    ordinary.append(Kind::Message {
        message: image.clone(),
    });
    ordinary.append_context_hint(route.clone(), false);
    assert_eq!(ordinary.model_messages(), vec![image, route]);
}
