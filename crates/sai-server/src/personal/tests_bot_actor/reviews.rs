//! 【个人助手】【审批回归】通过真实常驻 Bot 验证跨端裁决和重启恢复。

use super::*;
use crate::protocol::stream::ClientSessionCommand;
use sai_core::kernel::personal::{AutomationKind, BotPreflightOutcome, InboxResolutionKind};
use sai_core::kernel::tools::bash::BashTool;

/// 【个人助手】【跨端竞争】无参数，验证重启后恢复审批卡、聊天与收件箱同时确认只执行一次。
#[tokio::test]
async fn one_approval_survives_restart_and_runs_only_once() {
    let dir = temp_bot_dir("reviews");
    let sched = make_scheduler(&dir.join("state"));
    let mut cfg = BotConfig::new_workspace("chief", "Chief", "").unwrap();
    cfg.workspaces.push(dir.clone());
    let profile = sched.bots.create_bot(cfg, "", "").unwrap();
    let mut guard = sched.build_guard_for_run(&profile, AutomationKind::Routine, None, false);
    guard.task_key = "test-task".into();
    let args = serde_json::json!({"command":"echo completed >> count.txt"});
    let BotPreflightOutcome::QueuedToInbox { item_id, .. } =
        guard.preflight_tool("bot_chief", &BashTool, &args)
    else {
        panic!("应等待审批")
    };
    let launch = BuiltinLaunchConfig {
        models_path: Some(dir.join("models.json")),
        personal_root: Some(dir.clone()),
        ..BuiltinLaunchConfig::default()
    };
    for cycle in 0..3 {
        let hub = SessionHub::new(
            dir.clone(),
            Vec::new(),
            "builtin".into(),
            launch.clone(),
            Arc::new(PushQueueManager::new()),
        );
        let bot = BotSupervisor::new(
            sched.clone(),
            hub.clone(),
            Some(Arc::new(RecordingStubLlm::new(vec!["收到"]))),
            launch.clone(),
            dir.clone(),
            dir.join("manifest.json"),
            0,
        );
        let sid = bot.start_bot("chief").unwrap();
        if cycle < 2 {
            tokio::time::timeout(Duration::from_secs(4), async {
                while hub.stats().1 != 1 {
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
            })
            .await
            .unwrap();
            assert!(!dir.join("count.txt").exists());
        }
        if cycle == 1 {
            // 1. 收件箱与聊天使用同一个编号，重复回复不会新建第二个执行任务
            sched
                .inbox
                .resolve(&item_id, InboxResolutionKind::ApproveOnce, "inbox")
                .unwrap();
            hub.dispatch_command(
                &sid,
                ClientSessionCommand::AnswerElicitation {
                    request_id: format!("rpc_bot_review_{item_id}"),
                    action: "accept".into(),
                    content: Some(serde_json::json!({"confirm_bot_tool":true})),
                },
            )
            .unwrap();
            tokio::time::timeout(Duration::from_secs(4), async {
                while !dir.join("count.txt").exists() || hub.stats().1 > 0 {
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
            })
            .await
            .unwrap();
        }
        if cycle > 0 {
            // 2. 新实例至少完成一次磁盘同步，已消费的操作不能再次出现
            tokio::time::sleep(Duration::from_millis(450)).await;
            assert_eq!(
                std::fs::read_to_string(dir.join("count.txt")).unwrap(),
                "completed\n"
            );
            assert_eq!(hub.stats().1, 0);
        }
        bot.shutdown_all();
    }
    let _ = std::fs::remove_dir_all(dir);
}
