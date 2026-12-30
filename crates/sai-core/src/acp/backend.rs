//! 统一 Agent 后端句柄（兼容内置 `sai-kernel` 与外部 stdio ACP v1 子进程）及规格解析。

use std::path::Path;

use anyhow::Result;
use tokio::sync::mpsc;

use crate::kernel::{BuiltinBackend, BuiltinLaunchConfig};

use super::config::AcpConfig;
use super::{AcpClient, AcpCommand, AcpEvent};

/// 解析后的 ACP 后端启动规格（可执行程序、参数、环境变量、短标签及是否内置内核）。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ResolvedAcpSpec {
    /// 启动程序名或 `"builtin"`
    pub program: String,
    /// 启动命令行参数列表
    pub args: Vec<String>,
    /// 为该 ACP 后端配置的附加环境变量键值对
    pub env: Vec<(String, String)>,
    /// UI 展示短标签（如 `"builtin"` / `"agy"` / `"codex"`）
    pub label: String,
    /// 原始规范命令字符串
    pub raw_cmd: String,
    /// 为 `true` 时使用进程内内置内核而非拉起外部子进程
    pub is_builtin: bool,
}

/// 自定义异步通道驱动后端（供 `sai daemon` WebSocket 附着后端等跨进程/远端传输复用统一 `BackendHandle`）。
pub struct ChannelBackend {
    shared_builtin: Option<bool>,
    cmd_tx: mpsc::UnboundedSender<AcpCommand>,
}

impl ChannelBackend {
    /// 基于命令通道构造自定义异步后端句柄。
    ///
    /// 参数:
    /// - `cmd_tx`: 发往后台驱动任务的无界 `AcpCommand` 发送端
    ///
    /// 返回:
    /// - 轻量可转发命令的 [`ChannelBackend`]
    pub fn new(cmd_tx: mpsc::UnboundedSender<AcpCommand>) -> Self {
        Self {
            cmd_tx,
            shared_builtin: None,
        }
    }

    /// 投递一条 ACP 协议命令（非阻塞）。
    pub fn send(&self, cmd: AcpCommand) {
        let _ = self.cmd_tx.send(cmd);
    }

    /// 通知后台通道任务优雅退出（仅断开客户端连接，不终止远端守护进程）。
    pub async fn shutdown(&self) {
        let _ = self.cmd_tx.send(AcpCommand::Shutdown);
    }
}

/// 统一的 Agent 后端驱动句柄（屏蔽外置 ACP 子进程、进程内内置内核与通道附着后端的传输差异）。
pub enum BackendHandle {
    /// 外部基于 stdio JSON-RPC 2.0 的标准 ACP v1 子进程后端
    External(AcpClient),
    /// 进程内原生运行的内置 Agent 内核后端
    Builtin(BuiltinBackend),
    /// 自定义通道驱动后端（例如附着到本机常驻 `sai daemon` 的多会话 WebSocket 后端）
    Channel(ChannelBackend),
}

impl BackendHandle {
    /// 基于自定义命令通道构造统一 `BackendHandle`（用于 `sai daemon` 附着等非 stdio 后端）。
    ///
    /// 参数:
    /// - `cmd_tx`: 后台驱动任务的无界 `AcpCommand` 发送端
    ///
    /// 返回:
    /// - 封装后的 `BackendHandle::Channel`
    pub fn from_channel(cmd_tx: mpsc::UnboundedSender<AcpCommand>) -> Self {
        Self::Channel(ChannelBackend::new(cmd_tx))
    }

    /// 【共享服务】【构造连接】传入命令队列和后端类型，返回只持有订阅的客户端句柄。
    pub fn shared(cmd_tx: mpsc::UnboundedSender<AcpCommand>, builtin: bool) -> Self {
        Self::Channel(ChannelBackend {
            cmd_tx,
            shared_builtin: Some(builtin),
        })
    }

    /// 【共享服务】【连接类型】无参数，返回当前句柄是否指向共享服务。
    pub fn is_shared(&self) -> bool {
        matches!(self,Self::Channel(ch) if ch.shared_builtin.is_some())
    }

