//! 【远程网关】【可续传 WebSocket 帧协议】定义服务端出站控制帧/业务事件帧与客户端上行命令帧。

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::dto::{PlanItemDto, SessionActivityState, TimelineItemDto, ToolDiffDto};

/// 【远程网关】【本机图文】容纳终端允许的 20 MiB 原图、Base64 编码开销及消息正文
pub(crate) const LOCAL_PROMPT_BYTES: usize = 32 * 1024 * 1024;

/// 权限选项序列化投影。
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionOptionDto {
    pub option_id: String,
    pub name: String,
    pub kind: String,
}

/// Jev 自动审计降级说明投影。
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AuditEscalationDto {
    pub kind: String,
    pub badge: String,
    pub summary: String,
}

/// 待审批权限请求投影（附带稳定字符串 `request_id` 供手机二次核对）。
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionRequestDto {
    pub request_id: String,
    pub rpc_id: Value,
    pub session_id: String,
    pub tool_call_id: String,
    pub title: String,
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_input: Option<Value>,
    pub options: Vec<PermissionOptionDto>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audit_escalation: Option<AuditEscalationDto>,
}

/// Elicitation 选项投影。
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ElicitationOptionDto {
    pub value: String,
    pub label: String,
    pub description: String,
}

/// Elicitation 字段类型投影。
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ElicitationFieldKindDto {
    SingleSelect {
        options: Vec<ElicitationOptionDto>,
    },
    MultiSelect {
        options: Vec<ElicitationOptionDto>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        min_items: Option<usize>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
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

/// 单个 Elicitation 字段投影。
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ElicitationFieldDto {
    pub key: String,
    pub title: String,
    pub description: String,
    pub required: bool,
    pub kind: ElicitationFieldKindDto,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub other_key: Option<String>,
    pub other_title: String,
}

/// 待回答的 `ask_user` / Elicitation 请求投影。
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ElicitationRequestDto {
    pub request_id: String,
    pub rpc_id: Value,
    pub session_id: String,
    pub elicitation_id: String,
    pub mode: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    pub fields: Vec<ElicitationFieldDto>,
}

/// 配置选项（模型 / 思考档位 / 权限模式等）投影。
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigChoiceDto {
    pub value: String,
    pub name: String,
    pub description: String,
}

/// 单项可切换配置投影。
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigOptionDto {
    pub id: String,
    pub name: String,
    pub category: String,
    pub current_value: String,
    pub options: Vec<ConfigChoiceDto>,
}

/// 回合 Token 用量投影。
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnUsageDto {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cached_read_tokens: u64,
    pub thought_tokens: u64,
    pub total_tokens: u64,
}

/// 回合耗时、首字延迟与生成速度投影。
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnMetricsDto {
    pub finished_at_ms: i64,
    pub elapsed_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttft_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens_per_second: Option<f64>,
    pub output_tokens: u64,
    pub context_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_hit_percent: Option<u64>,
    pub model_label: String,
    pub stop_reason: String,
}

/// 会话完整历史与实时挂起状态快照（冷同步 `GET /api/v1/sessions/:id/history` 或首次 WS 连接下发）。
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionSnapshotDto {
    pub session_id: String,
    pub title: String,
    pub cwd: String,
    pub backend: String,
    pub state: SessionActivityState,
    pub timeline: Vec<TimelineItemDto>,
    pub pending_permissions: Vec<PermissionRequestDto>,
    pub pending_elicitations: Vec<ElicitationRequestDto>,
    pub config_options: Vec<ConfigOptionDto>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_model: Option<String>,
    pub context_used: u64,
    pub context_window: u64,
}

/// 可续传流控制帧：`stream_attached`（不计入 `seq`）。
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StreamAttachedFrame {
    #[serde(rename = "type")]
    pub frame_type: String,
    pub v: u32,
    pub stream: String,
    pub epoch: String,
    pub resumed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// 服务端已按序执行的最大客户端命令号
    pub cack: u64,
    /// 本次连接将收到的下一帧序号
    pub next: u64,
    /// 附着瞬间服务端最新帧序号（补发至该序号即追平）
    pub last: u64,
}

/// 客户端命令幂等确认帧：`command_ack`（不计入 `seq`）。
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CommandAckFrame {
    #[serde(rename = "type")]
    pub frame_type: String,
    pub cseq: u64,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// 服务端下发的业务事件帧（由可续传流外层附加 `seq`）。
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerSessionEvent {
    /// 初始完整快照
    Snapshot { snapshot: SessionSnapshotDto },
    /// 用户消息增量或新用户消息
    UserMessage {
        text: String,
        image_labels: Vec<String>,
    },
    /// 助手正文增量片段
    AgentMessageChunk { text: String },
    /// 模型思考增量片段
    AgentThoughtChunk { text: String },
    /// 工具调用开始或完整状态
    ToolCall {
        call_id: String,
        name: String,
        title: String,
        kind: String,
        status: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        raw_input: Option<Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        diffs: Vec<ToolDiffDto>,
    },
    /// 工具调用状态更新
    ToolCallUpdate {
        call_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        kind: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        status: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        raw_input: Option<Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        diffs: Vec<ToolDiffDto>,
    },
    /// 工具流式终端输出增量
    ToolCallOutputDelta { call_id: String, chunk: String },
    /// 模型准备工具参数的流式增量
    ToolCallArgumentDelta { call_id: String, chunk: String },
    /// 待办计划更新
    Plan { items: Vec<PlanItemDto> },
    /// 会话标题变更
    SessionTitle { title: String },
    /// 当前分支完成上下文压缩
    ContextCompacted,
    /// 上下文窗口用量更新
    Usage { used: u64, size: u64 },
    /// 已完成回合的持久化展示统计
    TurnMetrics { metrics: TurnMetricsDto },
    /// 配置项集合更新
    ConfigOptions { options: Vec<ConfigOptionDto> },
    /// 当前执行模式变更
    CurrentMode { mode: String },
    /// 挂起待审批权限请求
    PermissionRequested { request: PermissionRequestDto },
    /// 挂起权限请求已被处理（手机端或桌面端任一侧处理均广播）
    PermissionResolved { request_id: String },
    /// 挂起待回答 `ask_user` 请求
    ElicitationRequested { request: ElicitationRequestDto },
    /// 挂起 `ask_user` 已被处理
    ElicitationResolved { request_id: String },
    /// 本轮生成完成
    PromptFinished {
        prompt_id: u64,
        stop_reason: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        usage: Option<TurnUsageDto>,
    },
    /// 提示词被后端拒绝
    PromptRejected { prompt_id: u64, message: String },
    /// 后端错误提示
    Error { message: String },
    /// 心跳回应
    Pong { server_time: i64 },
}

/// 客户端上传的 Base64 图片附件载荷。
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClientImagePayload {
    pub mime_type: String,
    pub base64_data: String,
}

/// 客户端通过 WebSocket 发送的上行指令载荷。
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientSessionCommand {
    /// 发送新提示词（可选附带图片，支持正常排队或运行中 Steer 插话）
    Prompt {
        text: String,
        #[serde(default)]
        images: Vec<ClientImagePayload>,
        /// 为 `true` 时表示运行中即时插话（Steer）
        #[serde(default)]
        steer: bool,
    },
    /// 中断当前正在执行的回合
    Cancel,
    /// 响应挂起的权限审批（必须核对 `request_id`）
    AnswerPermission {
        request_id: String,
        #[serde(default)]
        option_id: Option<String>,
    },
    /// 响应挂起的 `ask_user` / Elicitation 表单
    AnswerElicitation {
        request_id: String,
        action: String,
        #[serde(default)]
        content: Option<Value>,
    },
    /// 切换会话配置项（如模型或思考档位）
    SetConfigOption { config_id: String, value: String },
    /// 切换执行模式（`default` / `accept-edits` / `yolo` / `plan`）
    SetMode { mode_id: String },
    /// 携带已消费最大帧号 `ack` 的心跳包，用于裁剪服务端环形缓冲
    Ping {
        #[serde(default)]
        ack: Option<u64>,
    },
    /// 单独发送帧确认（收到大量帧后提前释放服务端缓冲）
    Ack { ack: u64 },
}

/// 客户端上行 WS 消息外层封套（可选携带单调递增命令号 `cseq`）。
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ClientWireEnvelope {
    /// 客户端幂等命令序号（`Ping` / `Ack` 可省略）
    #[serde(default)]
    pub cseq: Option<u64>,
    /// 具体指令载荷
    #[serde(flatten)]
    pub command: ClientSessionCommand,
}
