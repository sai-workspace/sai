//! 【计划值守】【隔离回归】使用临时档案和脚本模型验证后台启动、停止、重连查询与终态。

use super::*;

use std::fs;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use sai_core::kernel::{
    BuiltinLaunchConfig,
    ai::*,
    personal::{
        AutomationKind, AutomationSpec, BotConfig, BotRuntimeScheduler, BotStore,
        InboxResolutionKind, InboxStore, RunStatus, ScheduleSpec, SecretsBroker,
    },
};
use sai_protocol::schedules::{ScheduleJobSnapshot, ScheduleRequest, ScheduleState};
use tokio::sync::{mpsc as events, watch};

/// 【计划值守】【脚本模型】离线返回一次写入工具申请和结束消息，不访问真实供应商。
struct WriteRequest;

impl LlmClient for WriteRequest {
    /// 【计划值守】【离线回复】按上下文 context 返回一次写入申请或结束文本，不联网。
    fn stream<'a>(
        &'a self,
        model: &'a ModelSpec,
        context: &'a LlmContext,
        _: &'a StreamOptions,
        _: Option<events::UnboundedSender<StreamDelta>>,
        _: watch::Receiver<bool>,
    ) -> StreamFuture<'a> {
        let done = context
            .messages
            .iter()
            .any(|m| matches!(m, LlmMessage::ToolResult { .. }));
        Box::pin(async move {
            let block = if done {
                ContentBlock::Text {
                    text: "已完成".into(),
                }
            } else {
                ContentBlock::ToolCall {
                    id: "call-write".into(),
                    name: "write".into(),
                    arguments: serde_json::json!({"path":"report.txt","content":"日报"}),
                    raw_arguments: None,
                }
            };
            AssistantMessage {
                content: vec![block],
                api: model.api,
                provider: model.provider.clone(),
                model: model.id.clone(),
                usage: LlmUsage::default(),
                stop_reason: if done {
                    StopReason::Stop
                } else {
                    StopReason::ToolUse
                },
                error_message: None,
                timestamp: 1,
            }
        })
    }
}

/// 【计划值守】【测试环境】保存临时根目录、项目目录、调度器和默认配置。
struct Fixture {
    root: std::path::PathBuf,
    project: std::path::PathBuf,
    scheduler: BotRuntimeScheduler,
    config: BotConfig,
    launch: BuiltinLaunchConfig,
}

impl Fixture {
    /// 【计划值守】【创建环境】无参数，返回仅授权单个项目且有一项到期计划的隔离环境。
    fn new() -> Self {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root =
            std::env::temp_dir().join(format!("sai-schedule-{}-{stamp}", std::process::id()));
        let state = root.join("state");
        let project = root.join("project");
        fs::create_dir_all(&project).unwrap();
        let project = sai_core::paths::canonicalize_clean(&project).unwrap();
        let scheduler = BotRuntimeScheduler::new(
            BotStore::new(state.join("bots")),
            InboxStore::new(state.join("inbox.json")),
            SecretsBroker::new(state.join("secrets.vault.json")),
        );
        let mut config = BotConfig::new_workspace("daily", "日报", "").unwrap();
        config.workspaces = vec![project.clone()];
        config.memory_upkeep.enabled = false;
        config.automations.push(AutomationSpec {
            id: "status".into(),
            title: "构建报告".into(),
            prompt: "生成日报".into(),
            schedule: ScheduleSpec::WakeAt {
                at: config.created_at,
            },
            kind: AutomationKind::Routine,
            enabled: true,
            catch_up_on_wake: true,
            use_wake_gate: false,
            last_run_at: None,
        });
        let config = scheduler.bots.create_bot(config, "", "").unwrap().config;
        let launch = BuiltinLaunchConfig {
            models_path: Some(state.join("models.json")),
            personal_root: Some(state),
            ..Default::default()
        };
        Self {
            root,
            project,
            scheduler,
            config,
            launch,
        }
    }

    /// 【计划值守】【启动服务】无参数，返回完全隔离且注入脚本模型的后台计划服务。
    fn server(&self) -> Schedules {
        Schedules::for_test(
            self.scheduler.clone(),
            Arc::new(WriteRequest),
            self.launch.clone(),
        )
    }

