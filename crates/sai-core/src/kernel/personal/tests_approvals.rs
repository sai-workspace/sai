//! 【个人助手】【审批回归】覆盖跨端竞争、目录变化、授权期限与重启后的单次消费。

use super::approvals::PendingAction;
use super::*;
use crate::kernel::tools::bash::BashTool;
use chrono::{Duration, Utc};
use serde_json::json;
use std::path::PathBuf;

struct Fixture {
    root: PathBuf,
    guard: BotExecutionGuard,
}

impl Fixture {
    /// 【个人助手】【测试档案】无参数，返回独立的 Bot、收件箱和测试工作区。
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("sai-review-{:x}", rand::random::<u64>()));
        let state = root.join("state");
        let scheduler = BotRuntimeScheduler::new(
            BotStore::new(state.join("bots")),
            InboxStore::new(state.join("inbox.json")),
            SecretsBroker::new(state.join("vault.json")),
        );
        let profile = scheduler
            .bots
            .create_bot(BotConfig::new_safe("demo", "demo", "").unwrap(), "", "")
            .unwrap();
        let mut guard =
            scheduler.build_guard_for_run(&profile, AutomationKind::Routine, None, false);
        guard.task_key = "task-1".into();
        Self { root, guard }
    }

    /// 【个人助手】【模拟申请】接收命令，返回成功写入的申请编号。
    fn request(&self, cmd: &str) -> String {
        let result = self.guard.preflight_at(
            &self.root,
            "bot_demo",
            &BashTool::default(),
            &json!({"command":cmd}),
        );
        let BotPreflightOutcome::QueuedToInbox { item_id, .. } = result else {
            panic!("{result:?}")
        };
        item_id
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// 【个人助手】【并发审批】无参数，验证相同动作共用卡片、不同参数独立授权和跨进程单次消费。
#[test]
fn identical_action_can_only_be_claimed_once() {
    let f = Fixture::new();
    let id = f.request("git push origin main");
    assert_eq!(id, f.request("git push origin main"));
    assert_eq!(
        f.guard.inbox.review_options().unwrap()[&id],
        ["approve_once"]
    );
    assert!(f.guard.inbox.task_scope(&id).is_err());
    assert_ne!(id, f.request("git push origin other"));
    let store = &f.guard.inbox;
    assert!(
        store
            .resolve(
                &id,
                InboxResolutionKind::ApproveScoped {
                    scope: GrantScope::TimeBounded {
                        expires_at: Utc::now() + Duration::minutes(10)
                    }
                },
                "web"
            )
            .is_err()
    );
    store
        .resolve(&id, InboxResolutionKind::ApproveOnce, "web")
        .unwrap();
    assert!(
        store
            .resolve(&id, InboxResolutionKind::ApproveOnce, "mobile")
            .is_err()
    );
    assert!(store.claim_action("other", &id).unwrap().is_none());
    let attempts: Vec<_> = (0..6)
        .map(|_| {
            let reopened = InboxStore::new(store.path().to_owned());
            let id = id.clone();
            std::thread::spawn(move || reopened.claim_action("demo", &id).unwrap().is_some())
        })
        .collect();
    assert_eq!(
        attempts
            .into_iter()
            .map(|t| t.join().unwrap())
            .filter(|x| *x)
            .count(),
        1
    );
    assert!(store.claim_action("demo", &id).unwrap().is_none());
}

/// 【个人助手】【临时授权】无参数，验证限定时间、任务变化和目标变化不会误用旧授权。
#[test]
fn scoped_review_is_exact_and_expires() {
    let mut f = Fixture::new();
    let args = json!({"path":"file","content":"v1"});
    let tool = crate::kernel::tools::write::WriteTool;
    let check = |guard: &BotExecutionGuard| guard.preflight_at(&f.root, "bot_demo", &tool, &args);
    let BotPreflightOutcome::QueuedToInbox { item_id, .. } = check(&f.guard) else {
        panic!()
    };
    let store = &f.guard.inbox;
    assert_eq!(
        store.review_options().unwrap()[&item_id],
        ["approve_once", "approve_task", "approve_15min"]
    );
    assert_eq!(
        store.task_scope(&item_id).unwrap(),
        GrantScope::Session {
            session_id: "task-1".into()
        }
    );
    assert!(
        store
            .resolve(
                &item_id,
                InboxResolutionKind::ApproveScoped {
                    scope: GrantScope::Session {
                        session_id: "bot_demo".into()
                    }
                },
                "web"
            )
            .is_err()
    );
    store
        .resolve(
            &item_id,
            InboxResolutionKind::ApproveScoped {
                scope: GrantScope::Session {
                    session_id: "task-1".into(),
                },
            },
            "web",
        )
        .unwrap();
    let saved = store.claim_action("demo", &item_id).unwrap().unwrap();
    assert_eq!(check(&f.guard), BotPreflightOutcome::Allow);
    f.guard.task_key = "task-2".into();
    assert!(matches!(
        check(&f.guard),
        BotPreflightOutcome::QueuedToInbox { .. }
    ));
    std::fs::write(f.root.join("file"), "v2").unwrap();
    assert!(!saved.unchanged());
    let action = PendingAction::new(&f.guard, &f.root, "read", &args, false).unwrap();
    assert!(
        action
            .validate_resolution(&InboxResolutionKind::ApproveScoped {
                scope: GrantScope::TimeBounded {
                    expires_at: Utc::now() - Duration::minutes(1)
                }
            })
            .is_err()
    );
}

/// 【个人助手】【过期拒绝】无参数，在列表未刷新时也必须拒绝已过期的卡片。
#[test]
fn expired_action_is_never_approved() {
    let f = Fixture::new();
    let id = f.request("echo example > result.txt");
    let store = &f.guard.inbox;
    let mut data = store.load_file().unwrap();
    data.items[0].expires_at = Some(Utc::now() - Duration::seconds(1));
    store.save_file(&data).unwrap();
    assert!(
        store
            .resolve(&id, InboxResolutionKind::ApproveOnce, "web")
            .is_err()
    );
    assert!(store.bot_actions("demo").unwrap().is_empty());
}

/// 【个人助手】【审批明细】无参数，验证完整命令只显示一次且明确标出执行超时。
#[test]
fn command_summary_shows_effective_parameters() {
    let f = Fixture::new();
    let args = json!({"command":"make check && make test","timeout":45,"background":false,"wait_seconds":30});
    let request = PendingAction::new(&f.guard, &f.root, "bash", &args, false).unwrap();
    assert_eq!(
        request.summary(),
        "Bash\nmake check && make test\n超时上限 45 秒"
    );
    assert_eq!(request.args, args);
}
