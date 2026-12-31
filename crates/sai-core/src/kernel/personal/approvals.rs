//! 【个人助手】【异步授权】保存待执行的原始调用，原子认领单次审批。临时授权严格绑定相同的操作和目录。

use super::inbox::generate_inbox_id;
use super::{
    BotExecutionGuard, GrantScope, InboxResolutionKind as Decision, InboxStore, NeedsYouItem,
    NeedsYouStatus,
};
use anyhow::{Result, ensure};
use chrono::{Duration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};

/// 【个人助手】【目标快照】规范路径及可选的文件长度、修改时间戳
type TargetSnapshot = (PathBuf, Option<(u64, u128)>);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingAction {
    pub tool: String,
    pub args: Value,
    pub cwd: PathBuf,
    pub task: String,
    pub profile: super::BotRunProfile,
    pub routine: Option<String>,
    pub single: bool,
    pub claimed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) self_target: Option<PathBuf>,
    targets: Vec<TargetSnapshot>,
}

impl PendingAction {
    /// 【个人助手】【冻结操作】接收当前权限、目录、工具、参数和风险标记，返回可用于后续核对的请求。
    pub(crate) fn new(
        guard: &BotExecutionGuard,
        cwd: &Path,
        tool: &str,
        args: &Value,
        high_risk: bool,
    ) -> Result<Self> {
        let raw = serde_json::to_string(args)?;
        ensure!(
            guard.secrets.redact_output(&raw) == raw,
            "参数包含敏感信息，未保存本次请求"
        );
        let cwd = crate::paths::canonicalize_clean(cwd)?;
        let mut action = Self {
            tool: tool.into(),
            args: args.clone(),
            cwd,
            task: guard.task_key.clone(),
            profile: guard.run_profile,
            routine: guard.routine_id.clone(),
            single: high_risk
                || (guard.unattended && matches!(tool, "edit" | "write"))
                || !matches!(
                    tool,
                    "read" | "find" | "grep" | "ls" | "web_fetch" | "web_search" | "edit" | "write"
                ),
            claimed: false,
            self_target: matches!(tool, "bot_self" | "bot_items")
                .then(|| super::self_profile::checked_target(guard, tool, args))
                .transpose()?,
            targets: Vec::new(),
        };
        action.targets = action.snapshot()?;
        Ok(action)
    }

    /// 【个人助手】【目标快照】无参数，返回规范文件路径和修改标记，防止审批期间链接改向或文件变化。
    fn snapshot(&self) -> Result<Vec<TargetSnapshot>> {
        let paths = match self.tool.as_str() {
            "bot_self" | "bot_items" => {
                let target = self
                    .self_target
                    .as_ref()
                    .ok_or_else(|| anyhow::anyhow!("缺少档案快照"))?;
                vec![target.to_string_lossy().into_owned()]
            }
            "apply_patch" => {
                crate::kernel::tools::apply_patch::review_paths(&self.args)
                    .map_err(anyhow::Error::msg)?
                    .0
            }
            "read" => crate::kernel::tools::read::permission_targets(&self.args),
            "write" | "edit" | "ls" | "find" | "grep" => {
                vec![self.args["path"].as_str().unwrap_or(".").to_string()]
            }
            _ => Vec::new(),
        };
        paths
            .into_iter()
            .map(|raw| {
                let p = crate::kernel::tools::resolve_tool_path(&self.cwd, &raw);
                let path = p
                    .canonicalize()
                    .or_else(|_| {
                        crate::kernel::tools::path_guard::resolve_safe_write_path(&self.cwd, &raw)
                    })
                    .map_err(anyhow::Error::msg)?;
                let stamp = path.metadata().ok().and_then(|m| {
                    Some((
                        m.len(),
                        m.modified()
                            .ok()?
                            .duration_since(std::time::UNIX_EPOCH)
                            .ok()?
                            .as_nanos(),
                    ))
                });
                Ok((path, stamp))
            })
            .collect()
    }

    /// 【个人助手】【目标复核】无参数，返回审批生效时工作区与文件是否仍对应原来的目标。
    pub fn unchanged(&self) -> bool {
        crate::paths::canonicalize_clean(&self.cwd).is_ok_and(|p| p == self.cwd)
            && self.snapshot().is_ok_and(|s| s == self.targets)
    }

