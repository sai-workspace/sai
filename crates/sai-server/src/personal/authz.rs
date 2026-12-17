//! 【Personal Agent】【三向正交授权检查器】强制隔离三个独立授权维度：
//! 1. `Channel`（消息来源通道：wechat / mobile / webhook / local）；
//! 2. `Workspace`（允许访问的本地工作区路径集合）；
//! 3. `Connector`（允许触发的外部集成/工具连接器，如 github / linear / http_egress）。
//!
//! 任一维度未显式授权即 fail-closed 拒绝，防止“通道授权隐式放大为全盘或全连接器权限”。

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// 单个 Bot 的三向正交授权边界配置。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct OrthogonalPolicy {
    /// 允许触发或操控该 Bot 的通道白名单（空集合表示仅允许本机 `local` 控制面）
    #[serde(default)]
    pub allowed_channels: Vec<String>,
    /// 允许该 Bot 访问的规范化工作区根路径白名单（空集合表示禁止越界访问任意外部目录）
    #[serde(default)]
    pub allowed_workspaces: Vec<PathBuf>,
    /// 允许该 Bot 调用的外部连接器/Webhook 源白名单（如 `github`, `linear`, `wechat`）
    #[serde(default)]
    pub allowed_connectors: Vec<String>,
}

/// 待校验的三向授权访问请求。
#[derive(Debug, Clone)]
pub struct AuthzCheckRequest<'a> {
    pub channel: &'a str,
    pub workspace: Option<&'a Path>,
    pub connector: Option<&'a str>,
}

/// 三向正交授权裁决结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthzDecision {
    Allow,
    Deny {
        dimension: &'static str,
        reason: String,
    },
}

/// 按 fail-closed 原则执行 Channel × Workspace × Connector 三向正交校验。
///
/// 参数:
/// - `policy`: 目标 Bot 的正交权限边界
/// - `req`: 本次请求的通道、工作区与连接器维度
///
/// 返回:
/// - 全部声明维度均满足时返回 [`AuthzDecision::Allow`]，否则标明被拒维度与原因
pub fn evaluate_orthogonal_authz(
    policy: &OrthogonalPolicy,
    req: &AuthzCheckRequest<'_>,
) -> AuthzDecision {
    // 1. 校验 Channel 维度（`local` 始终允许，外部通道必须在白名单内）
    let ch = req.channel.trim().to_ascii_lowercase();
    if ch != "local"
        && !policy
            .allowed_channels
            .iter()
            .any(|allowed| allowed.eq_ignore_ascii_case(&ch) || allowed == "*")
    {
        return AuthzDecision::Deny {
            dimension: "channel",
            reason: format!("通道 `{ch}` 未被列入该 Bot 的 allowed_channels 白名单"),
        };
    }

    // 2. 校验 Workspace 维度（若请求指定工作区，必须位于已授权工作区根目录内）
    if let Some(ws) = req.workspace {
        if policy.allowed_workspaces.is_empty() {
            return AuthzDecision::Deny {
                dimension: "workspace",
                reason: "该 Bot 尚未配置任何已授权工作区 (allowed_workspaces 为空)".into(),
            };
        }
        let target_norm = std::fs::canonicalize(ws).unwrap_or_else(|_| ws.to_path_buf());
        let ok = policy.allowed_workspaces.iter().any(|root| {
            let root_norm = std::fs::canonicalize(root).unwrap_or_else(|_| root.clone());
            target_norm.starts_with(&root_norm)
        });
        if !ok {
            return AuthzDecision::Deny {
                dimension: "workspace",
                reason: format!("工作区 `{}` 不在已授权根目录范围内", ws.display()),
            };
        }
    }

    // 3. 校验 Connector 维度（若请求涉及外部连接器，必须位于白名单内）
    if let Some(conn) = req.connector {
        let norm_conn = conn.trim().to_ascii_lowercase();
        if !policy
            .allowed_connectors
            .iter()
            .any(|allowed| allowed.eq_ignore_ascii_case(&norm_conn) || allowed == "*")
        {
            return AuthzDecision::Deny {
                dimension: "connector",
                reason: format!("连接器 `{norm_conn}` 未被列入 allowed_connectors 白名单"),
            };
        }
    }

    AuthzDecision::Allow
}
