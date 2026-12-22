//! 【上下文自管理】【批次记录】编辑与尾条状态或交接检查点共用一个节点及父指针。

use serde::{Deserialize, Serialize};

/// 批次 ID、父节点与时间戳沿用所属 SessionEntry，避免两套身份发生分歧。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ContextEditBatch {
    pub edits: Vec<PendingFreehandAction>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub omitted: Vec<String>,
    pub calls: usize,
    pub operations: usize,
    /// 新版末段写入没有可重放的管理调用，统计直接来自本批次
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub terminal: bool,
    /// 无正文时单独结算本轮用量，有正文时沿用助手消息中的用量
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub silent_usage: Option<crate::kernel::ai::LlmUsage>,
    /// 交接覆盖的有效消息数，排除检查点、运行期消息及交接调用本身
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived_entries: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum PendingFreehandAction {
    Shorten {
        id: String,
        summary: String,
    },
    /// 第一个 target 即展示位置，sources 始终为去重后的原始节点而非其他摘要。
    Merge {
        id: String,
        targets: Vec<String>,
        sources: Vec<String>,
        summary: String,
    },
    Drop {
        target_id: String,
        group_ids: Vec<String>,
    },
    /// 提交时摘要转为原生 Compaction，省略列表随检查点同一行保存。
    Handoff {
        summary: String,
        keep_from_id: Option<String>,
    },
}

impl PendingFreehandAction {
    /// 【上下文自管理】【修改范围】无参数，返回操作涉及的有效节点，交接由检查点单独处理。
    pub fn targets(&self) -> &[String] {
        match self {
            Self::Shorten { id, .. } => std::slice::from_ref(id),
            Self::Merge { targets, .. } => targets,
            Self::Drop { group_ids, .. } => group_ids,
            Self::Handoff { .. } => &[],
        }
    }
}
