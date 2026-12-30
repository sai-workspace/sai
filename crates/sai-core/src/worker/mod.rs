//! 【Worker 编排】【协议与预设模型】定义 `agy-tui worker` 子命令与 TUI 主进程本地控制通道之间
//! 的 RPC 请求/响应结构、ACP 后端别名解析、环境变量约定与权限策略。

pub mod artifacts;
pub mod backends;
pub mod bot_spawn;
pub mod bridge;
#[cfg(feature = "cli")]
pub mod cli;
pub mod parallel;
pub mod policy;
pub mod roles;
pub mod runtime;
pub mod server;
pub mod worktree;

use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;

pub use crate::acp::backend::{
    ResolvedAcpSpec, binary_exists_in_path, infer_acp_label, parse_command_line, program_exists,
    resolve_acp_spec, resolve_acp_spec_with_config,
};

use self::backends::WorkerCapabilitiesSnapshot;

/// TUI 注入给 ACP 子进程的本地控制服务地址环境变量（格式：`127.0.0.1:<port>`）。
pub const ENV_CTL_ADDR: &str = "AGY_TUI_CTL";
/// TUI 注入给 ACP 子进程的本地控制服务鉴权令牌环境变量。
pub const ENV_CTL_TOKEN: &str = "AGY_TUI_TOKEN";
/// TUI 注入给独立 Worker 进程的精确会话标识（主进程共用会话时可缺省）。
pub const ENV_CALLER_SESSION: &str = "AGY_TUI_SESSION_ID";
/// TUI 注入给 Worker 进程的嵌套派生深度（主会话为 0，每层派生递增）。
pub const ENV_WORKER_DEPTH: &str = "AGY_TUI_WORKER_DEPTH";

/// 默认同时允许存活的 Worker 上限，防止 Agent 异常循环耗尽系统资源。
pub const DEFAULT_MAX_WORKERS: usize = 8;
/// 默认允许的 Worker 嵌套派生最大深度（主会话 0 -> Worker 1 -> 子 Worker 2）。
pub const DEFAULT_MAX_DEPTH: usize = 2;

/// Worker 后台执行期间遇到权限审批请求时的处理策略。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "cli", derive(clap::ValueEnum))]
#[serde(rename_all = "snake_case")]
pub enum WorkerPermissionPolicy {
    /// 交由用户在右侧栏点击 Worker 后手动审批（默认，最安全）
    #[default]
    Ask,
    /// 自动放行只读检索类工具，写入文件或执行命令仍交由人工审批
    Readonly,
    /// 自动选择首个允许项放行（适合受控/只读或沙盒内无人值守任务）
    Auto,
    /// 自动拒绝所有权限审批请求
    Deny,
}

impl WorkerPermissionPolicy {
    /// 返回用于 CLI/UI 展示的简洁策略名称。
    ///
    /// 返回:
    /// - 策略英文标识字符串
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ask => "ask",
            Self::Readonly => "readonly",
            Self::Auto => "auto",
            Self::Deny => "deny",
        }
    }
}

/// `agy-tui worker` CLI 发往运行中 TUI 主进程的控制请求枚举。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum WorkerRpcRequest {
    Spawn {
        cwd: String,
        #[serde(default)]
        acp: Option<String>,
        #[serde(default)]
        model: Option<String>,
        #[serde(default)]
        effort: Option<String>,
        #[serde(default)]
        mode: Option<String>,
        #[serde(default)]
        name: Option<String>,
        #[serde(default)]
        role: Option<String>,
        #[serde(default)]
        group: Option<String>,
        #[serde(default)]
        prompt: Option<String>,
        #[serde(default)]
        permission: Option<WorkerPermissionPolicy>,
        #[serde(default)]
        readonly: bool,
        #[serde(default)]
        scope: Option<String>,
        #[serde(default)]
        timeout_secs: Option<u64>,
        #[serde(default)]
        worktree: bool,
        #[serde(default)]
        oneshot: bool,
        #[serde(default)]
        wait: bool,
        #[serde(default)]
        parent_session_id: Option<String>,
        #[serde(default)]
        depth: usize,
    },
    Send {
        target: String,
        prompt: String,
        #[serde(default)]
        timeout_secs: Option<u64>,
        #[serde(default)]
        wait: bool,
    },
    /// Fan-in 屏障等待：阻塞直到指定 Worker 列表或分组全部完成（或超时）并汇总返回
    Wait {
        #[serde(default)]
        targets: Vec<String>,
        #[serde(default)]
        group: Option<String>,
        #[serde(default)]
        timeout_secs: Option<u64>,
    },
    /// 探测本机可用 ACP 后端、并发配额与已注册角色预设
    Backends,
    /// 将指定隔离 worktree Worker 的代码变更安全合并回源仓库
    Merge {
        target: String,
        #[serde(default)]
        squash: bool,
        #[serde(default)]
        keep: bool,
    },
    List,
    Status {
        target: String,
        #[serde(default)]
        include_last: bool,
    },
    Cancel {
        target: String,
    },
    Close {
        #[serde(default)]
        target: Option<String>,
        #[serde(default)]
        all: bool,
    },
    /// 将已有普通会话纳管为指定父会话的 Worker（保留原上下文、工作目录与后端进程）
    Attach {
        session_id: String,
        #[serde(default)]
        parent_session_id: Option<String>,
        #[serde(default)]
        name: Option<String>,
        #[serde(default)]
        role: Option<String>,
        #[serde(default)]
        group: Option<String>,
        #[serde(default)]
        prompt: Option<String>,
        #[serde(default)]
        permission: Option<WorkerPermissionPolicy>,
        #[serde(default)]
        readonly: bool,
        #[serde(default)]
        scope: Option<String>,
        #[serde(default)]
        timeout_secs: Option<u64>,
        #[serde(default)]
        oneshot: bool,
        #[serde(default)]
        wait: bool,
        #[serde(default)]
        depth: usize,
    },
    /// 将运行中 Worker 脱离编排关系并转为独立普通会话（保留上下文、后端进程与 worktree）
    Detach {
        #[serde(default)]
        target: Option<String>,
    },
    /// 列出宿主当前在线且可纳管为 Worker 的活跃普通会话
    Sessions,
}

