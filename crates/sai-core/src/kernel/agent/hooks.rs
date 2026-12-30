//! 【内置内核】【工具前置权限与模式钩子】结合当前执行模式（`default`/`accept-edits`/`plan`）、
//! 会话级永久放行记忆与宿主权限审批卡（TUI / 微信 / Worker 策略）裁决每次工具调用。

use std::collections::HashSet;
use std::time::Instant;

use serde_json::Value;
use tokio::sync::mpsc;

use crate::acp::{AcpEvent, AuditEscalation, ModeInfo, PermissionOption, PermissionRequest};
use crate::kernel::jev::{
    AuditFacts, AuditOutcome, JevAuditConfig, JevEvaluator, review_permission_outcome,
};
use crate::kernel::tools::{InteractiveHost, KernelTool, ToolRisk};

use super::jev_events::{emit_jev_audit_finish, emit_jev_audit_start};

/// 内置内核支持的四种执行模式（与前端 `Shift+Tab` / `/mode` / `/yolo` 切换完全对齐）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ExecutionMode {
    /// 只读自动放行；文件编辑、写入与命令执行前请求审批
    #[default]
    Default,
    /// 文件读写与编辑自动放行；Shell 命令执行前请求审批
    AcceptEdits,
    /// 全自动免审批模式：文件修改、写入与命令执行均直接放行
    Yolo,
    /// 只读规划模式，拒绝一切可变写入与命令执行
    Plan,
}

impl ExecutionMode {
    /// 解析模式 ID 字符串。
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "default" | "ask" => Some(Self::Default),
            "accept-edits" | "accept_edits" | "auto-edit" => Some(Self::AcceptEdits),
            "yolo" | "auto" | "full-auto" | "bypass" | "dangerously-skip-permissions" => {
                Some(Self::Yolo)
            }
            "plan" | "readonly" | "read-only" => Some(Self::Plan),
            _ => None,
        }
    }

    /// 返回标准模式 ID。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::AcceptEdits => "accept-edits",
            Self::Yolo => "yolo",
            Self::Plan => "plan",
        }
    }

    /// 返回供前端 `SessionReady.modes` 展示的完整模式列表。
    pub fn all_mode_infos() -> Vec<ModeInfo> {
        vec![
            ModeInfo {
                id: "default".into(),
                name: "Default".into(),
                description: "只读自动放行，修改文件与执行命令前请求确认".into(),
            },
            ModeInfo {
                id: "accept-edits".into(),
                name: "Accept Edits".into(),
                description: "自动放行文件编辑与写入，执行命令前请求确认".into(),
            },
            ModeInfo {
                id: "yolo".into(),
                name: "YOLO".into(),
                description: "全自动免审批模式，直接放行所有文件修改与命令执行".into(),
            },
            ModeInfo {
                id: "plan".into(),
                name: "Plan".into(),
                description: "只读规划模式，禁止修改文件与执行命令".into(),
            },
        ]
    }
}

/// 前置钩子裁决结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreflightDecision {
    /// 允许执行（`remember_kind` 为 `Some(k)` 时表示将同类操作加入本会话永久放行集）
    Allow { remember_kind: Option<String> },
    /// 拦截执行，附带返回给模型的可读原因
    Block(String),
    /// 【个人助手】【等待审批】记录已提交的申请，不代表工具已经运行或失败。
    Queued { item_id: String, reason: String },
}

/// 传给前置权限钩子的 Jev 自动审计上下文。
pub struct JevAuditContext<'a> {
    pub evaluator: &'a dyn JevEvaluator,
    pub config: &'a JevAuditConfig,
    pub cwd: &'a str,
    pub recent_dialogue: &'a str,
    /// 可选 ACP 事件通道：传入时同步向 TUI 广播实时 Jev 权限审计卡片
    pub event_tx: Option<&'a mpsc::UnboundedSender<AcpEvent>>,
}

