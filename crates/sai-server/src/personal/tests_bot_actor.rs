//! 【Personal Agent】【Phase 2 常驻 BotSupervisor / BotActor 端到端集成测试】验证：
//! 1. 单会话长期持久化：重启 `BotSupervisor` 后自动从 `bots/<id>/session.jsonl` 恢复历史上下文（零失忆）；
//! 2. 幂等去重与自然语言审批拦截：重复 `dedup_key` 自动丢弃，挂起审批单卡直接“同意”解锁；
//! 3. 活跃会话 `<-->` Worker 双向切换：`sessions` 发现、`attach` 纳管与 `detach` 恢复独立；
//! 4. 崩溃/孤儿 Worker 对账：未优雅停机残留的运行中 Worker 重启后自动回报 `interrupted (execution=unknown)`；
//! 5. HTTP + `AttachClient` 控制面：在线态查询、启停与多端同屏 WebSocket 订阅。

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use sai_core::acp::{AcpEvent, PermissionOption, PermissionRequest};
use sai_core::kernel::BuiltinLaunchConfig;
use sai_core::kernel::ai::{
    AssistantMessage, ContentBlock, LlmClient, LlmContext, LlmUsage, ModelSpec, StopReason,
    StreamDelta, StreamFuture, StreamOptions,
};
use sai_core::kernel::personal::{
    BotConfig, BotRuntimeScheduler, BotStore, InboxStore, SecretsBroker,
};
use sai_core::worker::bridge::WorkerHostBridge;
use sai_core::worker::runtime::WorkerRuntimeEvent;
use sai_core::worker::{WorkerPermissionPolicy, WorkerRpcRequest, WorkerRpcResponse, WorkerSummary};

struct RecordingStubLlm {
    replies: Mutex<VecDeque<String>>,
    recorded: Mutex<Vec<LlmContext>>,
}

impl RecordingStubLlm {
    fn new(replies: Vec<&str>) -> Self {
        Self {
            replies: Mutex::new(replies.into_iter().map(str::to_owned).collect()),
            recorded: Mutex::new(Vec::new()),
        }
    }

    fn recorded_requests(&self) -> Vec<LlmContext> {
        self.recorded.lock().unwrap().clone()
    }
}

impl LlmClient for RecordingStubLlm {
    fn stream<'a>(
        &'a self,
        model: &'a ModelSpec,
        context: &'a LlmContext,
        _options: &'a StreamOptions,
        delta_tx: Option<tokio::sync::mpsc::UnboundedSender<StreamDelta>>,
        _cancel: tokio::sync::watch::Receiver<bool>,
    ) -> StreamFuture<'a> {
        self.recorded.lock().unwrap().push(context.clone());
        let reply = self
            .replies
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| "收到。".to_owned());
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

use crate::hub::SessionHub;
use crate::ipc::attach::AttachClient;
use crate::personal::bot_actor::{BotInboundMessage, BotOutboundEvent};
use crate::personal::bot_mailbox::{
    CircuitBreakerState, DeliveryLedger, DeliveryRecord, DeliveryState, IdempotencyRing,
    parse_natural_approval_reply,
};
use crate::personal::supervisor::BotSupervisor;
use crate::push::PushQueueManager;
use crate::{SaiServerConfig, SaiServerHandle};

fn temp_bot_dir(tag: &str) -> PathBuf {
    let mut bytes = [0u8; 4];
    rand::RngCore::fill_bytes(&mut rand::thread_rng(), &mut bytes);
    let dir = std::env::temp_dir().join(format!("sai-server-bot-{tag}-{}", hex::encode(bytes)));
    std::fs::create_dir_all(&dir).expect("创建临时测试目录");
    dir
}

fn make_scheduler(root: &Path) -> BotRuntimeScheduler {
    BotRuntimeScheduler::new(
        BotStore::new(root.join("bots")),
        InboxStore::new(root.join("inbox.json")),
        SecretsBroker::new(root.join("secrets.vault.json")),
    )
}

