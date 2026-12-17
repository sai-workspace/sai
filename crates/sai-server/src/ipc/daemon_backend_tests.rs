//! 【远程网关】【DaemonBackend 多端互通与断连续传集成测试】验证：
//! 1. 前端（TUI/Winc）通过 `spawn_daemon_backend` 附着 `bot_<id>` 并发送消息，收到回复且不重复回显本人用户气泡；
//! 2. 关闭前端连接（`Shutdown`）不会停止后台 `BotActor`，后台微信入站消息继续正常应答并落盘；
//! 3. 新前端重连 `LoadSession("bot_<id>")` 后通过 `Snapshot` 完整还原历史回合（含关闭期间后台对话）；
//! 4. 守护进程重启并由 `bots/<id>/session.jsonl` 重新水合后，新客户端依然可恢复完整历史时间线。

use std::collections::VecDeque;
use std::net::{IpAddr, Ipv4Addr};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::mpsc;

use sai_core::acp::{AcpCommand, AcpEvent, SessionUpdate};
use sai_core::kernel::BuiltinLaunchConfig;
use sai_core::kernel::ai::{
    AssistantMessage, ContentBlock, LlmClient, LlmContext, LlmUsage, ModelSpec, StopReason,
    StreamDelta, StreamFuture, StreamOptions,
};
use sai_core::kernel::personal::{
    BotConfig, BotRuntimeScheduler, BotStore, InboxStore, SecretsBroker,
};

use crate::ipc::attach::AttachClient;
use crate::ipc::daemon_backend::spawn_daemon_backend;
use crate::personal::bot_actor::BotInboundMessage;
use crate::{SaiServerConfig, SaiServerHandle};

struct FixedRepliesLlm {
    replies: Mutex<VecDeque<String>>,
    received_images: Mutex<Vec<serde_json::Value>>,
}

impl FixedRepliesLlm {
    fn new(list: Vec<&str>) -> Self {
        Self {
            received_images: Mutex::default(),
            replies: Mutex::new(list.into_iter().map(str::to_owned).collect()),
        }
    }
}

