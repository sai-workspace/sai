//! 【Personal Agent】【安全策略与出站门禁】融合 Orca Bots 硬隔离运行配置与 OrcaBot 纵深防御：
//! - `BotRunProfile` 在内核执行层强制区分常规交互、只读巡检（`LookAroundReadOnly`）与零工具记忆整理（`MemoryUpkeepToolFree`）；
//! - 声明式规则引擎（`Allow` / `Ask` / `Deny`）叠加不可逆动作硬门禁与作用域授权（`Once` / `Session` / `Routine` / `Ttl`）；
//! - `EgressPolicy` 校验后台任务的外部网络目标域名，阻断未知域名的静默数据外泄。

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::kernel::tools::ToolRisk;

/// Bot 常规会话默认权限模式（旧配置及导入默认使用 `Ask`，本地新建采用工作区编辑模式）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BotPermissionMode {
    /// 仅允许只读与检索工具，写/执行工具一律拒绝
    ReadOnly,
    /// 旧配置及导入的 Bot 默认需要审批写入、宿主命令及外部动作
    #[default]
    Ask,
    /// 工作区内编辑和所有者的常规 Bash 直接执行，保留高风险操作和出站审批
    AcceptEdits,
    /// 常规工作区工具放行，但不可逆高危动作与未授权 Egress 仍受硬门禁约束
    FullAccess,
}

/// 内核执行层硬强制的运行画像（严禁仅依赖系统提示词约束）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BotRunProfile {
    /// 常规对话或 Worktree Worker 执行
    #[default]
    Interactive,
    /// 只读巡检（`Look around`）：仅允许 `Read` / `Search`，拒绝全部写入、执行与交互工具
    LookAroundReadOnly,
    /// 夜间/空闲记忆整理（`Memory upkeep`）：禁止调用任何工具，仅允许纯文本推理产出新记忆
    MemoryUpkeepToolFree,
}

impl BotRunProfile {
    /// 判断在当前运行画像下是否允许调用给定风险级别的工具。
    ///
    /// 参数:
    /// - `risk`: 工具风险分类
    ///
    /// 返回:
    /// - 允许调用返回 `true`，被运行画像硬屏蔽返回 `false`
    pub const fn allows_tool_risk(self, risk: ToolRisk) -> bool {
        match self {
            Self::Interactive => true,
            Self::LookAroundReadOnly => matches!(risk, ToolRisk::Read | ToolRisk::Search),
            Self::MemoryUpkeepToolFree => false,
        }
    }
}

/// 不可逆或高风险动作分类（无论默认模式为何，未命中明确授权时必须人工审批）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IrreversibleAction {
    /// 删除文件、分支或持久化数据
    Delete,
    /// 向远端仓库推送或强制覆盖历史
    GitPush,
    /// 向外部人员/群聊/邮件/PR 发送公开或不可撤回消息
    ExternalSend,
    /// 涉及资金支出或购买动作
    Payment,
    /// 读取或修改凭据、密钥与认证配置
    CredentialAccess,
}

impl IrreversibleAction {
    /// 根据工具名与调用参数文本启发式识别是否命中不可逆高风险动作。
    ///
    /// 参数:
    /// - `tool_name`: 工具名称
    /// - `target_summary`: 参数摘要或待执行命令行文本
    ///
    /// 返回:
    /// - 若命中不可逆高危特征返回对应类别，否则返回 `None`
    pub fn detect(tool_name: &str, target_summary: &str) -> Option<Self> {
        let tool = tool_name.trim().to_ascii_lowercase();
        let text = target_summary.to_ascii_lowercase();

        // 1. 显式外发、支付与凭据类工具直接命中
        if tool.contains("send_email")
            || tool.contains("send_message")
            || tool == crate::kernel::tools::im::SEND_FILE_TOOL_NAME
            || tool.contains("post_comment")
            || tool.contains("publish")
        {
            return Some(Self::ExternalSend);
        }
        if tool.contains("pay") || tool.contains("checkout") || tool.contains("purchase") {
            return Some(Self::Payment);
        }
        if text.contains("secrets.vault")
            || text.contains(".ssh/id_")
            || text.contains(".aws/credentials")
            || text.contains(".netrc")
        {
            return Some(Self::CredentialAccess);
        }

        // 2. Shell / Bash 命令进一步检测删除与远端推送
        if matches!(tool.as_str(), "bash" | "shell" | "exec") {
            if text.contains("git push") || text.contains("git push ") {
                return Some(Self::GitPush);
            }
            if contains_shell_delete(&text) {
                return Some(Self::Delete);
            }
        }
        None
    }
}

/// 单条声明式权限规则的裁决结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PolicyAction {
    Allow,
    Ask,
    Deny,
}

