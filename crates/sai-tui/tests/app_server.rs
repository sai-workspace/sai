//! 【共享服务】【跨进程回归】使用独立档案、真实二进制和受控模型，避免依赖用户配置或真实服务。
#![cfg(target_os = "linux")]
#[path = "app_server/fixture.rs"]
mod fixture;
#[path = "app_server/goal.rs"]
mod goal;
#[path = "app_server/model.rs"]
mod model;
#[path = "app_server/tree.rs"]
mod tree;

use fixture::{BIN, Session, isolated, start, wait_for};
use model::Model;
use sai_client::Client;
use sai_core::{
    WorkerRpcRequest, WorkerRpcResponse,
    acp::{AcpCommand as C, AcpEvent as E},
    kernel::personal::{AutomationKind, AutomationSpec, BotConfig, BotStore, ScheduleSpec},
};
use sai_protocol::{
    BotAction,
    schedules::{ScheduleRequest as Job, ScheduleState},
};
use serde_json::{Value, json};
use std::{fs, path::Path};

/// 【共享服务】【断线与审批】空环境下验证多客户端共享、无订阅续行、抢占审批及重启后不重放。
#[test]
fn shared_turn_and_exact_approval() {
    isolated(async {
        let model = Model::bind().await;
        let client = start().await;
        let a = Session::open(&client, None).await;
        let id = a.id.clone();
        a.prompt(1, "first-input");
        let first = model.receive().await;
        let mut b = Session::open(&client, Some(&id)).await;
        let turn = b
            .until(|event| match event {
                E::TurnJoined { prompt_id, .. } => Some(prompt_id),
                _ => None,
            })
            .await;
        assert_ne!(turn, 1);
        assert_eq!(b.history, ["first-input"]);
        drop((a, b));
        wait_for(&client, &id, |s| s.clients == 0 && s.running).await;
        first.reply("finished-offline").await;
        wait_for(&client, &id, |s| !s.running).await;
        let mut c = Session::open(&client, Some(&id)).await;
        assert_eq!(c.history, ["first-input", "finished-offline"]);
        c.prompt(1, "needs-permission");
        model
            .receive()
            .await
            .tool("bash", json!({"command":"printf x >> count"}))
            .await;
        let rpc = permission(&mut c).await;
        drop(c);
        wait_for(&client, &id, |s| s.clients == 0 && s.pending == 1).await;
        let mut x = Session::open(&client, Some(&id)).await;
        let mut y = Session::open(&client, Some(&id)).await;
        assert_eq!(permission(&mut x).await, rpc);
        assert_eq!(permission(&mut y).await, rpc);
        let answer = |s: &Session, option: &str| {
            s.handle.send(C::AnswerPermission {
                rpc_id: rpc.clone(),
                option_id: Some(option.into()),
            })
        };
        answer(&x, "invalid");
        rejection(&mut x).await;
        assert!(!Path::new("count").exists());
        answer(&x, "allow_once");
        answer(&y, "allow_once");
        let tool = model.receive().await;
        assert_eq!(
            tool.1["messages"].as_array().unwrap().last().unwrap()["role"],
            "tool"
        );
        assert_eq!(fs::read_to_string("count").unwrap(), "x");
        let state = wait_for(&client, &id, |s| s.pending == 0).await;
        assert!(state.running);
        tool.reply("executed-once").await;
        wait_for(&client, &id, |s| !s.running).await;
        drop((x, y));
        let cwd = std::env::current_dir().unwrap();
        let after = Client::restart(Path::new(BIN), &cwd).await.unwrap();
        assert!(client.status().await.is_err());
        assert!(after.status().await.unwrap().sessions.is_empty());
        let (a, b) = tokio::join!(
            Session::open(&after, Some(&id)),
            Session::open(&after, Some(&id))
        );
        assert_eq!(a.history, b.history);
        assert!(
            a.history.iter().any(|s| s == "executed-once"),
            "{:?}",
            a.history
        );
        assert_eq!(after.status().await.unwrap().sessions.len(), 1);
        model.quiet().await;
        assert_eq!(fs::read_to_string("count").unwrap(), "x");
        assert!(Client::stop().await.unwrap());
        assert!(!sai_client::running().unwrap());
    });
}

