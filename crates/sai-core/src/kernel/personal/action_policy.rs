//! 【个人助手】【动作审核】将实际参数、工作区和运行职责合并为执行前的最终判断。

use super::guard::{extract_outbound_url, extract_target_summary};
use super::{
    BotExecutionGuard, BotPermissionMode, BotRunProfile, IrreversibleAction, PolicyAction,
    PolicyDecision, ToolCheckRequest,
};
use crate::kernel::tools::{
    KernelTool, ToolRisk, bot_shell, path_guard::resolve_safe_write_path, resolve_tool_path,
};
use chrono::Utc;
use serde_json::Value;
use std::path::{Path, PathBuf};

/// 【个人助手】【策略拒绝】接收原因，返回不可由审批放行的裁决。
fn deny(reason: impl Into<String>) -> PolicyDecision {
    PolicyDecision::Deny {
        reason: reason.into(),
    }
}

/// 【个人助手】【请求授权】接收原因，返回要求具体操作确认的裁决。
fn ask(reason: &str) -> PolicyDecision {
    PolicyDecision::RequireApproval {
        reason: reason.to_owned(),
        irreversible: None,
    }
}

/// 【个人助手】【文件范围】接收工作目录与目标，解析现有路径及符号链接；无法确定范围时保守处理。
fn target_path(cwd: &Path, raw: &str) -> Option<PathBuf> {
    let path = resolve_tool_path(cwd, raw);
    crate::paths::canonicalize_clean(&path)
        .ok()
        .or_else(|| resolve_safe_write_path(cwd, raw).ok())
}

/// 【个人助手】【受保护文件】传入规范路径，判断是否包含个人配置、凭据或仓库控制文件。
fn protected(path: &Path) -> bool {
    path.components().any(|part| {
        let name = part.as_os_str().to_string_lossy().to_ascii_lowercase();
        matches!(
            name.as_str(),
            ".ssh"
                | ".gnupg"
                | ".aws"
                | ".netrc"
                | ".npmrc"
                | ".git"
                | ".sai"
                | "secrets.vault.json"
                | "bot.json"
                | "id_rsa"
                | "id_ed25519"
                | "credentials.json"
        ) || name == ".env"
            || name.starts_with(".env.")
    })
}

impl BotExecutionGuard {
    /// 【个人助手】【工作区边界】接收当前工作目录和规范路径，返回是否位于显式授权范围内。
    pub(crate) fn inside(&self, cwd: &Path, path: &Path) -> bool {
        if self.workspaces.is_empty() {
            return crate::paths::canonicalize_clean(cwd)
                .is_ok_and(|p| p.parent().is_some() && path.starts_with(p));
        }
        self.workspaces.iter().any(|root| {
            crate::paths::canonicalize_clean(root)
                .is_ok_and(|r| r.parent().is_some() && path.starts_with(r))
        })
    }

    /// 【个人助手】【本地命令】接收当前工作目录，判断本轮是否允许使用所有者的真实工作区。
    pub(crate) fn direct_shell(&self, cwd: &Path) -> bool {
        self.owner_request
            && !self.unattended
            && self.run_profile == BotRunProfile::Interactive
            && matches!(
                self.policy.mode,
                BotPermissionMode::AcceptEdits | BotPermissionMode::FullAccess
            )
            && crate::paths::canonicalize_clean(cwd).is_ok_and(|path| self.inside(cwd, &path))
    }

