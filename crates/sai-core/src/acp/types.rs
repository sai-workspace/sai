//! ACP v1 协议数据结构（兼容 `agy acp` 与标准 Agent Client Protocol v1）。
#![allow(dead_code)]

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionSummary {
    pub session_id: String,
    pub cwd: String,
    pub title: String,
    pub updated_at: String,
    /// 会话所属后端短标识（`builtin` / `agy` / `codex` / `claude` 等，空串表示沿用当前活跃后端）。
    pub backend: String,
    /// 若该会话由父会话或常驻 Bot 派生，记录其归属父会话 ID（如 `bot_<id>` 或父会话 ID）。
    pub parent_session_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlashCommandInfo {
    pub name: String,
    pub description: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConfigChoice {
    pub value: String,
    pub name: String,
    pub description: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConfigOption {
    pub id: String,
    pub name: String,
    pub category: String,
    pub current_value: String,
    pub options: Vec<ConfigChoice>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModeInfo {
    pub id: String,
    pub name: String,
    pub description: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PermissionOption {
    pub option_id: String,
    pub name: String,
    pub kind: String,
}

/// Jev 自动权限审计未能直接放行/拦截而降级至人工确认的归因类别。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AuditEscalationKind {
    /// 审计请求超过硬超时上限
    Timeout,
    /// 审计明确弃权或未达概率/置信度双阈值
    Abstain,
    /// 审计网络请求失败或返回格式无效
    Error,
}

impl AuditEscalationKind {
    /// 返回用于 TUI 权限抽屉顶栏的紧凑状态标签。
    pub const fn drawer_badge(self) -> &'static str {
        match self {
            Self::Timeout => "Jev审计超时",
            Self::Abstain => "Jev审计降级",
            Self::Error => "Jev审计异常",
        }
    }

    /// 返回用于微信权限转发卡片首行的前缀标签。
    pub const fn wechat_prefix(self) -> &'static str {
        match self {
            Self::Timeout => "[Jev审计超时 · 权限确认]",
            Self::Abstain => "[Jev审计降级 · 权限确认]",
            Self::Error => "[Jev审计异常 · 权限确认]",
        }
    }
}

/// 附着在 `PermissionRequest` 上的 Jev 审计降级说明（用于 TUI 抽屉与微信转发卡片展示）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditEscalation {
    pub kind: AuditEscalationKind,
    pub summary: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PermissionRequest {
    pub rpc_id: Value,
    pub session_id: String,
    pub tool_call_id: String,
    pub title: String,
    pub kind: String,
    pub raw_input: Option<Value>,
    pub options: Vec<PermissionOption>,
    /// 可选 Jev 审计超时或降级归因说明（由内置内核在 fail-closed 回退人工审批时填充）
    pub audit_escalation: Option<AuditEscalation>,
}

/// Elicitation 表单单选/多选候选项。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ElicitationOption {
    pub value: String,
    pub label: String,
    pub description: String,
}

/// Elicitation 表单字段类型。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ElicitationFieldKind {
    SingleSelect(Vec<ElicitationOption>),
    MultiSelect {
        options: Vec<ElicitationOption>,
        min_items: Option<usize>,
        max_items: Option<usize>,
    },
    Text {
        default: String,
    },
    Boolean {
        default: bool,
    },
    Number {
        integer: bool,
        default: String,
    },
}

/// 解析后的单个 Elicitation 提问/表单字段。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ElicitationField {
    pub key: String,
    pub title: String,
    pub description: String,
    pub required: bool,
    pub kind: ElicitationFieldKind,
    /// `agy` 为带选项问题伴随生成的自由补充字段名（如 `q0_other`）。
    pub other_key: Option<String>,
    pub other_title: String,
}

/// 服务端发起的 `elicitation/create` 提问/表单交互请求。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ElicitationRequest {
    pub rpc_id: Value,
    pub session_id: String,
    pub elicitation_id: String,
    pub mode: String,
    pub message: String,
    pub url: Option<String>,
    pub fields: Vec<ElicitationField>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TurnUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cached_read_tokens: u64,
    pub thought_tokens: u64,
    pub total_tokens: u64,
}

impl TurnUsage {
    /// 将另一份用量累加到当前用量快照。
    ///
    /// 参数:
    /// - `other`: 待累加的用量快照
    pub fn accumulate(&mut self, other: &Self) {
        self.input_tokens = self.input_tokens.saturating_add(other.input_tokens);
        self.output_tokens = self.output_tokens.saturating_add(other.output_tokens);
        self.cached_read_tokens = self
            .cached_read_tokens
            .saturating_add(other.cached_read_tokens);
        self.thought_tokens = self.thought_tokens.saturating_add(other.thought_tokens);
        self.total_tokens = self.total_tokens.saturating_add(other.total_tokens);
    }

