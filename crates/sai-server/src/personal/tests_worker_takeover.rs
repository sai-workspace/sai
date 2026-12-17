//! 【Personal Agent】【用户自行接管 Worker 附带近期用户消息测试】验证：
//! 1. 父 Bot 自身通过 `Send` 下发指令完成回合时，不会将 Bot 指令误判为用户自行接管；
//! 2. 用户直接接管已纳管 `agy` 会话发言后，无论是轮次中 `sai bot report` 还是回合结束 `PromptFinished`，
//!    回报给父 Bot 的 `<worker-event>` 均附带脱敏后的近期用户消息且不重复推送已消费记录；
//! 3. `attach` 时若普通会话正处于人工发言运行中，也能补采该条进行中的用户消息。

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use sai_core::acp::{AcpEvent, SessionUpdate};
use sai_core::kernel::BuiltinLaunchConfig;
use sai_core::kernel::ai::{
    AssistantMessage, ContentBlock, LlmClient, LlmContext, LlmMessage, LlmUsage, ModelSpec,
    StopReason, StreamDelta, StreamFuture, StreamOptions,
};
use sai_core::kernel::personal::{
    BotConfig, BotRuntimeScheduler, BotStore, InboxStore, SecretsBroker,
};
use sai_core::worker::bridge::WorkerHostBridge;
use sai_core::worker::{WorkerPermissionPolicy, WorkerRpcRequest, WorkerRpcResponse};

use crate::hub::SessionHub;
use crate::personal::supervisor::BotSupervisor;
use crate::push::PushQueueManager;

struct TakeoverStubLlm {
    recorded_user_texts: Arc<Mutex<Vec<String>>>,
}

impl TakeoverStubLlm {
    fn new(recorded_user_texts: Arc<Mutex<Vec<String>>>) -> Self {
        Self {
            recorded_user_texts,
        }
    }
}

impl LlmClient for TakeoverStubLlm {
    fn stream<'a>(
        &'a self,
        model: &'a ModelSpec,
        context: &'a LlmContext,
        _options: &'a StreamOptions,
        delta_tx: Option<tokio::sync::mpsc::UnboundedSender<StreamDelta>>,
        _cancel: tokio::sync::watch::Receiver<bool>,
    ) -> StreamFuture<'a> {
        // 提取最新一条 User 消息文本供测试断言父 Bot 实际看到的 <worker-event>
        let latest = context
            .messages
            .iter()
            .rev()
            .find_map(|m| match m {
                LlmMessage::User { content, .. } => {
                    let mut buf = String::new();
                    for blk in content {
                        if let ContentBlock::Text { text } = blk {
                            buf.push_str(text);
                        }
                    }
                    Some(buf)
                }
                _ => None,
            })
            .unwrap_or_default();
        self.recorded_user_texts.lock().unwrap().push(latest);
        Box::pin(async move {
            let reply = "已结合用户接管上下文收到汇报。".to_owned();
            if let Some(tx) = delta_tx {
                let _ = tx.send(StreamDelta::Text(reply.clone()));
            }
            AssistantMessage {
                content: vec![ContentBlock::Text { text: reply }],
                api: model.api,
                provider: model.provider.clone(),
                model: model.id.clone(),
                usage: LlmUsage::default(),
                stop_reason: StopReason::Stop,
                error_message: None,
                timestamp: 1,
            }
        })
    }
}

