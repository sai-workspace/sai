//! 【会话树】【恢复选择】区分跳转时保留的会话设置与历史回复的模型来源。

use super::{LlmMessage, SessionEntry, SessionEntryKind as Kind, SessionTree, ThinkingLevel};
use serde::{Deserialize, Serialize};

/// 【会话树】【模型选择】只保存供应商、模型编号和思考等级，连接参数仍从模型目录读取。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionModelSelection {
    pub model: Option<(String, String)>,
    pub thinking: Option<ThinkingLevel>,
}

impl SessionTree {
    /// 【会话树】【读取选择】返回恢复会话所需的模型与思考等级，无需解码消息正文和图片。
    pub fn model_selection(&self) -> SessionModelSelection {
        self.model_selection_for_path(&self.path_to_leaf())
    }

    /// 【会话树】【恢复分支】结合当前父链 path 和最近一次跳转记录，返回该会话的实际选择。
    pub(super) fn model_selection_for_path(&self, path: &[&SessionEntry]) -> SessionModelSelection {
        // 1. 【会话树】【跳转边界】旧版记录缺少选择时按目标父链推断，不能越过最近跳转读取其他分支
        let saved = self
            .last_navigation
            .and_then(|i| match &self.entries[i].kind {
                Kind::Leaf {
                    selection: Some(value),
                    ..
                } => Some((i, value)),
                _ => None,
            });
        let mut selected = SessionModelSelection::default();
        // 2. 【会话树】【应用变更】优先取跳转后最近的显式选择，回复中的模型只用于兼容历史记录
        for entry in path.iter().rev() {
            if saved.is_some_and(|(index, _)| self.index_by_id[&entry.id] <= index) {
                break;
            }
            match &entry.kind {
                Kind::ModelChange { provider, model_id } if selected.model.is_none() => {
                    selected.model = Some((provider.clone(), model_id.clone()));
                }
                Kind::Message {
                    message: LlmMessage::Assistant(reply),
                } if saved.is_none() && selected.model.is_none() => {
                    selected.model = Some((reply.provider.clone(), reply.model.clone()));
                }
                Kind::ThinkingLevelChange { level } if selected.thinking.is_none() => {
                    selected.thinking = Some(*level);
                }
                _ => continue,
            }
            if selected.model.is_some() && selected.thinking.is_some() {
                break;
            }
        }
        if let Some((_, value)) = saved {
            selected.model = selected.model.or_else(|| value.model.clone());
            selected.thinking = selected.thinking.or(value.thinking);
        }
        selected
    }
}
