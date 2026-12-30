//! 【目标管理】【回归测试】使用隔离的会话目录和脚本模型，验证自动执行、手动操作和接管边界。

use crate::acp::{
    AcpCommand as Cmd, AcpEvent as Event, GoalCommandOp as Op, GoalDraft, SessionUpdate as Update,
    ThreadGoal, ThreadGoalStatus as Status,
};
use crate::kernel::ai::{AssistantMessage, ContentBlock, LlmMessage};
use crate::kernel::goal::{display, parse_goal_args, persistent};
use crate::kernel::tests_e2e_helpers::{MockStep, ScriptedLlm, recv_event, temp_workspace};
use crate::kernel::{BuiltinBackend, BuiltinLaunchConfig};
use serde_json::json;
use std::sync::Arc;
use tokio::sync::mpsc;

struct Fixture {
    backend: BuiltinBackend,
    rx: mpsc::UnboundedReceiver<Event>,
    model: Arc<ScriptedLlm>,
    sid: String,
    dir: std::path::PathBuf,
}

impl Fixture {
    /// 【目标管理】【启动内核】用 steps 作为唯一模型响应，返回已建立普通会话的测试环境。
    async fn start(steps: Vec<MockStep>) -> Self {
        let model = Arc::new(ScriptedLlm::new(steps));
        let dir = temp_workspace("goal-runtime");
        let (tx, rx) = mpsc::unbounded_channel();
        let launch = BuiltinLaunchConfig {
            sessions_dir: Some(dir.join("sessions")),
            report_background_turns: true,
            ..Default::default()
        };
        let backend = BuiltinBackend::spawn_with_client(
            dir.display().to_string(),
            Vec::new(),
            launch,
            model.clone(),
            tx,
        );
        let mut f = Self {
            backend,
            rx,
            model,
            dir,
            sid: String::new(),
        };
        f.open(false, false).await;
        f
    }

    /// 【目标管理】【打开会话】由 load 选择接管或新建，核对持续状态 expected 并记录会话编号。
    async fn open(&mut self, load: bool, expected: bool) {
        let cwd = self.dir.display().to_string();
        self.backend.send(if load {
            Cmd::LoadSession {
                session_id: self.sid.clone(),
                cwd,
            }
        } else {
            Cmd::NewSession { cwd }
        });
        loop {
            if let Event::SessionReady {
                session_id,
                config_options,
                ..
            } = recv_event(&mut self.rx).await
            {
                if load {
                    assert_eq!(session_id, self.sid);
                }
                self.sid = session_id;
                assert_eq!(persistent::enabled(&config_options), expected);
                break;
            }
        }
    }

    /// 【目标管理】【发出命令】向当前会话发送 op，不预判执行结果。
    fn op(&self, op: Op) {
        self.backend.send(Cmd::GoalOp {
            session_id: self.sid.clone(),
            op,
        });
    }

    /// 【目标管理】【模拟输入】向当前会话提交 id 和 text，等待真实完成事件，返回本次收到的目标快照。
    async fn prompt(&mut self, id: u64, text: &str) -> Vec<ThreadGoal> {
        self.backend.send(Cmd::Prompt {
            session_id: self.sid.clone(),
            prompt_id: id,
            text: text.into(),
            images: Vec::new(),
        });
        let mut goals = vec![];
        loop {
            match recv_event(&mut self.rx).await {
                Event::Update {
                    update: Update::GoalUpdated(Some(g)),
                    ..
                } => goals.push(g),
                Event::PromptFinished { prompt_id, .. }
                    if prompt_id == id || (id == 0 && prompt_id >= 1 << 61) =>
                {
                    break;
                }
                Event::Error(err) => panic!("{err}"),
                _ => {}
            }
        }
        goals
    }

