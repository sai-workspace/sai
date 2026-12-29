//! 【个人助手】【命令权限回归】验证个人工作区命令、授权来源及强制审批的优先级。

use super::*;
use crate::kernel::tools::bash::BashTool;
use serde_json::json;
use std::path::PathBuf;

struct Project {
    root: PathBuf,
    guard: BotExecutionGuard,
}

impl Project {
    /// 【个人助手】【工作区样例】无参数，返回带独立配置目录的个人 Bot。
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("sai-bash-{:x}", rand::random::<u64>()));
        let state = root.join("state");
        std::fs::create_dir_all(root.join("work")).unwrap();
        let scheduler = BotRuntimeScheduler::new(
            BotStore::new(state.join("bots")),
            InboxStore::new(state.join("inbox.json")),
            SecretsBroker::new(state.join("vault.json")),
        );
        let config = BotConfig::new_workspace("local", "Local", "").unwrap();
        let profile = scheduler.bots.create_bot(config, "", "").unwrap();
        let mut guard =
            scheduler.build_guard_for_run(&profile, AutomationKind::Routine, None, false);
        guard.task_key = "task".into();
        Self { root, guard }
    }

    /// 【个人助手】【命令预检】传入命令原文，返回和常驻会话一致的审批结果。
    fn check(&self, command: &str) -> BotPreflightOutcome {
        self.guard.preflight_at(
            &self.root.join("work"),
            "bot_local",
            &BashTool::default(),
            &json!({"command":command}),
        )
    }
}

impl Drop for Project {
    /// 【个人助手】【清理样例】无参数，删除本次测试创建的临时目录。
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// 【个人助手】【常规操作】无参数，验证所有者的复合命令、脚本和构建直接执行，不产生审批。
#[test]
fn personal_bash_uses_the_live_workspace_without_review() {
    let project = Project::new();
    assert!(project.guard.direct_shell(&project.root.join("work")));
    for command in [
        "pwd && ls -la",
        "cd src && rg 'hello world' | head -20",
        "printf 'hello' > hello.txt",
        "python3 -c 'print(1+2)'",
        "make test",
        "cargo build --offline",
        "pnpm test && pnpm build",
        "./run.sh",
        "git status --short",
        "sleep 10 && echo done",
    ] {
        assert_eq!(
            project.check(command),
            BotPreflightOutcome::Allow,
            "{command}"
        );
    }
    assert!(
        project
            .guard
            .inbox
            .list_pending_now(None)
            .unwrap()
            .is_empty()
    );
}

/// 【个人助手】【保留限制】无参数，验证危险操作、用户规则、外部输入和显式权限覆盖默认放行。
#[test]
fn direct_bash_respects_authority_and_explicit_policy() {
    let mut project = Project::new();
    for command in [
        "git push origin main",
        "rm -rf output",
        "curl https://unlisted.example/data",
    ] {
        assert!(
            matches!(
                project.check(command),
                BotPreflightOutcome::QueuedToInbox { .. }
            ),
            "{command}"
        );
    }
    assert!(matches!(
        project.check("cat bot.json"),
        BotPreflightOutcome::Deny(_)
    ));
    let local = "echo test > result.txt";
    project.guard.policy.rules.push(PolicyRule {
        id: "local-rule".into(),
        tool_pattern: "bash".into(),
        target_contains: Some("result.txt".into()),
        action: PolicyAction::Ask,
        reason: "确认写入".into(),
    });
    assert!(matches!(
        project.check(local),
        BotPreflightOutcome::QueuedToInbox { .. }
    ));
    project.guard.policy.rules[0].action = PolicyAction::Deny;
    assert!(matches!(project.check(local), BotPreflightOutcome::Deny(_)));
    project.guard.policy.rules.clear();
    project.guard.owner_request = false;
    assert!(matches!(
        project.check("echo test > external"),
        BotPreflightOutcome::QueuedToInbox { .. }
    ));
    project.guard.owner_request = true;
    project.guard.policy.mode = BotPermissionMode::Ask;
    assert!(matches!(
        project.check("echo test > ask"),
        BotPreflightOutcome::QueuedToInbox { .. }
    ));
    project.guard.policy.mode = BotPermissionMode::ReadOnly;
    assert!(matches!(project.check("pwd"), BotPreflightOutcome::Deny(_)));
}