/// 宿主在线普通会话的轻量摘要（供 Bot/协调器发现并执行 `attach` 切换为 Worker）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveSessionBrief {
    /// 会话唯一 ID
    pub session_id: String,
    /// 所属后端标识（如 `builtin` / `agy` / `codex` / `claude`）
    pub backend: String,
    /// 工作目录绝对路径
    pub cwd: String,
    /// 会话标题
    pub title: String,
    /// 当前是否正在生成/执行回合
    pub running: bool,
    /// 细粒度活动状态（`running` / `waiting_input` / `waiting_decision` / `error`）
    #[serde(default)]
    pub activity: String,
    /// 当前挂起待审批/待回答决策数量
    #[serde(default)]
    pub pending_decisions: usize,
    /// 当前激活模型名称（若可用）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// 会话来源（`winc` / `sai-tui` / `desktop` / `detached_worker` / `managed` / `bot`）
    pub source: String,
    /// 当前是否已被纳管为某个 Worker
    #[serde(default)]
    pub is_worker: bool,
    /// 若已被纳管，对应的 Worker ID（如 `wa-1`）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker_id: Option<String>,
}

/// 带鉴权令牌的本地 TCP 控制请求外层包。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkerRpcEnvelope {
    pub token: String,
    pub request: WorkerRpcRequest,
}

/// Worker 结构化状态快照（用于 `list` / `spawn` / `status` / `wait` 返回）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkerSummary {
    pub worker_id: String,
    pub name: String,
    pub status: String,
    pub acp: String,
    pub acp_cmd: String,
    pub model: String,
    pub cwd: String,
    pub parent_session_id: String,
    pub session_id: Option<String>,
    pub permission: WorkerPermissionPolicy,
    pub oneshot: bool,
    pub depth: usize,
    pub turns_completed: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    #[serde(default)]
    pub tool_calls_count: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changed_files: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff_stat: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_reply: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

/// TUI 主进程返回给 `agy-tui worker` CLI 的结构化响应。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WorkerRpcResponse {
    Ok {
        message: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        worker: Option<Box<WorkerSummary>>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        workers: Vec<WorkerSummary>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reply: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        capabilities: Option<WorkerCapabilitiesSnapshot>,
    },
    /// 活跃会话发现列表响应（对应 `WorkerRpcRequest::Sessions`）
    Sessions {
        message: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        sessions: Vec<LiveSessionBrief>,
    },
    Err {
        message: String,
    },
}

/// 本地控制服务转发至 TUI 主循环的带回复通道调用项。
pub struct WorkerControlCall {
    /// 【个人助手】【可信授权】此字段只存在于进程内，不属于序列化的请求。
    pub guard: Option<std::sync::Arc<crate::kernel::personal::BotExecutionGuard>>,
    pub request: WorkerRpcRequest,
    pub reply: oneshot::Sender<WorkerRpcResponse>,
}

/// 生成 Worker 在并行会话池中使用的唯一内部槽位键，避免与任意 ACP `session_id` 冲突。
///
/// 参数:
/// - `worker_id`: Worker 短 ID（如 `w-1`）
///
/// 返回:
/// - 带 `worker:` 前缀的槽位键
pub fn worker_slot_key(worker_id: &str) -> String {
    format!("worker:{worker_id}")
}

/// 判断一个槽位键是否指向 Worker 会话。
///
/// 参数:
/// - `key`: 槽位键或会话 ID
///
/// 返回:
/// - 是 Worker 槽位键时返回 `Some(worker_id)`
pub fn parse_worker_slot_key(key: &str) -> Option<&str> {
    key.strip_prefix("worker:")
}
