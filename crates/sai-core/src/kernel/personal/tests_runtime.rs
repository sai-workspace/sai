//! 【Personal Agent】【M2 运行时集成单测】验证运行时安全守卫（后台审批入 `Needs You`、
//! Egress 出站拦截、工具输出脱敏）、两级唤醒闸门（确定性预检 + `Jev` 三分类）、
//! 调度器到期任务与可回滚记忆整理，以及 `Goal::Sleeping` + `schedule_wake` 休眠唤醒闭环。

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration as StdDuration;

use chrono::Utc;
use serde_json::{Map, Value, json};
use tokio::sync::{Mutex as AsyncMutex, mpsc, watch};

use crate::acp::{GoalCommandOp, ThreadGoalStatus};
use crate::kernel::agent::BuiltinSession;
use crate::kernel::agent::hooks::ExecutionMode;
use crate::kernel::ai::{ContentBlock, WireApi};
use crate::kernel::goal::runtime::GoalRuntimeHandle;
use crate::kernel::goal::tool::ScheduleWakeTool;
use crate::kernel::jev::client::{JevEvaluator, JevFuture, SystemOneReply};
use crate::kernel::session::SessionTree;
use crate::kernel::tests_unit_helpers::{NoopHost, sample_model};
use crate::kernel::tools::bash::BashTool;
use crate::kernel::tools::file_lock::FileLockTable;
use crate::kernel::tools::web::WebFetchTool;
use crate::kernel::tools::{KernelTool, ToolContext, ToolOutput, ToolRegistry};

use super::*;

fn temp_rt_dir(tag: &str) -> PathBuf {
    let mut bytes = [0u8; 4];
    rand::RngCore::fill_bytes(&mut rand::thread_rng(), &mut bytes);
    let dir = std::env::temp_dir().join(format!("sai-personal-rt-{tag}-{}", hex::encode(bytes)));
    std::fs::create_dir_all(&dir).expect("创建临时测试目录");
    dir
}

struct MockJev {
    choice: &'static str,
    probs: [f64; 3],
}

impl JevEvaluator for MockJev {
    fn evaluate<'a>(
        &'a self,
        _state: &'a Value,
        _questions: Map<String, Value>,
        _timeout: StdDuration,
    ) -> JevFuture<'a, anyhow::Result<SystemOneReply>> {
        let mut answers = Map::new();
        answers.insert(
            "wake_action".into(),
            json!({
                "type": "choice",
                "choice": self.choice,
                "confidence": 0.92,
                "probabilities": {
                    "ignore": self.probs[0],
                    "brief": self.probs[1],
                    "wake": self.probs[2],
                }
            }),
        );
        let reply = SystemOneReply {
            model: Some("mock-jev".into()),
            answers,
        };
        Box::pin(async move { Ok(reply) })
    }
}