/// 用户或管理员定义的单条声明式权限规则。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyRule {
    /// 规则唯一标识
    pub id: String,
    /// 匹配的工具名模式（支持 `*` 全匹配或 `prefix*` 前缀通配）
    pub tool_pattern: String,
    /// 可选的目标/参数子串匹配（留空表示不限目标）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_contains: Option<String>,
    /// 命中规则后的策略动作
    pub action: PolicyAction,
    /// 规则说明（展示于审批卡片与审计日志）
    #[serde(default)]
    pub reason: String,
}

impl PolicyRule {
    /// 判断规则是否匹配给定的工具名与目标摘要。
    ///
    /// 参数:
    /// - `tool_name`: 工具名
    /// - `target_summary`: 参数或路径摘要
    ///
    /// 返回:
    /// - 命中规则返回 `true`
    pub fn matches(&self, tool_name: &str, target_summary: &str) -> bool {
        let pat = self.tool_pattern.trim();
        let tool_ok = if pat == "*" {
            true
        } else if let Some(prefix) = pat.strip_suffix('*') {
            tool_name.starts_with(prefix)
        } else {
            tool_name == pat
        };
        if !tool_ok {
            return false;
        }
        match self.target_contains.as_deref() {
            Some(sub) if !sub.is_empty() => target_summary
                .to_ascii_lowercase()
                .contains(&sub.to_ascii_lowercase()),
            _ => true,
        }
    }
}

/// 用户审批后授予的作用域类型（覆盖单次、会话、例行任务与限时授权）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GrantScope {
    /// 仅放行本次调用
    Once,
    /// 在指定会话内持续有效
    Session { session_id: String },
    /// 在指定例行任务内持续有效
    Routine { routine_id: String },
    /// 在截止时间前有效
    TimeBounded { expires_at: DateTime<Utc> },
}

/// 已生效的一条作用域授权记录。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScopedGrant {
    pub id: String,
    pub tool_pattern: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_contains: Option<String>,
    pub scope: GrantScope,
    pub granted_at: DateTime<Utc>,
}

impl ScopedGrant {
    /// 判断该授权在指定上下文与当前时刻是否有效。
    ///
    /// 参数:
    /// - `tool_name`: 工具名
    /// - `target_summary`: 参数或目标摘要
    /// - `session_id`: 当前会话 ID（可选）
    /// - `routine_id`: 当前例行任务 ID（可选）
    /// - `now`: 当前 UTC 时间
    ///
    /// 返回:
    /// - 有效命中返回 `true`
    pub fn matches(
        &self,
        tool_name: &str,
        target_summary: &str,
        session_id: Option<&str>,
        routine_id: Option<&str>,
        now: DateTime<Utc>,
    ) -> bool {
        let rule = PolicyRule {
            id: self.id.clone(),
            tool_pattern: self.tool_pattern.clone(),
            target_contains: self.target_contains.clone(),
            action: PolicyAction::Allow,
            reason: String::new(),
        };
        if !rule.matches(tool_name, target_summary) {
            return false;
        }
        match &self.scope {
            // 【个人助手】【授权消费】一次性许可只由收件箱按动作编号原子消费，不能作为长期模式
            GrantScope::Once => false,
            GrantScope::Session { session_id: sid } => {
                !sid.starts_with("bot_")
                    && !sid.starts_with("bot:")
                    && !sid.is_empty()
                    && session_id == Some(sid.as_str())
            }
            GrantScope::Routine { routine_id: rid } => routine_id == Some(rid.as_str()),
            GrantScope::TimeBounded { expires_at } => self.granted_at <= now && now < *expires_at,
        }
    }
}

/// 后台无人值守任务的出站网络域名策略（对标 OrcaBot Egress 防火墙）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EgressPolicy {
    /// 是否启用出站域名检查（后台任务建议默认开启）
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// 允许直接访问的域名后缀白名单（如 `github.com`、`api.github.com`、`docs.rs`）
    #[serde(default)]
    pub allow_domains: Vec<String>,
    /// 强制拒绝的域名黑名单
    #[serde(default)]
    pub deny_domains: Vec<String>,
    /// 遇到未列明域名时的默认策略（默认 `Ask`，进入 `Needs You` 审批）
    #[serde(default = "default_egress_unknown")]
    pub unknown_action: PolicyAction,
}

impl Default for EgressPolicy {
    fn default() -> Self {
        Self {
            enabled: true,
            allow_domains: vec![
                "github.com".to_owned(),
                "api.github.com".to_owned(),
                "docs.rs".to_owned(),
                "crates.io".to_owned(),
            ],
            deny_domains: Vec::new(),
            unknown_action: PolicyAction::Ask,
        }
    }
}

