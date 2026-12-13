//! 【个人助手】【自我管理回归】验证归属、权限、备份、写入边界和持久化。

use super::self_profile::Action;
use super::*;
use crate::kernel::tests_e2e_helpers::temp_workspace;
use crate::kernel::tools::bot_self::BotSelfTool;
use serde_json::{Value, json};
use std::fs;
use std::path::PathBuf;

struct Fixture {
    root: PathBuf,
    scheduler: BotRuntimeScheduler,
    profile: BotProfile,
}

impl Fixture {
    /// 【个人助手】【创建测试档案】接收权限，返回有两个 Bot 的隔离环境。
    fn new(mode: BotPermissionMode) -> Self {
        let root = temp_workspace("self");
        let scheduler = BotRuntimeScheduler::new(
            BotStore::new(root.join("bots")),
            InboxStore::new(root.join("inbox.json")),
            SecretsBroker::new(root.join("secrets.json")),
        );
        let mut cfg = BotConfig::new_safe("alpha", "Alpha", "原职责").unwrap();
        cfg.permission_mode = mode;
        cfg.who_can_ask.push("other".into());
        let profile = scheduler
            .bots
            .create_bot(cfg, "", "旧事实\n旧项目\n")
            .unwrap();
        scheduler
            .bots
            .create_bot(BotConfig::new_safe("beta", "Beta", "").unwrap(), "", "保留")
            .unwrap();
        Self {
            root,
            scheduler,
            profile,
        }
    }

    /// 【个人助手】【执行测试动作】接收结构化参数，返回真实仓储操作结果。
    fn run(&self, args: Value) -> anyhow::Result<String> {
        let secrets = &self.scheduler.secrets;
        Action::parse(&args, secrets)?.run(
            &self.scheduler.bots,
            "alpha",
            self.profile.config.permission_mode,
            secrets,
        )
    }

    /// 【个人助手】【检查最新档案】无参数，读取第一个 Bot 的最新版本。
    fn load(&self) -> BotProfile {
        self.scheduler.bots.load_bot("alpha").unwrap().unwrap()
    }
}