/// 【共享服务】【读取审批】接收 s 的待裁决卡片，返回跨客户端唯一编号。
async fn permission(s: &mut Session) -> Value {
    s.until(|event| match event {
        E::PermissionRequested(req) => Some(req.rpc_id),
        _ => None,
    })
    .await
}
/// 【共享服务】【无效裁决】确认 s 收到明确拒绝，而不是静默消费卡片。
async fn rejection(s: &mut Session) {
    loop {
        if let E::Error(msg) = s.next().await {
            assert!(msg.contains("审批"), "{msg}");
            return;
        }
    }
}

/// 【共享服务】【子任务接管】父会话关闭后仍可恢复 Worker、裁决并接收回报，工作目录不能越界。
#[test]
fn worker_survives_disconnect() {
    isolated(async {
        let model = Model::bind().await;
        let client = start().await;
        let session = Session::open(&client, None).await;
        let id = session.id.clone();
        let spawn = |cwd: &str| {
            serde_json::from_value::<WorkerRpcRequest>(json!({
            "op":"spawn", "cwd":cwd,"acp":"builtin","prompt":"child request", "permission":"ask", "mode":"yolo"
        })).unwrap()
        };
        assert!(client.worker(&id, spawn("..")).await.is_err());
        let response = client.worker(&id, spawn(".")).await.unwrap();
        assert!(
            matches!(response, WorkerRpcResponse::Ok { .. }),
            "{response:?}"
        );
        let request = model.receive().await;
        drop(session);
        wait_for(&client, &id, |s| s.clients == 0 && s.workers == 1).await;
        request
            .tool("write", json!({"path":"child-file","content":"worker"}))
            .await;
        let mut resumed = Session::open(&client, Some(&id)).await;
        let (worker, rpc) = resumed
            .until(|event| match event {
                E::WorkerSnapshots { workers, .. } => workers.into_iter().find_map(|w| {
                    w.pending_permission
                        .map(|p| (w.summary.worker_id, p.rpc_id))
                }),
                _ => None,
            })
            .await;
        assert!(!Path::new("child-file").exists());
        let approve = |option: &str| {
            client.answer_worker(&id, worker.clone(), rpc.clone(), Some(option.into()))
        };
        assert!(approve("wrong").await.is_err());
        approve("allow_once").await.unwrap();
        assert!(approve("allow_once").await.is_err());
        // 1. 【共享服务】【复用编号】模型重复上一轮的调用编号，旧裁决必须失效
        model
            .receive()
            .await
            .tool("write", json!({"path":"second-file","content":"second"}))
            .await;
        let second = resumed
            .until(|event| match event {
                E::WorkerSnapshots { workers, .. } => workers
                    .into_iter()
                    .filter_map(|w| w.pending_permission)
                    .find(|p| p.rpc_id != rpc)
                    .map(|p| p.rpc_id),
                _ => None,
            })
            .await;
        assert!(approve("allow_once").await.is_err());
        assert!(!Path::new("second-file").exists());
        client
            .answer_worker(&id, worker, second, Some("reject_once".into()))
            .await
            .unwrap();
        model.receive().await.reply("child completed").await;
        assert!(!Path::new("second-file").exists());
        assert_eq!(fs::read_to_string("child-file").unwrap(), "worker");
        resumed
            .until(|event| match event {
                E::WorkerSnapshots { workers, .. } => workers
                    .into_iter()
                    .any(|w| {
                        w.summary.turns_completed == 1 && !w.busy && w.pending_permission.is_none()
                    })
                    .then_some(()),
                _ => None,
            })
            .await;
        let parent = model.receive().await;
        assert!(parent.1["messages"].to_string().contains("child completed"));
        drop(resumed);
        wait_for(&client, &id, |s| s.clients == 0 && s.running).await;
        let mut another = Session::open(&client, Some(&id)).await;
        let turn = another
            .until(|event| match event {
                E::TurnJoined { prompt_id, .. } => Some(prompt_id),
                _ => None,
            })
            .await;
        parent.reply("received").await;
        another
            .until(|event| match event {
                E::PromptFinished { prompt_id, .. } if prompt_id == turn => Some(()),
                _ => None,
            })
            .await;
        wait_for(&client, &id, |s| !s.running).await;
    });
}

