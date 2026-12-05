//! 【Worker 编排】【能力自省】探测本机可用的 ACP v1 后端（`agy` / `codex` / `claude` 及宿主默认命令），
//! 并汇总当前并发配额、最大嵌套深度与已注册角色模板，供 Boss 自动执行异构路由。

use serde::{Deserialize, Serialize};

use super::roles::{WorkerRolePreset, load_role_presets};
use super::{binary_exists_in_path, parse_command_line};

/// 单个 ACP 后端的可用性探测摘要。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BackendCapability {
    pub alias: String,
    pub command: String,
    pub available: bool,
    pub is_host_default: bool,
    pub note: String,
}

/// `agy-tui worker backends` 返回的宿主编排能力快照。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorkerCapabilitiesSnapshot {
    pub default_acp_cmd: String,
    pub active_workers: usize,
    pub max_workers: usize,
    pub max_depth: usize,
    pub backends: Vec<BackendCapability>,
    pub roles: Vec<WorkerRolePreset>,
}

/// 【Worker 编排】【构建能力快照】扫描本机 PATH 中主流 ACP 后端、宿主默认命令与角色模板。
///
/// 参数:
/// - `default_acp_cmd`: 当前宿主 `agy-tui` 使用的默认 ACP 命令
/// - `active_workers`: 当前存活 Worker 数量
/// - `max_workers`: 允许的最大并发存活 Worker 数
/// - `max_depth`: 允许的最大嵌套派生深度
///
/// 返回:
/// - 结构化 `WorkerCapabilitiesSnapshot`
pub fn inspect_capabilities(
    default_acp_cmd: &str,
    active_workers: usize,
    max_workers: usize,
    max_depth: usize,
) -> WorkerCapabilitiesSnapshot {
    let default_trimmed = default_acp_cmd.trim();
    let (default_prog, _) = parse_command_line(default_trimmed);

    // 1. 探测三大内置别名对应的可执行文件
    let agy_ok = binary_exists_in_path("agy");
    let codex_ok = binary_exists_in_path("codex-acp");
    let claude_agent_ok = binary_exists_in_path("claude-agent-acp");
    let claude_code_ok = binary_exists_in_path("claude-code-acp");
    let claude_cmd = if claude_agent_ok || !claude_code_ok {
        "claude-agent-acp"
    } else {
        "claude-code-acp"
    };

    let mut backends = vec![
        BackendCapability {
            alias: "builtin".into(),
            command: "builtin".into(),
            available: true,
            is_host_default: default_trimmed.eq_ignore_ascii_case("builtin")
                || default_trimmed.eq_ignore_ascii_case("sai-kernel"),
            note: "进程内原生内置 Agent 内核（零子进程冷启动）".into(),
        },
        BackendCapability {
            alias: "agy".into(),
            command: "agy acp".into(),
            available: agy_ok,
            is_host_default: default_prog.eq_ignore_ascii_case("agy")
                || default_prog.eq_ignore_ascii_case("agy.exe"),
            note: "Antigravity 原生 ACP v1 后端".into(),
        },
        BackendCapability {
            alias: "codex".into(),
            command: "codex-acp".into(),
            available: codex_ok,
            is_host_default: default_prog.to_ascii_lowercase().contains("codex"),
            note: if codex_ok {
                "本地 codex-acp 可直接调用".into()
            } else {
                "未在 PATH 找到 codex-acp，可用 --acp \"npx -y @agentclientprotocol/codex-acp\""
                    .into()
            },
        },
        BackendCapability {
            alias: "claude".into(),
            command: claude_cmd.into(),
            available: claude_agent_ok || claude_code_ok,
            is_host_default: default_prog.to_ascii_lowercase().contains("claude"),
            note: if claude_agent_ok || claude_code_ok {
                format!("本地 {claude_cmd} 可直接调用")
            } else {
                "未在 PATH 找到 claude-agent-acp，可用 --acp \"npx -y @agentclientprotocol/claude-agent-acp\"".into()
            },
        },
    ];

    // 2. 若宿主使用自定义 ACP 命令（非内置三别名），补充一条宿主默认项
    if !backends.iter().any(|b| b.is_host_default) && !default_trimmed.is_empty() {
        let host_ok = std::path::Path::new(&default_prog).is_file()
            || binary_exists_in_path(&default_prog);
        backends.push(BackendCapability {
            alias: "default".into(),
            command: default_trimmed.to_string(),
            available: host_ok,
            is_host_default: true,
            note: "当前宿主启动时指定的默认 ACP 后端".into(),
        });
    }

    WorkerCapabilitiesSnapshot {
        default_acp_cmd: default_trimmed.to_string(),
        active_workers,
        max_workers,
        max_depth,
        backends,
        roles: load_role_presets(None),
    }
}