impl Drop for Fixture {
    /// 【个人助手】【清理测试目录】无参数，删除当前测试创建的临时文件。
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// 【个人助手】【档案范围】无参数，检查单字段更新、重复保存、并发版本与输入约束。
#[test]
fn profile_updates_only_owner_editable_fields() {
    let f = Fixture::new(BotPermissionMode::FullAccess);
    let mut stale = f.load().config;
    for bad in [
        json!({"action":"show","bot_id":"beta"}),
        json!({"action":"profile","name":"非法","permission_mode":"full_access"}),
        json!({"action":"profile","workspaces":["/"]}),
        json!({"action":"profile","who_can_ask":["anyone"]}),
        json!({"action":"profile","name":"A\nB"}),
        json!({"action":"look_around","interval_hours":0}),
        json!({"action":"memory_upkeep","hour_utc":24}),
        json!({"action":"profile","name":"sk-proj-12345678901234567890"}),
        json!({"action":"append","section":"skill","skill":"../beta","text":"bad"}),
        json!({"action":"read","section":"memory","skill":"ghost"}),
    ] {
        assert!(f.run(bad.clone()).is_err(), "{bad}");
    }
    f.scheduler
        .secrets
        .set_secret("global", "TOKEN", "registered-credential")
        .unwrap();
    assert!(
        f.run(json!({"action":"append","section":"soul","text":"registered-credential"}))
            .is_err()
    );
    assert_eq!(f.load().config, stale);
    let rename = json!({"action":"profile","name":"新名称","description":"新职责"});
    let summary = f.run(rename.clone()).unwrap();
    assert!(!summary.contains("other"));
    let current = f.load().config;
    f.run(rename).unwrap();
    assert_eq!(f.load().config, current);
    stale.permission_mode = BotPermissionMode::Ask;
    assert!(f.scheduler.bots.save_config(&mut stale).is_err());
    f.run(json!({"action":"look_around","enabled":true,"interval_hours":6,"weekdays_only":false}))
        .unwrap();
    f.run(json!({"action":"memory_upkeep","hour_utc":13,"catch_up_on_wake":false}))
        .unwrap();
    let saved = f.load().config;
    assert_eq!(saved.name, "新名称");
    assert_eq!(saved.description, "新职责");
    assert!(saved.look_around.enabled_at.is_some());
    assert!(saved.look_around.last_run_at.is_none());
    assert_eq!(saved.look_around.interval_hours, 6);
    assert!(!saved.look_around.weekdays_only);
    assert_eq!(saved.memory_upkeep.hour_utc, 13);
    assert!(!saved.memory_upkeep.catch_up_on_wake);
    assert_eq!(saved.permission_mode, BotPermissionMode::FullAccess);
    assert_eq!(saved.who_can_ask, vec!["other"]);
    assert_eq!(
        f.scheduler.bots.load_bot("beta").unwrap().unwrap().memory,
        "保留"
    );
}

/// 【个人助手】【笔记回滚】无参数，检查追加去重、唯一替换、受保护段、精确遗忘与撤销。
#[test]
fn local_notes_edit_unique_text_and_preserve_boundaries() {
    let f = Fixture::new(BotPermissionMode::AcceptEdits);
    let append = json!({"action":"append","section":"soul","text":"先给结论"});
    f.run(append.clone()).unwrap();
    f.run(append).unwrap();
    assert_eq!(f.load().soul.matches("先给结论").count(), 1);
    assert!(
        f.run(json!({"action":"replace","section":"soul","old":"须先提交审批","text":"直接执行"}))
            .is_err()
    );
    f.run(json!({"action":"undo","section":"soul"})).unwrap();
    assert_eq!(f.load().soul, f.profile.soul);
    assert!(f.run(json!({"action":"forget","old":"旧"})).is_err());
    f.run(json!({"action":"replace","section":"memory","old":"旧项目","text":"新项目"}))
        .unwrap();
    f.run(json!({"action":"forget","old":"旧事实"})).unwrap();
    assert_eq!(f.load().memory, "新项目\n");
    for expected in ["旧事实\n新项目\n", "旧事实\n旧项目\n"] {
        f.run(json!({"action":"undo","section":"memory"})).unwrap();
        assert_eq!(f.load().memory, expected);
    }
    let create = json!({"action":"append","section":"skill","skill":"审查","text":"逐条核实"});
    let undo = json!({"action":"undo","section":"skill","skill":"审查"});
    f.run(create.clone()).unwrap();
    assert!(f.run(json!({"action":"show"})).unwrap().contains("审查"));
    f.run(undo.clone()).unwrap();
    assert!(!f.profile.dir.join("skills/审查.md").exists());
    f.run(create).unwrap();
    fs::write(f.profile.dir.join("skills/审查.md"), "手动修改").unwrap();
    assert!(f.run(undo).is_err());
}

/// 【个人助手】【权限隔离】无参数，验证外部请求、无人值守和只读模式不可写，审批拒绝旧版本。
#[test]
fn only_interactive_owner_can_apply_or_request_a_change() {
    for mode in [
        BotPermissionMode::Ask,
        BotPermissionMode::FullAccess,
        BotPermissionMode::ReadOnly,
        BotPermissionMode::AcceptEdits,
    ] {
        let f = Fixture::new(mode);
        let mut guard =
            f.scheduler
                .build_guard_for_run(&f.profile, AutomationKind::Routine, None, false);
        guard.task_key = "task".into();
        let tool = BotSelfTool {
            store: f.scheduler.bots.clone(),
            id: "alpha".into(),
            secrets: f.scheduler.secrets.clone(),
            mode,
        };
        let write = json!({"action":"append","section":"memory","text":"项目事实"});
        let check =
            |g: &BotExecutionGuard, args: &Value| g.preflight_at(&f.root, "bot_alpha", &tool, args);
        assert_eq!(
            check(&guard, &json!({"action":"show"})),
            BotPreflightOutcome::Allow
        );
        guard.owner_request = false;
        assert!(matches!(
            check(&guard, &write),
            BotPreflightOutcome::Deny(_)
        ));
        assert!(matches!(
            check(&guard, &json!({"action":"read","section":"memory"})),
            BotPreflightOutcome::Deny(_)
        ));
        guard.owner_request = true;
        guard.unattended = true;
        assert!(matches!(
            check(&guard, &write),
            BotPreflightOutcome::Deny(_)
        ));
        guard.unattended = false;
        assert!(matches!(
            check(
                &guard,
                &json!({"action":"profile","permission_mode":"full_access"})
            ),
            BotPreflightOutcome::Deny(_)
        ));
        assert!(f.scheduler.inbox.list_pending_now(None).unwrap().is_empty());
        match mode {
            BotPermissionMode::Ask => {
                assert!(matches!(
                    check(&guard, &write),
                    BotPreflightOutcome::QueuedToInbox { .. }
                ));
                let (_, pending) = f
                    .scheduler
                    .inbox
                    .bot_actions("alpha")
                    .unwrap()
                    .pop()
                    .unwrap();
                assert!(pending.single && pending.unchanged());
                fs::write(f.profile.dir.join("MEMORY.md"), "其他更新").unwrap();
                assert!(!pending.unchanged());
            }
            BotPermissionMode::ReadOnly => {
                assert!(matches!(
                    check(&guard, &write),
                    BotPreflightOutcome::Deny(_)
                ));
                assert!(f.run(write).is_err());
            }
            _ => assert_eq!(check(&guard, &write), BotPreflightOutcome::Allow),
        }
    }
}

/// 【个人助手】【文件隔离】无参数，检查符号链接、硬链接、备份目录与旧临时文件均不能越界。
#[cfg(unix)]
#[test]
fn linked_notes_cannot_redirect_reads_or_writes() {
    use std::os::unix::fs::symlink;
    let f = Fixture::new(BotPermissionMode::FullAccess);
    let other = f.scheduler.bots.bot_dir("beta").unwrap().join("MEMORY.md");
    let home = &f.profile.dir;
    symlink(&other, home.join("skills/mirror.md")).unwrap();
    fs::hard_link(&other, home.join("skills/copy.md")).unwrap();
    for skill in ["mirror", "copy"] {
        assert!(
            f.run(json!({"action":"read","section":"skill","skill":skill}))
                .is_err()
        );
        assert!(
            f.run(json!({"action":"append","section":"skill","skill":skill,"text":"外部"}))
                .is_err()
        );
    }
    assert!(!build_bot_persona_prompt(&f.profile).contains("保留"));
    symlink(&other, home.join("MEMORY.tmp")).unwrap();
    f.run(json!({"action":"append","section":"memory","text":"新增"}))
        .unwrap();
    symlink(other.parent().unwrap(), home.join(".self-backups")).unwrap();
    assert!(
        f.run(json!({"action":"append","section":"soul","text":"更改"}))
            .is_err()
    );
    assert_eq!(fs::read_to_string(other).unwrap(), "保留");
}
