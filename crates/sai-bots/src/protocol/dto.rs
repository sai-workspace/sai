//! 【远程网关】【业务 REST DTO】定义健康探针、网关总览状态、工作区、后端清单、
//! 会话摘要、历史时间线、文件改动 Diff、只读文件预览与免 FCM 推送轮询结构。

use sai_core::acp::TurnMetrics;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::auth::{PairedDeviceView, PendingPairView};

/// 公开健康探针响应（`GET /health`，不泄露任何业务或凭证信息）。
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HealthResponse {
    /// 服务状态，正常为 `"ok"`
    pub status: String,
    /// 当前网关运行实例随机标识（用于验证公网隧道确实路由至本机实例）
    pub gateway_id: String,
    /// 协议版本号
    pub protocol_version: u32,
}

/// `cloudflared` 隧道运行模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TunnelMode {
    /// 仅本地/局域网模式，不启动公网隧道
    #[default]
    LocalOnly,
    /// 免账号临时公网隧道（`trycloudflare.com`）
    QuickTunnel,
    /// 固定命名隧道（使用 Cloudflare Tunnel Token）
    NamedTunnel,
}

/// 隧道与远程网关综合状态快照（供桌面端 Winc / `sai serve` 展示）。
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GatewayStatusSnapshot {
    /// 网关是否正在监听
    pub enabled: bool,
    /// 当前绑定的网关端口
    pub gateway_port: Option<u16>,
    /// 本机控制端口（仅回环）
    pub control_port: Option<u16>,
    /// 局域网重定位端口（`gateway_port + 1`）
    pub lan_locate_port: Option<u16>,
    /// 当前本机局域网可访问地址列表（如 `http://192.168.1.5:port`）
    pub lan_urls: Vec<String>,
    /// 当前隧道模式
    pub tunnel_mode: TunnelMode,
    /// 隧道运行阶段（`stopped` / `starting` / `ready` / `error`）
    pub tunnel_state: String,
    /// 已分配的公网 HTTPS Origin（Quick Tunnel 或固定域名）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_url: Option<String>,
    /// 公网隧道是否已通过 `/health` 可达性校验
    pub public_url_verified: bool,
    /// 最近一次隧道错误摘要（若有）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tunnel_error: Option<String>,
    /// 当前已激活的待审批配对列表
    pub pending: Vec<PendingPairView>,
    /// 已配对且未过期的设备列表
    pub devices: Vec<PairedDeviceView>,
    /// 当前是否有活跃的一次性配对码及过期时间戳
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_pair_expires_at: Option<i64>,
    /// 当前活跃配对链接（便于桌面端重新渲染二维码）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_pair_url: Option<String>,
    /// 当前活跃的在线会话数
    pub active_sessions: usize,
    /// 当前待人工决策项总数（权限审批 + `ask_user`）
    pub pending_decisions: usize,
}

/// 单个已登记工作区摘要。
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceItem {
    /// 规范化绝对路径
    pub path: String,
    /// 展示名称（目录尾名）
    pub name: String,
    /// 折叠主目录后的紧凑路径
    pub display_path: String,
    /// 当前 Git 分支名（非 Git 仓库为空）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_branch: Option<String>,
}

/// 工作区子目录浏览条目。
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DirectoryEntryDto {
    /// 条目名
    pub name: String,
    /// 绝对路径
    pub path: String,
    /// 是否为目录
    pub is_dir: bool,
}

/// 工作区列表与目录浏览响应。
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspacesResponse {
    /// 已登记工作区列表
    pub workspaces: Vec<WorkspaceItem>,
    /// 若传入 `?browse=<dir>`，返回该目录下的子目录条目
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub entries: Vec<DirectoryEntryDto>,
}

/// 可用 Agent 后端能力描述。
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BackendInfoDto {
    /// 后端规范标识（`builtin` / `agy` / `codex` / `claude` / `gemini` / `opencode` 等）
    pub id: String,
    /// 展示短徽标
    pub badge: String,
    /// 是否为进程内内置内核
    pub is_builtin: bool,
    /// 本机可执行文件是否已就绪
    pub available: bool,
    /// 是否为当前默认后端
    pub is_default: bool,
}