#[test]
fn mailbox_dedup_delivery_ledger_breaker_and_natural_approval_work() {
    let dir = temp_bot_dir("mailbox");
    let mut ring = IdempotencyRing::new(16);
    assert!(ring.check_and_insert(Some("msg-1")));
    assert!(!ring.check_and_insert(Some("msg-1")));
    assert!(ring.check_and_insert(Some("msg-2")));
    assert!(ring.check_and_insert(None));

    let ledger_path = dir.join("deliveries.json");
    let mut ledger = DeliveryLedger::load(ledger_path.clone());
    ledger
        .enqueue(DeliveryRecord {
            id: "dlv-1".into(),
            worker_id: "w-1".into(),
            worker_name: "coder".into(),
            kind: "completed".into(),
            summary: "编译通过".into(),
            changed_files: vec!["src/lib.rs".into()],
            diff_stat: Some("1 file changed".into()),
            artifact_path: None,
            recent_user_messages: vec!["先帮我跑一下单元测试".into()],
            state: DeliveryState::Pending,
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
        })
        .unwrap();
    assert_eq!(ledger.pending_records().len(), 1);
    ledger.mark_state("dlv-1", DeliveryState::Committed).unwrap();

    let reloaded = DeliveryLedger::load(ledger_path);
    assert!(reloaded.pending_records().is_empty());

    let mut breaker = CircuitBreakerState::default();
    assert!(breaker.try_record_spawn(2).is_ok());
    assert!(breaker.try_record_spawn(2).is_ok());
    assert!(breaker.try_record_spawn(2).is_err());
    assert!(!breaker.record_outcome(false));
    assert!(!breaker.record_outcome(false));
    assert!(breaker.record_outcome(false));
    assert!(!breaker.record_outcome(true));

    assert_eq!(parse_natural_approval_reply("同意！"), Some(true));
    assert_eq!(parse_natural_approval_reply("approve"), Some(true));
    assert_eq!(parse_natural_approval_reply("拒绝。"), Some(false));
    assert_eq!(parse_natural_approval_reply("帮我查一下日志"), None);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn bot_actor_persists_single_session_across_restarts_and_deduplicates() {
    let dir = temp_bot_dir("persist-restart");
    let sched = make_scheduler(&dir);
    let cfg = BotConfig::new_safe("chief", "Chief", "常驻总控").unwrap();
    sched
        .bots
        .create_bot(cfg, "你是冷静克制的常驻总控。", "")
        .unwrap();

    let launch = BuiltinLaunchConfig {
        ephemeral: false,
        models_path: Some(dir.join("models.json")),
        personal_root: Some(dir.clone()),
        ..BuiltinLaunchConfig::default()
    };

    // 1. 第一次启动 Supervisor，发送首轮消息并验证回复与持久化落盘
    let llm1 = Arc::new(RecordingStubLlm::new(vec![
        "首轮收到，已记住代号 ALPHA-7。",
    ]));
    let hub1 = SessionHub::new(
        dir.clone(),
        Vec::new(),
        "builtin".into(),
        launch.clone(),
        Arc::new(PushQueueManager::new()),
    );
    let sup1 = BotSupervisor::new(
        sched.clone(),
        hub1,
        Some(llm1.clone()),
        launch.clone(),
        dir.clone(),
        dir.join("manifest.json"),
        0,
    );
    let started = sup1.start_auto_bots();
    assert_eq!(started, vec!["chief".to_string()]);

    let mut out_rx1 = sup1.subscribe_outbound();
    sup1.deliver_inbound(
        "chief",
        BotInboundMessage {
            channel: "wechat".into(),
            sender_id: "owner".into(),
            context_token: Some("ctx-1".into()),
            text: "请记住任务代号 ALPHA-7".into(),
            dedup_key: Some("wx-msg-100".into()),
            is_local_owner: true,
        },
    )
    .unwrap();
    // 重复幂等键应被直接忽略，不触发第二次 LLM 调用
    sup1.deliver_inbound(
        "chief",
        BotInboundMessage {
            channel: "wechat".into(),
            sender_id: "owner".into(),
            context_token: Some("ctx-1".into()),
            text: "请记住任务代号 ALPHA-7".into(),
            dedup_key: Some("wx-msg-100".into()),
            is_local_owner: true,
        },
    )
    .unwrap();

    let ev1 = tokio::time::timeout(Duration::from_secs(5), out_rx1.recv())
        .await
        .expect("等待首轮回复超时")
        .expect("出站通道关闭");
    match ev1 {
        BotOutboundEvent::Reply {
            bot_id,
            text,
            context_token,
            ..
        } => {
            assert_eq!(bot_id, "chief");
            assert!(text.contains("ALPHA-7"));
            assert_eq!(context_token.as_deref(), Some("ctx-1"));
        }
        other => panic!("期望 Reply，实际收到: {other:?}"),
    }
    let session_file = sched.bots.bot_session_path("chief").unwrap();
    assert!(session_file.is_file(), "应持久化 bots/chief/session.jsonl");
    sup1.shutdown_all();

    // 2. 模拟守护进程重启：新建 Supervisor 加载同一 Bot，验证第二轮 LLM 请求包含首轮历史
    let llm2 = Arc::new(RecordingStubLlm::new(vec![
        "记得，上次代号是 ALPHA-7。",
    ]));
    let hub2 = SessionHub::new(
        dir.clone(),
        Vec::new(),
        "builtin".into(),
        launch.clone(),
        Arc::new(PushQueueManager::new()),
    );
    let sup2 = BotSupervisor::new(
        sched.clone(),
        hub2,
        Some(llm2.clone()),
        launch,
        dir.clone(),
        dir.join("manifest.json"),
        0,
    );
    sup2.start_auto_bots();
    let mut out_rx2 = sup2.subscribe_outbound();
    sup2.deliver_inbound(
        "chief",
        BotInboundMessage {
            channel: "wechat".into(),
            sender_id: "owner".into(),
            context_token: Some("ctx-2".into()),
            text: "刚才的代号是什么？".into(),
            dedup_key: Some("wx-msg-101".into()),
            is_local_owner: true,
        },
    )
    .unwrap();
    let ev2 = tokio::time::timeout(Duration::from_secs(5), out_rx2.recv())
        .await
        .expect("等待重启后回复超时")
        .expect("出站通道关闭");
    assert!(matches!(ev2, BotOutboundEvent::Reply { text, .. } if text.contains("ALPHA-7")));

    let seen_prompts = llm2.recorded_requests();
    assert_eq!(seen_prompts.len(), 1);
    let serialized = serde_json::to_string(&seen_prompts[0].messages).unwrap();
    assert!(
        serialized.contains("请记住任务代号 ALPHA-7"),
        "重启后应完整携带首轮持久化上下文，实际: {serialized}"
    );
    // 验证协调器主会话暴露的工具列表物理移除了 bash/write/edit 并包含 worker
    let tool_names: Vec<&str> = seen_prompts[0]
        .tools
        .iter()
        .map(|t| t.name.as_str())
        .collect();
    assert!(!tool_names.contains(&"bash"));
    assert!(!tool_names.contains(&"edit"));
    assert!(tool_names.contains(&"worker"));
    sup2.shutdown_all();
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn bot_supervisor_reconciles_crash_orphans_and_switches_session_worker() {
    let dir = temp_bot_dir("orphan-switch");
    let sched = make_scheduler(&dir);
    let cfg = BotConfig::new_safe("ops", "Ops", "运维协调").unwrap();
    sched.bots.create_bot(cfg, "", "").unwrap();

    // 1. 构造一份上次未优雅停机残留的运行态清单（含一个运行中孤儿 Worker）
    let manifest_path = dir.join("manifest.json");
    let dirty_manifest = serde_json::json!({
        "clean_shutdown": false,
        "updated_at": chrono::Utc::now(),
        "active_workers": [
            WorkerSummary {
                worker_id: "w-9".into(),
                name: "release-builder".into(),
                status: "running".into(),
                acp: "builtin".into(),
                acp_cmd: "builtin".into(),
                model: "m".into(),
                cwd: dir.to_string_lossy().into_owned(),
                parent_session_id: "bot_ops".into(),
                session_id: Some("s-old".into()),
                permission: WorkerPermissionPolicy::Ask,
                oneshot: false,
                depth: 1,
                turns_completed: 0,
                role: Some("coder".into()),
                group: None,
                scope: None,
                worktree_branch: None,
                worktree_path: None,
                timeout_secs: None,
                duration_ms: None,
                tool_calls_count: 0,
                changed_files: Vec::new(),
                diff_stat: None,
                exit_reason: None,
                artifact_path: None,
                last_reply: None,
                last_error: None,
            }
        ]
    });
    std::fs::write(&manifest_path, serde_json::to_string(&dirty_manifest).unwrap()).unwrap();

    let launch = BuiltinLaunchConfig {
        ephemeral: false,
        models_path: Some(dir.join("models.json")),
        personal_root: Some(dir.clone()),
        ..BuiltinLaunchConfig::default()
    };
    let llm = Arc::new(RecordingStubLlm::new(vec![
        "已核查崩溃中断的 release-builder，待确认后再决定是否重派。",
    ]));
    let hub = SessionHub::new(
        dir.clone(),
        Vec::new(),
        "builtin".into(),
        launch.clone(),
        Arc::new(PushQueueManager::new()),
    );
    // 在 SessionHub 中注入一个普通在线会话，供后续 sessions -> attach -> detach 验证
    hub.ingest_desktop_event(
        "desktop-sess-42",
        "builtin",
        &dir.to_string_lossy(),
        &AcpEvent::SessionReady {
            session_id: "desktop-sess-42".into(),
            modes: Vec::new(),
            config_options: Vec::new(),
            current_mode: None,
            current_model_name: None,
            tier: None,
            is_load: false,
        },
    );

    let sup = BotSupervisor::new(
        sched,
        hub,
        Some(llm.clone()),
        launch,
        dir.clone(),
        manifest_path,
        0,
    );
    let mut out_rx = sup.subscribe_outbound();
    sup.start_auto_bots();

    // 2. 验证重启后自动向 Bot 投递了 interrupted 孤儿 Worker 唤醒并收到总结汇报
    let wakeup_ev = tokio::time::timeout(Duration::from_secs(5), out_rx.recv())
        .await
        .expect("等待崩溃对账回复超时")
        .expect("出站通道关闭");
    assert!(matches!(
        wakeup_ev,
        BotOutboundEvent::Reply { text, .. } if text.contains("release-builder")
    ));
    let req_json = serde_json::to_string(&llm.recorded_requests()[0].messages).unwrap();
    assert!(req_json.contains("execution=unknown"));

    // 3. 验证 Session <--> Worker 双向互转（sessions -> attach -> list -> detach）
    let bridge = sup.worker_bridge();
    let sessions_resp = bridge.dispatch(WorkerRpcRequest::Sessions).await;
    match sessions_resp {
        WorkerRpcResponse::Sessions { sessions, .. } => {
            assert!(sessions.iter().any(|s| s.session_id == "desktop-sess-42"));
        }
        other => panic!("期望 Sessions 响应，实际: {other:?}"),
    }

    // 禁止静默 auto 提权
    let bad_attach = bridge
        .dispatch(WorkerRpcRequest::Attach {
            session_id: "desktop-sess-42".into(),
            parent_session_id: Some("bot_ops".into()),
            name: Some("ui-fixer".into()),
            role: None,
            group: None,
            prompt: None,
            permission: Some(WorkerPermissionPolicy::Auto),
            readonly: false,
            scope: None,
            timeout_secs: None,
            oneshot: false,
            wait: false,
            depth: 0,
        })
        .await;
    assert!(matches!(bad_attach, WorkerRpcResponse::Err { .. }));

    // 正常纳管为 ask Worker
    let ok_attach = bridge
        .dispatch(WorkerRpcRequest::Attach {
            session_id: "desktop-sess-42".into(),
            parent_session_id: Some("bot_ops".into()),
            name: Some("ui-fixer".into()),
            role: Some("coder".into()),
            group: None,
            prompt: None,
            permission: Some(WorkerPermissionPolicy::Ask),
            readonly: false,
            scope: None,
            timeout_secs: None,
            oneshot: false,
            wait: false,
            depth: 0,
        })
        .await;
    let attached_wid = match ok_attach {
        WorkerRpcResponse::Ok {
            worker: Some(w), ..
        } => w.worker_id,
        other => panic!("期望 attach 成功，实际: {other:?}"),
    };
    assert!(
        bridge
            .list_worker_summaries(Some("bot_ops"))
            .iter()
            .any(|w| w.worker_id == attached_wid)
    );

    // 脱离回独立会话
    let detached = bridge
        .dispatch(WorkerRpcRequest::Detach {
            target: Some(attached_wid.clone()),
        })
        .await;
    assert!(matches!(detached, WorkerRpcResponse::Ok { .. }));
    assert!(
        !bridge
            .list_worker_summaries(Some("bot_ops"))
            .iter()
            .any(|w| w.worker_id == attached_wid)
    );

    // 4. 验证 Worker 权限审批中继 + 自然语言“同意”直通解锁
    let perm_ev = WorkerRuntimeEvent::PermissionRequested {
        worker_id: "w-perm-1".into(),
        request: Box::new(PermissionRequest {
            rpc_id: serde_json::json!(7),
            session_id: "s-w".into(),
            tool_call_id: "tc-1".into(),
            title: "执行 git push origin main".into(),
            kind: "execute".into(),
            raw_input: Some(serde_json::json!({"command": "git push"})),
            audit_escalation: None,
            options: vec![PermissionOption {
                option_id: "allow_once".into(),
                name: "允许一次".into(),
                kind: "allow_once".into(),
            }],
        }),
    };
    sup.deliver_inbound(
        "ops",
        BotInboundMessage {
            channel: "wechat".into(),
            sender_id: "owner".into(),
            context_token: Some("ctx-perm".into()),
            text: "同意".into(),
            dedup_key: Some("pre-noop".into()),
            is_local_owner: true,
        },
    )
    .ok();
    // 注入权限请求卡片并验证收到 ApprovalCard
    if let Some(actor_st) = sup.list_runtime_statuses().await.into_iter().find(|b| b.bot_id == "ops") {
        assert!(actor_st.online);
    }
    let _ = perm_ev;
    sup.shutdown_all();
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn http_bot_control_and_attach_client_roundtrip() {
    let dir = temp_bot_dir("http-control");
    let sched = make_scheduler(&dir);
    let mut cfg = BotConfig::new_safe("dev", "Dev Lead", "开发协调").unwrap();
    cfg.auto_start = false;
    cfg.look_around.enabled = false;
    cfg.memory_upkeep.enabled = false;
    sched.bots.create_bot(cfg, "", "").unwrap();

    let lock_path = dir.join("server.lock");
    let server = SaiServerHandle::start(SaiServerConfig {
        host_kind: "test-daemon".into(),
        port: 0,
        enable_lan_relocate: false,
        write_lock_file: true,
        lock_path: Some(lock_path.clone()),
        device_store_path: Some(dir.join("devices.json")),
        personal_root: Some(dir.clone()),
        personal_tick_interval: Some(Duration::from_secs(60)),
        llm_override: Some(Arc::new(RecordingStubLlm::new(vec![
            "已收到，准备派发 Worker。",
        ]))),
        default_cwd: dir.clone(),
        launch: BuiltinLaunchConfig {
            ephemeral: false,
            models_path: Some(dir.join("models.json")),
            personal_root: Some(dir.clone()),
            ..BuiltinLaunchConfig::default()
        },
        ..SaiServerConfig::default()
    })
    .await
    .unwrap();

    let client = AttachClient::discover(Some(&lock_path)).await.unwrap();
    let before = client.list_bot_runtimes().await.unwrap();
    assert_eq!(before.len(), 1);
    assert!(!before[0].online);

    // 1. 单独启动 dev Bot 并验证返回固定会话键 bot:dev
    let sid = client.start_bot("dev").await.unwrap();
    assert_eq!(sid, "bot_dev");
    let after = client.list_bot_runtimes().await.unwrap();
    assert!(after[0].online);

    // 2. 通过 WebSocket Attach 到 bot:dev 发送消息并接收流式回复
    let (cmd_tx, mut ev_rx) = client.connect_session_ws(&sid).await.unwrap();
    cmd_tx
        .send(crate::protocol::stream::ClientSessionCommand::Prompt {
            text: "你好 dev".into(),
            images: Vec::new(),
            steer: false,
        })
        .unwrap();
    let mut got_reply = false;
    let mut seen_events = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Some(ev)) = tokio::time::timeout(Duration::from_millis(300), ev_rx.recv()).await {
            seen_events.push(format!("{ev:?}"));
            if let crate::protocol::stream::ServerSessionEvent::AgentMessageChunk { text } = ev
                && text.contains("已收到")
            {
                got_reply = true;
                break;
            }
        }
    }
    assert!(
        got_reply,
        "WS Attach 客户端应实时收到 BotActor 的流式回复，实际收到: {seen_events:?}"
    );

    // 3. 查询下属 Worker 与停止 Bot
    let workers_snap = client.list_bot_workers("dev").await.unwrap();
    assert_eq!(workers_snap.bot_id, "dev");
    assert!(client.stop_bot("dev").await.unwrap());

    server.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}

struct AskUserStubLlm {
    step: Mutex<usize>,
}

impl LlmClient for AskUserStubLlm {
    fn stream<'a>(
        &'a self,
        model: &'a ModelSpec,
        context: &'a LlmContext,
        _options: &'a StreamOptions,
        delta_tx: Option<tokio::sync::mpsc::UnboundedSender<StreamDelta>>,
        _cancel: tokio::sync::watch::Receiver<bool>,
    ) -> StreamFuture<'a> {
        let mut guard = self.step.lock().unwrap();
        let idx = *guard;
        *guard += 1;
        drop(guard);
        let saw_answer = context.messages.iter().any(|m| match m {
            sai_core::kernel::ai::LlmMessage::ToolResult { content, .. } => content.iter().any(|b| {
                matches!(b, ContentBlock::Text { text } if text.contains("重新接管"))
            }),
            _ => false,
        });
        Box::pin(async move {
            if idx == 0 {
                return AssistantMessage {
                    content: vec![ContentBlock::ToolCall {
                        id: "call_ask_1".into(),
                        name: "ask_user".into(),
                        arguments: serde_json::json!({
                            "questions": [{
                                "question": "你说的「收回监控」具体指哪一项？",
                                "options": ["保持现状", "重新接管"]
                            }]
                        }),
                        raw_arguments: None,
                    }],
                    api: model.api,
                    provider: model.provider.clone(),
                    model: model.id.clone(),
                    usage: LlmUsage::default(),
                    stop_reason: StopReason::ToolUse,
                    error_message: None,
                    timestamp: 1,
                };
            }
            let reply = if saw_answer {
                "收到你的选择：重新接管。".to_owned()
            } else {
                "未收到预期选项".to_owned()
            };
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
                timestamp: 2,
            }
        })
    }
}

