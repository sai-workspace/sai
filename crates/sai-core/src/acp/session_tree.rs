//! 【会话分支树】【协议快照】定义内置内核向 TUI `/tree` 离屏交互视图导出的会话树节点、
//! 树快照以及原地切换分支后用于重建前端对话时间线的回放载荷。

use super::{ConfigOption, SessionUpdate};

/// 会话分支树中单个可见节点的语义分类。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum SessionTreeNodeKind {
    /// 虚拟空根（会话起点，允许从此开启全新对话分支）
    Root,
    /// 用户消息节点
    User,
    /// 助手回复或工具调用节点
    Assistant,
    /// 回合结束时写入的统计记录，可作为新一轮对话的父节点
    TurnMetrics,
    /// 工具执行结果节点
    ToolResult,
    /// 上下文压缩检查点（L2 全量/增量或 L4 Snip）
    Compaction,
    /// 微压缩叠加层节点
    MicroCompact,
    /// 长程目标（Goal）状态快照节点
    Goal,
    /// 激活模型切换节点
    ModelChange,
    /// 思考等级切换节点
    ThinkingChange,
}

impl SessionTreeNodeKind {
    /// 返回面向 TUI 树列表展示的简短中文类别标签。
    pub const fn badge(self) -> &'static str {
        match self {
            Self::Root => "起点",
            Self::User => "用户",
            Self::Assistant => "助手",
            Self::TurnMetrics => "统计",
            Self::ToolResult => "工具",
            Self::Compaction => "压缩",
            Self::MicroCompact => "微压",
            Self::Goal => "目标",
            Self::ModelChange => "模型",
            Self::ThinkingChange => "思考",
        }
    }

    /// 是否属于默认「对话主干」过滤视图中可见的高信噪比节点（隐藏高频工具结果与微压缩）。
    pub const fn is_dialogue_node(self) -> bool {
        !matches!(self, Self::ToolResult | Self::MicroCompact)
    }
}

/// 会话分支树中的单个可导航节点快照。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SessionTreeNode {
    /// 节点唯一 ID（虚拟根节点固定为 `"root"`）
    pub id: String,
    /// 节点短 ID 前缀（虚拟根节点为 `"root"`，其余为前 8 字符）
    pub short_id: String,
    /// 在可见树中穿透内部元数据后的逻辑父节点 ID（`None` 仅用于 `"root"`）
    pub parent_id: Option<String>,
    /// 节点在可见树中的深度（`"root"` 为 0）
    pub depth: usize,
    /// 节点语义类别
    pub kind: SessionTreeNodeKind,
    /// 该消息是否为发起工具调用的助手中间节点（含同时输出正文与工具调用的情况）
    pub has_tool_calls: bool,
    /// 节点创建时间（RFC3339 原文或简短展示文本）
    pub timestamp: String,
    /// 列表单行摘要文案
    pub summary: String,
    /// 右侧详情面板使用的完整 Markdown 预览内容
    pub detail_markdown: String,
    /// 用户消息节点对应的原始可编辑正文，其他节点为空。
    pub user_text: Option<String>,
    /// 是否为当前激活叶节点
    pub is_active_leaf: bool,
    /// 是否位于从根到当前激活叶节点的路径上
    pub on_active_path: bool,
    /// 在全量可见树中的直接子节点数（大于 1 表示存在分支分叉点）
    pub child_count: usize,
}

impl SessionTreeNode {
    /// 【会话树】【节点标签】根据当前节点及其完整子节点数返回列表、预览与搜索共用的标签。
    pub const fn badge(&self) -> &'static str {
        match self.kind {
            SessionTreeNodeKind::TurnMetrics if self.child_count == 0 => "终点",
            kind => kind.badge(),
        }
    }
}

/// 当前内置会话的完整树状分支只读快照（供 `/tree` 交互视图渲染与跳转）。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SessionTreeSnapshot {
    /// 当前会话 ID
    pub session_id: String,
    /// 会话展示标题（可为空）
    pub session_title: String,
    /// 会话工作目录
    pub cwd: String,
    /// 当前激活叶节点 ID（已穿透内部节点；处于空根时为 `None`）
    pub active_leaf_id: Option<String>,
    /// 原始持久化的树节点总数
    pub total_entries: usize,
    /// 树中独立分支末端（叶节点）数量
    pub branch_count: usize,
    /// 按先序深度优先排列的全部可见节点（首项恒为 `"root"`）
    pub nodes: Vec<SessionTreeNode>,
}

/// 内置内核原地完成分支切换后的前端同步载荷（驱动 TUI 清空旧时间线并回放目标分支）。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SessionTreeNavigated {
    /// 目标会话 ID
    pub session_id: String,
    /// 切换后的最新叶节点 ID（回到空根时为 `None`）
    pub target_leaf_id: Option<String>,
    /// 新分支从根到目标叶节点的完整回放事件序列
    pub updates: Vec<SessionUpdate>,
    /// 新分支预估已占用的上下文 Token 数
    pub used_tokens: u64,
    /// 当前生效模型的上下文窗口上限
    pub context_window: u64,
    /// 切换后生效的执行模式标识
    pub current_mode: String,
    /// 切换后生效的模型展示名
    pub model_name: Option<String>,
    /// 切换后同步的完整配置选项列表（模型/思考等级/模式）
    pub config_options: Vec<ConfigOption>,
}
