//! 【Personal Agent】【运行时执行守卫】将 M1 的 `BotRunProfile`、声明式 `PolicyEngine`、
//! `EgressPolicy`、`SecretsBroker` 与全局 `Needs You` 收件箱直接挂接到 `sai-core` 工具执行链路：
//! - 交互会话（`bot_guard == None`）保持零开销、零行为变更；
//! - 后台无人值守任务命中需审批动作或未知出站域名时自动投递 `Needs You` 收件箱而非死等阻塞；
//! - 工具返回给模型的文本与展示摘要在回传前统一经 `SecretsBroker` 扫描脱敏。

use std::collections::BTreeMap;

use chrono::{Duration, Utc};
use serde_json::Value;

use crate::kernel::ai::ContentBlock;
use crate::kernel::tools::{KernelTool, ToolOutput};

use super::inbox::{InboxStore, NeedsYouItem, NeedsYouKind, NeedsYouStatus};
use super::policy::{BotRunProfile, PolicyDecision, PolicyEngine};
use super::secrets::SecretsBroker;

/// 守卫前置检查的最终动作结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BotPreflightOutcome {
    /// 守卫明确放行（可跳过重复审批）
    Allow,
    /// 守卫硬拒绝执行（如只读巡检拒写、零工具整理拒所有工具、命中 Deny 规则）
    Deny(String),
    /// 交互态下需要用户实时审批，回落给现有交互式审批抽屉
    FallbackInteractive,
    /// 后台无人值守态下已挂起并投递至全局 `Needs You` 收件箱
    QueuedToInbox { item_id: String, reason: String },
}

/// 挂载在 `BuiltinSession` 上的 Personal Agent 运行时安全守卫。
#[derive(Debug, Clone)]
pub struct BotExecutionGuard {
    pub bot_id: String,
    pub bot_name: String,
    /// 【个人助手】【专属档案】仅绑定主对话，其他运行环境无自我管理入口。
    pub bot_store: Option<super::BotStore>,
    /// 同一用户任务内的临时授权标识，独立于长存的 Bot 会话编号。
    pub task_key: String,
    /// 仅受信任的所有者交互可直接使用工作区 Shell，后台任务和外部输入不继承该标记。
    pub owner_request: bool,
    pub max_concurrent_workers: usize,
    pub max_daily_worker_spawns: usize,
    pub workspaces: Vec<std::path::PathBuf>,
    pub state_root: Option<std::path::PathBuf>,
    pub routine_id: Option<String>,
    pub run_profile: BotRunProfile,
    pub policy: PolicyEngine,
    pub secrets: SecretsBroker,
    pub inbox: InboxStore,
    /// `true` 表示后台定时/事件无人值守运行（需审批项写入 `Needs You` 收件箱而非等待前台弹窗）
    pub unattended: bool,
}

impl BotExecutionGuard {
    /// 返回当前强制生效的运行画像。
    pub const fn run_profile(&self) -> BotRunProfile {
        self.run_profile
    }