    /// 返回从当前用量中扣除已计入部分后的剩余用量，逐字段饱和相减。
    ///
    /// 参数:
    /// - `applied`: 已经累加过的用量部分
    ///
    /// 返回:
    /// - 仍需补记的剩余用量
    pub fn saturating_sub(&self, applied: &Self) -> Self {
        Self {
            input_tokens: self.input_tokens.saturating_sub(applied.input_tokens),
            output_tokens: self.output_tokens.saturating_sub(applied.output_tokens),
            cached_read_tokens: self
                .cached_read_tokens
                .saturating_sub(applied.cached_read_tokens),
            thought_tokens: self.thought_tokens.saturating_sub(applied.thought_tokens),
            total_tokens: self.total_tokens.saturating_sub(applied.total_tokens),
        }
    }
}

/// 已完成模型回合的展示统计，随会话树持久化并在历史回放时恢复。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnMetrics {
    /// 回合结束时的 Unix 毫秒时间戳
    pub finished_at_ms: i64,
    /// 从回合开始到结束的墙钟时长
    pub elapsed_ms: u64,
    /// 从回合开始到首个模型输出的时长
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttft_ms: Option<u64>,
    /// 本回合结束时最近一次有效的 Token 生成速度
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens_per_second: Option<f64>,
    /// 用于计算速度的模型输出 Token 数
    #[serde(default)]
    pub output_tokens: u64,
    /// 回合结束时的上下文占用 Token 数
    #[serde(default)]
    pub context_tokens: u64,
    /// 输入缓存命中比例（百分数）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_hit_percent: Option<u64>,
    /// 产生该回合的模型展示名
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub model_label: String,
    /// 回合结束原因
    #[serde(default)]
    pub stop_reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlanItem {
    pub content: String,
    pub status: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolDiff {
    pub path: String,
    pub old_text: String,
    pub new_text: String,
}

/// 工具调用产出的图片附件（支持本地文件路径与 ACP 内联 Base64 图像块）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolImage {
    pub path: Option<String>,
    pub mime_type: Option<String>,
    pub base64_data: Option<String>,
}

/// 单个线程/会话的持久化目标单次最大目标正文字符数（超长由 TUI 自动物化落盘引用）。
pub const MAX_THREAD_GOAL_OBJECTIVE_CHARS: usize = 32_768;

/// 会话级长程目标（Goal）的 7 态持久化状态机（兼容 `openai/codex` 6 态并扩展 `Sleeping` 异步休眠唤醒态）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThreadGoalStatus {
    /// 活跃推进中：回合空闲时自动续跑
    Active,
    /// 休眠待唤醒：等待预定时刻或外部事件，到期后自动恢复推进
    Sleeping,
    /// 已暂停：保留目标与统计，等待用户 `/goal resume`
    Paused,
    /// 阻塞/停滞：同一阻塞连续 3 轮或命中执行故障/空回复/异常熔断
    Blocked,
    /// 配额/限流受限：等待配额恢复后由用户恢复
    UsageLimited,
    /// 预算耗尽终态：已达到用户设定的 Token 预算上限
    BudgetLimited,
    /// 已达成终态：通过逐项权威证据审计确认目标完成
    Complete,
}

impl ThreadGoalStatus {
    /// 返回协议规范小写状态标识。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Sleeping => "sleeping",
            Self::Paused => "paused",
            Self::Blocked => "blocked",
            Self::UsageLimited => "usage_limited",
            Self::BudgetLimited => "budget_limited",
            Self::Complete => "complete",
        }
    }

    /// 返回面向 TUI 展示的简洁状态文本（与 Codex `goal_status_label` 保持一致）。
    pub const fn display_label(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Sleeping => "sleeping",
            Self::Paused => "paused",
            Self::Blocked => "stalled",
            Self::UsageLimited => "usage limited",
            Self::BudgetLimited => "limited by budget",
            Self::Complete => "complete",
        }
    }

    /// 解析大小写不敏感的目标状态字符串。
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "active" => Some(Self::Active),
            "sleeping" | "sleep" => Some(Self::Sleeping),
            "paused" | "pause" => Some(Self::Paused),
            "blocked" | "stalled" => Some(Self::Blocked),
            "usage_limited" | "usage-limited" => Some(Self::UsageLimited),
            "budget_limited" | "budget-limited" => Some(Self::BudgetLimited),
            "complete" | "completed" | "done" => Some(Self::Complete),
            _ => None,
        }
    }

    /// 当前目标是否处于活跃自动续跑态。
    pub const fn is_active(self) -> bool {
        matches!(self, Self::Active)
    }

    /// 当前目标是否已进入不可再自动推进的终态（预算耗尽或已完成）。
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::BudgetLimited | Self::Complete)
    }
}

