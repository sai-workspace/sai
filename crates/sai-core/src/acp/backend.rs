//! 统一 Agent 后端句柄（兼容内置 `sai-kernel` 与外部 stdio ACP v1 子进程）及规格解析。

use std::path::Path;

use anyhow::Result;
use tokio::sync::mpsc;

use crate::kernel::{BuiltinBackend, BuiltinLaunchConfig};

use super::{AcpClient, AcpCommand, AcpEvent};

/// 解析后的 ACP 后端启动规格（可执行程序、参数、短标签及是否内置内核）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedAcpSpec {
    /// 启动程序名或 `"builtin"`
    pub program: String,
    /// 启动命令行参数列表
    pub args: Vec<String>,
    /// UI 展示短标签（如 `"builtin"` / `"agy"` / `"codex"`）
    pub label: String,
    /// 原始规范命令字符串
    pub raw_cmd: String,
    /// 为 `true` 时使用进程内内置内核而非拉起外部子进程
    pub is_builtin: bool,
}

/// 统一的 Agent 后端驱动句柄（屏蔽外置 ACP 子进程与进程内内置内核的传输差异）。
pub enum BackendHandle {
    /// 外部基于 stdio JSON-RPC 2.0 的标准 ACP v1 子进程后端
    External(AcpClient),
    /// 进程内原生运行的内置 Agent 内核后端
    Builtin(BuiltinBackend),
}

impl BackendHandle {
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
        }
    }

    /// 优雅关闭后端实例并释放关联子进程或后台异步任务。
    pub async fn shutdown(&self) {
        match self {
            Self::External(client) => client.shutdown().await,
            Self::Builtin(backend) => backend.shutdown().await,
        }
    }

    /// 判断当前后端句柄是否为进程内内置内核。
    pub fn is_builtin(&self) -> bool {
        matches!(self, Self::Builtin(_))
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

/// 解析后端别名或自定义命令行，生成可执行的启动配置。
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

/// 解析带单双引号的简易命令行字符串为 `(program, args)`。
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
