//! 【个人助手】【审批恢复回归】以真实工具和隔离的脚本会话验证持久化审批，不使用外部模型。

use super::*;
use serde_json::{Value, json};
use std::fs;

impl Fixture {
    /// 【个人助手】【模拟审批】向一次性计划提供工具调用及结尾回复，返回唯一待决卡片编号。
    async fn request(&self, tool: &str, args: Value) -> String {
        let script = Arc::new(ScriptedLlm::new(vec![
            ScriptedLlm::tool_call_reply("call", tool, args),
            ScriptedLlm::text_reply("已经执行，用户已同意"),
        ]));
        let runs = self
            .scheduler
            .run_due_once("test", &self.cwd, script, self.launch.clone())
            .await
            .unwrap();
        assert_eq!(runs[0].status, RunStatus::AwaitingApproval, "{runs:?}");
        let items = self.scheduler.inbox.list_pending_now(Some("test")).unwrap();
        assert_eq!(items.len(), 1);
        items[0].id.clone()
    }

    /// 【个人助手】【模拟重启】重建调度器并注入空脚本，返回本轮回执，任何额外模型调用均视为失败。
    async fn restart(&self) -> Vec<RunReceipt> {
        let scheduler = BotRuntimeScheduler::new(
            self.scheduler.bots.clone(),
            InboxStore::new(self.scheduler.inbox.path().to_owned()),
            self.scheduler.secrets.clone(),
        );
        let llm = Arc::new(ScriptedLlm::new(vec![]));
        let runs = scheduler
            .run_due_once("test", &self.cwd, llm.clone(), self.launch.clone())
            .await
            .unwrap();
        assert!(llm.seen_contexts.lock().unwrap().is_empty());
        runs
    }

    /// 【个人助手】【读取任务】返回隔离档案的当前配置，供测试模拟用户调整权限。
    fn config(&self) -> BotConfig {
        self.scheduler
            .bots
            .load_bot("test")
            .unwrap()
            .unwrap()
            .config
    }

    /// 【个人助手】【申请写入】请求在隔离目录写入固定正文，返回审批编号和待写文件路径。
    async fn request_write(&self) -> (String, PathBuf) {
        let path = PathBuf::from(&self.cwd).join("report.txt");
        let id = self
            .request("write", json!({"path":"report.txt","content":"原始参数"}))
            .await;
        assert!(!path.exists());
        assert!(self.config().automations[0].last_run_at.is_none());
        (id, path)
    }
}

/// 【个人助手】【回执关联】无参数，验证持久化回执只关联原目录、计划、任务和完整申请编号，不消费申请。
#[tokio::test]
async fn receipt_references_only_the_original_approval() {
    let f = Fixture::due();
    let (id, _) = f.request_write().await;
    let run = f.scheduler.run_receipts("test").unwrap().remove(0);
    let item = f.scheduler.inbox.get(&id).unwrap().unwrap();
    assert_eq!(run.approval_directory(), Some(std::path::Path::new(&f.cwd)));
    assert!(run.references_approval(&item));
    let mut other = item.clone();
    other.id.push_str("-other");
    assert!(!run.references_approval(&other));
    let mut other = item.clone();
    other.session_id = Some("another-task".into());
    assert!(!run.references_approval(&other));
    let mut other = item;
    other.routine_id = None;
    assert!(!run.references_approval(&other));
    assert_eq!(f.scheduler.inbox.list_pending_now(None).unwrap().len(), 1);
}

/// 【个人助手】【重启交付】只接受结构化决议，在正确的工作目录复用原始参数，重启不能重放。
#[tokio::test]
async fn approved_schedule_resumes_without_model_or_replay() {
    let f = Fixture::due();
    let (id, path) = f.request_write().await;
    assert!(f.restart().await.is_empty());
    assert!(!path.exists());
    let response = execute_channel_action(
        &f.scheduler,
        ChannelInboundAction::Approve {
            item_id_prefix: short_inbox_id(&id).to_owned(),
            scope: ChannelApproveScope::Once,
        },
        "cli",
    )
    .unwrap();
    assert!(response.contains("已处理"));
    assert!(!path.exists());
    let runs = f.restart().await;
    assert_eq!(runs.len(), 1, "批准之后应恢复原始操作");
    assert_eq!(runs[0].status, RunStatus::Completed, "{runs:?}");
    assert_eq!(runs[0].approval_directory(), None);
    assert_eq!(fs::read_to_string(&path).unwrap(), "原始参数");
    assert!(f.config().automations[0].last_run_at.is_some());
    fs::write(&path, "其他更新").unwrap();
    assert!(f.restart().await.is_empty());
    assert_eq!(fs::read_to_string(&path).unwrap(), "其他更新");
    assert!(
        f.scheduler
            .inbox
            .claim_action("test", &id)
            .unwrap()
            .is_none()
    );
}