    /// 【个人助手】【显示参数】无参数，优先显示完整命令或文件路径，保留影响操作的附加参数。
    pub fn summary(&self) -> String {
        let mut args = self.args.clone();
        let Some(fields) = args.as_object_mut() else {
            return format!("{}\n{args}", self.tool);
        };
        let (label, key) = match self.tool.as_str() {
            "bash" => ("Bash", "command"),
            "read" => ("读取文件", "path"),
            "write" => ("写入文件", "path"),
            "edit" => ("编辑文件", "path"),
            "web_fetch" => ("访问网址", "url"),
            _ => return format!("{}\n{args}", self.tool),
        };
        let Some(Value::String(target)) = fields.remove(key) else {
            return format!("{}\n{}", self.tool, self.args);
        };
        let mut lines = vec![label.to_string(), target];
        if self.tool == "bash" {
            // 【个人助手】【审批摘要】前台等待由 Bot 固定限制，只显示实际生效的超时和常驻标记
            fields.remove("background");
            fields.remove("wait_seconds");
            if let Some(timeout) = fields.remove("timeout") {
                lines.push(format!("超时上限 {timeout} 秒"));
            }
            if fields.remove("is_daemon") == Some(Value::Bool(true)) {
                lines.push("常驻后台运行".into());
            }
        }
        if !fields.is_empty() {
            lines.push(args.to_string());
        }
        lines.join("\n")
    }

    /// 【个人助手】【批准范围】接收用户选择，核验是否允许本任务或限定时间复用。
    pub(super) fn validate_resolution(&self, decision: &Decision) -> Result<()> {
        match decision {
            Decision::ApproveOnce | Decision::Deny { .. } | Decision::Dismiss => Ok(()),
            Decision::ApproveScoped { scope } if !self.single => {
                let now = Utc::now();
                let valid = match scope {
                    GrantScope::Session { session_id } => {
                        !self.task.is_empty() && *session_id == self.task
                    }
                    GrantScope::Routine { routine_id } => {
                        !routine_id.is_empty() && self.routine.as_ref() == Some(routine_id)
                    }
                    GrantScope::TimeBounded { expires_at } => {
                        *expires_at > now && *expires_at <= now + Duration::hours(1)
                    }
                    GrantScope::Once => false,
                };
                ensure!(valid, "授权范围或有效期不匹配");
                Ok(())
            }
            _ => anyhow::bail!("该申请仅支持单次批准或拒绝"),
        }
    }

    /// 【个人助手】【匹配操作】接收新调用，仅当工具、原始参数、作用目录和目标均相同时返回真。
    fn matches(&self, next: &Self) -> bool {
        self.profile == next.profile
            && self.tool == next.tool
            && self.cwd == next.cwd
            && self.args == next.args
            && self.targets == next.targets
            && self.routine == next.routine
    }
}