/// 【目标管理】【续行记录】只统计实际开始的自动回合，手动恢复重置本段计数，历史总轮次不回退。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct GoalContinuation {
    pub round: u32,
    pub run_turns: u32,
    pub max_turns: Option<u32>,
}

impl GoalContinuation {
    /// 【目标管理】【检查轮次】返回本段自动执行是否已达到用户设置的上限。
    pub fn at_limit(self) -> bool {
        self.max_turns.is_some_and(|max| self.run_turns >= max)
    }
}

/// 【目标管理】【提交草稿】以打开编辑器时的目标编号校验归属，明确区分替换和保留用量的编辑。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoalDraft {
    pub expected_goal_id: Option<String>,
    pub replace: bool,
    pub objective: String,
    pub token_budget: Option<u64>,
    pub max_turns: Option<u32>,
    pub status: ThreadGoalStatus,
}

/// 单个会话的持久化目标快照（含目标正文、状态、Token 预算/已耗与墙钟秒数）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadGoal {
    pub goal_id: String,
    pub objective: String,
    pub status: ThreadGoalStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_budget: Option<u64>,
    #[serde(default)]
    pub tokens_used: u64,
    #[serde(default)]
    pub time_used_seconds: u64,
    pub created_at: i64,
    pub updated_at: i64,
    /// `Sleeping` 态下的预定唤醒时间（Unix 毫秒时间戳）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wake_at: Option<i64>,
    /// `Sleeping` 态下的休眠等待原因说明
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wake_reason: Option<String>,
    #[serde(default)]
    pub continuation: GoalContinuation,
}

impl ThreadGoal {
    /// 返回当前剩余 Token 预算（未设预算时返回 `None`）。
    pub fn remaining_tokens(&self) -> Option<u64> {
        self.token_budget
            .map(|budget| budget.saturating_sub(self.tokens_used))
    }

    /// 校验目标正文非空且未超出单字段上限。
    pub fn validate_objective(objective: &str) -> Result<(), String> {
        let trimmed = objective.trim();
        if trimmed.is_empty() {
            return Err("目标内容不能为空".into());
        }
        if trimmed.chars().count() > MAX_THREAD_GOAL_OBJECTIVE_CHARS {
            return Err(format!(
                "目标内容超过 {MAX_THREAD_GOAL_OBJECTIVE_CHARS} 字符上限，请精简或引用本地文件"
            ));
        }
        Ok(())
    }
}

/// 前端下发给内置内核的结构化 Goal 控制指令。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum GoalCommandOp {
    /// 校验当前目标后一次提交正文、预算、轮次和初始状态。
    Configure(GoalDraft),
    /// 只操作界面实际展示的目标，status 为空表示清除。
    Control {
        goal_id: String,
        status: Option<ThreadGoalStatus>,
    },
    /// 创建新目标或替换已完成的旧目标
    Set {
        objective: String,
        token_budget: Option<u64>,
    },
    /// 编辑现有目标的正文与可选预算（运行中即时注入 steering 转向）
    Edit {
        objective: String,
        token_budget: Option<u64>,
        status: ThreadGoalStatus,
    },
    /// 变更现有目标状态（暂停 / 恢复 / 标记阻塞等）
    UpdateStatus(ThreadGoalStatus),
    /// 将当前目标置入休眠态并登记唤醒时刻与原因
    Sleep {
        wake_at: Option<i64>,
        wake_reason: Option<String>,
    },
    /// 彻底清除当前会话目标
    Clear,
}

/// 【上下文压缩】【实时预览】按候选编号报告正文与提交结果，不进入历史或跨进程协议。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum CompactionProgress {
    /// 同一请求重试时直接启用新编号，保留原预览直到新正文到达
    Started,
    Text(String),
    /// 自动压缩已提交，携带校验通过的摘要正文，不包含内核追加的原话和归档信息
    Committed(String),
    /// 手动压缩已提交，保留预览直到下一条助手消息送达完整回执
    ManualCommitted,
    /// 请求取消、失败或未提交可供展示的摘要
    Finished,
}