    /// 【计划值守】【协议启动配置】无参数，把隔离启动配置转换为协议边界数据。
    fn launch(&self) -> Launch {
        Launch::try_from(&self.launch).unwrap()
    }
}

impl Drop for Fixture {
    /// 【计划值守】【清理环境】无参数，仅删除本用例创建的临时目录。
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// 【计划值守】【启动请求】按测试环境构造指定值守模式的 Start 请求。
fn start_request(f: &Fixture, watch: bool, cwd: &std::path::Path) -> ScheduleRequest {
    ScheduleRequest::Start {
        bot: f.config.id.clone(),
        config: f.config.clone(),
        cwd: cwd.to_owned(),
        watch,
        launch: f.launch(),
    }
}

/// 【计划值守】【等待变化】等待任务版本变化或终态，超时则失败。
async fn wait_change(server: &Schedules, bot: &str, revision: u64) -> ScheduleJobSnapshot {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let response = server
            .handle(ScheduleRequest::Wait {
                bot: bot.into(),
                revision,
                timeout_ms: 100,
                job_id: None,
            })
            .await
            .unwrap();
        let snapshot = response.into_snapshot().unwrap();
        if snapshot.revision != revision || snapshot.is_terminal() {
            return snapshot;
        }
        assert!(Instant::now() < deadline, "等待后台计划任务变化超时");
    }
}

/// 【计划值守】【等待终态】持续查询直到任务进入终态，超时则失败。
async fn wait_terminal(server: &Schedules, bot: &str, mut revision: u64) -> ScheduleJobSnapshot {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let snapshot = wait_change(server, bot, revision).await;
        revision = snapshot.revision;
        if snapshot.is_terminal() {
            return snapshot;
        }
        assert!(Instant::now() < deadline, "等待后台计划终态超时");
    }
}

/// 【计划值守】【单轮执行】验证一轮任务审批恢复、终态保留、无新增和目录与配置复核。
#[tokio::test]
async fn explicit_run_waits_for_approval_and_keeps_terminal_snapshot() {
    let mut f = Fixture::new();
    let server = f.server();
    let started = server
        .handle(start_request(&f, false, &f.project))
        .await
        .unwrap()
        .into_snapshot()
        .unwrap();
    assert_eq!(started.state, ScheduleState::Running);
    assert!(!started.job_id.is_empty());
    let checked = wait_change(&server, "daily", started.revision).await;
    assert_eq!(
        checked.receipts[0].status,
        RunStatus::AwaitingApproval,
        "{checked:?}"
    );
    let done = wait_terminal(&server, "daily", checked.revision).await;
    assert_eq!(done.state, ScheduleState::Completed);
    // 1. 【计划值守】【终态查询】任务结束后仍可按 Bot 重连查询并看到最终回执
    let status = server
        .handle(ScheduleRequest::Status {
            bot: "daily".into(),
        })
        .await
        .unwrap()
        .into_snapshot()
        .unwrap();
    assert_eq!(status.state, ScheduleState::Completed);
    assert_eq!(status.receipts.len(), 1);
    // 2. 【计划值守】【审批恢复】批准后再次显式执行，按原目录写入且只消费一次
    let item = f.scheduler.inbox.list_pending_now(None).unwrap().remove(0);
    f.scheduler
        .inbox
        .resolve(&item.id, InboxResolutionKind::ApproveOnce, "test")
        .unwrap();
    let retry = server
        .handle(start_request(&f, false, &f.project))
        .await
        .unwrap()
        .into_snapshot()
        .unwrap();
    let checked = wait_change(&server, "daily", retry.revision).await;
    assert_eq!(checked.receipts[0].status, RunStatus::Completed);
    let done = wait_terminal(&server, "daily", checked.revision).await;
    assert_eq!(done.state, ScheduleState::Completed);
    let report = f.project.join("report.txt");
    assert_eq!(fs::read_to_string(&report).unwrap(), "日报");
    // 3. 【计划值守】【无新增】没有到期计划和待审请求时不重复写入
    fs::write(&report, "手工更新").unwrap();
    f.config = f.scheduler.bots.load_bot("daily").unwrap().unwrap().config;
    let again = server
        .handle(start_request(&f, false, &f.project))
        .await
        .unwrap()
        .into_snapshot()
        .unwrap();
    let checked = wait_change(&server, "daily", again.revision).await;
    assert!(checked.receipts.is_empty());
    let done = wait_terminal(&server, "daily", checked.revision).await;
    assert_eq!(done.state, ScheduleState::Completed);
    assert_eq!(fs::read_to_string(&report).unwrap(), "手工更新");
}