    /// 【目标管理】【等待状态】等到指定 status 的真实快照，返回目标，超时则测试失败。
    async fn goal(&mut self, status: Status) -> ThreadGoal {
        loop {
            if let Event::Update {
                session_id,
                update: Update::GoalUpdated(Some(g)),
            } = recv_event(&mut self.rx).await
                && session_id == self.sid
                && g.status == status
            {
                return g;
            }
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// 【目标管理】【持续开关】同一会话接管保留开关，内部通知与独立会话不能触发目标，用户正文只提交一次。
#[tokio::test]
async fn persistent_is_session_local_and_never_replays_prompts() {
    let mut f = Fixture::start(vec![
        ScriptedLlm::text_reply("通知"),
        ScriptedLlm::text_reply("普通回答"),
        ScriptedLlm::tool_call_reply("done", "update_goal", json!({"status":"complete"})),
        ScriptedLlm::text_reply("验收通过"),
    ])
    .await;
    assert!(f.prompt(1, "/persistent on").await.is_empty());
    f.open(true, true).await;
    assert!(f.prompt(0, "后台任务结束").await.is_empty());
    let first = f.sid.clone();
    f.open(false, false).await;
    assert_ne!(first, f.sid);
    assert!(f.prompt(2, "普通问题").await.is_empty());
    f.sid = first;
    f.open(true, true).await;
    let goals = f.prompt(3, "核对内容\n  保留缩进").await;
    let goal = goals.last().unwrap();
    assert_eq!(goal.status, Status::Complete);
    assert_eq!(goal.continuation.round, 0);
    assert_eq!(goal.objective, "核对内容\n  保留缩进");
    assert_eq!(goal.tokens_used, 125);
    f.prompt(4, "/persistent off").await;
    f.open(true, false).await;
    let ctx = f.model.seen_contexts.lock().unwrap();
    assert_eq!(ctx.len(), 4);
    assert_eq!(ctx[2].messages.iter().filter(|msg|matches!(msg,LlmMessage::User{content,..} if matches!(content.first(),Some(ContentBlock::Text{text}) if text==&goal.objective))).count(),1);
}

/// 【目标管理】【轮次限制】工具不单计轮次，暂停后普通消息不重启，恢复重置连续计数但保留累计用量。
#[tokio::test]
async fn goal_limit_counts_turns_not_tools() {
    let mut f = Fixture::start(vec![
        ScriptedLlm::tool_call_reply("read", "get_goal", json!({})),
        ScriptedLlm::text_reply("第一轮"),
        ScriptedLlm::text_reply("普通回答"),
        ScriptedLlm::text_reply("第二轮"),
    ])
    .await;
    f.prompt(1, "/persistent on").await;
    f.prompt(2, "/goal 完成核对 --max-turns 1 --budget 2k")
        .await;
    let first = f.goal(Status::Paused).await;
    assert_eq!((first.continuation.round, first.tokens_used), (1, 275));
    assert_eq!(first.token_budget, Some(2000));
    assert!(first.continuation.at_limit());
    assert!(f.prompt(3, "查询状态").await.is_empty());
    f.op(Op::UpdateStatus(Status::Active));
    let second = f.goal(Status::Paused).await;
    assert_eq!(first.goal_id, second.goal_id);
    assert_eq!(
        (
            second.continuation.round,
            second.continuation.run_turns,
            second.tokens_used
        ),
        (2, 1, 425)
    );
    assert_eq!(f.model.seen_contexts.lock().unwrap().len(), 4);
}

/// 【目标管理】【自动停止】连续三轮空回复、配额限制和其他错误都必须停止，且状态可区分。
#[tokio::test]
async fn goal_stops_on_failure_or_three_empty_turns() {
    for (steps, status, n) in [
        (
            (0..3)
                .map(|_| ScriptedLlm::text_reply(""))
                .collect::<Vec<MockStep>>(),
            Status::Blocked,
            3,
        ),
        (
            vec![Box::new(|m, _, _| {
                AssistantMessage::failure(m, "rate limit 429".into(), false)
            })],
            Status::UsageLimited,
            1,
        ),
        (
            vec![Box::new(|m, _, _| {
                AssistantMessage::failure(m, "unavailable".into(), false)
            })],
            Status::Blocked,
            1,
        ),
    ] {
        let mut f = Fixture::start(steps).await;
        f.op(Op::Set {
            objective: "检查结果".into(),
            token_budget: None,
        });
        let stopped = f.goal(status).await;
        assert_eq!(stopped.continuation.round, n);
        assert_eq!(f.model.seen_contexts.lock().unwrap().len(), n as usize);
    }
}

/// 【目标管理】【跨端保护】旧工具和过时的客户端草稿不能覆盖新目标，冷恢复不自动启动。
#[tokio::test]
async fn goal_change_invalidates_old_tools_and_restored_runs() {
    use crate::kernel::agent::{BuiltinSession, hooks::ExecutionMode};
    use crate::kernel::ai::{ThinkingLevel, WireApi};
    use crate::kernel::goal::runtime::GoalRuntimeHandle;
    use crate::kernel::session::SessionTree;
    use crate::kernel::tests_unit_helpers::sample_model;
    use crate::kernel::tools::ToolRegistry;
    let state = Arc::new(tokio::sync::Mutex::new(BuiltinSession::with_mode(
        SessionTree::new("/work".into(), None),
        None,
        "/work".into(),
        sample_model("test", "model", WireApi::OpenAiCompletions),
        ThinkingLevel::Off,
        ExecutionMode::Default,
    )));
    let gr = GoalRuntimeHandle::new(
        "test".into(),
        state.clone(),
        Arc::new(ToolRegistry::default_coding_tools()),
        None,
        mpsc::unbounded_channel().0,
        mpsc::unbounded_channel().0,
    );
    state.lock().await.goal_runtime = Some(gr.clone());
    let old = gr
        .apply_external_goal_op(Op::Set {
            objective: "甲".into(),
            token_budget: None,
        })
        .await
        .unwrap()
        .unwrap();
    let stale = gr.for_request(state.lock().await.goal_epoch);
    let draft = Op::Configure(GoalDraft {
        expected_goal_id: Some(old.goal_id),
        replace: true,
        objective: "乙".into(),
        status: Status::Active,
        token_budget: None,
        max_turns: Some(4),
    });
    gr.apply_external_goal_op(draft.clone()).await.unwrap();
    assert!(gr.apply_external_goal_op(draft).await.is_err());
    assert!(stale.update_goal_from_tool(Status::Complete).await.is_err());
    assert!(gr.update_goal_from_tool(Status::Blocked).await.is_err());
    state.lock().await.defer_restored_goal(&None);
    assert!(gr.try_admit_idle_continuation(true).await.is_none());
    assert!(gr.update_goal_from_tool(Status::Complete).await.is_err());
    let current = gr.current_goal().await.unwrap();
    assert_eq!(
        (current.objective.as_str(), current.status),
        ("乙", Status::Paused)
    );
}

/// 【目标管理】【输入与展示】拒绝无效参数，计时只在真实回合内增长，极大预算占比不会溢出。
#[test]
fn goal_inputs_and_clock_are_bounded() {
    use std::time::{Duration, Instant};
    let args = parse_goal_args("检查\n  结果 --budget 1.5m --max-turns=3").unwrap();
    assert_eq!(args.objective, "检查\n  结果");
    assert_eq!(
        (args.token_budget, args.max_turns),
        (Some(1_500_000), Some(3))
    );
    for raw in [
        "--budget 0",
        "--max-turns -1",
        "--budget 1 --budget 2",
        "--max-turns",
        "--max-turns 0",
    ] {
        assert!(parse_goal_args(raw).is_err());
    }
    let mut g = super::mutations::new_goal("计时".into(), Some(u64::MAX));
    g.tokens_used = u64::MAX;
    g.time_used_seconds = 42;
    let now = Instant::now();
    let observed = now - Duration::from_secs(50);
    let started = now - Duration::from_secs(3);
    assert_eq!(display::budget_percent(&g), Some(100));
    assert_eq!(display::live_seconds(&g, observed, None, now), 42);
    assert_eq!(display::live_seconds(&g, observed, Some(started), now), 45);
    assert_eq!(display::live_seconds(&g, started, Some(observed), now), 45);
    g.status = Status::Paused;
    assert_eq!(display::live_seconds(&g, observed, Some(started), now), 42);
}