/// 【上下文压缩】【已提交结果】供主动请求详情的本地时间线使用，不含未提交草稿或原始工具结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum CompactionReport {
    Summary(String),
    Micro {
        folded_tools: usize,
        image_entries: usize,
        tokens_saved: u64,
    },
    Snip {
        tokens_before: u64,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum SessionUpdate {
    UserMessageChunk {
        /// 发送时间的 Unix 毫秒数，缺少时间的协议或旧会话为空。
        sent_at_ms: Option<i64>,
        text: String,
        images: Vec<ToolImage>,
    },
    AgentMessageChunk(String),
    AgentThoughtChunk(String),
    ToolCall {
        call_id: String,
        name: String,
        title: String,
        kind: String,
        status: String,
        raw_input: Option<Value>,
        output: Option<String>,
        diffs: Vec<ToolDiff>,
        images: Vec<ToolImage>,
    },
    ToolCallUpdate {
        call_id: String,
        name: Option<String>,
        title: Option<String>,
        kind: Option<String>,
        status: Option<String>,
        raw_input: Option<Value>,
        output: Option<String>,
        diffs: Vec<ToolDiff>,
        images: Vec<ToolImage>,
    },
    /// 工具流式输出增量片段（兼容 Codex `_meta.terminal_output_delta` / `_meta.mcp_output_delta` 与 Claude `_meta.terminal_output`）
    ToolCallOutputDelta {
        call_id: String,
        chunk: String,
    },
    /// 模型开始流式准备工具调用（仅提示前端显示准备态，不创建时间线工具卡片）。
    ToolCallPreparing {
        call_id: String,
        name: String,
    },
    /// 模型流式准备工具参数的增量片段，用于实时 Token 速率采样与准备态更新。
    ToolCallArgumentDelta {
        call_id: String,
        chunk: String,
    },
    Plan(Vec<PlanItem>),
    AvailableCommands(Vec<SlashCommandInfo>),
    ConfigOptions(Vec<ConfigOption>),
    CurrentMode(String),
    SessionTitle(String),
    /// 【输入预测】【临时建议】仅在对应请求完成后通知本地输入框，不加入历史回放
    InputPrediction {
        prompt_id: u64,
        text: String,
    },
    /// 当前分支已提交上下文压缩，实时通知与历史回放共用同一标记。
    ContextCompacted,
    /// 替代空标记的本地结果，回放不重发实时预览。
    CompactionReport(CompactionReport),
    /// 仅内置会话实时发送；id 区分重试与迟到的结束通知。
    CompactionProgress {
        id: u64,
        progress: CompactionProgress,
    },
    Usage {
        used: u64,
        size: u64,
    },
    /// 单次模型请求完成后的即时用量，供前端逐请求刷新累计 Token 与缓存命中统计
    RequestUsage(TurnUsage),
    /// 会话级长程目标（Goal）最新状态快照（`None` 表示已清空）
    GoalUpdated(Option<ThreadGoal>),
    /// 长程目标（Goal）新一轮自动续跑回合开始标记（实时续跑与历史回放均按轮次发出）
    GoalTurnStarted {
        /// 当前目标的 1-based 自动续跑轮次号
        round: u32,
        /// 当前目标正文（前端按可用宽度紧凑截断）
        objective: String,
        /// 本轮开始前该目标累计已消耗 Token 数
        tokens_used: u64,
        /// 可选的 Token 预算上限
        token_budget: Option<u64>,
        /// 本轮开始前该目标累计已推进时长（秒）
        time_used_seconds: u64,
    },
    /// 当前回合结束统计，紧接最后一条助手/工具记录发送。
    TurnMetrics(TurnMetrics),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImagePayload {
    pub mime_type: String,
    pub base64_data: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub enum AcpCommand {
    NewSession {
        cwd: String,
    },
    LoadSession {
        session_id: String,
        cwd: String,
    },
    ListSessions {
        cwd: Option<String>,
    },
    Prompt {
        prompt_id: u64,
        session_id: String,
        text: String,
        images: Vec<ImagePayload>,
    },
    Cancel {
        session_id: String,
    },
    SetConfigOption {
        session_id: String,
        config_id: String,
        value: String,
    },
    SetMode {
        session_id: String,
        mode_id: String,
    },
    /// 内置内核原生 Goal 生命周期操作（新建/编辑/暂停/恢复/清空）
    GoalOp {
        session_id: String,
        op: GoalCommandOp,
    },
    /// 导出当前会话最近一次主模型请求，未指定路径时使用用户专属目录
    ExportRequest {
        session_id: String,
        path: Option<std::path::PathBuf>,
    },
    /// 请求内置内核导出当前会话的系统提示词与工具定义快照（供 TUI `/system-prompt` 离屏阅读器展示）
    InspectSystemPrompt {
        session_id: String,
    },
    /// 请求内置内核导出当前会话的分支树快照（供 TUI `/tree` 交互分支跳转视图展示）
    InspectSessionTree {
        session_id: String,
    },
    /// 请求内置内核原地切换激活分支至指定节点（或 `"root"`）并回传新分支时间线回放
    NavigateSessionTree {
        session_id: String,
        target_id: String,
    },
    /// 请求内置内核从指定历史节点（缺省为当前叶节点）分叉出独立新会话
    ForkSessionFromNode {
        session_id: String,
        target_id: Option<String>,
    },
    /// 发起 `/btw` 旁路追问（复用当前会话上下文前缀、零写入主历史、不阻塞运行中主回合）
    AskBtw {
        btw_id: u64,
        session_id: String,
        question: String,
    },
    /// 取消在途的 `/btw` 旁路追问（仅中止旁路请求，绝不干扰主回合）
    CancelBtw {
        btw_id: u64,
        session_id: String,
    },
    AnswerPermission {
        rpc_id: Value,
        option_id: Option<String>,
    },
    AnswerElicitation {
        rpc_id: Value,
        action: String,
        content: Option<Value>,
    },
    Shutdown,
}

#[derive(Debug, Serialize, Deserialize)]
pub enum AcpEvent {
    Initialized {
        agent_name: String,
        agent_version: String,
    },
    SessionReady {
        session_id: String,
        config_options: Vec<ConfigOption>,
        modes: Vec<ModeInfo>,
        current_mode: Option<String>,
        current_model_name: Option<String>,
        tier: Option<String>,
        is_load: bool,
    },
    SessionsListed(Vec<SessionSummary>),
    Update {
        session_id: String,
        update: SessionUpdate,
    },
    /// 【共享服务】【接管回合】重连或旁观者登记运行中的回合，不能重新提交输入
    TurnJoined {
        session_id: String,
        prompt_id: u64,
    },
    /// 【共享服务】【同步子任务】按父会话隔离短编号和审批请求
    WorkerSnapshots {
        session_id: String,
        workers: Vec<crate::WorkerDetailSnapshot>,
    },
    /// 【子会话】【跨端同步】其他入口已裁决指定会话的原始请求
    PermissionResolved {
        session_id: String,
        rpc_id: Value,
    },
    PermissionRequested(PermissionRequest),
    ElicitationRequested(ElicitationRequest),
    PromptFinished {
        prompt_id: u64,
        stop_reason: String,
        usage: Option<TurnUsage>,
    },
    PromptRejected {
        prompt_id: u64,
        message: String,
    },
    ConfigUpdated(Vec<ConfigOption>),
    /// 内核 `reload_config` 完成后通知前端宿主热重载 `prefs.json`、自定义主题与补全缓存
    HostConfigReloaded,
    /// 请求文件导出结果，成功但路径为空表示当前会话尚无可用请求
    RequestExported {
        session_id: String,
        #[serde(with = "super::export_result")]
        result: std::io::Result<Option<std::path::PathBuf>>,
    },
    /// 内置内核导出当前会话的系统提示词与工具定义完整快照，触发全屏离屏阅读器
    SystemPromptSnapshot(super::SystemPromptSnapshot),
    /// 内置内核导出当前会话的树状分支快照，触发 `/tree` 全屏交互跳转视图
    SessionTreeSnapshot(super::SessionTreeSnapshot),
    /// 内置内核原地切换分支完成，携带新分支完整回放事件供前端重建对话时间线
    SessionTreeNavigated(super::SessionTreeNavigated),
    /// `/btw` 旁路追问流式增量输出（正文或思考，绝不写入主对话时间线）
    BtwDelta {
        btw_id: u64,
        session_id: String,
        text: String,
        is_thought: bool,
    },
    /// `/btw` 旁路追问结束事件（含可选用量、错误信息或主动取消标志）
    BtwFinished {
        btw_id: u64,
        session_id: String,
        usage: Option<TurnUsage>,
        error: Option<String>,
        cancelled: bool,
    },
    Error(String),
    Disconnected(String),
}