impl EgressPolicy {
    /// 校验目标 URL 或主机名是否符合当前出站策略。
    ///
    /// 参数:
    /// - `url_or_host`: 目标网址或域名
    ///
    /// 返回:
    /// - 策略裁决结果（放行、待审批或拒绝）
    pub fn check_url(&self, url_or_host: &str) -> PolicyDecision {
        if !self.enabled {
            return PolicyDecision::Allow;
        }
        let Some(host) = extract_host(url_or_host) else {
            return PolicyDecision::Deny {
                reason: format!("无法解析出站目标域名：{url_or_host}"),
            };
        };
        // 2. 黑名单最高优先级拒绝
        if self.deny_domains.iter().any(|d| domain_matches(&host, d)) {
            return PolicyDecision::Deny {
                reason: format!("出站域名 {host} 命中安全黑名单"),
            };
        }
        // 3. 白名单直接放行
        if self.allow_domains.iter().any(|d| domain_matches(&host, d)) {
            return PolicyDecision::Allow;
        }
        // 4. 未知域名按配置决策（默认进入 Needs You 审批）
        match self.unknown_action {
            PolicyAction::Allow => PolicyDecision::Allow,
            PolicyAction::Ask => PolicyDecision::RequireApproval {
                reason: format!("未授权出站域名 {host}，需人工确认放行"),
                irreversible: None,
            },
            PolicyAction::Deny => PolicyDecision::Deny {
                reason: format!("出站域名 {host} 不在白名单中"),
            },
        }
    }
}

/// 策略引擎评估请求载荷。
#[derive(Debug, Clone)]
pub struct ToolCheckRequest<'a> {
    pub tool_name: &'a str,
    pub risk: ToolRisk,
    pub target_summary: &'a str,
    pub outbound_url: Option<&'a str>,
    pub run_profile: BotRunProfile,
    pub session_id: Option<&'a str>,
    pub routine_id: Option<&'a str>,
    pub now: DateTime<Utc>,
}

/// 策略引擎最终裁决结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PolicyDecision {
    /// 允许执行
    Allow,
    /// 需要人工确认（在后台任务中应投递至 `Needs You` 收件箱）
    RequireApproval {
        reason: String,
        irreversible: Option<IrreversibleAction>,
    },
    /// 硬拒绝执行
    Deny { reason: String },
}

/// 组合默认权限模式、自定义规则、作用域授权与 Egress 策略的统一裁决引擎。
#[derive(Debug, Clone, Default)]
pub struct PolicyEngine {
    pub mode: BotPermissionMode,
    pub rules: Vec<PolicyRule>,
    pub grants: Vec<ScopedGrant>,
    pub egress: EgressPolicy,
}