    /// 启动外置 ACP v1 子进程后端。
    ///
    /// # Errors
    ///
    /// 当目标程序不存在或无法建立 stdio 通信管道时返回错误。
    pub fn spawn_external_with_env(
        program: String,
        args: Vec<String>,
        cwd: String,
        extra_env: Vec<(String, String)>,
        event_tx: mpsc::UnboundedSender<AcpEvent>,
    ) -> Result<Self> {
        let client = AcpClient::spawn_with_env(program, args, cwd, extra_env, event_tx)?;
        Ok(Self::External(client))
    }

    /// 在当前 Tokio 运行时中启动进程内内置 Agent 内核后端。
    ///
    /// # Errors
    ///
    /// 当工作目录异常或内置运行时初始化失败时返回错误。
    pub fn spawn_builtin(
        cwd: String,
        extra_env: Vec<(String, String)>,
        launch: BuiltinLaunchConfig,
        event_tx: mpsc::UnboundedSender<AcpEvent>,
    ) -> Result<Self> {
        let backend = BuiltinBackend::spawn(cwd, extra_env, launch, event_tx)?;
        Ok(Self::Builtin(backend))
    }

    /// 向后端异步投递一条协议命令（非阻塞）。
    pub fn send(&self, cmd: AcpCommand) {
        match self {
            Self::External(client) => client.send(cmd),
            Self::Builtin(backend) => backend.send(cmd),
            Self::Channel(ch) => ch.send(cmd),
        }
    }

    /// 优雅关闭后端实例并释放关联子进程或后台异步任务。
    pub async fn shutdown(&self) {
        match self {
            Self::External(client) => client.shutdown().await,
            Self::Builtin(backend) => backend.shutdown().await,
            Self::Channel(ch) => ch.shutdown().await,
        }
    }

    /// 判断当前后端句柄是否为进程内内置内核。
    pub fn is_builtin(&self) -> bool {
        matches!(
            self,
            Self::Builtin(_)
                | Self::Channel(ChannelBackend {
                    shared_builtin: Some(true),
                    ..
                })
        )
    }

    /// 判断当前后端句柄是否为自定义通道后端（如 `sai daemon` 附着后端）。
    pub fn is_channel(&self) -> bool {
        matches!(self, Self::Channel(ch) if ch.shared_builtin.is_none())
    }

    /// 构造测试用桩句柄。
    #[cfg(any(test, feature = "test-support"))]
    pub fn dummy_for_test(cmd_tx: mpsc::UnboundedSender<AcpCommand>) -> Self {
        Self::External(AcpClient::dummy_for_test(cmd_tx))
    }
}

impl From<AcpClient> for BackendHandle {
    fn from(client: AcpClient) -> Self {
        Self::External(client)
    }
}

/// 解析后端别名或自定义命令行，生成可执行的启动配置（非测试环境自动合并 `models.json -> acp` 共享配置）。
///
/// 参数:
/// - `spec`: 可选后端别名或完整命令行
/// - `default_cmd`: `spec` 留空时的回退命令或别名
///
/// 返回:
/// - 解析后的可执行 `ResolvedAcpSpec`
pub fn resolve_acp_spec(spec: Option<&str>, default_cmd: &str) -> ResolvedAcpSpec {
    // 依赖方以测试构建启用 `test-support` 时同样隔离宿主真实配置，保证别名解析结果确定
    let config = if cfg!(any(test, feature = "test-support")) {
        AcpConfig::default()
    } else {
        crate::kernel::config_store::load_acp_config(None)
    };
    resolve_acp_spec_with_config(spec, default_cmd, &config)
}

