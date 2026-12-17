//! 【Worker 编排】【能力自省】探测本机可用的 ACP v1 后端（`agy` / `codex` / `claude` 及宿主默认命令），
//! 并汇总当前并发配额、最大嵌套深度与已注册角色模板，供 Boss 自动执行异构路由。

use serde::{Deserialize, Serialize};

use crate::acp::{AcpConfig, normalize_backend_key};

use super::roles::{WorkerRolePreset, load_role_presets};
use super::{parse_command_line, program_exists};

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

    // 1. 载入共享 ACP 配置并汇总内置内核与全部有效 ACP 后端（含自定义覆盖与新增条目）
    let acp_config = if cfg!(any(test, feature = "test-support")) {
        AcpConfig::default()
    } else {
        crate::kernel::config_store::load_acp_config(None)
    };
    let effective = acp_config.effective_backends();
    let default_key = normalize_backend_key(default_trimmed);

    let mut backends = vec![BackendCapability {
        alias: "builtin".into(),
        command: "builtin".into(),
        available: true,
        is_host_default: default_key == "builtin",
        note: "进程内原生内置 Agent 内核（零子进程冷启动）".into(),
    }];

    for row in effective {
        let is_host_default = default_key == row.id
            || (!row.effective_cmd.is_empty() && default_trimmed == row.effective_cmd)
            || (!row.program.is_empty() && default_prog.eq_ignore_ascii_case(&row.program));
        let note = if row.is_customized {
            if row.available {
                format!("已配置自定义命令：{}", row.effective_cmd)
            } else {
                format!(
                    "已配置命令 `{}`，但当前环境未找到入口 `{}`",
                    row.effective_cmd, row.program
                )
            }
        } else if row.available {
            format!("本地 {} 可直接调用", row.program)
        } else {
            format!(
                "未找到入口 `{}`，可通过 /acp config 配置入口与启动命令",
                row.program
            )
        };
        backends.push(BackendCapability {
            alias: row.id,
            command: row.effective_cmd,
            available: row.available,
            is_host_default,
            note,
        });
    }

    // 2. 若宿主使用临时 ad-hoc ACP 命令（不在已知预设或自定义配置内），补充一条宿主默认项
    if !backends.iter().any(|b| b.is_host_default) && !default_trimmed.is_empty() {
        let host_ok = program_exists(&default_prog);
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