impl LlmClient for FixedRepliesLlm {
    fn stream<'a>(
        &'a self,
        model: &'a ModelSpec,
        context: &'a LlmContext,
        options: &'a StreamOptions,
        delta_tx: Option<mpsc::UnboundedSender<StreamDelta>>,
        _cancel: tokio::sync::watch::Receiver<bool>,
    ) -> StreamFuture<'a> {
        // 1. 【原生客户端】【图片投递】检查最终协议中的真实图片，而非仅检查会话存储
        if context.messages.iter().any(|msg| {
            matches!(msg,
            sai_core::kernel::ai::LlmMessage::User {content,..}
            if content.iter().any(|b| matches!(b, ContentBlock::Image {..})))
        }) {
            let sanitized = LlmContext {
                messages: sai_core::kernel::ai::transform::transform_messages(
                    &context.messages,
                    &model.provider,
                    model.api,
                ),
                system_prompt: context.system_prompt.clone(),
                tools: context.tools.clone(),
            };
            let wire =
                sai_core::kernel::ai::openai_chat::build_request_body(model, &sanitized, options);
            if let Some(last) = wire["messages"].as_array().and_then(|items| items.last()) {
                self.received_images
                    .lock()
                    .unwrap()
                    .push(last["content"].clone());
            }
        }
        let reply = self
            .replies
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| "已收到。".to_owned());
        Box::pin(async move {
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

fn temp_test_dir(tag: &str) -> PathBuf {
    let mut bytes = [0u8; 4];
    rand::RngCore::fill_bytes(&mut rand::thread_rng(), &mut bytes);
    let dir = std::env::temp_dir().join(format!("sai-daemon-backend-{tag}-{}", hex::encode(bytes)));
    std::fs::create_dir_all(&dir).expect("创建临时目录");
    dir
}

fn build_scheduler(root: &std::path::Path) -> BotRuntimeScheduler {
    BotRuntimeScheduler::new(
        BotStore::new(root.join("bots")),
        InboxStore::new(root.join("inbox.json")),
        SecretsBroker::new(root.join("secrets.vault.json")),
    )
}

async fn start_test_server(
    root: &std::path::Path,
    llm: Arc<dyn LlmClient>,
) -> (SaiServerHandle, AttachClient) {
    let lock_path = root.join("remote-state").join("server.lock");
    let cfg = SaiServerConfig {
        host_kind: "sai-serve".into(),
        bind_addr: IpAddr::V4(Ipv4Addr::LOCALHOST),
        port: 0,
        enable_lan_relocate: false,
        write_lock_file: true,
        lock_path: Some(lock_path.clone()),
        device_store_path: Some(root.join("remote-state").join("devices.json")),
        personal_root: Some(root.to_path_buf()),
        personal_tick_interval: Some(Duration::from_secs(60)),
        llm_override: Some(llm),
        default_cwd: root.to_path_buf(),
        extra_workspaces: Vec::new(),
        default_backend: "builtin".into(),
        launch: BuiltinLaunchConfig::default(),
        initial_tunnel_mode: crate::protocol::dto::TunnelMode::LocalOnly,
        ..SaiServerConfig::default()
    };
    let handle = SaiServerHandle::start(cfg).await.expect("启动测试网关");
    let client = AttachClient::discover(Some(&lock_path))
        .await
        .expect("发现测试网关");
    (handle, client)
}

#[tokio::test]
async fn daemon_backend_persists_across_client_detach_and_daemon_restart() {
    let root = temp_test_dir("roundtrip");
    let sched1 = build_scheduler(&root);
    let mut cfg = BotConfig::new_safe("alpha", "Alpha Bot", "端到端联调助手").unwrap();
    cfg.model = Some("openrouter/anthropic/claude-sonnet-4.6".into());
    cfg.auto_start = false;
    cfg.look_around.enabled = false;
    cfg.memory_upkeep.enabled = false;
    sched1.bots.create_bot(cfg, "简洁中文回复", "").unwrap();

    // 1. 启动第一轮守护进程并通过 DaemonBackend 连接（模拟 TUI/Winc 前台进入 /bots）
    let llm1 = Arc::new(FixedRepliesLlm::new(vec![
        "你好，已记录第一轮问题。",
        "收到微信消息，后台持续处理中。",
    ]));
    let (srv1, client1) = start_test_server(&root, llm1.clone()).await;

    let (ev_tx1, mut ev_rx1) = mpsc::unbounded_channel();
    let backend1 = spawn_daemon_backend(client1.clone(), ev_tx1);

    let init = tokio::time::timeout(Duration::from_secs(5), ev_rx1.recv())
        .await
        .expect("等待 Initialized 超时")
        .expect("事件通道关闭");
    assert!(matches!(init, AcpEvent::Initialized { .. }));

    backend1.send(AcpCommand::LoadSession {
        session_id: "bot_alpha".into(),
        cwd: root.to_string_lossy().into_owned(),
    });
    let mut ready1 = false;
    while let Ok(Some(ev)) = tokio::time::timeout(Duration::from_secs(5), ev_rx1.recv()).await {
        if matches!(ev, AcpEvent::SessionReady { ref session_id, is_load: true, .. } if session_id == "bot_alpha")
        {
            ready1 = true;
            break;
        }
    }
    assert!(ready1, "附着 bot_alpha 后必须收到 SessionReady");

    // 2. 【原生客户端】【超限回退】提前拒绝过大的附件，后续正常请求仍能使用同一连接
    backend1.send(AcpCommand::Prompt {
        prompt_id: 41,
        session_id: "bot_alpha".into(),
        text: "检查附件大小".into(),
        images: vec![sai_core::acp::ImagePayload {
            mime_type: "image/png".into(),
            base64_data: "A".repeat(crate::protocol::stream::LOCAL_PROMPT_BYTES),
        }],
    });
    tokio::time::timeout(Duration::from_secs(5), async {
        while let Some(event) = ev_rx1.recv().await {
            if let AcpEvent::PromptRejected {
                prompt_id: 41,
                message,
            } = event
            {
                assert!(message.contains("32 MiB"));
                return;
            }
        }
        panic!("超限消息导致连接断开");
    })
    .await
    .unwrap();

    // 【原生客户端】【大图回归】模拟超过原 1 MiB 消息上限的 Base64 附件
    use base64::Engine;
    let png = base64::engine::general_purpose::STANDARD.encode(vec![42u8; 1_300_000]);
    backend1.send(AcpCommand::Prompt {
        prompt_id: 42,
        session_id: "bot_alpha".into(),
        text: "请帮我值守发布流水线".into(),
        images: vec![sai_core::acp::ImagePayload {
            mime_type: "image/png".into(),
            base64_data: png.clone(),
        }],
    });
    let mut reply_buf = String::new();
    let mut echoed_user = false;
    let mut finished_pid = None;
    while let Ok(Some(ev)) = tokio::time::timeout(Duration::from_secs(5), ev_rx1.recv()).await {
        match ev {
            AcpEvent::Update {
                update: SessionUpdate::UserMessageChunk { .. },
                ..
            } => echoed_user = true,
            AcpEvent::Update {
                update: SessionUpdate::AgentMessageChunk(chunk),
                ..
            } => reply_buf.push_str(&chunk),
            AcpEvent::PromptFinished { prompt_id, .. } => {
                finished_pid = Some(prompt_id);
                break;
            }
            _ => {}
        }
    }
    {
        let messages = llm1.received_images.lock().unwrap();
        let parts = messages.first().expect("模型未收到多模态消息");
        assert_eq!(parts[0]["type"], "text");
        assert!(
            parts[0]["text"]
                .as_str()
                .unwrap()
                .contains("请帮我值守发布流水线")
        );
        assert_eq!(parts[1]["type"], "image_url");
        assert!(parts[1]["image_url"]["url"] == format!("data:image/png;base64,{png}"));
    }
    assert!(!echoed_user, "本地发送的消息不应回显重复 UserMessageChunk");
    assert!(
        reply_buf.contains("已记录第一轮问题"),
        "实际回复: {reply_buf}"
    );
    assert_eq!(
        finished_pid,
        Some(42),
        "PromptFinished 应匹配前端 prompt_id"
    );

    // 3. 关闭前端连接，验证后台 BotActor 依然在线并持续响应微信消息
    backend1.shutdown().await;
    tokio::time::sleep(Duration::from_millis(80)).await;
    let mut out_rx = srv1.bot_supervisor().subscribe_outbound();
    assert!(
        srv1.bot_supervisor()
            .deliver_inbound(
                "alpha",
                BotInboundMessage {
                    channel: "wechat".into(),
                    sender_id: "wx-owner".into(),
                    context_token: None,
                    text: "后台微信确认一下进度".into(),
                    dedup_key: Some("wx-msg-1".into()),
                    is_local_owner: true,
                },
            )
            .is_ok()
    );
    let mut wx_replied = false;
    for _ in 0..8 {
        if let Ok(Ok(crate::personal::bot_actor::BotOutboundEvent::Reply { text, .. })) =
            tokio::time::timeout(Duration::from_secs(5), out_rx.recv()).await
            && text.contains("收到微信消息")
        {
            wx_replied = true;
            break;
        }
    }
    assert!(wx_replied, "关闭前台后后台 Bot 应继续响应微信消息");

    // 4. 新客户端重连（模拟关闭 TUI 后重新 /bots 或 Winc 打开同一 Bot），应通过 Snapshot 完整恢复两轮历史
    let (ev_tx2, mut ev_rx2) = mpsc::unbounded_channel();
    let backend2 = spawn_daemon_backend(client1, ev_tx2);
    let _ = ev_rx2.recv().await;
    backend2.send(AcpCommand::LoadSession {
        session_id: "bot_alpha".into(),
        cwd: root.to_string_lossy().into_owned(),
    });
    let mut replayed_users = Vec::new();
    let mut replayed_assistants = Vec::new();
    while let Ok(Some(ev)) = tokio::time::timeout(Duration::from_secs(5), ev_rx2.recv()).await {
        match ev {
            AcpEvent::Update {
                update: SessionUpdate::UserMessageChunk { text, .. },
                ..
            } => replayed_users.push(text),
            AcpEvent::Update {
                update: SessionUpdate::AgentMessageChunk(text),
                ..
            } => replayed_assistants.push(text),
            AcpEvent::SessionReady { .. } => break,
            _ => {}
        }
    }
    assert!(
        replayed_users.iter().any(|t| t.contains("值守发布流水线"))
            && replayed_users.iter().any(|t| t.contains("后台微信确认")),
        "重连 Snapshot 应包含前台与后台微信全部用户消息: {replayed_users:?}"
    );
    assert!(
        replayed_assistants
            .iter()
            .any(|t| t.contains("已记录第一轮问题"))
            && replayed_assistants
                .iter()
                .any(|t| t.contains("收到微信消息")),
        "重连 Snapshot 应包含全部助手回复: {replayed_assistants:?}"
    );
    backend2.shutdown().await;
    srv1.shutdown().await;

    // 5. 模拟守护进程完全重启：从磁盘 bots/alpha/session.jsonl 重新水合 SessionHub，新客户端仍可见完整历史
    let llm2 = Arc::new(FixedRepliesLlm::new(vec!["重启后继续服务。"]));
    let (srv2, client2) = start_test_server(&root, llm2).await;
    let (ev_tx3, mut ev_rx3) = mpsc::unbounded_channel();
    let backend3 = spawn_daemon_backend(client2, ev_tx3);
    let _ = ev_rx3.recv().await;
    backend3.send(AcpCommand::LoadSession {
        session_id: "bot_alpha".into(),
        cwd: root.to_string_lossy().into_owned(),
    });
    let mut persisted_replay = String::new();
    while let Ok(Some(ev)) = tokio::time::timeout(Duration::from_secs(5), ev_rx3.recv()).await {
        match ev {
            AcpEvent::Update {
                update: SessionUpdate::UserMessageChunk { text, .. },
                ..
            }
            | AcpEvent::Update {
                update: SessionUpdate::AgentMessageChunk(text),
                ..
            } => persisted_replay.push_str(&text),
            AcpEvent::SessionReady { .. } => break,
            _ => {}
        }
    }
    assert!(
        persisted_replay.contains("值守发布流水线") && persisted_replay.contains("收到微信消息"),
        "守护进程重启后水合历史必须保留先前的完整对话: {persisted_replay}"
    );

    backend3.shutdown().await;
    srv2.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

/// 【常驻 Bot】【验证发送路由】以本地模拟宿主检查目标归属、消息原文和关闭后的错误
#[tokio::test]
async fn bot_worker_send_routes_only_to_owned_session() {
    use crate::hub::bridge::HostBridgeCommand;

    // 1. 【常驻 Bot】【模拟纳管】两个 Bot 各自管理一个同名 Worker
    let root = temp_test_dir("worker-send");
    let scheduler = build_scheduler(&root);
    for bot in ["alpha", "beta"] {
        let mut cfg = BotConfig::new_safe(bot, bot, "测试助手").unwrap();
        cfg.auto_start = false;
        cfg.look_around.enabled = false;
        cfg.memory_upkeep.enabled = false;
        scheduler.bots.create_bot(cfg, "测试", "").unwrap();
    }
    let (server, client) = start_test_server(&root, Arc::new(FixedRepliesLlm::new(vec![]))).await;
    let (tx, mut rx) = mpsc::unbounded_channel();
    server.hub().register_host_sink("mock".into(), tx);
    for (bot, sid) in [("alpha", "session-a"), ("beta", "session-b")] {
        client.start_bot(bot).await.unwrap();
        server.hub().ingest_host_event(
            "mock",
            "winc",
            sid,
            "agy",
            &root.to_string_lossy(),
            &AcpEvent::SessionReady {
                session_id: sid.into(),
                config_options: vec![],
                modes: vec![],
                current_mode: None,
                current_model_name: None,
                tier: None,
                is_load: false,
            },
        );
        client
            .attach_session_to_bot(bot, sid, Some("tester"))
            .await
            .unwrap();
    }
    let alpha = client
        .list_bot_workers("alpha")
        .await
        .unwrap()
        .workers
        .remove(0);
    let beta = client
        .list_bot_workers("beta")
        .await
        .unwrap()
        .workers
        .remove(0);
    assert_eq!(alpha.name, beta.name);
    assert_ne!(alpha.worker_id, beta.worker_id);
    let id = &alpha.worker_id;
    while rx.try_recv().is_ok() {}

    // 2. 【常驻 Bot】【拒绝误投】两个入口均拒绝跨 Bot 编号、同名别名、空消息和零超时
    let lock = super::read_lock_file(&root.join("remote-state").join("server.lock")).unwrap();
    let http = reqwest::Client::new();
    let send = |route: &str, target: &str, prompt: &str, timeout_secs: u64| {
        http.post(format!("http://127.0.0.1:{}/api/v1/bots/alpha/workers/{target}/{route}", lock.gateway_port))
            .bearer_auth(&lock.local_control_token)
            .json(&serde_json::json!({"action": "send", "prompt": prompt, "wait": false, "timeout_secs": timeout_secs}))
            .send()
    };
    for route in ["send", "action"] {
        for target in [&beta.worker_id, &alpha.name] {
            let result = send(route, target, "拒绝误投", 5)
                .await
                .unwrap()
                .json::<serde_json::Value>()
                .await
                .unwrap();
            assert_eq!(result["ok"], false);
            assert_eq!(result["code"], "WORKER_CLOSED");
        }
        assert_eq!(send(route, id, " ", 5).await.unwrap().status(), 400);
        assert_eq!(send(route, id, "超时", 0).await.unwrap().status(), 400);
    }
    assert!(rx.try_recv().is_err());

    // 3. 【常驻 Bot】【核对投递】客户端和通用动作接口各投递一次相同的多行消息，核对宿主实际收到的会话
    let prompt = "复查\n  第二项";
    let (ok, message) = client
        .bot_worker_send("alpha", id, prompt, false, Some(5))
        .await
        .unwrap();
    assert!(ok, "{message}");
    let action = send("action", id, prompt, 5)
        .await
        .unwrap()
        .json::<serde_json::Value>()
        .await
        .unwrap();
    assert_eq!(action["ok"], true);
    assert_eq!(action["message"], message);
    assert_eq!(action["worker_id"], *id);
    for _ in 0..2 {
        let frame = tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(
            matches!(frame, HostBridgeCommand::Prompt { session_id, text, .. } if session_id == "session-a" && text == prompt)
        );
    }
    assert!(rx.try_recv().is_err());

    // 4. 【子会话】【操作回归】验证模型和审批都只投递给对应宿主，历史请求不得重复执行
    use sai_core::acp::{ConfigChoice, ConfigOption, PermissionOption, PermissionRequest};
    let inject = |event| {
        server.hub().ingest_host_event(
            "mock",
            "winc",
            "session-a",
            "agy",
            &root.to_string_lossy(),
            &event,
        )
    };
    inject(AcpEvent::ConfigUpdated(vec![ConfigOption {
        id: "agent_model".into(),
        name: "Model".into(),
        category: "model".into(),
        current_value: "old".into(),
        options: vec![ConfigChoice {
            value: "fast".into(),
            name: "Fast".into(),
            description: String::new(),
        }],
    }]));
    inject(AcpEvent::PermissionRequested(PermissionRequest {
        rpc_id: serde_json::json!(42),
        session_id: "session-a".into(),
        tool_call_id: "cmd-42".into(),
        title: "bash: sleep 120".into(),
        kind: "execute".into(),
        raw_input: Some(serde_json::json!({"command":"sleep 120"})),
        audit_escalation: None,
        options: vec![PermissionOption {
            option_id: "ok".into(),
            name: "允许一次".into(),
            kind: "allow_once".into(),
        }],
    }));
    let (_, detail) = client
        .list_bot_worker_snapshots("alpha", None)
        .await
        .unwrap();
    let worker = detail.unwrap().remove(0);
    assert_eq!(worker.config_options[0].id, "agent_model");
    assert_eq!(worker.pending_permission.unwrap().rpc_id, 42);
    assert!(
        client
            .configure_worker("alpha", id, "session-b", "agent_model", "fast")
            .await
            .is_err()
    );
    assert!(
        client
            .configure_worker("alpha", id, "session-a", "agent_model", "unknown")
            .await
            .is_err()
    );
    client
        .configure_worker("alpha", id, "session-a", "agent_model", "fast")
        .await
        .unwrap();
    assert!(
        matches!(rx.try_recv(),Ok(HostBridgeCommand::SetConfigOption{session_id,config_id,value,..})
        if session_id=="session-a" && config_id=="agent_model" && value=="fast")
    );
    assert!(
        client
            .resolve_worker_request("alpha", id, &serde_json::json!(41), true, Some("ok".into()))
            .await
            .is_err()
    );
    client
        .resolve_worker_request("alpha", id, &serde_json::json!(42), true, Some("ok".into()))
        .await
        .unwrap();
    assert!(
        matches!(rx.try_recv(),Ok(HostBridgeCommand::AnswerPermission{session_id,rpc_id,option_id,..})
        if session_id=="session-a" && rpc_id==42 && option_id.as_deref()==Some("ok"))
    );
    assert!(
        client
            .resolve_worker_request("alpha", id, &serde_json::json!(42), true, Some("ok".into()))
            .await
            .is_err()
    );

    // 5. 【常驻 Bot】【关闭后重发】沿用刚关闭的旧编号，不能将消息投给同名 Worker
    assert!(
        client
            .bot_worker_action("alpha", id, "close", false, false)
            .await
            .unwrap()
            .0
    );
    for route in ["send", "action"] {
        let result = send(route, id, prompt, 5)
            .await
            .unwrap()
            .json::<serde_json::Value>()
            .await
            .unwrap();
        assert_eq!(result["ok"], false);
        assert_eq!(result["code"], "WORKER_CLOSED");
    }
    assert!(
        !std::iter::from_fn(|| rx.try_recv().ok())
            .any(|ev| matches!(ev, HostBridgeCommand::Prompt { .. }))
    );
    assert!(
        client
            .bot_worker_send("beta", &beta.worker_id, prompt, false, None)
            .await
            .unwrap()
            .0
    );
    assert!(
        matches!(rx.try_recv(), Ok(HostBridgeCommand::Prompt { session_id, text, .. }) if session_id == "session-b" && text == prompt)
    );
    server.shutdown().await;
    let _ = std::fs::remove_dir_all(root);
}

/// 【个人助手】【审批往返】无参数，通过真实网关验证客户端按顺序处理两次裁决，只有获准操作会执行。
#[cfg(unix)]
#[tokio::test]
async fn native_bot_reviews_show_only_approved_executions() {
    use sai_core::kernel::personal::{AutomationKind, BotPreflightOutcome};
    use sai_core::kernel::tools::bash::BashTool;

    let root = temp_test_dir("bot-review");
    let scheduler = build_scheduler(&root);
    let mut config = BotConfig::new_safe("alpha", "Alpha", "").unwrap();
    config.workspaces.push(root.clone());
    config.auto_start = false;
    let profile = scheduler.bots.create_bot(config, "", "").unwrap();
    let mut guard = scheduler.build_guard_for_run(&profile, AutomationKind::Routine, None, false);
    guard.task_key = "test-order".into();
    // 1. 模拟断开期间产生的两次申请
    for command in ["echo accepted >> allowed", "echo rejected >> denied"] {
        let args = serde_json::json!({"command": command});
        assert!(matches!(
            guard.preflight_tool("bot_alpha", &BashTool, &args),
            BotPreflightOutcome::QueuedToInbox { .. }
        ));
    }
    let (server, client) =
        start_test_server(&root, Arc::new(FixedRepliesLlm::new(vec!["完成"]))).await;
    let (tx, mut rx) = mpsc::unbounded_channel();
    let backend = spawn_daemon_backend(client, tx);
    backend.send(AcpCommand::LoadSession {
        session_id: "bot_alpha".into(),
        cwd: root.to_string_lossy().into_owned(),
    });
    // 2. 【个人助手】【执行回执】只有批准后的真实执行生成工具事件，编号与审批请求不同
    let mut executed = None;
    let mut completed = false;
    let mut decisions = 0;
    let mut finished = false;
    tokio::time::timeout(Duration::from_secs(6), async {
        while let Some(event) = rx.recv().await {
            match event {
                AcpEvent::ElicitationRequested(_) => panic!("审批不应显示为提问"),
                AcpEvent::Update {
                    update:
                        SessionUpdate::ToolCall {
                            call_id, raw_input, ..
                        },
                    ..
                } => {
                    assert!(call_id.starts_with("bot_exec_"));
                    assert_eq!(raw_input.unwrap()["command"], "echo accepted >> allowed");
                    assert!(executed.replace(call_id).is_none());
                }
                AcpEvent::Update {
                    update:
                        SessionUpdate::ToolCallUpdate {
                            call_id, status, ..
                        },
                    ..
                } => {
                    assert_eq!(executed.as_ref(), Some(&call_id));
                    completed |= status.as_deref() == Some("completed");
                }
                AcpEvent::PermissionRequested(req) => {
                    let args = req.raw_input.unwrap();
                    let choice = match args["command"].as_str() {
                        Some("echo accepted >> allowed") => "allow_once",
                        Some("echo rejected >> denied") => "reject_once",
                        _ => panic!("权限卡必须展示原始命令"),
                    };
                    backend.send(AcpCommand::AnswerPermission {
                        rpc_id: req.rpc_id,
                        option_id: Some(choice.into()),
                    });
                    decisions += 1;
                }
                AcpEvent::PromptFinished { .. } => finished = true,
                _ => {}
            }
            if decisions == 2 && finished && completed {
                break;
            }
        }
        while !scheduler.inbox.list_pending_now(None).unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(decisions, 2);
    assert!(finished);
    assert_eq!(
        std::fs::read_to_string(root.join("allowed")).unwrap(),
        "accepted\n"
    );
    assert!(!root.join("denied").exists());
    backend.shutdown().await;
    server.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

#[path = "worker_review_tests.rs"]
mod worker_review_tests;
