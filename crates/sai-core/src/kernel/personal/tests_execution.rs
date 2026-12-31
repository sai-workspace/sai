//! 【个人助手】【执行回归】使用固定时间与隔离的档案、收件箱和脚本模型检查实际调度行为。
use super::*;
use crate::kernel::BuiltinLaunchConfig;
use crate::kernel::tests_e2e_helpers::{ScriptedLlm, temp_workspace};
use chrono::{Duration, TimeZone, Utc};
use std::{path::PathBuf, sync::Arc};

mod approval_resume;

struct Fixture {
    root: PathBuf,
    scheduler: BotRuntimeScheduler,
    cwd: String,
    launch: BuiltinLaunchConfig,
}

impl Fixture {
    /// 【个人助手】【测试环境】接收触发规则，返回隔离的工作区与内核配置。
    fn new(schedule: ScheduleSpec) -> Self {
        let root = temp_workspace("automation");
        let state = root.join("state");
        let project = root.join("project");
        std::fs::create_dir_all(&project).unwrap();
        let project = crate::paths::canonicalize_clean(&project).unwrap();
        let scheduler = BotRuntimeScheduler::new(
            BotStore::new(state.join("bots")),
            InboxStore::new(state.join("inbox.json")),
            SecretsBroker::new(state.join("vault.json")),
        );
        let mut config = BotConfig::new_workspace("test", "test", "").unwrap();
        config.memory_upkeep.enabled = false;
        config.workspaces = vec![project.clone()];
        config.created_at = Utc.with_ymd_and_hms(2026, 1, 5, 8, 0, 0).unwrap();
        config.automations.push(AutomationSpec {
            id: "check".into(),
            title: "检查".into(),
            prompt: "执行检查".into(),
            kind: AutomationKind::Routine,
            schedule,
            enabled: true,
            catch_up_on_wake: false,
            use_wake_gate: false,
            last_run_at: None,
        });
        scheduler.bots.create_bot(config, "", "").unwrap();
        let launch = BuiltinLaunchConfig {
            models_path: Some(state.join("models.json")),
            personal_root: Some(state),
            ..Default::default()
        };
        Self {
            root,
            scheduler,
            cwd: project.display().to_string(),
            launch,
        }
    }

    /// 【个人助手】【模拟到期】创建已到期的一次性任务，返回独立测试环境。
    fn due() -> Self {
        Self::new(ScheduleSpec::WakeAt {
            at: Utc::now() - Duration::seconds(10),
        })
    }
}