impl PolicyEngine {
    /// 按严格安全优先级评估一次工具调用：
    /// 1. `BotRunProfile` 硬运行画像限制（只读巡检 / 零工具整理）；
    /// 2. 显式 `Deny` 规则；
    /// 3. Egress 出站域名检查（若携带外部 URL）；
    /// 4. 不可逆高风险动作硬门禁（除非命中有效 `ScopedGrant`）；
    /// 5. 有效 `ScopedGrant` 与显式 `Allow` / `Ask` 规则；
    /// 6. 按 `BotPermissionMode` 与 `ToolRisk` 回落默认裁决。
    ///
    /// 参数:
    /// - `req`: 工具校验请求上下文
    ///
    /// 返回:
    /// - 最终策略裁决 [`PolicyDecision`]
    pub fn evaluate(&self, req: &ToolCheckRequest<'_>) -> PolicyDecision {
        // 1. 运行画像硬边界：不可被任何规则或提示词绕过
        if !req.run_profile.allows_tool_risk(req.risk) {
            return PolicyDecision::Deny {
                reason: format!(
                    "运行画像 {:?} 禁止调用风险级别为 {:?} 的工具 {}",
                    req.run_profile, req.risk, req.tool_name
                ),
            };
        }

        if self.mode == BotPermissionMode::ReadOnly && req.risk.is_mutating() {
            return PolicyDecision::Deny {
                reason: "只读权限禁止修改和执行命令".into(),
            };
        }
        // 2. 显式 Deny 规则最高优先
        if let Some(deny) = self.rules.iter().find(|r| {
            r.action == PolicyAction::Deny && r.matches(req.tool_name, req.target_summary)
        }) {
            return PolicyDecision::Deny {
                reason: if deny.reason.is_empty() {
                    format!("命中拒绝规则 {}", deny.id)
                } else {
                    deny.reason.clone()
                },
            };
        }

        // 3. Egress 出站域名门禁
        if let Some(url) = req.outbound_url {
            match self.egress.check_url(url) {
                PolicyDecision::Allow => {}
                other => return other,
            }
        }

        let has_grant = self.grants.iter().any(|g| {
            g.matches(
                req.tool_name,
                req.target_summary,
                req.session_id,
                req.routine_id,
                req.now,
            )
        });

        // 4. 不可逆高风险动作硬门禁：无显式作用域授权时一律要求人工确认
        if let Some(irrev) = IrreversibleAction::detect(req.tool_name, req.target_summary) {
            return PolicyDecision::RequireApproval {
                reason: format!("检测到不可逆高风险动作 ({irrev:?})，需人工确认"),
                irreversible: Some(irrev),
            };
        }

        // 5. 已授权作用域或自定义规则
        if has_grant {
            return PolicyDecision::Allow;
        }
        if let Some(rule) = self
            .rules
            .iter()
            .find(|r| r.matches(req.tool_name, req.target_summary))
        {
            return match rule.action {
                PolicyAction::Allow => PolicyDecision::Allow,
                PolicyAction::Ask => PolicyDecision::RequireApproval {
                    reason: if rule.reason.is_empty() {
                        format!("命中人工审批规则 {}", rule.id)
                    } else {
                        rule.reason.clone()
                    },
                    irreversible: None,
                },
                PolicyAction::Deny => PolicyDecision::Deny {
                    reason: rule.reason.clone(),
                },
            };
        }

        // 6. 默认权限模式回落
        match self.mode {
            BotPermissionMode::ReadOnly => {
                if matches!(req.risk, ToolRisk::Read | ToolRisk::Search) {
                    PolicyDecision::Allow
                } else {
                    PolicyDecision::Deny {
                        reason: format!("只读模式禁止执行工具 {}", req.tool_name),
                    }
                }
            }
            BotPermissionMode::Ask => {
                if matches!(req.risk, ToolRisk::Read | ToolRisk::Search) {
                    PolicyDecision::Allow
                } else {
                    PolicyDecision::RequireApproval {
                        reason: format!(
                            "工具 {} 具有 {:?} 风险，默认需人工审批",
                            req.tool_name, req.risk
                        ),
                        irreversible: None,
                    }
                }
            }
            BotPermissionMode::AcceptEdits => {
                if matches!(
                    req.risk,
                    ToolRisk::Read | ToolRisk::Search | ToolRisk::Edit | ToolRisk::Write
                ) {
                    PolicyDecision::Allow
                } else {
                    PolicyDecision::RequireApproval {
                        reason: format!("工具 {} 需执行外部命令或交互，需人工审批", req.tool_name),
                        irreversible: None,
                    }
                }
            }
            BotPermissionMode::FullAccess => PolicyDecision::Allow,
        }
    }
}

fn default_true() -> bool {
    true
}

fn default_egress_unknown() -> PolicyAction {
    PolicyAction::Ask
}

/// 识别常见 Shell 删除命令特征（用于触发 `IrreversibleAction::Delete` 硬门禁）。
fn contains_shell_delete(lower_cmd: &str) -> bool {
    let tokens: Vec<&str> = lower_cmd
        .split(|c: char| c.is_whitespace() || matches!(c, ';' | '&' | '|'))
        .filter(|s| !s.is_empty())
        .collect();
    for (idx, tok) in tokens.iter().enumerate() {
        if matches!(*tok, "rm" | "rmdir" | "del" | "erase" | "shred") {
            return true;
        }
        if *tok == "git"
            && matches!(tokens.get(idx + 1).copied(), Some("clean" | "reset"))
            && tokens.get(idx + 2..).is_some_and(|rest| {
                rest.iter()
                    .any(|a| *a == "-fd" || *a == "-fdx" || *a == "--hard")
            })
        {
            return true;
        }
    }
    false
}

/// 从 URL 或 `host:port` 字符串中提取小写域名。
fn extract_host(input: &str) -> Option<String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return None;
    }
    let without_scheme = trimmed.split_once("://").map_or(trimmed, |(_, rest)| rest);
    let authority = without_scheme.split('/').next()?;
    let without_userinfo = authority.rsplit('@').next()?;
    let host = if without_userinfo.starts_with('[') {
        without_userinfo.trim_start_matches('[').split(']').next()?
    } else {
        without_userinfo.split(':').next()?
    };
    let clean = host.trim().trim_end_matches('.').to_ascii_lowercase();
    (!clean.is_empty()).then_some(clean)
}

/// 判断主机名 `host` 是否精确匹配规则域名 `pattern` 或为其子域名。
fn domain_matches(host: &str, pattern: &str) -> bool {
    let p = pattern
        .trim()
        .trim_start_matches("*.")
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if p.is_empty() {
        return false;
    }
    host == p || host.ends_with(&format!(".{p}"))
}