/// 【共享服务】【显式授权】已启用的 Bot 和到期计划均不随服务启动，值守由另一个连接查询并停止。
#[test]
fn schedule_and_bot_require_explicit_start() {
    isolated(async {
        let model = Model::bind().await;
        let cwd = std::env::current_dir().unwrap();
        let mut config = BotConfig::new_workspace("daily", "Daily", "").unwrap();
        config.enabled = true;
        config.auto_start = true;
        config.workspaces = vec![cwd.clone()];
        config.memory_upkeep.enabled = false;
        config.automations.push(AutomationSpec {
            id: "routine".into(),
            title: "Daily".into(),
            prompt: "report".into(),
            schedule: ScheduleSpec::WakeAt {
                at: config.created_at,
            },
            kind: AutomationKind::Routine,
            enabled: true,
            catch_up_on_wake: true,
            use_wake_gate: false,
            last_run_at: None,
        });
        let config = BotStore::default_store()
            .create_bot(config, "", "")
            .unwrap()
            .config;
        let bot = config.id.clone();
        let client = start().await;
        let status = || Job::Status { bot: bot.clone() };
        assert!(
            client
                .schedule(status())
                .await
                .unwrap()
                .into_snapshot()
                .is_none()
        );
        let idle = client.bot(BotAction::List).await.unwrap();
        client.bot(BotAction::Start(bot.clone())).await.unwrap();
        assert_ne!(client.bot(BotAction::List).await.unwrap(), idle);
        client.bot(BotAction::Stop(bot.clone())).await.unwrap();
        model.quiet().await;
        let job = client
            .schedule(Job::Start {
                bot: bot.clone(),
                config,
                cwd,
                watch: true,
                launch: Default::default(),
            })
            .await
            .unwrap()
            .into_snapshot()
            .unwrap();
        // 【计划值守】【离线执行】启动请求的短连接已关闭，重新发现服务并查询原任务
        model.receive().await.reply("schedule completed").await;
        let client = Client::discover().await.unwrap();
        let mut actual = client
            .schedule(status())
            .await
            .unwrap()
            .into_snapshot()
            .unwrap();
        while actual.receipts.is_empty() {
            assert_eq!(actual.state, ScheduleState::Running, "{actual:?}");
            actual = client
                .schedule(Job::Wait {
                    bot: bot.clone(),
                    job_id: Some(job.job_id.clone()),
                    revision: actual.revision,
                    timeout_ms: 2000,
                })
                .await
                .unwrap()
                .into_snapshot()
                .unwrap();
        }
        assert_eq!(actual.job_id, job.job_id);
        assert_eq!(actual.state, ScheduleState::Running);
        let stop = client
            .schedule(Job::Stop {
                bot: bot.clone(),
                job_id: Some(job.job_id),
            })
            .await
            .unwrap()
            .into_snapshot()
            .unwrap();
        assert!(matches!(
            stop.state,
            ScheduleState::Stopping | ScheduleState::Stopped
        ));
        let stopped = client
            .schedule(Job::Wait {
                bot,
                job_id: Some(stop.job_id),
                revision: stop.revision,
                timeout_ms: 3000,
            })
            .await
            .unwrap()
            .into_snapshot()
            .unwrap();
        assert_eq!(stopped.state, ScheduleState::Stopped);
        model.quiet().await;
    });
}
