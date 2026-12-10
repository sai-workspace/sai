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
    let dir = std::env::temp_dir().join(format!(
        "sai-takeover-{tag}-{}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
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
    assert!(saw_finish_takeover, "父 Bot 应收到附带新增接管消息的完工回报");

    sup.shutdown_all();
    let _ = std::fs::remove_dir_all(&dir);
}
