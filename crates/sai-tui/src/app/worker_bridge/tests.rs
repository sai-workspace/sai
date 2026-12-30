use super::*;
use crate::app::App;
use crate::kernel::personal::{
    AutomationKind, BotConfig, BotPermissionMode, BotRuntimeScheduler, BotStore, InboxStore,
    SecretsBroker,
};
use crate::worker::{WorkerPermissionPolicy, WorkerRpcRequest, WorkerRpcResponse};
use sai_core::WorkerHostBridge;
use std::sync::Arc;

/// 【个人助手】【终端派发】构造隔离的只读助手，验证原生桥接、并发上限和进度，无模型请求。
#[tokio::test]
async fn bot_spawn_through_tui_preserves_limits_and_progress() {
    let root = std::env::temp_dir().join(format!("sai-bridge-{:x}", rand::random::<u64>()));
    let project = root.join("project");
    let scope = project.join("src");
    std::fs::create_dir_all(&scope).unwrap();
    let scheduler = BotRuntimeScheduler::new(
        BotStore::new(root.join("bots")),
        InboxStore::new(root.join("inbox.json")),
        SecretsBroker::new(root.join("vault.json")),
    );
    let mut config = BotConfig::new_safe("test", "测试", "").unwrap();
    config.permission_mode = BotPermissionMode::ReadOnly;
    config.max_concurrent_workers = 1;
    config.workspaces = vec![project.clone()];
    let profile = scheduler.bots.create_bot(config, "", "").unwrap();
    let guard =
        Arc::new(scheduler.build_guard_for_run(&profile, AutomationKind::Routine, None, false));
    let mut app = App::new(None, project.display().to_string(), None, false, false);
    app.transcript.session_id = Some("parent".into());
    app.workers.runs_root = root.join("runs");
    app.primary_host.builtin_launch.models_path = Some(root.join("models.json"));
    app.workers.builtin_launch.models_path = Some(root.join("models.json"));
    let (tx, mut rx) = mpsc::unbounded_channel();
    let bridge = Arc::new(TuiWorkerBridge { tx });
    let spawn:WorkerRpcRequest = serde_json::from_value(serde_json::json!({"op":"spawn","cwd":project,"scope":scope,"acp":"builtin","mode":"yolo","permission":"auto","parent_session_id":"parent"})).unwrap();
    for attempt in 0..2 {
        let mut pending = bridge.spawn_for_bot(spawn.clone(), guard.clone());
        tokio::select! {
            response = &mut pending => panic!("未进入终端控制器：{response:?}"),
            call = rx.recv() => app.handle_worker_control_call(call.unwrap()),
        }
        let response = pending.await;
        if attempt == 1 {
            assert!(matches!(response,WorkerRpcResponse::Err{message} if message.contains("并发")));
            break;
        }
        let WorkerRpcResponse::Ok {
            worker: Some(w), ..
        } = response
        else {
            panic!("{response:?}")
        };
        assert_eq!(w.permission, WorkerPermissionPolicy::Readonly);
        assert_eq!(w.cwd, scope.display().to_string());
        let key = crate::worker::worker_slot_key(&w.worker_id);
        let bid = app.parallel_sessions[&key].backend_id;
        app.handle_worker_acp_event(
            bid,
            crate::acp::AcpEvent::Update {
                session_id: "child".into(),
                update: crate::acp::SessionUpdate::Plan(vec![crate::acp::PlanItem {
                    content: "读取源码".into(),
                    status: "in_progress".into(),
                }]),
            },
        );
        let status = serde_json::to_value(app.worker_summary_for_key(&key, false)).unwrap();
        assert!(status["progress"].as_str().unwrap().contains("读取源码"));
    }
    drop(app);
    std::fs::remove_dir_all(root).unwrap();
}