/// 会话运行状态分类（供手机首页分为「待决定 / 运行中 / 最近」三组）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionActivityState {
    /// 存在待审批权限或待回答 `ask_user` 表单
    WaitingDecision,
    /// Agent 正在生成或执行工具调用
    Running,
    /// 会话空闲或来自历史磁盘记录
    Idle,
    /// 最近回合异常中止
    Error,
}

/// 面向手机首页展示的会话摘要条目。
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionOverviewDto {
    /// 会话 ID
    pub session_id: String,
    /// 会话标题
    pub title: String,
    /// 所属工作区路径
    pub cwd: String,
    /// 所属后端规范标识
    pub backend: String,
    /// 后端展示徽标
    pub backend_badge: String,
    /// 最近更新时间（RFC3339 或文本时间戳）
    pub updated_at: String,
    /// 当前活跃状态分类
    pub state: SessionActivityState,
    /// 是否正挂载在当前运行中的实时进程内（支持同屏实时流）
    pub live: bool,
    /// 是否来自桌面端（Winc）实时标签页桥接
    pub desktop_attached: bool,
    /// 若该会话镜像自外部宿主，标注宿主来源类别（如 `"winc"` / `"sai-tui"` / `"desktop"`）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_kind: Option<String>,
    /// 待人工处理的权限审批与 `ask_user` 总数
    pub pending_decisions: usize,
    /// 当前模型名称（若已知）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_model: Option<String>,
    /// 当前执行模式（`default` / `accept-edits` / `yolo` / `plan` 等）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_mode: Option<String>,
    /// 若该会话由父会话或常驻 Bot 派生，记录其归属父会话 ID
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_session_id: Option<String>,
}

/// 新建会话请求体（`POST /api/v1/sessions`）。
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateSessionRequest {
    /// 目标工作区路径（留空时回退服务端默认工作区）
    #[serde(default)]
    pub cwd: Option<String>,
    /// 目标后端标识（留空默认 `builtin`）
    #[serde(default)]
    pub backend: Option<String>,
    /// 可选初始提示词（若非空则建完会话后立即投递）
    #[serde(default)]
    pub initial_prompt: Option<String>,
    /// 可选模型标识覆盖
    #[serde(default)]
    pub model: Option<String>,
}

/// 时间线条目投影（用于冷同步历史与移动端渲染）。
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TimelineItemDto {
    /// 用户消息
    User {
        id: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sent_at_ms: Option<i64>,
        text: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        image_labels: Vec<String>,
    },
    /// 模型思考块
    Thought {
        id: u64,
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        elapsed_ms: Option<u64>,
    },
    /// 工具调用卡片
    Tool {
        id: u64,
        call_id: String,
        name: String,
        title: String,
        tool_kind: String,
        status: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        raw_input: Option<Value>,
        output: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        diffs: Vec<ToolDiffDto>,
    },
    /// 助手 Markdown 正文
    Assistant {
        id: u64,
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        done_line: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        metrics: Option<TurnMetrics>,
    },
    /// 待办计划步骤列表
    Plan { id: u64, items: Vec<PlanItemDto> },
    /// 系统提示或报错条目
    Notice {
        id: u64,
        text: String,
        is_error: bool,
        /// 【上下文压缩】【快照兼容】沿用提示类型，旧版客户端可忽略空正文和扩展标记。
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        context_compacted: bool,
    },
}

/// 待办计划单项。
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanItemDto {
    pub content: String,
    pub status: String,
}

/// 文件改动 Diff 载荷。
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolDiffDto {
    pub path: String,
    pub old_text: String,
    pub new_text: String,
}

/// 单个文件的改动汇总（含统计行数与统一 Diff 文本）。
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionFileChangeDto {
    pub path: String,
    pub added_lines: usize,
    pub removed_lines: usize,
    pub unified_diff: String,
}

/// 会话改动清单响应（`GET /api/v1/sessions/:id/changes`）。
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionChangesResponse {
    pub session_id: String,
    pub changes: Vec<SessionFileChangeDto>,
}