/// 【计划值守】【范围复核】验证跨目录、过期确认和篡改配置均不能认领任务。
#[tokio::test]
async fn stale_or_unauthorized_start_is_rejected() {
    let f = Fixture::new();
    let server = f.server();
    let root = sai_core::paths::canonicalize_clean(&f.root).unwrap();
    let started = server
        .handle(start_request(&f, false, &root))
        .await
        .unwrap()
        .into_snapshot()
        .unwrap();
    let denied = wait_terminal(&server, "daily", started.revision).await;
    assert_eq!(denied.state, ScheduleState::Failed, "{denied:?}");
    assert!(
        denied
            .error
            .as_deref()
            .is_some_and(|error| error.contains("工作目录")),
        "{denied:?}"
    );
    let mut config = f.config.clone();
    config.automations[0].prompt = "已更改".into();
    f.scheduler.bots.save_config(&mut config).unwrap();
    let error = server
        .handle(start_request(&f, false, &f.project))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("已变更"), "{error}");
    assert!(f.scheduler.run_receipts("daily").unwrap().is_empty());
    assert!(f.scheduler.inbox.list_pending_now(None).unwrap().is_empty());
}

/// 【计划值守】【停止与重连】验证值守任务停止后不领取下一轮、终态可查且服务关闭等待当前执行。
#[tokio::test]
async fn watch_stops_at_safe_boundary_and_shutdown_waits() {
    let mut f = Fixture::new();
    let server = f.server();
    let started = server
        .handle(start_request(&f, true, &f.project))
        .await
        .unwrap()
        .into_snapshot()
        .unwrap();
    let checked = wait_change(&server, "daily", started.revision).await;
    assert_eq!(checked.receipts[0].status, RunStatus::AwaitingApproval);
    assert_eq!(checked.state, ScheduleState::Running);
    // 1. 【计划值守】【重连挂接】目录与模式一致时返回既有任务，不一致时拒绝重复启动
    let duplicate = server
        .handle(start_request(&f, true, &f.project))
        .await
        .unwrap()
        .into_snapshot()
        .unwrap();
    assert_eq!(duplicate.bot, "daily");
    assert_eq!(duplicate.job_id, checked.job_id);
    assert!(duplicate.watch);
    assert_eq!(duplicate.state, ScheduleState::Running);
    let mismatch = server
        .handle(start_request(&f, false, &f.project))
        .await
        .unwrap_err();
    assert!(
        mismatch.to_string().contains("不同的后台计划任务"),
        "{mismatch}"
    );
    let other = f.root.join("project-other");
    fs::create_dir_all(&other).unwrap();
    let mut changed = f.scheduler.bots.load_bot("daily").unwrap().unwrap().config;
    changed
        .workspaces
        .push(sai_core::paths::canonicalize_clean(&other).unwrap());
    f.scheduler.bots.save_config(&mut changed).unwrap();
    f.config = changed.clone();
    let mut request = start_request(&f, true, &other);
    if let ScheduleRequest::Start { config, .. } = &mut request {
        *config = changed;
    }
    let mismatch = server.handle(request).await.unwrap_err();
    assert!(
        mismatch.to_string().contains("不同的后台计划任务"),
        "{mismatch}"
    );
    let stopping = server
        .handle(ScheduleRequest::Stop {
            bot: "daily".into(),
            job_id: None,
        })
        .await
        .unwrap()
        .into_snapshot()
        .unwrap();
    assert_eq!(stopping.state, ScheduleState::Stopping);
    let stopped = wait_terminal(&server, "daily", stopping.revision).await;
    assert_eq!(stopped.state, ScheduleState::Stopped);
    let jobs = match server.handle(ScheduleRequest::Jobs).await.unwrap() {
        ScheduleResponse::Jobs { jobs } => jobs,
        other => panic!("意外的响应：{other:?}"),
    };
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].bot, "daily");
    // 1. 【计划值守】【关闭等待】重新启动值守后调用 shutdown，任务在安全边界进入终态
    let watch = server
        .handle(start_request(&f, true, &f.project))
        .await
        .unwrap()
        .into_snapshot()
        .unwrap();
    server.shutdown().await;
    let final_state = server
        .handle(ScheduleRequest::Status {
            bot: "daily".into(),
        })
        .await
        .unwrap()
        .into_snapshot()
        .unwrap();
    assert!(final_state.is_terminal(), "{watch:?} {final_state:?}");
    assert_eq!(final_state.state, ScheduleState::Stopped);
}

