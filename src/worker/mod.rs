//! 【Worker 编排】【协议与预设模型】定义 `agy-tui worker` 子命令与 TUI 主进程本地控制通道之间
//! 的 RPC 请求/响应结构、ACP 后端别名解析、环境变量约定与权限策略。

pub mod artifacts;
pub mod backends;
pub mod cli;
pub mod policy;
pub mod roles;
pub mod server;
pub mod worktree;

use std::path::Path;

use clap::ValueEnum;
use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;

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
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, ValueEnum, Serialize, Deserialize)]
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

/// 解析后的 ACP 后端启动规格（可执行程序、参数、侧栏短标签及是否内置内核）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedAcpSpec {
    pub program: String,
    pub args: Vec<String>,
    pub label: String,
    pub raw_cmd: String,
    /// 为 `true` 时使用进程内内置内核而非拉起外部子进程
    pub is_builtin: bool,
}

/// 解析 `--acp` 协议别名或自定义命令行，生成可执行的后端启动配置。
///
/// 参数:
/// - `spec`: 用户指定的后端别名（如 `builtin` / `agy` / `codex` / `claude`）或完整命令字符串；
///   为 `None` 或空白时沿用 `default_cmd`
/// - `default_cmd`: 宿主启动时使用的默认后端命令（例如 `"agy acp"` 或 `"builtin"`）
///
/// 返回:
/// - 解析后的 `ResolvedAcpSpec`
pub fn resolve_acp_spec(spec: Option<&str>, default_cmd: &str) -> ResolvedAcpSpec {
    let raw = spec
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            let trimmed = default_cmd.trim();
            if trimmed.is_empty() {
                "builtin"
            } else {
                trimmed
            }
        });
    let lower = raw.to_ascii_lowercase();
    match lower.as_str() {
        "builtin" | "internal" | "native" | "sai" | "sai-kernel" => ResolvedAcpSpec {
            program: "builtin".into(),
            args: Vec::new(),
            label: "builtin".into(),
            raw_cmd: "builtin".into(),
            is_builtin: true,
        },
        "agy" | "antigravity" => ResolvedAcpSpec {
            program: "agy".into(),
            args: vec!["acp".into()],
            label: "agy".into(),
            raw_cmd: "agy acp".into(),
            is_builtin: false,
        },
        "codex" | "codex-acp" => ResolvedAcpSpec {
            program: "codex-acp".into(),
            args: Vec::new(),
            label: "codex".into(),
            raw_cmd: "codex-acp".into(),
            is_builtin: false,
        },
        "claude" | "claude-acp" | "claude-agent-acp" | "claude-code-acp" => {
            let use_code_bin = lower == "claude-code-acp"
                || (lower != "claude-agent-acp"
                    && !binary_exists_in_path("claude-agent-acp")
                    && binary_exists_in_path("claude-code-acp"));
            let bin = if use_code_bin {
                "claude-code-acp".to_string()
            } else {
                "claude-agent-acp".to_string()
            };
            ResolvedAcpSpec {
                raw_cmd: bin.clone(),
                program: bin,
                args: Vec::new(),
                label: "claude".into(),
                is_builtin: false,
            }
        }
        "gemini" | "gemini-acp" => ResolvedAcpSpec {
            program: "gemini".into(),
            args: vec!["--acp".into()],
            label: "gemini".into(),
            raw_cmd: "gemini --acp".into(),
            is_builtin: false,
        },
        "opencode" | "opencode-acp" => ResolvedAcpSpec {
            program: "opencode".into(),
            args: vec!["acp".into()],
            label: "opencode".into(),
            raw_cmd: "opencode acp".into(),
            is_builtin: false,
        },
        _ => {
            let (program, args) = parse_command_line(raw);
            let label = infer_acp_label(&program);
            ResolvedAcpSpec {
                program,
                args,
                label,
                raw_cmd: raw.to_string(),
                is_builtin: false,
            }
        }
    }
}

/// 从可执行程序路径推导紧凑的侧栏协议短标签（如 `agy` / `codex` / `claude`）。
///
/// 参数:
/// - `program`: 可执行文件名或路径
///
/// 返回:
/// - 用于 UI/状态展示的短标签
pub fn infer_acp_label(program: &str) -> String {
    let base = Path::new(program)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(program)
        .trim();
    let lower = base.to_ascii_lowercase();
    if lower == "agy" {
        "agy".into()
    } else if lower.contains("codex") {
        "codex".into()
    } else if lower.contains("claude") {
        "claude".into()
    } else if base.is_empty() {
        "acp".into()
    } else {
        base.to_string()
    }
}

/// 解析带单双引号的简易命令行字符串为 `(program, args)`。
///
/// 参数:
/// - `cmd`: 完整命令行文本
///
/// 返回:
/// - `(主程序, 参数列表)`
pub fn parse_command_line(cmd: &str) -> (String, Vec<String>) {
    let mut parts: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut chars = cmd.chars().peekable();
    while let Some(ch) = chars.next() {
        if let Some(q) = quote {
            if ch == q {
                quote = None;
            } else if ch == '\\' && q == '"' && let Some(&next) = chars.peek() {
                cur.push(next);
                chars.next();
            } else {
                cur.push(ch);
            }
        } else if ch == '\'' || ch == '"' {
            quote = Some(ch);
        } else if ch.is_whitespace() {
            if !cur.is_empty() {
                parts.push(std::mem::take(&mut cur));
            }
        } else {
            cur.push(ch);
        }
    }
    if !cur.is_empty() {
        parts.push(cur);
    }
    if parts.is_empty() {
        return ("agy".into(), vec!["acp".into()]);
    }
    let program = parts.remove(0);
    (program, parts)
}

/// 检查指定可执行程序名是否存在于当前进程 `PATH` 中。
///
/// 参数:
/// - `name`: 可执行程序名（不含扩展名）
///
/// 返回:
/// - 找到返回 `true`
pub(crate) fn binary_exists_in_path(name: &str) -> bool {
    let Some(path_var) = std::env::var_os("PATH") else {
        return false;
    };
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return true;
        }
        #[cfg(windows)]
        {
            for ext in ["exe", "cmd", "bat"] {
                if dir.join(format!("{name}.{ext}")).is_file() {
                    return true;
                }
            }
        }
    }
    false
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
    Err {
        message: String,
    },
}

/// 本地控制服务转发至 TUI 主循环的带回复通道调用项。
pub struct WorkerControlCall {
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