impl InboxStore {
    /// 【个人助手】【可选授权】无参数，按申请编号返回可用操作，避免向网页暴露任务标识和存储细节。
    pub fn review_options(&self) -> Result<std::collections::BTreeMap<String, Vec<&'static str>>> {
        let data = self.load_file()?;
        let mut result = std::collections::BTreeMap::new();
        for item in data
            .items
            .iter()
            .filter(|i| i.status == NeedsYouStatus::Pending)
        {
            let Some(action) = data.actions.get(&item.id) else {
                continue;
            };
            let mut options = vec!["approve_once"];
            if !action.single {
                if !action.task.is_empty() {
                    options.push("approve_task");
                }
                options.push("approve_15min");
            }
            result.insert(item.id.clone(), options);
        }
        Ok(result)
    }

    /// 【个人助手】【任务范围】接收条目编号，仅从原申请派生临时授权，拒绝将常驻会话视为一次任务。
    pub fn task_scope(&self, id: &str) -> Result<GrantScope> {
        let data = self.load_file()?;
        let action = data
            .actions
            .get(id)
            .filter(|a| !a.single && !a.task.is_empty())
            .ok_or_else(|| anyhow::anyhow!("该申请不支持任务授权"))?;
        Ok(GrantScope::Session {
            session_id: action.task.clone(),
        })
    }

    /// 【个人助手】【申请授权】接收公开审批记录和私有操作参数，返回新建或复用的编号。已获有效授权时返回空。
    pub(super) fn request_action(
        &self,
        mut item: NeedsYouItem,
        action: PendingAction,
    ) -> Result<Option<String>> {
        let _lock = self.write_lock()?;
        let mut data = self.load_file()?;
        let now = Utc::now();
        for prior in data.items.iter().rev().filter(|p| p.bot_id == item.bot_id) {
            let Some(existing) = data.actions.get(&prior.id) else {
                continue;
            };
            if !existing.matches(&action) || prior.expires_at.is_some_and(|d| d <= now) {
                continue;
            }
            // 【个人助手】【任务归属】未消费的卡片只属于原任务，不能用上一轮的待审操作代替新申请
            if !existing.claimed && existing.task != action.task {
                continue;
            }
            if prior.status == NeedsYouStatus::Pending {
                return Ok(Some(prior.id.clone()));
            }
            if let Some(r) = &prior.resolution {
                if !existing.claimed
                    && matches!(
                        r.kind,
                        Decision::ApproveOnce | Decision::ApproveScoped { .. }
                    )
                {
                    return Ok(Some(prior.id.clone()));
                }
                if let Decision::ApproveScoped { scope } = &r.kind
                    && !action.single
                    && !existing.single
                    && existing.claimed
                {
                    let valid = match scope {
                        GrantScope::Session { session_id } => {
                            !action.task.is_empty() && *session_id == action.task
                        }
                        GrantScope::Routine { routine_id } => {
                            action.routine.as_ref() == Some(routine_id)
                        }
                        GrantScope::TimeBounded { expires_at } => now < *expires_at,
                        GrantScope::Once => false,
                    };
                    if valid {
                        return Ok(None);
                    }
                }
                if !action.task.is_empty() && action.task == existing.task {
                    anyhow::bail!("本次任务中的相同操作已处理，不重复申请或执行");
                }
                break;
            }
        }
        item.id = generate_inbox_id();
        let id = item.id.clone();
        data.actions.insert(id.clone(), action);
        data.items.push(item);
        self.save_file(&data)?;
        Ok(Some(id))
    }

    /// 【个人助手】【读取审批】接收 Bot 标识，返回未结束的操作及其公开申请，不修改状态。
    pub fn bot_actions(&self, bot: &str) -> Result<Vec<(NeedsYouItem, PendingAction)>> {
        let data = self.load_file()?;
        let now = Utc::now();
        Ok(data
            .items
            .iter()
            .filter(|i| i.bot_id == bot && i.expires_at.is_none_or(|d| d > now))
            .filter_map(|item| {
                let action = data.actions.get(&item.id)?;
                (!action.claimed
                    && matches!(
                        item.status,
                        NeedsYouStatus::Pending | NeedsYouStatus::Resolved
                    ))
                .then(|| (item.clone(), action.clone()))
            })
            .collect())
    }

    /// 【个人助手】【认领操作】接收 Bot 和申请编号，原子标记已消费；重复认领、过期或未批准均不执行。
    pub fn claim_action(&self, bot: &str, id: &str) -> Result<Option<PendingAction>> {
        let _lock = self.write_lock()?;
        let mut data = self.load_file()?;
        let Some(item) = data
            .items
            .iter()
            .find(|i| i.bot_id == bot && i.id == id && i.status == NeedsYouStatus::Resolved)
        else {
            return Ok(None);
        };
        let Some(action) = data.actions.get_mut(id) else {
            return Ok(None);
        };
        if action.claimed || item.expires_at.is_some_and(|d| d <= Utc::now()) {
            return Ok(None);
        }
        action.claimed = true;
        let allowed = item.resolution.as_ref().is_some_and(|r| {
            matches!(
                r.kind,
                Decision::ApproveOnce | Decision::ApproveScoped { .. }
            ) && action.validate_resolution(&r.kind).is_ok()
        });
        let result = allowed.then(|| action.clone());
        self.save_file(&data)?;
        Ok(result)
    }
}