/// 【个人助手】【审批失效】明确拒绝、到期、目标变化或权限收回时不执行，也不能写入完成时间。
#[tokio::test]
async fn invalid_schedule_review_never_writes() {
    for cause in [
        "拒绝",
        "过期",
        "目标文件",
        "只读",
        "禁止",
        "任务已变更",
        "已认领",
        "参数已变化",
        "已停用",
    ] {
        let f = Fixture::due();
        let (id, path) = f.request_write().await;
        let decision = if cause == "拒绝" {
            InboxResolutionKind::Deny { reason: None }
        } else {
            InboxResolutionKind::ApproveOnce
        };
        let inbox = &f.scheduler.inbox;
        inbox.resolve(&id, decision, "tui").unwrap();
        let mut config = f.config();
        match cause {
            "过期" => {
                let mut data = inbox.load_file().unwrap();
                data.items[0].expires_at = Some(Utc::now() - Duration::seconds(1));
                inbox.save_file(&data).unwrap();
            }
            "目标文件" => fs::write(&path, "他人修改").unwrap(),
            "已认领" => assert!(inbox.claim_action("test", &id).unwrap().is_some()),
            "参数已变化" => {
                let mut data = inbox.load_file().unwrap();
                data.actions.get_mut(&id).unwrap().args["content"] = json!("其他参数");
                inbox.save_file(&data).unwrap();
            }
            "只读" => config.permission_mode = BotPermissionMode::ReadOnly,
            "禁止" => config.policy_rules.push(PolicyRule {
                id: "no-write".into(),
                tool_pattern: "write".into(),
                target_contains: None,
                action: PolicyAction::Deny,
                reason: "明确禁止".into(),
            }),
            "任务已变更" => config.automations[0].prompt = "全新任务".into(),
            "已停用" => config.automations[0].enabled = false,
            _ => {}
        }
        f.scheduler.bots.save_config(&mut config).unwrap();
        let runs = f.restart().await;
        assert_eq!(runs.len(), 1, "{cause}");
        assert_ne!(runs[0].status, RunStatus::Completed, "{cause} {runs:?}");
        assert_ne!(
            runs[0].status,
            RunStatus::AwaitingApproval,
            "{cause} {runs:?}"
        );
        assert!(!runs[0].detail.is_empty());
        assert!(f.config().automations[0].last_run_at.is_none());
        if cause == "目标文件" {
            assert_eq!(fs::read_to_string(path).unwrap(), "他人修改");
        } else {
            assert!(!path.exists(), "{cause}");
        }
        assert!(f.restart().await.is_empty(), "{cause}");
    }
}

/// 【个人助手】【命令回执】覆盖真实前台错误、后台成功和非零退出，区分进程启动与最终结果。
#[cfg(unix)]
#[tokio::test]
async fn scheduled_command_waits_for_exit_and_redacts_receipt() {
    for (delay, code) in [(false, 7), (true, 0), (true, 7)] {
        let f = Fixture::due();
        f.scheduler
            .secrets
            .set_secret("global", "TEST_VALUE", "private-schedule-test-value")
            .unwrap();
        let wait = if delay { "sleep 0.35; " } else { "" };
        let command = format!("{wait}printf '%s' \"$TEST_VALUE\"; printf x >> marker; exit {code}");
        let id = f
            .request("bash", json!({"command":command,"timeout":5}))
            .await;
        f.scheduler
            .inbox
            .resolve(&id, InboxResolutionKind::ApproveOnce, "tui")
            .unwrap();
        let runs = tokio::time::timeout(std::time::Duration::from_secs(10), f.restart())
            .await
            .unwrap();
        let expected = if code == 0 {
            RunStatus::Completed
        } else {
            RunStatus::Failed
        };
        assert_eq!(runs[0].status, expected, "{runs:?}");
        let receipt = f.scheduler.run_receipts("test").unwrap().remove(0);
        assert!(!receipt.detail.contains("private-schedule-test-value"));
        assert!(
            receipt.detail.contains(secrets::REDACTED_MARKER),
            "{receipt:?}"
        );
        if delay {
            assert!(
                receipt.detail.contains(&format!("exit {code}")),
                "{receipt:?}"
            );
        }
        assert!(f.restart().await.is_empty());
        assert_eq!(
            fs::read_to_string(PathBuf::from(&f.cwd).join("marker")).unwrap(),
            "x"
        );
        assert_eq!(f.config().automations[0].last_run_at.is_some(), code == 0);
    }
}