/// 基于显式传入的共享 `AcpConfig` 解析后端别名或自定义命令行，生成可执行的启动配置。
///
/// 参数:
/// - `spec`: 可选后端别名或完整命令行
/// - `default_cmd`: `spec` 留空时的回退命令（再为空时回退 `config.effective_default_backend()`）
/// - `config`: 共享持久化 ACP 配置
///
/// 返回:
/// - 解析后的可执行 `ResolvedAcpSpec`
pub fn resolve_acp_spec_with_config(
    spec: Option<&str>,
    default_cmd: &str,
    config: &AcpConfig,
) -> ResolvedAcpSpec {
    let raw = spec
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            let trimmed = default_cmd.trim();
            if trimmed.is_empty() {
                config.effective_default_backend()
            } else {
                trimmed
            }
        });

    // 1. 优先命中共享配置中的自定义覆盖或自定义 ACP 后端条目
    if let Some(configured) = config.resolve_configured_spec(raw) {
        return configured;
    }

    // 2. 回退到内置别名与 ad-hoc 自定义命令行解析
    let lower = raw.to_ascii_lowercase();
    match lower.as_str() {
        "builtin" | "internal" | "native" | "sai" | "sai-kernel" => ResolvedAcpSpec {
            program: "builtin".into(),
            args: Vec::new(),
            env: Vec::new(),
            label: "builtin".into(),
            raw_cmd: "builtin".into(),
            is_builtin: true,
        },
        "agy" | "antigravity" => ResolvedAcpSpec {
            program: "agy".into(),
            args: vec!["acp".into()],
            env: Vec::new(),
            label: "agy".into(),
            raw_cmd: "agy acp".into(),
            is_builtin: false,
        },
        "codex" | "codex-acp" => ResolvedAcpSpec {
            program: "codex-acp".into(),
            args: Vec::new(),
            env: Vec::new(),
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
                env: Vec::new(),
                label: "claude".into(),
                is_builtin: false,
            }
        }
        "gemini" | "gemini-acp" => ResolvedAcpSpec {
            program: "gemini".into(),
            args: vec!["--acp".into()],
            env: Vec::new(),
            label: "gemini".into(),
            raw_cmd: "gemini --acp".into(),
            is_builtin: false,
        },
        "opencode" | "opencode-acp" => ResolvedAcpSpec {
            program: "opencode".into(),
            args: vec!["acp".into()],
            env: Vec::new(),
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
                env: Vec::new(),
                label,
                raw_cmd: raw.to_string(),
                is_builtin: false,
            }
        }
    }
}

/// 从可执行程序路径推导紧凑短标签。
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

/// 解析带单双引号的命令行字符串为词元数组。
///
/// 参数:
/// - `cmd`: 原始命令行或参数串
///
/// 返回:
/// - 解析得到的词元列表
pub fn split_command_tokens(cmd: &str) -> Vec<String> {
    let mut parts: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut chars = cmd.chars().peekable();
    while let Some(ch) = chars.next() {
        if let Some(q) = quote {
            if ch == q {
                quote = None;
            } else if ch == '\\'
                && q == '"'
                && let Some(&next) = chars.peek()
            {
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
    parts
}

/// 解析带单双引号的简易命令行字符串为 `(program, args)`。
pub fn parse_command_line(cmd: &str) -> (String, Vec<String>) {
    let mut parts = split_command_tokens(cmd);
    if parts.is_empty() {
        return ("agy".into(), vec!["acp".into()]);
    }
    let program = parts.remove(0);
    (program, parts)
}

/// 检查指定可执行程序（支持绝对/相对路径或 `PATH` 中的命令名）在当前环境是否可用。
///
/// 参数:
/// - `program`: 可执行程序名或路径
///
/// 返回:
/// - 存在对应可执行文件返回 `true`
pub fn program_exists(program: &str) -> bool {
    let trimmed = program.trim();
    if trimmed.is_empty() {
        return false;
    }
    let path = Path::new(trimmed);
    if path.is_absolute() || trimmed.contains('/') || trimmed.contains('\\') {
        if path.is_file() {
            return true;
        }
        #[cfg(windows)]
        {
            for ext in ["exe", "cmd", "bat"] {
                if Path::new(&format!("{trimmed}.{ext}")).is_file() {
                    return true;
                }
            }
        }
        return false;
    }
    binary_exists_in_path(trimmed)
}

/// 检查指定可执行程序名是否存在于当前进程 `PATH` 中。
pub fn binary_exists_in_path(name: &str) -> bool {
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