/// 工作区边界内只读文件预览响应（`GET /api/v1/files/read`）。
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FileReadResponse {
    pub path: String,
    pub content: String,
    pub truncated: bool,
    pub total_bytes: u64,
}

/// 移动端向服务端注册免 FCM 桌面长轮询推送的请求体（`PUT /api/v1/mobile-push`）。
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RegisterPushRequest {
    /// 推送通道类型，当前固定支持 `"desktop_pull"`
    #[serde(default = "default_push_provider")]
    pub provider: String,
    /// 客户端自定义设备显示名
    #[serde(default)]
    pub device_name: Option<String>,
}

fn default_push_provider() -> String {
    "desktop_pull".to_owned()
}

/// 免 FCM 长轮询拉取请求体（`POST /api/v1/mobile-push/pull`）。
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PullPushRequest {
    /// 客户端已确认消费的最大推送序号（服务端据此裁剪队列）
    #[serde(default)]
    pub ack: u64,
    /// 期望最长挂起等待秒数（服务端限制在 1..=25 秒）
    #[serde(default)]
    pub wait_secs: Option<u64>,
}

/// 单条移动端通知事件（映射 Android 三大通知渠道：`decisions` / `completed` / `errors`）。
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PushNotificationItem {
    /// 单调递增通知序号（用于 `ack` 去重）
    pub seq: u64,
    /// 通知渠道标识（`decisions` / `completed` / `errors`）
    pub channel: String,
    /// 通知标题
    pub title: String,
    /// 通知正文摘要
    pub body: String,
    /// 关联会话 ID
    pub session_id: String,
    /// 若为待决策通知，附带精确请求 ID（用于打开 App 后二次核对防误点）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    /// 深链跳转 URI（如 `sai://session/<id>`）
    pub deep_link: String,
    /// 产生时间戳（Unix 毫秒）
    pub created_at: i64,
}

/// 长轮询推送响应体。
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PullPushResponse {
    /// 本批待投递的通知列表（无新事件超时返回空数组）
    pub items: Vec<PushNotificationItem>,
    /// 当前队列最新序号
    pub latest_seq: u64,
    /// 若公网地址变更，附带经设备 MAC 签名的最新公网地址通告
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_origin_update: Option<HostOriginAnnouncement>,
}

/// Quick Tunnel 域名重启后通过推送队列广播的新地址通告。
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HostOriginAnnouncement {
    /// 最新已验证公网 HTTPS Origin
    pub url: String,
    /// HMAC-SHA256 签名（防伪造）
    pub mac: String,
}

/// 桌面控制面启停隧道请求体。
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TunnelStartRequest {
    /// 目标隧道模式（`quick_tunnel` 或 `named_tunnel`）
    pub mode: TunnelMode,
    /// 固定命名隧道使用的 Cloudflare Tunnel Token（仅 `named_tunnel` 模式）
    #[serde(default)]
    pub token: Option<String>,
    /// 固定命名隧道绑定的公网 HTTPS Origin（仅 `named_tunnel` 模式）
    #[serde(default)]
    pub public_url: Option<String>,
}

/// 面向 GUI/TUI 客户端同步的单个常驻 Bot 托管 Worker 完整详情 DTO（含实时时间线与挂起审批）。
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkerDetailDto {
    #[serde(default)]
    pub config_options: Vec<crate::protocol::stream::ConfigOptionDto>,
    pub summary: sai_core::worker::WorkerSummary,
    pub busy: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_permission: Option<crate::protocol::stream::PermissionRequestDto>,
    #[serde(default)]
    pub timeline: Vec<TimelineItemDto>,
}

/// 指定常驻 Bot 下属全部托管 Worker 详情快照响应（`GET /api/v1/bots/{id}/workers/snapshots`）。
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BotWorkerSnapshotsResponse {
    pub bot_id: String,
    pub session_id: String,
    /// 单调递增快照版本号（客户端通过 `?since_version=` 实现无变化零序列化返回）
    pub version: u64,
    /// 为 `true` 时表示自 `since_version` 以来无任何状态或对话变更，`workers` 为空数组
    pub unchanged: bool,
    #[serde(default)]
    pub workers: Vec<WorkerDetailDto>,
}