/// 【计划值守】【跨代保护】验证旧代次监控的停止和等待不会作用于新启动的任务。
#[tokio::test]
async fn old_generation_cannot_stop_or_follow_new_job() {
    let f = Fixture::new();
    let server = f.server();
    let first = server
        .handle(start_request(&f, false, &f.project))
        .await
        .unwrap()
        .into_snapshot()
        .unwrap();
    let old_id = first.job_id.clone();
    let checked = wait_change(&server, "daily", first.revision).await;
    let done = wait_terminal(&server, "daily", checked.revision).await;
    assert_eq!(done.state, ScheduleState::Completed);
    let second = server
        .handle(start_request(&f, true, &f.project))
        .await
        .unwrap()
        .into_snapshot()
        .unwrap();
    assert_ne!(second.job_id, old_id);
    let checked = wait_change(&server, "daily", second.revision).await;
    assert_eq!(checked.state, ScheduleState::Running);
    let old_stop = server
        .handle(ScheduleRequest::Stop {
            bot: "daily".into(),
            job_id: Some(old_id.clone()),
        })
        .await
        .unwrap();
    assert!(old_stop.into_snapshot().is_none());
    let old_wait = server
        .handle(ScheduleRequest::Wait {
            bot: "daily".into(),
            revision: checked.revision,
            timeout_ms: 10,
            job_id: Some(old_id),
        })
        .await
        .unwrap();
    assert!(old_wait.into_snapshot().is_none());
    let status = server
        .handle(ScheduleRequest::Status {
            bot: "daily".into(),
        })
        .await
        .unwrap()
        .into_snapshot()
        .unwrap();
    assert_eq!(status.job_id, second.job_id);
    assert_eq!(status.state, ScheduleState::Running);
    let stopping = server
        .handle(ScheduleRequest::Stop {
            bot: "daily".into(),
            job_id: None,
        })
        .await
        .unwrap()
        .into_snapshot()
        .unwrap();
    assert_eq!(stopping.state, ScheduleState::Stopping);
    let stopped = wait_terminal(&server, "daily", stopping.revision).await;
    assert_eq!(stopped.state, ScheduleState::Stopped);
}

/// 【计划值守】【只读查询】验证状态、列表、等待和停止查询不会领取计划或修改 Bot 配置。
#[tokio::test]
async fn queries_do_not_claim_or_modify_bot_config() {
    let f = Fixture::new();
    let server = f.server();
    let before = f.scheduler.bots.load_bot("daily").unwrap().unwrap().config;
    for request in [
        ScheduleRequest::Status {
            bot: "daily".into(),
        },
        ScheduleRequest::Stop {
            bot: "daily".into(),
            job_id: None,
        },
        ScheduleRequest::Jobs,
        ScheduleRequest::Wait {
            bot: "daily".into(),
            revision: 0,
            timeout_ms: 10,
            job_id: None,
        },
    ] {
        server.handle(request).await.unwrap();
    }
    assert!(f.scheduler.run_receipts("daily").unwrap().is_empty());
    assert!(f.scheduler.inbox.list_pending_now(None).unwrap().is_empty());
    let after = f.scheduler.bots.load_bot("daily").unwrap().unwrap().config;
    assert_eq!(after, before);
}