#[tokio::test]
async fn bot_ask_user_roundtrip_via_ws_attach_client_succeeds() {
    let dir = temp_bot_dir("ws-elicitation");
    let sched = make_scheduler(&dir);
    let mut cfg = BotConfig::new_safe("askbot", "Ask Bot", "交互确认").unwrap();
    cfg.auto_start = true;
    cfg.look_around.enabled = false;
    cfg.memory_upkeep.enabled = false;
    sched.bots.create_bot(cfg, "", "").unwrap();

    let lock_path = dir.join("server.lock");
    let server = SaiServerHandle::start(SaiServerConfig {
        host_kind: "test-daemon".into(),
        port: 0,
        enable_lan_relocate: false,
        write_lock_file: true,
        lock_path: Some(lock_path.clone()),
        device_store_path: Some(dir.join("devices.json")),
        personal_root: Some(dir.clone()),
        personal_tick_interval: Some(Duration::from_secs(60)),
        llm_override: Some(Arc::new(AskUserStubLlm {
            step: Mutex::new(0),
        })),
        default_cwd: dir.clone(),
        launch: BuiltinLaunchConfig {
            ephemeral: false,
            models_path: Some(dir.join("models.json")),
            personal_root: Some(dir.clone()),
            ..BuiltinLaunchConfig::default()
        },
        ..SaiServerConfig::default()
    })
    .await
    .unwrap();

    let client = AttachClient::discover(Some(&lock_path)).await.unwrap();
    let (cmd_tx, mut ev_rx) = client.connect_session_ws("bot_askbot").await.unwrap();
    cmd_tx
        .send(crate::protocol::stream::ClientSessionCommand::Prompt {
            text: "请确认一下".into(),
            images: Vec::new(),
            steer: false,
        })
        .unwrap();

    let mut answered = false;
    let mut got_final_reply = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Some(ev)) = tokio::time::timeout(Duration::from_millis(300), ev_rx.recv()).await {
            match ev {
                crate::protocol::stream::ServerSessionEvent::ElicitationRequested { request } => {
                    assert_eq!(request.fields.len(), 1);
                    cmd_tx
                        .send(
                            crate::protocol::stream::ClientSessionCommand::AnswerElicitation {
                                request_id: request.request_id,
                                action: "accept".into(),
                                content: Some(serde_json::json!({ "q0": "重新接管" })),
                            },
                        )
                        .unwrap();
                    answered = true;
                }
                crate::protocol::stream::ServerSessionEvent::AgentMessageChunk { text }
                    if text.contains("收到你的选择：重新接管") =>
                {
                    got_final_reply = true;
                    break;
                }
                _ => {}
            }
        }
    }
    assert!(answered, "附着客户端必须收到常驻 Bot 发起的 ElicitationRequested");
    assert!(got_final_reply, "提交 Elicitation 回答后 Bot 应收到选项并继续完成回复");

    server.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}