    /// 【个人助手】【动作审核】接收运行目录、会话、工具和实际参数，返回允许、等待审批或硬拒绝。
    pub(crate) fn assess(
        &self,
        cwd: &Path,
        sid: &str,
        tool: &dyn KernelTool,
        args: &Value,
    ) -> PolicyDecision {
        let name = tool.name();
        // 【个人助手】【自我管理】先校验当前输入来源和字段，非法操作不得进入审批
        if matches!(name, "bot_self" | "bot_items")
            && let Err(error) = super::self_profile::checked_target(self, name, args)
        {
            return deny(error.to_string());
        }
        let target = extract_target_summary(name, args);
        let url = extract_outbound_url(name, args);
        let risk = tool.effective_risk(args);
        let interactive = self.run_profile == BotRunProfile::Interactive;
        let acl = &self.policy;
        // 1. 运行画像、用户拒绝、只读模式和受保护配置优先于所有临时授权
        let mut decision = acl.evaluate(&ToolCheckRequest {
            tool_name: name,
            risk,
            target_summary: &target,
            outbound_url: url.as_deref(),
            run_profile: self.run_profile,
            session_id: Some(sid),
            routine_id: self.routine_id.as_deref(),
            now: Utc::now(),
        });
        if matches!(decision, PolicyDecision::Deny { .. }) {
            return decision;
        }
        if self.unattended && name == "bash" && args["is_daemon"] == true {
            return deny("本地计划不托管常驻命令，请在交互会话中启动");
        }
        if self.unattended && matches!(name, "ask_user" | "worker") {
            return deny("无人值守任务不能等待实时输入或控制子代理");
        }
        if name == "reload_config" || (name == "worker" && !interactive) {
            return deny("当前 Bot 不能修改运行配置或从巡检任务派生子代理");
        }
        if name == "bash"
            && [
                "secrets.vault.json",
                "bot.json",
                "/etc/sudoers",
                "/etc/passwd",
                "/etc/shadow",
                "/etc/ssh/",
                "sudo ",
                "doas ",
                "pkexec ",
            ]
            .iter()
            .any(|needle| target.to_ascii_lowercase().contains(needle))
        {
            return deny("禁止通过命令更改权限或系统配置");
        }
        let mut paths = Vec::new();
        let mut deletion = false;
        match name {
            "apply_patch" => match crate::kernel::tools::apply_patch::review_paths(args) {
                Ok((targets, removes)) => {
                    paths = targets;
                    deletion = removes;
                }
                Err(reason) => return deny(reason),
            },
            "read" => paths.extend(crate::kernel::tools::read::permission_targets(args)),
            "ls" | "find" | "grep" | "write" | "edit" => {
                paths.push(args["path"].as_str().unwrap_or(".").to_owned())
            }
            "worker" if args["action"] == "spawn" => {
                paths.push(args["cwd"].as_str().unwrap_or(".").to_owned())
            }
            _ => {}
        }
        for raw in paths {
            let Some(path) = target_path(cwd, &raw) else {
                return deny("无法确认目标文件范围");
            };
            if protected(&path)
                || self
                    .state_root
                    .as_ref()
                    .is_some_and(|p| path.starts_with(p))
            {
                return deny("Bot 无权访问个人配置或授权数据");
            }
            if acl
                .rules
                .iter()
                .any(|r| r.action == PolicyAction::Deny && r.matches(name, &path.to_string_lossy()))
            {
                return deny("目标路径命中禁止规则");
            }
            if !self.inside(cwd, &path) {
                if !interactive || !matches!(name, "read" | "ls" | "find" | "grep") {
                    return deny("写入、巡检和子代理工作目录必须位于授权工作区内");
                }
                decision = ask("读取工作区以外的内容需要单独授权");
            }
        }
        if deletion {
            return PolicyDecision::RequireApproval {
                reason: "删除或移动文件需要单次授权".into(),
                irreversible: Some(IrreversibleAction::Delete),
            };
        }
        if let PolicyDecision::RequireApproval {
            irreversible: Some(_),
            ..
        } = decision
        {
            return decision;
        }
        if acl
            .rules
            .iter()
            .any(|r| r.action == PolicyAction::Ask && r.matches(name, &target))
        {
            return ask("此操作需要用户确认");
        }
        // 【个人助手】【后台权限】普通定时任务只自动读取，写入和执行均需要用户确认
        if self.unattended && risk.is_mutating() {
            return ask("后台任务需要确认后才能写入文件或执行命令");
        }
        // 2. 区分本地受限动作和需要宿主权限的调用；系统权限不可由模型自行指定
        if name == "bash" {
            // 先处理出站策略，不能用本地权限覆盖未知目标的审批
            if let Some(url) = &url {
                let access = acl.egress.check_url(url);
                if access != PolicyDecision::Allow {
                    return access;
                }
            }
            if self.direct_shell(cwd) {
                return PolicyDecision::Allow;
            }
            if bot_shell::eligible(args, cwd)
                && crate::paths::canonicalize_clean(cwd).is_ok_and(|p| self.inside(cwd, &p))
            {
                return PolicyDecision::Allow;
            }
            return ask("当前请求需要确认后才能在本机执行命令");
        }
        if name == "worker" {
            let action = args["action"]
                .as_str()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            // 2. 【个人助手】【Worker编排】所有者交办的前台任务由 Bot 自主维护 Worker 生命周期
            if self.owner_request
                && !self.unattended
                && interactive
                && (self.policy.mode == BotPermissionMode::FullAccess
                    || (self.policy.mode == BotPermissionMode::AcceptEdits && action == "detach"))
                && matches!(action.as_str(), "attach" | "detach" | "merge")
            {
                return PolicyDecision::Allow;
            }
            if action == "spawn" {
                if args["acp"].as_str().is_some_and(|s| s != "builtin") {
                    return ask("外部后端使用独立的执行环境，需逐次授权");
                }
                return PolicyDecision::Allow;
            }
            if matches!(action.as_str(), "attach" | "detach" | "merge") {
                return ask("接管、移交会话或合并工作目录需要确认");
            }
        }
        if interactive && risk == ToolRisk::Interactive && url.is_none() {
            return PolicyDecision::Allow;
        }
        decision
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kernel::personal::{
        AutomationKind, BotConfig, BotRuntimeScheduler, BotStore, InboxStore, SecretsBroker,
    };
    use crate::kernel::tools::{
        apply_patch::ApplyPatchTool, bash::BashTool, read::ReadTool, write::WriteTool,
    };
    use serde_json::json;

    /// 【个人助手】【范围测试】无参数，验证本地新建、目录边界、明确拒绝与高风险操作的优先级。
    #[test]
    fn checks_the_action_before_allowing_workspace_tools() {
        let root = std::env::temp_dir().join(format!("sai-policy-{:x}", rand::random::<u64>()));
        let work = root.join("project");
        let state = root.join("state");
        std::fs::create_dir_all(&work).unwrap();
        std::fs::write(root.join("outside"), "outside").unwrap();
        let scheduler = BotRuntimeScheduler::new(
            BotStore::new(state.join("bots")),
            InboxStore::new(state.join("inbox.json")),
            SecretsBroker::new(state.join("vault.json")),
        );
        let mut config = BotConfig::new_workspace("demo", "Demo", "").unwrap();
        config.policy_rules.push(super::super::PolicyRule {
            id: "deny".into(),
            tool_pattern: "read".into(),
            target_contains: Some("restricted-test-file".into()),
            action: PolicyAction::Deny,
            reason: "禁止".into(),
        });
        let profile = scheduler.bots.create_bot(config, "", "").unwrap();
        let guard = scheduler.build_guard_for_run(&profile, AutomationKind::Routine, None, false);
        let check =
            |tool: &dyn KernelTool, args: Value| guard.assess(&work, "bot_demo", tool, &args);
        assert_eq!(
            check(&WriteTool, json!({"path":"file"})),
            PolicyDecision::Allow
        );
        // 1. 【个人助手】【路径比较】已存在和待创建的目标应使用一致的目录边界
        std::fs::write(work.join("existing"), "test").unwrap();
        assert_eq!(
            check(&WriteTool, json!({"path":"existing"})),
            PolicyDecision::Allow
        );
        assert!(matches!(
            check(&ReadTool, json!({"path":"../state/bots/demo/SOUL.md"})),
            PolicyDecision::Deny { .. }
        ));
        assert!(matches!(
            check(&WriteTool, json!({"path":"../other"})),
            PolicyDecision::Deny { .. }
        ));
        assert!(matches!(
            check(&ReadTool, json!({"path":"restricted-test-file"})),
            PolicyDecision::Deny { .. }
        ));
        assert!(matches!(
            check(&ReadTool, json!({"path":"../outside"})),
            PolicyDecision::RequireApproval { .. }
        ));
        assert!(matches!(
            check(&WriteTool, json!({"path":"bot.json"})),
            PolicyDecision::Deny { .. }
        ));
        assert!(matches!(
            check(
                &ApplyPatchTool,
                json!({"patch":"*** Begin Patch\n*** Delete File: file\n*** End Patch"})
            ),
            PolicyDecision::RequireApproval { .. }
        ));
        assert!(matches!(
            check(
                &BashTool::default(),
                json!({"command":"git push origin main"})
            ),
            PolicyDecision::RequireApproval { .. }
        ));
        assert_eq!(
            check(&BashTool::default(), json!({"command":"pwd; ls"})),
            PolicyDecision::Allow
        );
        // 2. 相同 Bot 的后台任务不得继承交互式自动编辑，也不能停在输入表单
        let background = scheduler.build_guard_for_run(
            &profile,
            AutomationKind::Routine,
            Some("daily".into()),
            true,
        );
        let assess =
            |tool: &dyn KernelTool, args: Value| background.assess(&work, "bg", tool, &args);
        assert_eq!(
            assess(&ReadTool, json!({"path":"file"})),
            PolicyDecision::Allow
        );
        assert!(matches!(
            assess(&WriteTool, json!({"path":"file"})),
            PolicyDecision::RequireApproval { .. }
        ));
        assert!(matches!(
            assess(&BashTool::default(), json!({"command":"pwd"})),
            PolicyDecision::RequireApproval { .. }
        ));
        assert!(matches!(
            assess(&crate::kernel::tools::interactive::AskUserTool, json!({})),
            PolicyDecision::Deny { .. }
        ));
        assert!(matches!(
            assess(
                &crate::kernel::tools::worker::WorkerTool,
                json!({"action":"spawn"})
            ),
            PolicyDecision::Deny { .. }
        ));
        let _ = std::fs::remove_dir_all(root);
    }

    /// 【个人助手】【Worker编排权限】验证所有者交办的前台任务可自主维护 Worker，后台任务仍禁止控制子代理。
    #[test]
    fn owner_task_manages_worker_lifecycle_without_needs_you() {
        let root =
            std::env::temp_dir().join(format!("sai-worker-policy-{:x}", rand::random::<u64>()));
        let work = root.join("project");
        let state = root.join("state");
        std::fs::create_dir_all(&work).unwrap();
        let scheduler = BotRuntimeScheduler::new(
            BotStore::new(state.join("bots")),
            InboxStore::new(state.join("inbox.json")),
            SecretsBroker::new(state.join("vault.json")),
        );
        let mut config = BotConfig::new_workspace("coordinator", "Coordinator", "").unwrap();
        config.permission_mode = BotPermissionMode::FullAccess;
        let profile = scheduler.bots.create_bot(config, "", "").unwrap();
        let guard = scheduler.build_guard_for_run(&profile, AutomationKind::Routine, None, false);
        let tool = crate::kernel::tools::worker::WorkerTool;
        for action in ["attach", "detach", "merge", "send", "cancel", "close"] {
            assert_eq!(
                guard.assess(
                    &work,
                    "bot_coordinator",
                    &tool,
                    &json!({"action": action, "target": "wa-1"}),
                ),
                PolicyDecision::Allow,
                "owner task should manage worker action {action}"
            );
        }
        let mut restricted = guard.clone();
        let detach = json!({"action":"detach","target":"wa-1"});
        restricted.owner_request = false;
        assert_ne!(
            restricted.assess(&work, "bot_coordinator", &tool, &detach),
            PolicyDecision::Allow
        );
        restricted.owner_request = true;
        restricted.policy.mode = BotPermissionMode::Ask;
        assert_ne!(
            restricted.assess(&work, "bot_coordinator", &tool, &detach),
            PolicyDecision::Allow
        );
        restricted.policy.mode = BotPermissionMode::AcceptEdits;
        assert_eq!(
            restricted.assess(&work, "bot_coordinator", &tool, &detach),
            PolicyDecision::Allow
        );
        let mut background = scheduler.build_guard_for_run(
            &profile,
            AutomationKind::Routine,
            Some("nightly".into()),
            true,
        );
        background.owner_request = false;
        assert!(matches!(
            background.assess(
                &work,
                "bot_coordinator",
                &tool,
                &json!({"action": "detach", "target": "wa-1"}),
            ),
            PolicyDecision::Deny { .. }
        ));
        let _ = std::fs::remove_dir_all(root);
    }
}