impl Drop for Fixture {
    /// 【个人助手】【测试清理】销毁当前测试的临时目录，无返回值。
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// 【个人助手】【到期检查】首次间隔不随轮询后移，关闭补做仍在当天计划分钟执行一次。
#[test]
fn interval_anchor_and_daily_window() {
    let start = Utc.with_ymd_and_hms(2026, 1, 5, 8, 0, 0).unwrap();
    let interval = Fixture::new(ScheduleSpec::IntervalMinutes { minutes: 10 });
    let daily = Fixture::new(ScheduleSpec::DailyAt {
        hour: 8,
        minute: 10,
        weekdays_only: true,
    });
    let slot = start + Duration::minutes(10);
    let spec = ScheduleSpec::IntervalMinutes { minutes: 10 };
    assert_eq!(
        compute_next_fire(&spec, None, start + Duration::minutes(2)),
        Some(slot)
    );
    assert_eq!(
        compute_next_fire(&spec, None, start + Duration::minutes(9)),
        Some(slot)
    );
    for f in [&interval, &daily] {
        assert_eq!(
            f.scheduler
                .list_up_next(start + Duration::minutes(2))
                .unwrap()[0]
                .next_fire_at,
            slot
        );
        let tick = slot + Duration::seconds(40);
        assert_eq!(f.scheduler.collect_due_runs(tick).unwrap().len(), 1);
        f.scheduler
            .mark_run_completed("test", "check", tick)
            .unwrap();
        assert!(f.scheduler.collect_due_runs(tick).unwrap().is_empty());
    }
}

/// 【个人助手】【失败结算】无模型结果时不得写入成功时间戳。
#[tokio::test]
async fn failed_turn_is_not_a_successful_run() {
    let f = Fixture::due();
    let due = f.scheduler.collect_due_runs(Utc::now()).unwrap().remove(0);
    let result = run_headless_bot_automation(
        &f.scheduler,
        &due,
        Arc::new(ScriptedLlm::new(vec![])),
        f.launch.clone(),
        f.cwd.clone(),
        None,
    )
    .await;
    assert!(result.is_err(), "{result:?}");
    assert_eq!(f.scheduler.collect_due_runs(Utc::now()).unwrap().len(), 1);
}

/// 【个人助手】【并发认领】收到同一个时间窗口的两个请求时只启动一次模型，重开仓储后保留脱敏结果。
#[tokio::test]
async fn one_slot_has_one_claim_and_one_receipt() {
    let f = Fixture::due();
    let other = BotRuntimeScheduler::new(
        f.scheduler.bots.clone(),
        f.scheduler.inbox.clone(),
        f.scheduler.secrets.clone(),
    );
    let due = f.scheduler.collect_due_runs(Utc::now()).unwrap().remove(0);
    let llm = Arc::new(ScriptedLlm::new(vec![ScriptedLlm::text_reply(
        "检查完成 sk-live-secret1234567890abcdef",
    )]));
    let (first, second) = tokio::join!(
        f.scheduler
            .run_due_once("test", &f.cwd, llm.clone(), f.launch.clone()),
        other.run_due_once("test", &f.cwd, llm.clone(), f.launch.clone())
    );
    let mut total = 0;
    for result in [first, second] {
        match result {
            Ok(receipts) => total += receipts.len(),
            Err(e) => assert!(e.to_string().contains("正在修改"), "{e}"),
        }
    }
    assert_eq!(total, 1);
    let receipt = other.run_receipts("test").unwrap().remove(0);
    assert_eq!(receipt.status, RunStatus::Completed);
    assert!(receipt.detail.contains("检查完成"));
    assert!(!receipt.detail.contains("secret123"));
    assert!(other.collect_due_runs(Utc::now()).unwrap().is_empty());
    assert!(matches!(
        run_headless_bot_automation(
            &other,
            &due,
            llm.clone(),
            f.launch.clone(),
            f.cwd.clone(),
            None
        )
        .await
        .unwrap(),
        HeadlessBotRunOutcome::SkippedDisabled { .. }
    ));
    assert_eq!(llm.seen_contexts.lock().unwrap().len(), 1);
}

/// 【个人助手】【中断恢复】模拟进程在认领后退出，确认下次扫描不重放，错误目录不消耗额度。
#[tokio::test]
async fn interrupted_automation_does_not_replay() {
    let f = Fixture::due();
    let llm = Arc::new(ScriptedLlm::new(vec![]));
    assert!(
        f.scheduler
            .run_due_once(
                "test",
                f.root.to_str().unwrap(),
                llm.clone(),
                f.launch.clone()
            )
            .await
            .is_err()
    );
    let slot = f.scheduler.collect_due_runs(Utc::now()).unwrap().remove(0);
    let dir = f.scheduler.bots.bot_runtime_dir("test").unwrap();
    std::fs::create_dir_all(&dir).unwrap();
    let interrupted = serde_json::json!({"check":{"automation_id":"check","scheduled_at":slot.next_fire_at,"status":"started","detail":"中断"}});
    std::fs::write(dir.join("runs.json"), interrupted.to_string()).unwrap();
    assert!(
        f.scheduler
            .run_due_once("test", &f.cwd, llm.clone(), f.launch.clone())
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        f.scheduler.run_receipts("test").unwrap()[0].status,
        RunStatus::Started
    );
    assert!(llm.seen_contexts.lock().unwrap().is_empty());
}

/// 【个人助手】【失败去重】空答复与截断都不算完成，重启后同一窗口不重复请求。
#[tokio::test]
async fn incomplete_turn_keeps_the_last_run_unchanged() {
    use crate::kernel::ai::StopReason;
    for reason in [StopReason::Stop, StopReason::Length, StopReason::Aborted] {
        let f = Fixture::due();
        let step = ScriptedLlm::text_reply(if reason == StopReason::Stop {
            " "
        } else {
            "未完成"
        });
        let llm = Arc::new(ScriptedLlm::new(vec![Box::new(move |model, ctx, tx| {
            let mut reply = step(model, ctx, tx);
            reply.stop_reason = reason;
            reply
        })]));
        let runs = f
            .scheduler
            .run_due_once("test", &f.cwd, llm.clone(), f.launch.clone())
            .await
            .unwrap();
        assert_eq!(runs[0].status, RunStatus::Failed);
        assert!(
            f.scheduler
                .run_due_once("test", &f.cwd, llm.clone(), f.launch.clone())
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(llm.seen_contexts.lock().unwrap().len(), 1);
        assert!(
            f.scheduler
                .bots
                .load_bot("test")
                .unwrap()
                .unwrap()
                .config
                .automations[0]
                .last_run_at
                .is_none()
        );
    }
}