fn temp_takeover_dir(tag: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir =
        std::env::temp_dir().join(format!("sai-takeover-{tag}-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// 【子代理】【纳管并行上限】无参数，验证离线失败不占名额，重试成功后拒绝重复派发，无返回值。
#[tokio::test]
async fn parallel_limit_recovers_after_adopted_dispatch_failure() {
    let dir = temp_takeover_dir("parallel");
    std::fs::write(dir.join("agent.json"), r#"{"subagent":{"maxParallel":1}}"#).unwrap();
    let launch = BuiltinLaunchConfig {
        models_path: Some(dir.join("models.json")),
        ..Default::default()
    };
    let hub = SessionHub::new(
        dir.clone(),
        vec![],
        "builtin".into(),
        launch.clone(),
        Arc::new(PushQueueManager::new()),
    );
    let bridge = super::worker_bridge::UnifiedWorkerBridge::new(Arc::clone(&hub), launch);
    // 1. 【子代理】【离线纳管】只有镜像会话，尚无宿主接收指令
    hub.ingest_host_event(
        "host",
        "winc",
        "session",
        "builtin",
        &dir.to_string_lossy(),
        &AcpEvent::SessionReady {
            session_id: "session".into(),
            config_options: vec![],
            modes: vec![],
            current_mode: None,
            current_model_name: None,
            tier: None,
            is_load: false,
        },
    );
    let attach = serde_json::from_value(serde_json::json!({
        "op":"attach", "session_id":"session", "parent_session_id":"bot_ops"
    }))
    .unwrap();
    let WorkerRpcResponse::Ok {
        worker: Some(worker),
        ..
    } = bridge.dispatch(attach).await
    else {
        panic!("空闲会话应能纳管")
    };
    let send = || WorkerRpcRequest::Send {
        target: worker.worker_id.clone(),
        prompt: "检查".into(),
        timeout_secs: None,
        wait: false,
    };
    assert!(
        matches!(bridge.dispatch(send()).await, WorkerRpcResponse::Err { message } if message.contains("投递至纳管会话失败"))
    );
    assert!(!hub.inspect_live_session("session").unwrap().3);
    // 2. 【子代理】【重试派发】恢复连接后只允许一条任务进入宿主队列
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    hub.register_host_sink("host".into(), tx);
    assert!(matches!(
        bridge.dispatch(send()).await,
        WorkerRpcResponse::Ok { .. }
    ));
    assert!(rx.try_recv().is_ok());
    assert!(
        matches!(bridge.dispatch(send()).await, WorkerRpcResponse::Err { message } if message.starts_with("SUBAGENT_PARALLEL_LIMIT"))
    );
    assert!(rx.try_recv().is_err());
    bridge.shutdown_all();
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn adopted_worker_takeover_attaches_recent_user_messages_without_false_positives() {
    let dir = temp_takeover_dir("agy-takeover");
    let sched = BotRuntimeScheduler::new(
        BotStore::new(dir.join("bots")),
        InboxStore::new(dir.join("inbox.json")),
        SecretsBroker::new(dir.join("secrets.vault.json")),
    );
    let mut cfg = BotConfig::new_safe("coord-bot", "CoordBot", "接管汇报测试").unwrap();
    cfg.auto_start = true;
    sched
        .bots
        .create_bot(cfg, "# SOUL\n严谨协调", "# MEMORY")
        .unwrap();

    let recorded = Arc::new(Mutex::new(Vec::<String>::new()));
    let llm: Arc<dyn LlmClient> = Arc::new(TakeoverStubLlm::new(Arc::clone(&recorded)));
    let hub = SessionHub::new(
        dir.clone(),
        vec![dir.clone()],
        "builtin".into(),
        BuiltinLaunchConfig::default(),
        Arc::new(PushQueueManager::new()),
    );
    let (host_tx, _host_rx) = tokio::sync::mpsc::unbounded_channel();
    hub.register_host_sink("host-winc".into(), host_tx);

    let sup = BotSupervisor::new(
        sched,
        Arc::clone(&hub),
        Some(llm),
        BuiltinLaunchConfig::default(),
        dir.clone(),
        dir.join("runtime_manifest.json"),
        0,
    );
    let bot_sid = sup.start_bot("coord-bot").unwrap();

    // 1. 注册一个外部 agy 普通会话并纳管为 coord-bot 的 Worker（不带初始 prompt）
    hub.ingest_host_event(
        "host-winc",
        "winc",
        "agy-sess-1",
        "agy",
        &dir.to_string_lossy(),
        &AcpEvent::SessionReady {
            session_id: "agy-sess-1".into(),
            config_options: Vec::new(),
            modes: Vec::new(),
            current_mode: None,
            current_model_name: Some("Gemini".into()),
            tier: None,
            is_load: false,
        },
    );
    let bridge = sup.worker_bridge().clone();
    let attach_resp = bridge
        .dispatch(WorkerRpcRequest::Attach {
            session_id: "agy-sess-1".into(),
            parent_session_id: Some(bot_sid.clone()),
            name: Some("agy-worker".into()),
            role: Some("coder".into()),
            group: None,
            scope: None,
            prompt: None,
            permission: Some(WorkerPermissionPolicy::Ask),
            readonly: false,
            wait: false,
            timeout_secs: None,
            oneshot: false,
            depth: 1,
        })
        .await;
    let wid = match attach_resp {
        WorkerRpcResponse::Ok {
            worker: Some(w), ..
        } => w.worker_id,
        other => panic!("attach 应成功，实际: {other:?}"),
    };
    tokio::time::sleep(Duration::from_millis(60)).await;

    // 2. Bot 自身通过 Send 下发任务并结束回合：不得触发 Recent direct user messages
    let _ = bridge
        .dispatch(WorkerRpcRequest::Send {
            target: wid.clone(),
            prompt: "排查登录模块单测".into(),
            timeout_secs: None,
            wait: false,
        })
        .await;
    hub.ingest_host_event(
        "host-winc",
        "winc",
        "agy-sess-1",
        "agy",
        &dir.to_string_lossy(),
        &AcpEvent::Update {
            session_id: "agy-sess-1".into(),
            update: SessionUpdate::AgentMessageChunk("登录单测已通过".into()),
        },
    );
    hub.ingest_host_event(
        "host-winc",
        "winc",
        "agy-sess-1",
        "agy",
        &dir.to_string_lossy(),
        &AcpEvent::PromptFinished {
            prompt_id: 1,
            stop_reason: "end_turn".into(),
            usage: None,
        },
    );

    let mut saw_bot_turn = false;
    for _ in 0..30 {
        let snap = recorded.lock().unwrap().clone();
        if let Some(ev) = snap.iter().find(|p| p.contains("登录单测已通过")) {
            assert!(
                !ev.contains("Recent direct user messages"),
                "Bot 自身下发指令不应误报为用户自行接管: {ev}"
            );
            saw_bot_turn = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(saw_bot_turn, "父 Bot 应收到首轮完成回报");

    // 3. 用户直接在桌面宿主接管该 agy Worker 发言（含敏感凭据），随后 Worker 走 sai bot report 中期汇报
    hub.ingest_host_user_prompt(
        "host-winc",
        "winc",
        "agy-sess-1",
        "agy",
        &dir.to_string_lossy(),
        "先别改登录了，改查支付回调超时的日志，临时密钥 sk-1234567890abcdef1234567890".into(),
        Vec::new(),
    );
    tokio::time::sleep(Duration::from_millis(60)).await;

    sup.deliver_worker_report(
        "coord-bot",
        wid.clone(),
        None,
        "progress".into(),
        "已切换为排查支付回调日志，发现超时告警".into(),
        Vec::new(),
        None,
    )
    .unwrap();

    let mut saw_mid_takeover = false;
    for _ in 0..30 {
        let snap = recorded.lock().unwrap().clone();
        if let Some(ev) = snap.iter().find(|p| p.contains("已切换为排查支付回调日志")) {
            assert!(
                ev.contains("Recent direct user messages to this worker"),
                "中期汇报必须附带用户接管消息区段: {ev}"
            );
            assert!(ev.contains("先别改登录了，改查支付回调超时的日志"));
            assert!(
                !ev.contains("sk-1234567890abcdef1234567890"),
                "用户接管消息中的密钥必须脱敏: {ev}"
            );
            saw_mid_takeover = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(saw_mid_takeover, "父 Bot 应收到附带近期用户消息的中期汇报");

    // 4. 用户再补发一条接管消息后回合完工：完工回报仅附带新增消息，不重复携带已消费的上一条
    hub.ingest_host_user_prompt(
        "host-winc",
        "winc",
        "agy-sess-1",
        "agy",
        &dir.to_string_lossy(),
        "顺便把完整错误堆栈整理给我".into(),
        Vec::new(),
    );
    tokio::time::sleep(Duration::from_millis(40)).await;
    hub.ingest_host_event(
        "host-winc",
        "winc",
        "agy-sess-1",
        "agy",
        &dir.to_string_lossy(),
        &AcpEvent::Update {
            session_id: "agy-sess-1".into(),
            update: SessionUpdate::AgentMessageChunk("已整理支付回调错误堆栈并定位根因".into()),
        },
    );
    hub.ingest_host_event(
        "host-winc",
        "winc",
        "agy-sess-1",
        "agy",
        &dir.to_string_lossy(),
        &AcpEvent::PromptFinished {
            prompt_id: 2,
            stop_reason: "end_turn".into(),
            usage: None,
        },
    );

    let mut saw_finish_takeover = false;
    for _ in 0..30 {
        let snap = recorded.lock().unwrap().clone();
        if let Some(ev) = snap
            .iter()
            .find(|p| p.contains("已整理支付回调错误堆栈并定位根因"))
        {
            assert!(ev.contains("Recent direct user messages to this worker"));
            assert!(ev.contains("顺便把完整错误堆栈整理给我"));
            assert!(
                !ev.contains("先别改登录了"),
                "已随中期汇报消费的旧消息不应在完工汇报重复出现: {ev}"
            );
            saw_finish_takeover = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        saw_finish_takeover,
        "父 Bot 应收到附带新增接管消息的完工回报"
    );

    sup.shutdown_all();
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn bot_worker_snapshots_endpoint_returns_transcript_and_honors_since_version_and_action() {
    let dir = temp_takeover_dir("worker-snapshots-http");
    let bots_root = dir.join("bots");
    let store = BotStore::new(bots_root.clone());
    let mut cfg = BotConfig::new_safe("snap-bot", "SnapBot", "快照接口测试").unwrap();
    cfg.auto_start = false;
    store.create_bot(cfg, "# SOUL", "# MEMORY").unwrap();

    let lock_path = dir.join("server.lock");
    let server = crate::SaiServerHandle::start(crate::SaiServerConfig {
        host_kind: "test-daemon".into(),
        port: 0,
        enable_lan_relocate: false,
        write_lock_file: true,
        lock_path: Some(lock_path.clone()),
        device_store_path: Some(dir.join("devices.json")),
        personal_root: Some(dir.clone()),
        personal_tick_interval: Some(Duration::from_secs(60)),
        llm_override: Some(Arc::new(TakeoverStubLlm::new(Arc::new(Mutex::new(
            Vec::new(),
        ))))),
        default_cwd: dir.clone(),
        extra_workspaces: vec![dir.clone()],
        launch: BuiltinLaunchConfig {
            ephemeral: false,
            models_path: Some(dir.join("models.json")),
            personal_root: Some(dir.clone()),
            ..BuiltinLaunchConfig::default()
        },
        ..crate::SaiServerConfig::default()
    })
    .await
    .unwrap();

    let lock = crate::ipc::read_lock_file(&lock_path).unwrap();
    let client = crate::ipc::attach::AttachClient::from_lock(&lock)
        .await
        .unwrap();
    let bot_sid = client.start_bot("snap-bot").await.unwrap();

    // 1. 往 SessionHub 注入带用户消息、工具调用与助手回复的活跃 agy 会话并纳管为 snap-bot 的 Worker
    let (host_tx, _host_rx) = tokio::sync::mpsc::unbounded_channel();
    server.hub().register_host_sink("winc-snap".into(), host_tx);
    server.hub().ingest_host_event(
        "winc-snap",
        "winc",
        "agy-snap-1",
        "agy",
        &dir.to_string_lossy(),
        &AcpEvent::SessionReady {
            session_id: "agy-snap-1".into(),
            config_options: Vec::new(),
            modes: Vec::new(),
            current_mode: None,
            current_model_name: Some("Gemini".into()),
            tier: None,
            is_load: false,
        },
    );
    server.hub().ingest_host_user_prompt(
        "winc-snap",
        "winc",
        "agy-snap-1",
        "agy",
        &dir.to_string_lossy(),
        "检查仓库中的配置开关".into(),
        Vec::new(),
    );
    server.hub().ingest_host_event(
        "winc-snap",
        "winc",
        "agy-snap-1",
        "agy",
        &dir.to_string_lossy(),
        &AcpEvent::Update {
            session_id: "agy-snap-1".into(),
            update: SessionUpdate::ToolCall {
                call_id: "call-1".into(),
                name: "read_file".into(),
                title: "read_file config.rs".into(),
                kind: "read".into(),
                status: "completed".into(),
                raw_input: Some(serde_json::json!({"path": "config.rs"})),
                output: Some("self_managed_context: false".into()),
                diffs: Vec::new(),
                images: Vec::new(),
            },
        },
    );
    server.hub().ingest_host_event(
        "winc-snap",
        "winc",
        "agy-snap-1",
        "agy",
        &dir.to_string_lossy(),
        &AcpEvent::Update {
            session_id: "agy-snap-1".into(),
            update: SessionUpdate::AgentMessageChunk("开关位于 config.rs。".into()),
        },
    );
    server.hub().ingest_host_event(
        "winc-snap",
        "winc",
        "agy-snap-1",
        "agy",
        &dir.to_string_lossy(),
        &AcpEvent::PromptFinished {
            prompt_id: 1,
            stop_reason: "end_turn".into(),
            usage: None,
        },
    );

    let attach_msg = client
        .attach_session_to_bot("snap-bot", "agy-snap-1", Some("config-finder"))
        .await
        .unwrap();
    assert!(attach_msg.contains("config-finder"));
    assert_eq!(bot_sid, "bot_snap-bot");

    // 1.5 模拟宿主对一次性 <worker-protocol> 注入完成确认回合，使会话回到空闲态
    server.hub().ingest_host_event(
        "winc-snap",
        "winc",
        "agy-snap-1",
        "agy",
        &dir.to_string_lossy(),
        &AcpEvent::PromptFinished {
            prompt_id: 2,
            stop_reason: "end_turn".into(),
            usage: None,
        },
    );
    tokio::time::sleep(Duration::from_millis(40)).await;

    // 2. 首次拉取完整快照：必须包含真实 tool_calls_count 与完整 Transcript（用户/工具/助手）
    let (v1, first_list) = client
        .list_bot_worker_snapshots("snap-bot", None)
        .await
        .unwrap();
    let workers = first_list.expect("首次无 since_version 应返回完整 Worker 快照列表");
    assert_eq!(workers.len(), 1);
    let w = &workers[0];
    assert_eq!(w.summary.name, "config-finder");
    assert_eq!(w.summary.tool_calls_count, 1);
    assert!(!w.busy);
    assert!(
        w.transcript.entries.len() >= 3,
        "还原的 Worker Transcript 应包含用户、工具与助手条目，实际: {}",
        w.transcript.entries.len()
    );

    // 3. 携带相同 since_version 再次查询：必须命中 unchanged 零序列化短路
    let (v1_again, unchanged_list) = client
        .list_bot_worker_snapshots("snap-bot", Some(v1))
        .await
        .unwrap();
    assert_eq!(v1_again, v1);
    assert!(unchanged_list.is_none());

    // 4. 经控制面关闭该 Worker 后版本号递增，增量查询立即返回空列表
    let (ok, close_msg) = client
        .bot_worker_action("snap-bot", &w.summary.worker_id, "close", false, false)
        .await
        .unwrap();
    assert!(ok, "close 动作应成功: {close_msg}");
    let (v2, after_close) = client
        .list_bot_worker_snapshots("snap-bot", Some(v1))
        .await
        .unwrap();
    assert!(v2 > v1, "关闭 Worker 后快照版本号应递增");
    assert!(after_close.expect("变更后应返回新快照").is_empty());

    server.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}
