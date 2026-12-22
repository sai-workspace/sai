//! 【上下文自管理】【FreeHand 核心模块】对标 `pi-context-freehand` 实现实验性模型上下文自管理引擎：
//! 1. 默认关闭，开启后替换内置自动压缩/闲置微压缩，由模型通过 `context_freehand` 自主执行
//!    `inspect` / `shorten` / `drop` / `handoff` / `recall`；
//! 2. 所有裁剪与状态尺均以非破坏式 `SessionEntryKind::ContextEdit` 或 `Compaction` 叠加到会话树，
//!    原始消息始终保留供 `recall`、`/tree`、`/fork` 与时间线无损回放。

mod batch;
pub mod config;
mod constraints;
mod estimate;
pub(crate) mod guidance;
pub mod labels;
pub mod ops;
pub mod projection;
mod protocol;
mod recall;
pub mod record;
mod reminder;
pub mod rules;
mod selection;
pub mod status;
pub(crate) mod terminal;
mod timeline;
pub mod turn_end;
mod validation;

pub use config::ContextFreehandConfig;

/// 模型自管理上下文工具的标准协议名称。
pub const FREEHAND_TOOL_NAME: &str = "context_freehand";

/// `shorten` 与 `handoff` 允许的最大摘要字符数（Unicode 标量值）。
pub const SUMMARY_LIMIT: usize = 20_000;

/// `recall` 单页返回的字符数上限（按 Unicode 标量值安全分页）。
pub const RECALL_PAGE_SIZE: usize = 2_000;

/// `inspect` 单页列出的消息条目上限。
pub const INSPECT_PAGE_SIZE: usize = 30;

/// 单张图片在上下文估算中的等效字符数（约 1,200 tokens）。
pub const IMAGE_EQUIV_CHARS: usize = 4_800;

/// `shorten` 替换摘要的固定开头标记前缀。
pub const SUMMARY_MARK: &str = "[context_freehand summary of ";

/// `handoff` 生效后写入状态尺与摘要尾部的固定标识。
pub const HANDOFF_APPLIED_MARK: &str =
    "handoff applied; supersedes [context_freehand] lines with a lower turn number";

/// `ContextEdit.kind`：`shorten` 摘要改写。
pub const CONTEXT_EDIT_KIND_SHORTEN: &str = "shorten";

/// `ContextEdit.kind`：`drop` 整段移除。
pub const CONTEXT_EDIT_KIND_DROP: &str = "drop";

/// `ContextEdit.kind`：部分交接时省略交接回合自身工具调用与回执。
pub const CONTEXT_EDIT_KIND_HANDOFF_OMIT: &str = "handoff_omit";

/// `ContextEdit.kind`：回合结束附着于尾条 `ToolResult` 的上下文状态尺。
pub const CONTEXT_EDIT_KIND_STATUS: &str = "status";

pub use guidance::FREEHAND_CONTEXT_GUIDELINE;
pub use record::{ContextEditBatch, PendingFreehandAction};

/// 绑定单次工具批执行上下文的 FreeHand 待提交动作收集器。
#[derive(Debug, Clone)]
pub struct FreehandTurnCollector {
    /// 当前回合助手消息在 `SessionTree` 中的节点 ID
    pub assistant_entry_id: String,
    /// 当前回合助手发出的工具调用总数（用于校验 `handoff` 必须独占单工具回合）
    pub total_tool_calls: usize,
    /// 本批次中按调用顺序已通过校验的待提交动作
    pub actions: Vec<PendingFreehandAction>,
    /// 与 actions 一一对应，跳过只读或重复操作后仍指向原请求下标
    pub(crate) action_indices: Vec<usize>,
    pub(crate) snapshot: Option<(String, Vec<String>)>,
    pub(crate) failed: Option<String>,
    pub(crate) calls: usize,
    pub(crate) operations: usize,
    pub(crate) auto_compact: bool,
    pub(crate) settings: super::compaction::CompactionSettings,
    /// 只有末段写入暂存原始助手与回执，提交前不修改活动会话或会话文件
    pub(crate) pending: Option<std::sync::Arc<super::SessionTree>>,
}

impl FreehandTurnCollector {
    /// 【上下文自管理】【初始化回合收集器】为单次工具批次构造空的待提交动作容器。
    ///
    /// 参数:
    /// - `assistant_entry_id`: 本轮助手消息在会话树中的节点 ID
    /// - `total_tool_calls`: 本轮助手发出的全部工具调用数量
    ///
    /// 返回:
    /// - 新建的 [`FreehandTurnCollector`]
    pub fn new(assistant_entry_id: String, total_tool_calls: usize) -> Self {
        Self {
            assistant_entry_id,
            total_tool_calls,
            actions: Vec::new(),
            action_indices: Vec::new(),
            snapshot: None,
            failed: None,
            calls: 0,
            operations: 0,
            auto_compact: false,
            settings: Default::default(),
            pending: None,
        }
    }

    /// 收集当前批次内此前已排队的全部 `drop` 节点 ID，供同批次后续 `drop` 串联校验交替约束。
    ///
    /// 返回:
    /// - 已排队待移除的节点 ID 集合
    pub fn pending_dropped_ids(&self) -> std::collections::HashSet<String> {
        let mut set = std::collections::HashSet::new();
        for action in &self.actions {
            if let PendingFreehandAction::Drop { group_ids, .. } = action {
                for id in group_ids {
                    set.insert(id.clone());
                }
            }
        }
        set
    }
}