/// 【内置内核】【带 Jev 审计的工具前置权限评估】在模式与会话记忆之后、人工弹窗之前插入
/// Jev 三态 Choice 审核：高置信放行直接执行、高置信拒绝直接拦截、弃权/低置信/异常 fail-closed 回退人工审批。
#[allow(clippy::too_many_arguments)]
pub async fn preflight_tool_call_with_audit(
    session_id: &str,
    call_id: &str,
    tool: &dyn KernelTool,
    args: &Value,
    mode: ExecutionMode,
    always_allowed: &HashSet<String>,
    host: &dyn InteractiveHost,
    jev_audit: Option<JevAuditContext<'_>>,
    external_paths: &[std::path::PathBuf],
) -> PreflightDecision {
    let risk = tool.effective_risk(args);
    let external = !external_paths.is_empty();

    // 1. 只读检索与交互式工具无需审批直接放行
    if !risk.is_mutating() {
        return PreflightDecision::Allow {
            remember_kind: None,
        };
    }

    // 2. YOLO 模式全自动放行所有文件修改与命令执行，不弹出确认卡
    if mode == ExecutionMode::Yolo {
        return PreflightDecision::Allow {
            remember_kind: None,
        };
    }

    // 3. Plan 模式禁止所有文件写入与命令执行
    if mode == ExecutionMode::Plan {
        return PreflightDecision::Block(format!(
            "当前处于 Plan 只读模式，已拦截 `{}` 操作。请仅做分析规划或提示用户按 Shift+Tab 切换执行模式。",
            tool.name()
        ));
    }

    // 4. 【文件工具】【外部审批】自动编辑和会话记忆仅对工作区内的文件生效
    if !external
        && mode == ExecutionMode::AcceptEdits
        && matches!(risk, ToolRisk::Edit | ToolRisk::Write)
    {
        return PreflightDecision::Allow {
            remember_kind: None,
        };
    }

    // 5. 若用户在本会话中已选择同类工具“始终允许”，直接放行
    let kind_str = risk.acp_kind();
    if !external && always_allowed.contains(kind_str) {
        return PreflightDecision::Allow {
            remember_kind: None,
        };
    }

    // 6. 可选 Jev System One 三态 Choice 自动权限审计（实时向 TUI 广播审计状态；硬超时/abstain/低置信/异常均带归因回退人工审批）
    let mut audit_escalation: Option<AuditEscalation> = None;
    if let Some(audit) = jev_audit
        && audit.config.enabled
    {
        let tool_title = tool.title_for_args(args);
        let audit_call_id = format!("jev-audit-{call_id}");
        let started = Instant::now();
        if let Some(tx) = audit.event_tx {
            emit_jev_audit_start(
                tx,
                session_id,
                &audit_call_id,
                tool.name(),
                &tool_title,
                audit.config.minimum_probability,
                audit.config.minimum_confidence,
            );
        }
        let args_json = serde_json::to_string(args).unwrap_or_default();
        let facts = AuditFacts {
            tool: tool.name(),
            arguments_json: &args_json,
            recent_context: audit.recent_dialogue,
            workdir: audit.cwd,
            policy: audit.config.effective_policy(),
        };
        let outcome = review_permission_outcome(audit.evaluator, &facts, audit.config).await;
        if let Some(tx) = audit.event_tx {
            emit_jev_audit_finish(
                tx,
                session_id,
                &audit_call_id,
                tool.name(),
                &tool_title,
                &outcome,
                started.elapsed().as_millis(),
            );
        }
        match outcome {
            AuditOutcome::Allow(_) if external => {}
            AuditOutcome::Allow(_) => {
                return PreflightDecision::Allow {
                    remember_kind: None,
                };
            }
            AuditOutcome::Deny(reason) => {
                return PreflightDecision::Block(format!(
                    "Jev 安全审计已拒绝执行 `{}`：{reason}",
                    tool.name()
                ));
            }
            AuditOutcome::Escalate(esc) => {
                audit_escalation = Some(esc);
            }
        }
    }

    // 7. 发起标准 ACP PermissionRequest，交由 TUI 卡片、微信远程审批或 Worker 护栏策略裁决
    let title = if external {
        let paths = external_paths
            .iter()
            .map(|p| format!("{p:?}"))
            .collect::<Vec<_>>()
            .join(", ");
        format!("工作区外写入 · {} · {paths}", tool.name())
    } else {
        format!("{}: {}", tool.name(), tool.title_for_args(args))
    };
    let mut req = PermissionRequest {
        rpc_id: Value::String(format!("perm_{call_id}")),
        session_id: session_id.to_string(),
        tool_call_id: call_id.to_string(),
        title,
        kind: kind_str.to_string(),
        raw_input: Some(args.clone()),
        options: vec![
            PermissionOption {
                option_id: "allow_once".into(),
                name: "本次允许".into(),
                kind: "allow_once".into(),
            },
            PermissionOption {
                option_id: "allow_always".into(),
                name: format!("本会话始终允许 {kind_str} 类操作"),
                kind: "allow_always".into(),
            },
            PermissionOption {
                option_id: "reject_once".into(),
                name: "拒绝".into(),
                kind: "reject_once".into(),
            },
        ],
        audit_escalation,
    };

    // 【文件工具】【单次确认】外部写入仅接受明确的单次许可，不保存同类授权
    if external {
        req.options
            .retain(|option| option.option_id != "allow_always");
        return match host.request_permission(req).await.as_deref() {
            Some("allow_once") => PreflightDecision::Allow {
                remember_kind: None,
            },
            _ => PreflightDecision::Block("未获得本次工作区外写入许可，未修改文件".into()),
        };
    }
    match host.request_permission(req).await.as_deref() {
        Some("allow_once") => PreflightDecision::Allow {
            remember_kind: None,
        },
        Some("allow_always") => PreflightDecision::Allow {
            remember_kind: Some(kind_str.to_string()),
        },
        Some("reject_once") => PreflightDecision::Block(format!(
            "用户拒绝执行工具 `{}`，请调整方案或向用户确认。",
            tool.name()
        )),
        Some(other) if other.to_ascii_lowercase().contains("allow") => PreflightDecision::Allow {
            remember_kind: None,
        },
        _ => PreflightDecision::Block(format!("工具 `{}` 的权限确认已取消。", tool.name())),
    }
}