#[test]
fn guard_queues_unattended_approvals_to_inbox_and_redacts_tool_output() {
    let root = temp_rt_dir("guard");
    let bots = BotStore::new(root.join("bots"));
    let inbox = InboxStore::new(root.join("inbox.json"));
    let secrets = SecretsBroker::new(root.join("secrets.vault.json"));
    secrets
        .set_secret("bot:scout", "DEPLOY_TOKEN", "deploy-secret-token-xyz999")
        .unwrap();

    let cfg = BotConfig::new_safe("scout", "Scout", "后台发布巡检").unwrap();
    let profile = bots.create_bot(cfg, "", "").unwrap();
    let sched = BotRuntimeScheduler::new(bots, inbox.clone(), secrets);
    let guard = sched.build_guard_for_run(
        &profile,
        AutomationKind::Routine,
        Some("nightly-check".into()),
        true,
    );

    // 1. 后台无人值守执行不可逆 git push 应写入 Needs You 收件箱而非静默放行
    let bash = BashTool::default();
    let outcome = guard.preflight_tool(
        "sess-bg-1",
        &bash,
        &json!({ "command": "git push origin main" }),
    );
    assert!(matches!(outcome, BotPreflightOutcome::QueuedToInbox { .. }));

    // 2. 后台无人值守访问未知外部域名应写入 EgressApproval 条目
    let fetch = WebFetchTool;
    let egress_outcome = guard.preflight_tool(
        "sess-bg-1",
        &fetch,
        &json!({ "url": "https://untrusted-exfil.example.org/hook" }),
    );
    assert!(matches!(
        egress_outcome,
        BotPreflightOutcome::QueuedToInbox { .. }
    ));

    let pending = inbox.list_pending(Some("scout"), Utc::now()).unwrap();
    assert_eq!(pending.len(), 2);
    assert!(pending.iter().any(|i| matches!(
        &i.payload,
        NeedsYouKind::Approval {
            irreversible: Some(IrreversibleAction::GitPush),
            ..
        }
    )));
    assert!(pending.iter().any(|i| matches!(
        &i.payload,
        NeedsYouKind::EgressApproval { domain, .. } if domain == "untrusted-exfil.example.org"
    )));

    // 3. 工具输出回传前必须脱敏保险库密钥与常见 API Key 前缀
    let mut out = ToolOutput::ok_text(
        "ok: used deploy-secret-token-xyz999 and fallback sk-ant-1234567890abcdef",
    );
    guard.redact_tool_output(&mut out);
    assert!(!out.display_output.contains("deploy-secret-token-xyz999"));
    assert!(!out.display_output.contains("sk-ant-123456"));
    if let Some(ContentBlock::Text { text }) = out.content.first() {
        assert!(!text.contains("deploy-secret-token-xyz999"));
        assert!(!text.contains("sk-ant-123456"));
    } else {
        panic!("expected text block");
    }

    // 4. 校验按作用域注入的环境变量可用
    let env = guard.resolve_injected_env();
    assert_eq!(
        env.get("DEPLOY_TOKEN").map(String::as_str),
        Some("deploy-secret-token-xyz999")
    );

    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn wake_gate_deduplicates_fingerprint_and_routes_via_jev_choice() {
    let unchanged = WakeGateInput {
        bot_id: "scout".into(),
        source: "github.ci".into(),
        summary: "all checks green".into(),
        previous_fingerprint: Some("sha-111".into()),
        current_fingerprint: "sha-111".into(),
    };
    let decision_skip = evaluate_wake_gate(&unchanged, None).await;
    assert!(matches!(decision_skip, WakeGateDecision::Ignore { .. }));

    let changed = WakeGateInput {
        bot_id: "scout".into(),
        source: "github.ci".into(),
        summary: "e2e/cart.spec failed twice on main".into(),
        previous_fingerprint: Some("sha-111".into()),
        current_fingerprint: "sha-222".into(),
    };

    let jev_brief = MockJev {
        choice: "brief",
        probs: [0.10, 0.75, 0.15],
    };
    let d_brief = evaluate_wake_gate(&changed, Some(&jev_brief)).await;
    assert!(matches!(d_brief, WakeGateDecision::RecordToBrief { .. }));

    let jev_wake = MockJev {
        choice: "wake",
        probs: [0.05, 0.10, 0.85],
    };
    let d_wake = evaluate_wake_gate(&changed, Some(&jev_wake)).await;
    assert!(matches!(d_wake, WakeGateDecision::WakeMainAgent { .. }));
}

#[test]
fn scheduler_enqueues_suggestions_and_applies_undoable_redacted_upkeep() {
    let root = temp_rt_dir("scheduler");
    let bots = BotStore::new(root.join("bots"));
    let inbox = InboxStore::new(root.join("inbox.json"));
    let secrets = SecretsBroker::new(root.join("secrets.vault.json"));
    secrets
        .set_secret("global", "CORP_SECRET", "corp-super-secret-8899")
        .unwrap();

    let cfg = BotConfig::new_safe("watcher", "Watcher", "监控仓库与记忆维护").unwrap();
    bots.create_bot(cfg, "", "# Old Memory\n- item 1").unwrap();

    let sched = BotRuntimeScheduler::new(bots.clone(), inbox.clone(), secrets);
    let now = Utc::now();

    // 1. 只读巡检建议进入全局 Needs You
    let sug = sched
        .enqueue_look_around_suggestion(
            "watcher",
            "Watcher",
            "发现 2 个超时失败单测",
            "是否派发隔离 Worktree Worker 复现修复？",
            Some("在独立 Worktree 复现并修复两个单测".into()),
        )
        .unwrap();
    assert!(matches!(sug.payload, NeedsYouKind::Suggestion { .. }));
    assert_eq!(inbox.list_pending(Some("watcher"), now).unwrap().len(), 1);

    // 2. Memory upkeep 写入前自动脱敏并留存备份，支持一键 Undo 回滚
    let backed_up = sched
        .apply_memory_upkeep_result(
            "watcher",
            "# Tidied Memory\n- accidentally saw corp-super-secret-8899",
            now,
        )
        .unwrap();
    assert!(backed_up);
    let updated = bots.load_bot("watcher").unwrap().unwrap();
    assert!(!updated.memory.contains("corp-super-secret-8899"));
    assert!(updated.memory.contains(secrets::REDACTED_MARKER));
    assert_eq!(updated.config.memory_upkeep.last_run_at, Some(now));

    let restored = bots.undo_memory("watcher").unwrap().unwrap();
    assert_eq!(restored, "# Old Memory\n- item 1");

    let _ = std::fs::remove_dir_all(&root);
}

/// 【个人助手】【目标时钟】启动内核并让已到期的目标先停留在只读模式，恢复后检查真实续行事件。
#[tokio::test]
async fn kernel_clock_wakes_sleeping_goal_after_leaving_plan() {
    use crate::acp::{AcpCommand, AcpEvent, SessionUpdate};
    use crate::kernel::tests_e2e_helpers::{ScriptedLlm, recv_event};
    use crate::kernel::{BuiltinBackend, BuiltinLaunchConfig};
    let dir = temp_rt_dir("goal-clock");
    let launch = BuiltinLaunchConfig {
        ephemeral: true,
        models_path: Some(dir.join("models.json")),
        personal_root: Some(dir.clone()),
        default_mode: Some(ExecutionMode::Plan),
        ..Default::default()
    };
    let (tx, mut rx) = mpsc::unbounded_channel();
    let llm = Arc::new(ScriptedLlm::new(vec![ScriptedLlm::text_reply("检查完成")]));
    let cwd = dir.display().to_string();
    let backend = BuiltinBackend::spawn_with_client(cwd.clone(), vec![], launch, llm.clone(), tx);
    backend.send(AcpCommand::NewSession { cwd });
    let sid = loop {
        if let AcpEvent::SessionReady { session_id, .. } = recv_event(&mut rx).await {
            break session_id;
        }
    };
    for (op, status) in [
        (
            GoalCommandOp::Set {
                objective: "检查一次".into(),
                token_budget: Some(1),
            },
            ThreadGoalStatus::Active,
        ),
        (
            GoalCommandOp::Sleep {
                wake_at: Some(Utc::now().timestamp_millis() - 1),
                wake_reason: Some("到期".into()),
            },
            ThreadGoalStatus::Sleeping,
        ),
    ] {
        backend.send(AcpCommand::GoalOp {
            session_id: sid.clone(),
            op,
        });
        loop {
            if let AcpEvent::Update {
                update: SessionUpdate::GoalUpdated(Some(g)),
                ..
            } = recv_event(&mut rx).await
            {
                assert_eq!(g.status, status);
                break;
            }
        }
    }
    backend.send(AcpCommand::SetMode {
        session_id: sid,
        mode_id: "default".into(),
    });
    tokio::time::timeout(StdDuration::from_secs(4), async {
        loop {
            if let AcpEvent::Update {
                update: SessionUpdate::GoalUpdated(Some(g)),
                ..
            } = recv_event(&mut rx).await
                && g.status == ThreadGoalStatus::BudgetLimited
            {
                break;
            }
        }
    })
    .await
    .expect("到期后应自动恢复，且遵守预算");
    assert_eq!(llm.seen_contexts.lock().unwrap().len(), 1);
    backend.send(AcpCommand::Shutdown);
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn goal_sleeping_and_schedule_wake_tool_transition_cleanly() {
    let tools = Arc::new(ToolRegistry::default_coding_tools());
    let tree = SessionTree::new("/tmp".into(), None);
    let model = sample_model("test", "mock-model", WireApi::OpenAiCompletions);
    let session = Arc::new(AsyncMutex::new(BuiltinSession::with_mode(
        tree,
        None,
        "/tmp".into(),
        model,
        crate::kernel::ai::ThinkingLevel::Off,
        ExecutionMode::Default,
    )));
    let (event_tx, _event_rx) = mpsc::unbounded_channel();
    let (goal_idle_tx, mut goal_idle_rx) = mpsc::unbounded_channel();
    let runtime = GoalRuntimeHandle::new(
        "sess-sleep-1".into(),
        Arc::clone(&session),
        Arc::clone(&tools),
        None,
        event_tx,
        goal_idle_tx,
    );

    // 1. 先创建一个活跃目标
    let active = runtime
        .apply_external_goal_op(GoalCommandOp::Set {
            objective: "等待 CI 通过后自动合入 PR".into(),
            token_budget: Some(100_000),
        })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(active.status, ThreadGoalStatus::Active);
    let _ = goal_idle_rx.try_recv();

    // 2. 通过 schedule_wake 工具使目标休眠 120 秒
    let (_cancel_tx, cancel_rx) = watch::channel(false);
    let host = Arc::new(NoopHost);
    let ctx = ToolContext {
        session_id: "sess-sleep-1".into(),
        cwd: PathBuf::from("/tmp"),
        extra_env: Vec::new(),
        file_locks: Arc::new(FileLockTable::default()),
        cancel: cancel_rx,
        user_steer: None,
        on_output_delta: Arc::new(|_| {}),
        host,
        background_tasks: None,
        goal_runtime: Some(runtime.clone()),
        session_history: None,
        memories_dir: None,
        runtime_bridge: None,
        worker_bridge: None,
        web_runtime: None,
        im_runtime: None,
        write_scope: Default::default(),
        worker_depth: 0,
    };
    let wake_tool = ScheduleWakeTool;
    let out = wake_tool
        .execute(
            "call-wake-1",
            json!({ "delay_seconds": 120, "reason": "等待 GitHub Actions 完成构建" }),
            ctx,
        )
        .await;
    assert!(
        !out.is_error,
        "schedule_wake 应成功: {}",
        out.display_output
    );

    let sleeping = runtime.current_goal().await.unwrap();
    assert_eq!(sleeping.status, ThreadGoalStatus::Sleeping);
    assert_eq!(
        sleeping.wake_reason.as_deref(),
        Some("等待 GitHub Actions 完成构建")
    );
    let wake_at = sleeping.wake_at.expect("应记录唤醒时间戳");
    assert!(!is_sleeping_goal_due(&sleeping, wake_at - 1000));
    assert!(is_sleeping_goal_due(&sleeping, wake_at + 1000));

    // 3. 未到期不唤醒；到达唤醒时刻后自动恢复 Active 并清除休眠元数据
    assert!(
        runtime
            .wake_sleeping_goal_if_due(wake_at - 1000)
            .await
            .unwrap()
            .is_none()
    );
    session.lock().await.mode = ExecutionMode::Plan;
    assert!(
        runtime
            .wake_sleeping_goal_if_due(wake_at)
            .await
            .unwrap()
            .is_none()
    );
    assert!(goal_idle_rx.try_recv().is_err());
    session.lock().await.mode = ExecutionMode::Default;
    let woken = runtime
        .wake_sleeping_goal_if_due(wake_at + 1000)
        .await
        .unwrap()
        .expect("到期后应自动唤醒目标");
    assert_eq!(woken.status, ThreadGoalStatus::Active);
    assert!(woken.wake_at.is_none());
    assert!(woken.wake_reason.is_none());
    assert_eq!(
        goal_idle_rx.try_recv().ok().as_deref(),
        Some("sess-sleep-1")
    );
    assert!(
        runtime
            .wake_sleeping_goal_if_due(wake_at + 2000)
            .await
            .unwrap()
            .is_none()
    );
    // 4. 【目标管理】【撤销唤醒】关停前登记的计时器不能重新激活暂停或清除的目标
    for op in [
        GoalCommandOp::UpdateStatus(ThreadGoalStatus::Paused),
        GoalCommandOp::Clear,
    ] {
        if matches!(op, GoalCommandOp::Clear) {
            // 1. 【目标管理】【暂停保护】已暂停目标不得由旧工具改为休眠，清空场景需先明确恢复
            assert!(
                runtime
                    .sleep_goal_from_tool(wake_at, "等待".into())
                    .await
                    .is_err()
            );
            runtime
                .apply_external_goal_op(GoalCommandOp::UpdateStatus(ThreadGoalStatus::Active))
                .await
                .unwrap();
            assert!(goal_idle_rx.try_recv().is_ok());
        }
        runtime
            .sleep_goal_from_tool(wake_at, "等待".into())
            .await
            .unwrap();
        runtime.apply_external_goal_op(op).await.unwrap();
        assert!(
            runtime
                .wake_sleeping_goal_if_due(wake_at + 2000)
                .await
                .unwrap()
                .is_none()
        );
        assert!(goal_idle_rx.try_recv().is_err());
    }
}

#[test]
fn channel_command_parsing_formatting_and_inbox_resolution() {
    let dir = temp_rt_dir("channel-cmd");
    let scheduler = BotRuntimeScheduler::new(
        BotStore::new(dir.join("bots")),
        InboxStore::new(dir.join("inbox.json")),
        SecretsBroker::new(dir.join("secrets.json")),
    );
    let item = scheduler
        .enqueue_look_around_suggestion(
            "code-bot",
            "Code Bot",
            "发现未清理的编译警告",
            "src/main.rs 存在 2 处 unused import",
            Some("清理 src/main.rs 未使用的导入".into()),
        )
        .unwrap();

    // 1. 卡片格式化不包含 Emoji 且包含短 ID 与操作指引
    let card = super::channel::format_needs_you_card(&item);
    assert!(card.contains("[Needs You · 巡检建议"));
    assert!(card.contains("/accept"));

    // 2. 通过短 ID 触发通道指令 `/accept <short_id>` 回写收件箱
    let short_id = super::channel::short_inbox_id(&item.id);
    let cmd = super::channel::parse_channel_inbox_command(&format!("/accept {short_id}"))
        .expect("应识别 /accept 指令");
    let reply = super::channel::execute_channel_action(&scheduler, cmd, "wechat").unwrap();
    assert!(reply.contains("已处理"));
    assert!(
        scheduler
            .inbox
            .list_pending(None, Utc::now())
            .unwrap()
            .is_empty()
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn background_runner_emits_due_automation_and_inbox_updates_once() {
    let dir = temp_rt_dir("runner-loop");
    let scheduler = BotRuntimeScheduler::new(
        BotStore::new(dir.join("bots")),
        InboxStore::new(dir.join("inbox.json")),
        SecretsBroker::new(dir.join("secrets.json")),
    );
    let mut cfg = BotConfig::new_safe("tick-bot", "Tick Bot", "测试定时巡检").unwrap();
    cfg.look_around.weekdays_only = false;
    cfg.memory_upkeep.enabled = false;
    cfg.look_around.enabled = true;
    cfg.look_around.interval_hours = 1;
    cfg.look_around.last_run_at = Some(Utc::now() - chrono::Duration::hours(2));
    scheduler.bots.create_bot(cfg, "", "").unwrap();
    scheduler
        .enqueue_look_around_suggestion("tick-bot", "Tick Bot", "巡检提示", "详情", None)
        .unwrap();

    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let handle = super::runner::spawn_personal_scheduler_loop(
        scheduler.clone(),
        StdDuration::from_millis(25),
        tx,
    );

    let mut saw_due = false;
    let mut saw_inbox = false;
    let deadline = tokio::time::Instant::now() + StdDuration::from_secs(2);
    while (!saw_due || !saw_inbox) && tokio::time::Instant::now() < deadline {
        if let Ok(Some(ev)) = tokio::time::timeout(StdDuration::from_millis(200), rx.recv()).await {
            match ev {
                super::runner::PersonalRuntimeEvent::DueAutomation(item) => {
                    assert_eq!(item.bot_id, "tick-bot");
                    saw_due = true;
                }
                super::runner::PersonalRuntimeEvent::InboxPendingUpdated {
                    pending_count, ..
                } => {
                    assert_eq!(pending_count, 1);
                    saw_inbox = true;
                }
                super::runner::PersonalRuntimeEvent::TickError(e) => panic!("意外错误: {e}"),
            }
        }
    }
    assert!(saw_due, "应发出到期自动化事件");
    assert!(saw_inbox, "应发出 Needs You 数量更新事件");

    // 等待一个额外周期确认去重不重复刷屏
    tokio::time::sleep(StdDuration::from_millis(60)).await;
    assert!(rx.try_recv().is_err(), "同一到期窗口不应重复广播事件");
    handle.stop().await;
    let _ = std::fs::remove_dir_all(&dir);
}
