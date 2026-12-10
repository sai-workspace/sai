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
}

impl FixedRepliesLlm {
    fn new(list: Vec<&str>) -> Self {
        Self {
            replies: Mutex::new(list.into_iter().map(str::to_owned).collect()),
        }
    }
}

impl LlmClient for FixedRepliesLlm {
    fn stream<'a>(
        &'a self,
        model: &'a ModelSpec,
        _context: &'a LlmContext,
        _options: &'a StreamOptions,
        delta_tx: Option<mpsc::UnboundedSender<StreamDelta>>,
        _cancel: tokio::sync::watch::Receiver<bool>,
    ) -> StreamFuture<'a> {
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
    cfg.auto_start = false;
    cfg.look_around.enabled = false;
    cfg.memory_upkeep.enabled = false;
    sched1.bots.create_bot(cfg, "简洁中文回复", "").unwrap();

    // 1. 启动第一轮守护进程并通过 DaemonBackend 连接（模拟 TUI/Winc 前台进入 /bots）
    let llm1 = Arc::new(FixedRepliesLlm::new(vec![
        "你好，已记录第一轮问题。",
        "收到微信消息，后台持续处理中。",
    ]));
    let (srv1, client1) = start_test_server(&root, llm1).await;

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

    // 2. 前端发送首条提问，验证仅收到助手回复与 PromptFinished（无重复用户气泡回显）
    backend1.send(AcpCommand::Prompt {
        prompt_id: 42,
        session_id: "bot_alpha".into(),
        text: "请帮我值守发布流水线".into(),
        images: Vec::new(),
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
    assert!(!echoed_user, "本地发送的消息不应回显重复 UserMessageChunk");
    assert!(reply_buf.contains("已记录第一轮问题"), "实际回复: {reply_buf}");
    assert_eq!(finished_pid, Some(42), "PromptFinished 应匹配前端 prompt_id");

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