    /// 在工具执行前按硬运行画像、声明式策略、不可逆门禁与 Egress 出站策略进行统一前置裁决。
    ///
    /// 参数:
    /// - `session_id`: 当前会话 ID
    /// - `tool`: 目标工具实现
    /// - `args`: 本次工具调用 JSON 参数
    ///
    /// 返回:
    /// - 守卫前置裁决结果 [`BotPreflightOutcome`]
    pub fn preflight_tool(
        &self,
        session_id: &str,
        tool: &dyn KernelTool,
        args: &Value,
    ) -> BotPreflightOutcome {
        let cwd = self
            .workspaces
            .first()
            .cloned()
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_default());
        self.preflight_at(&cwd, session_id, tool, args)
    }

    /// 【个人助手】【权限预检】接收真实工作区、会话、工具和参数，返回裁决或待审批条目。
    pub(crate) fn preflight_at(
        &self,
        cwd: &std::path::Path,
        session_id: &str,
        tool: &dyn KernelTool,
        args: &Value,
    ) -> BotPreflightOutcome {
        let tool_name = tool.name();
        let target_summary = extract_target_summary(tool_name, args);
        let outbound_url = extract_outbound_url(tool_name, args);
        let now = Utc::now();
        let decision = self.assess(cwd, session_id, tool, args);
        match decision {
            PolicyDecision::Allow => BotPreflightOutcome::Allow,
            PolicyDecision::Deny { reason } => BotPreflightOutcome::Deny(reason),
            PolicyDecision::RequireApproval {
                reason,
                irreversible,
            } => {
                if !self.unattended && self.task_key.is_empty() {
                    return BotPreflightOutcome::FallbackInteractive;
                }
                if tool_name == crate::kernel::tools::im::SEND_FILE_TOOL_NAME {
                    if self.unattended {
                        return BotPreflightOutcome::Deny(
                            "无人值守任务不能借用聊天渠道发送文件".into(),
                        );
                    }
                    return BotPreflightOutcome::FallbackInteractive;
                }
                let action = match super::approvals::PendingAction::new(
                    self,
                    cwd,
                    tool_name,
                    args,
                    irreversible.is_some(),
                ) {
                    Ok(action) => action,
                    Err(error) => return BotPreflightOutcome::Deny(error.to_string()),
                };
                // 后台无人值守任务不死等前台弹窗：自动写入全局 Needs You 收件箱并返回清晰状态提示
                let payload = if let Some(url) = outbound_url
                    && irreversible.is_none()
                {
                    let domain = extract_display_host(&url);
                    NeedsYouKind::EgressApproval { domain, url }
                } else {
                    NeedsYouKind::Approval {
                        tool_name: tool_name.to_owned(),
                        target_summary: target_summary.clone(),
                        irreversible,
                    }
                };
                let title = format!("{} 请求执行 `{tool_name}`", self.bot_name);
                let item = NeedsYouItem {
                    id: String::new(),
                    bot_id: self.bot_id.clone(),
                    bot_name: self.bot_name.clone(),
                    session_id: Some(session_id.to_owned()),
                    routine_id: self.routine_id.clone(),
                    title,
                    detail: format!(
                        "{reason}\n工作目录：{}\n{}",
                        cwd.display(),
                        action.summary()
                    ),
                    payload,
                    status: NeedsYouStatus::Pending,
                    created_at: now,
                    expires_at: Some(now + Duration::hours(24)),
                    resolution: None,
                };
                match self.inbox.request_action(item, action) {
                    Ok(None) => BotPreflightOutcome::Allow,
                    Ok(Some(item_id)) => BotPreflightOutcome::QueuedToInbox { item_id, reason },
                    Err(err) => BotPreflightOutcome::Deny(format!(
                        "{reason}（投递 Needs You 收件箱失败：{err}）"
                    )),
                }
            }
        }
    }

    /// 对工具返回给模型和前端的文本内容执行全量密钥扫描脱敏。
    ///
    /// 参数:
    /// - `out`: 待回传的 [`ToolOutput`]（原地脱敏）
    pub fn redact_tool_output(&self, out: &mut ToolOutput) {
        if !out.display_output.is_empty() {
            out.display_output = self.secrets.redact_output(&out.display_output);
        }
        for block in &mut out.content {
            if let ContentBlock::Text { text } = block
                && !text.is_empty()
            {
                *text = self.secrets.redact_output(text);
            }
        }
    }

    /// 取出当前 Bot 授权注入的环境变量密钥表（仅限执行层注入，禁止序列化进上下文或日志）。
    pub fn resolve_injected_env(&self) -> BTreeMap<String, String> {
        self.secrets
            .resolve_for_bot(&self.bot_id)
            .unwrap_or_default()
    }
}

/// 从工具入参 JSON 中提取供规则与不可逆检测使用的目标摘要。
pub(super) fn extract_target_summary(tool_name: &str, args: &Value) -> String {
    // 【个人助手】【外发审批】仅按路径匹配文件授权，避免说明文字或无关字段影响规则
    if tool_name == crate::kernel::tools::im::SEND_FILE_TOOL_NAME {
        return args["path"]
            .as_str()
            .map(str::trim)
            .unwrap_or_default()
            .to_owned();
    }
    if tool_name == "read" {
        return crate::kernel::tools::read::permission_targets(args).join(", ");
    }
    for key in [
        "command",
        "cmd",
        "url",
        "path",
        "file_path",
        "target",
        "query",
    ] {
        if let Some(val) = args.get(key).and_then(Value::as_str)
            && !val.trim().is_empty()
        {
            return val.trim().to_owned();
        }
    }
    if let Some(obj) = args.as_object()
        && !obj.is_empty()
    {
        return serde_json::to_string(args).unwrap_or_else(|_| tool_name.to_owned());
    }
    tool_name.to_owned()
}

/// 从网络或命令工具入参中提取待访问的外部 URL（供 `EgressPolicy` 校验）。
pub(super) fn extract_outbound_url(tool_name: &str, args: &Value) -> Option<String> {
    // 1. 显式 URL 字段（如 web_fetch / webhook / http 工具）
    for key in ["url", "endpoint", "target_url", "href"] {
        if let Some(u) = args.get(key).and_then(Value::as_str) {
            let trimmed = u.trim();
            if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
                return Some(trimmed.to_owned());
            }
        }
    }
    // 2. Shell/Bash 命令中内联的 `http://` 或 `https://` 目标地址（如 curl / wget）
    if matches!(tool_name, "bash" | "shell" | "exec")
        && let Some(cmd) = args
            .get("command")
            .or_else(|| args.get("cmd"))
            .and_then(Value::as_str)
    {
        for token in cmd.split_whitespace() {
            let clean = token.trim_matches(|c: char| matches!(c, '\'' | '"' | ';' | ')' | '('));
            if clean.starts_with("http://") || clean.starts_with("https://") {
                return Some(clean.to_owned());
            }
        }
    }
    None
}

fn extract_display_host(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    rest.split('/')
        .next()
        .unwrap_or(url)
        .split(':')
        .next()
        .unwrap_or(url)
        .to_ascii_lowercase()
}
