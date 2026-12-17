//! 【远程网关】【集成测试】覆盖扫码配对、可续传 WS、免 FCM 推送长轮询、桌面桥接与网关优雅关闭。

use std::net::{IpAddr, Ipv4Addr};
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use sai_core::acp::{AcpEvent, PermissionOption, PermissionRequest};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

use crate::auth::mac::{device_mac, locate_mac_message, random_secret, sha256_hex};
use crate::protocol::auth::{
    LanLocateResponse, PairClaimRequest, PairClaimResponse, PairClientType, PairSubmitRequest,
    PairSubmitResponse, PendingPairStatus,
};
use crate::protocol::dto::{PullPushRequest, PullPushResponse, RegisterPushRequest};
use crate::protocol::stream::{
    ClientSessionCommand, ClientWireEnvelope, CommandAckFrame, StreamAttachedFrame,
};
use crate::{SaiServerConfig, SaiServerHandle};

#[tokio::test]
async fn end_to_end_pairing_resumable_ws_push_pull_and_desktop_bridge() {
    let tmp = std::env::temp_dir().join(format!("sai_srv_e2e_{}", random_secret(6)));
    std::fs::create_dir_all(&tmp).unwrap();
    std::fs::write(tmp.join("hello.txt"), "hello sai mobile\n").unwrap();

    let server = SaiServerHandle::start(SaiServerConfig {
        bind_addr: IpAddr::V4(Ipv4Addr::LOCALHOST),
        port: 0,
        enable_lan_relocate: true,
        write_lock_file: false,
        device_store_path: Some(tmp.join("devices.json")),
        h5_dir: None,
        default_cwd: tmp.clone(),
        ..SaiServerConfig::default()
    })
    .await
    .expect("启动测试网关失败");

    let base = format!("http://127.0.0.1:{}", server.gateway_port());
    let client = reqwest::Client::new();

    // 1. 公开健康探针可读，但未认证访问业务接口必须 401
    let health: crate::protocol::dto::HealthResponse = client
        .get(format!("{base}/health"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(health.status, "ok");
    let unauth = client
        .get(format!("{base}/api/v1/sessions"))
        .send()
        .await
        .unwrap();
    assert_eq!(unauth.status(), reqwest::StatusCode::UNAUTHORIZED);

    // 2. 完整 5 分钟一次性 #pair -> 桌面批准 -> claim 换取 30 天 Bearer Token
    let issued = server.issue_pairing();
    let submitted: PairSubmitResponse = client
        .post(format!("{base}/api/v1/public-access/pair"))
        .json(&PairSubmitRequest {
            secret: issued.secret,
            name: Some("Test Android".into()),
            client_type: Some(PairClientType::Native),
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    server.approve_pair(&submitted.id).expect("桌面批准失败");
    let claimed: PairClaimResponse = client
        .post(format!("{base}/api/v1/public-access/claim"))
        .json(&PairClaimRequest {
            id: submitted.id.clone(),
            claim_secret: submitted.claim_secret,
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(claimed.status, PendingPairStatus::Approved);
    let token = claimed.token.expect("应签发 Bearer Token");

    // 3. 模拟 Winc 桌面端桥接实时会话与挂起权限审批
    let (bridge_tx, mut bridge_rx) = mpsc::unbounded_channel();
    server.hub().attach_desktop_sink(bridge_tx);
    server.hub().ingest_desktop_user_prompt(
        "sess-live-1",
        "builtin",
        &tmp.to_string_lossy(),
        "检查代码".into(),
    );

    // 4. 注册免 FCM 推送，随后桌面触发权限请求应立即唤醒长轮询
    client
        .put(format!("{base}/api/v1/mobile-push"))
        .bearer_auth(&token)
        .json(&RegisterPushRequest {
            provider: "desktop_pull".into(),
            device_name: Some("Test Android".into()),
        })
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();

    server.hub().ingest_desktop_event(
        "sess-live-1",
        "builtin",
        &tmp.to_string_lossy(),
        &AcpEvent::PermissionRequested(PermissionRequest {
            rpc_id: serde_json::json!(42),
            session_id: "sess-live-1".into(),
            tool_call_id: "tc-1".into(),
            title: "执行 cargo test".into(),
            kind: "execute".into(),
            raw_input: None,
            options: vec![PermissionOption {
                option_id: "allow".into(),
                name: "允许".into(),
                kind: "allow_once".into(),
            }],
            audit_escalation: None,
        }),
    );

    let pulled: PullPushResponse = client
        .post(format!("{base}/api/v1/mobile-push/pull"))
        .bearer_auth(&token)
        .json(&PullPushRequest {
            ack: 0,
            wait_secs: Some(3),
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(pulled.items.len(), 1);
    assert_eq!(pulled.items[0].channel, "decisions");
    let req_id = pulled.items[0]
        .request_id
        .clone()
        .expect("应携带 request_id");

    // 5. 建立可续传 WS 连接、通过 cseq 批准权限、断线重连后验证增量补发与 cseq 幂等
    let stream_id = "BBBBBBBBBBBBBBBBBBBBBB";
    let ws_url = format!(
        "ws://127.0.0.1:{}/ws/v1/sessions/sess-live-1?stream={stream_id}",
        server.gateway_port()
    );
    let mut req1 = ws_url.into_client_request().unwrap();
    req1.headers_mut()
        .insert("Authorization", format!("Bearer {token}").parse().unwrap());
    let (mut ws1, _) = tokio_tungstenite::connect_async(req1).await.unwrap();

    let attached_txt = ws1.next().await.unwrap().unwrap().into_text().unwrap();
    let attached: StreamAttachedFrame = serde_json::from_str(&attached_txt).unwrap();
    assert!(!attached.resumed);
    let epoch = attached.epoch.clone();

    // 首帧应为带 seq=1 的 Snapshot
    let snap_txt = ws1.next().await.unwrap().unwrap().into_text().unwrap();
    assert!(snap_txt.contains(r#""seq":1"#));
    assert!(snap_txt.contains(r#""type":"snapshot""#));

    // 手机端通过 cseq=1 放行权限，验证桌面桥接收到指令且重复发送 cseq=1 不二次触发
    let cmd_json = serde_json::to_string(&ClientWireEnvelope {
        cseq: Some(1),
        command: ClientSessionCommand::AnswerPermission {
            request_id: req_id,
            option_id: Some("allow".into()),
        },
    })
    .unwrap();
    ws1.send(Message::Text(cmd_json.clone().into()))
        .await
        .unwrap();
    let ack_txt = ws1.next().await.unwrap().unwrap().into_text().unwrap();
    let cmd_ack: CommandAckFrame = serde_json::from_str(&ack_txt).unwrap();
    assert_eq!(cmd_ack.cseq, 1);
    assert!(cmd_ack.ok);
    assert!(
        bridge_rx.try_recv().is_ok(),
        "桌面宿主应收到一次权限审批回传"
    );

    // 重发 cseq=1 必须幂等去重
    ws1.send(Message::Text(cmd_json.into())).await.unwrap();
    // 消费广播的 permission_resolved 帧与二次 command_ack
    let mut got_dup_ack = false;
    for _ in 0..3 {
        let txt = ws1.next().await.unwrap().unwrap().into_text().unwrap();
        if txt.contains(r#""type":"command_ack""#) {
            got_dup_ack = true;
            break;
        }
    }
    assert!(got_dup_ack);
    assert!(bridge_rx.try_recv().is_err(), "重复 cseq 不得二次执行命令");

    // 断开 ws1 后重连携带 ack=1 与 epoch，确认成功续传补发
    let _ = ws1.close(None).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    let ws_resume_url = format!(
        "ws://127.0.0.1:{}/ws/v1/sessions/sess-live-1?stream={stream_id}&ack=1&epoch={epoch}",
        server.gateway_port()
    );
    let mut req2 = ws_resume_url.into_client_request().unwrap();
    req2.headers_mut()
        .insert("Authorization", format!("Bearer {token}").parse().unwrap());
    let (mut ws2, _) = tokio_tungstenite::connect_async(req2).await.unwrap();
    let resumed_txt = ws2.next().await.unwrap().unwrap().into_text().unwrap();
    let resumed: StreamAttachedFrame = serde_json::from_str(&resumed_txt).unwrap();
    assert!(resumed.resumed);
    assert_eq!(resumed.cack, 1);
    let _ = ws2.close(None).await;

    // 6. 验证工作区只读文件预览与 LAN 重定位 HMAC 证明
    let file_resp = client
        .get(format!("{base}/api/v1/files/read"))
        .bearer_auth(&token)
        .query(&[
            ("workspace", tmp.to_string_lossy().as_ref()),
            ("path", "hello.txt"),
        ])
        .send()
        .await
        .unwrap();
    assert!(file_resp.status().is_success());

    let _ = server
        .state
        .auth
        .confirm_verified_public_origin("https://test-sai.trycloudflare.com");
    if let Some(lan_port) = server.status().lan_locate_port {
        let tok_hash = sha256_hex(&token);
        let id_hash = sha256_hex(&tok_hash);
        let nonce = "test_nonce_1234567890";
        let loc: LanLocateResponse = client
            .get(format!(
                "http://127.0.0.1:{lan_port}/api/v1/public-access/locate"
            ))
            .query(&[("id", id_hash.as_str()), ("nonce", nonce)])
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(loc.url, "https://test-sai.trycloudflare.com");
        assert_eq!(
            loc.mac,
            device_mac(&tok_hash, &locate_mac_message(nonce, &loc.url))
        );
    }

    server.shutdown().await;
    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn shutdown_completes_promptly_with_active_ws_and_long_poll_and_removes_lock() {
    let tmp = std::env::temp_dir().join(format!("sai_srv_shutdown_{}", random_secret(6)));
    std::fs::create_dir_all(&tmp).unwrap();
    let lock_path = tmp.join("server.lock");

    // 1. 启动带锁文件的测试网关
    let server = SaiServerHandle::start(SaiServerConfig {
        bind_addr: IpAddr::V4(Ipv4Addr::LOCALHOST),
        port: 0,
        enable_lan_relocate: false,
        write_lock_file: true,
        lock_path: Some(lock_path.clone()),
        device_store_path: Some(tmp.join("devices.json")),
        personal_root: Some(tmp.join("personal")),
        h5_dir: None,
        default_cwd: tmp.clone(),
        ..SaiServerConfig::default()
    })
    .await
    .expect("启动测试网关失败");
    assert!(lock_path.exists(), "启动后应写入 server.lock");

    let base = format!("http://127.0.0.1:{}", server.gateway_port());
    let client = reqwest::Client::new();

    // 2. 完成设备配对并注册推送长轮询
    let issued = server.issue_pairing();
    let submitted: PairSubmitResponse = client
        .post(format!("{base}/api/v1/public-access/pair"))
        .json(&PairSubmitRequest {
            secret: issued.secret,
            name: Some("Shutdown Test Phone".into()),
            client_type: Some(PairClientType::Native),
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    server.approve_pair(&submitted.id).unwrap();
    let claimed: PairClaimResponse = client
        .post(format!("{base}/api/v1/public-access/claim"))
        .json(&PairClaimRequest {
            id: submitted.id,
            claim_secret: submitted.claim_secret,
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let token = claimed.token.unwrap();

    client
        .put(format!("{base}/api/v1/mobile-push"))
        .bearer_auth(&token)
        .json(&RegisterPushRequest {
            provider: "desktop_pull".into(),
            device_name: Some("Shutdown Test Phone".into()),
        })
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();

    // 3. 启动一个挂起 25 秒的移动端长轮询请求，并同时保持一条活跃 WS 连接
    let pull_client = client.clone();
    let pull_base = base.clone();
    let pull_token = token.clone();
    let pull_task = tokio::spawn(async move {
        pull_client
            .post(format!("{pull_base}/api/v1/mobile-push/pull"))
            .bearer_auth(&pull_token)
            .json(&PullPushRequest {
                ack: 0,
                wait_secs: Some(25),
            })
            .send()
            .await
    });

    server.hub().ingest_desktop_user_prompt(
        "sess-shutdown-1",
        "builtin",
        &tmp.to_string_lossy(),
        "测试优雅退出".into(),
    );
    let ws_url = format!(
        "ws://127.0.0.1:{}/ws/v1/sessions/sess-shutdown-1?stream=CCCCCCCCCCCCCCCCCCCCCC",
        server.gateway_port()
    );
    let mut ws_req = ws_url.into_client_request().unwrap();
    ws_req
        .headers_mut()
        .insert("Authorization", format!("Bearer {token}").parse().unwrap());
    let (_ws_stream, _) = tokio_tungstenite::connect_async(ws_req).await.unwrap();

    // 给长轮询请求短暂时间进入挂起状态
    tokio::time::sleep(Duration::from_millis(80)).await;

    // 4. 触发优雅关闭：必须在 2 秒内完成，同时立即唤醒长轮询并删除 server.lock
    let started = Instant::now();
    server.shutdown().await;
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_secs(2),
        "网关优雅关闭耗时过长: {elapsed:?}"
    );
    assert!(!lock_path.exists(), "优雅关闭后应立即删除 server.lock");

    let pull_res = tokio::time::timeout(Duration::from_secs(2), pull_task)
        .await
        .expect("长轮询请求未被关闭信号及时唤醒");
    assert!(pull_res.is_ok(), "长轮询任务应正常结束");

    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn host_bridge_mirrors_agy_and_codex_sessions_for_bot_adopt_send_approve_and_detach() {
    use sai_core::worker::bridge::WorkerHostBridge;
    use sai_core::worker::{WorkerPermissionPolicy, WorkerRpcRequest, WorkerRpcResponse};

    use crate::ipc::host_bridge_client::HostBridgeClient;
    use crate::protocol::host_bridge::HostBridgeDownstream;

    let tmp = std::env::temp_dir().join(format!("sai_srv_host_bridge_{}", random_secret(6)));
    std::fs::create_dir_all(&tmp).unwrap();
    let lock_path = tmp.join("server.lock");

    // 1. 先在隔离目录创建一个测试 Bot `dev`，并启动带锁文件的测试网关
    let personal_root = tmp.join("personal");
    let bot_store = sai_core::kernel::personal::BotStore::new(personal_root.join("bots"));
    let bot_cfg = sai_core::kernel::personal::BotConfig::new_safe("dev", "DevBot", "测试父 Bot")
        .expect("创建测试 BotConfig 失败");
    bot_store
        .create_bot(bot_cfg, "# SOUL\n测试", "# MEMORY")
        .expect("写入测试 Bot 失败");

    struct StubReportLlm {
        seen_prompts: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    }

    impl sai_core::kernel::ai::LlmClient for StubReportLlm {
        fn stream<'a>(
            &'a self,
            model: &'a sai_core::kernel::ai::ModelSpec,
            context: &'a sai_core::kernel::ai::LlmContext,
            _options: &'a sai_core::kernel::ai::StreamOptions,
            _delta_tx: Option<
                tokio::sync::mpsc::UnboundedSender<sai_core::kernel::ai::StreamDelta>,
            >,
            _cancel: tokio::sync::watch::Receiver<bool>,
        ) -> sai_core::kernel::ai::StreamFuture<'a> {
            let mut texts = Vec::new();
            for m in &context.messages {
                if let sai_core::kernel::ai::LlmMessage::User { content, .. } = m {
                    for b in content {
                        if let sai_core::kernel::ai::ContentBlock::Text { text } = b {
                            texts.push(text.clone());
                        }
                    }
                }
            }
            if let Ok(mut g) = self.seen_prompts.lock() {
                g.extend(texts);
            }
            let msg = sai_core::kernel::ai::AssistantMessage {
                content: vec![sai_core::kernel::ai::ContentBlock::Text {
                    text: "收到进展汇报".into(),
                }],
                provider: model.provider.clone(),
                model: model.id.clone(),
                api: model.api,
                usage: sai_core::kernel::ai::LlmUsage::default(),
                stop_reason: sai_core::kernel::ai::StopReason::Stop,
                error_message: None,
                timestamp: chrono::Utc::now().timestamp_millis(),
            };
            Box::pin(async move { msg })
        }
    }

    let seen_prompts = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let server = SaiServerHandle::start(SaiServerConfig {
        bind_addr: IpAddr::V4(Ipv4Addr::LOCALHOST),
        port: 0,
        enable_lan_relocate: false,
        write_lock_file: true,
        lock_path: Some(lock_path.clone()),
        device_store_path: Some(tmp.join("devices.json")),
        personal_root: Some(personal_root),
        llm_override: Some(std::sync::Arc::new(StubReportLlm {
            seen_prompts: std::sync::Arc::clone(&seen_prompts),
        })),
        h5_dir: None,
        default_cwd: tmp.clone(),
        ..SaiServerConfig::default()
    })
    .await
    .expect("启动测试网关失败");

    // 2. 启动模拟 Winc 宿主的 HostBridgeClient，并上报两个外部 ACP 会话（codex 运行中、agy 待输入）
    let (host_client, mut down_rx) = HostBridgeClient::spawn("winc", Some(lock_path.clone()));
    host_client.sync_session(
        "codex-live-1".into(),
        "codex".into(),
        tmp.to_string_lossy().into_owned(),
        "Codex 重构任务".into(),
        true,
        Some("gpt-5.3-codex".into()),
        Some("default".into()),
    );
    host_client.sync_session(
        "agy-live-2".into(),
        "agy".into(),
        tmp.to_string_lossy().into_owned(),
        "Agy 调试会话".into(),
        false,
        Some("gemini-3".into()),
        Some("default".into()),
    );

    // 3. 等待宿主 WS 完成握手与会话镜像，并验证 worker(action="sessions") 能发现 codex 与 agy 及精确活动态
    let bridge = server.bot_supervisor().worker_bridge().clone();
    let mut discovered = Vec::new();
    for _ in 0..40 {
        let list = bridge.list_live_sessions();
        if list.iter().any(|s| s.session_id == "codex-live-1")
            && list.iter().any(|s| s.session_id == "agy-live-2")
        {
            discovered = list;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let codex_brief = discovered
        .iter()
        .find(|s| s.session_id == "codex-live-1")
        .expect("应发现 codex 活跃会话");
    assert_eq!(codex_brief.backend, "codex");
    assert_eq!(codex_brief.activity, "running");
    assert_eq!(codex_brief.source, "winc");
    let agy_brief = discovered
        .iter()
        .find(|s| s.session_id == "agy-live-2")
        .expect("应发现 agy 待输入会话");
    assert_eq!(agy_brief.backend, "agy");
    assert_eq!(agy_brief.activity, "waiting_input");

    // 3.5 验证 list_sessions() 携带 host_kind="winc"，便于 Winc 侧栏过滤自身镜像避免重复展示
    let overviews = server.hub().list_sessions();
    let agy_ov = overviews
        .iter()
        .find(|s| s.session_id == "agy-live-2")
        .expect("list_sessions 应包含镜像的 agy 会话");
    assert_eq!(agy_ov.host_kind.as_deref(), Some("winc"));

    // 4. Bot 将 agy 会话纳管为 Worker：在转为 Worker 的瞬间必须一次性注入 <worker-protocol> 规范
    let attach_resp = bridge
        .dispatch(WorkerRpcRequest::Attach {
            session_id: "agy-live-2".into(),
            parent_session_id: Some("bot_dev".into()),
            name: Some("agy-helper".into()),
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
    let wid = match attach_resp {
        WorkerRpcResponse::Ok {
            worker: Some(w), ..
        } => {
            assert_eq!(w.acp, "agy");
            w.worker_id
        }
        other => panic!("纳管 agy 会话应成功，实际: {other:?}"),
    };

    // 4.5 验证 agy 宿主立即收到一次性 <worker-protocol> 规范（含 sai bot report CLI 命令）并简短应答结束
    let init_cmd = tokio::time::timeout(Duration::from_secs(2), down_rx.recv())
        .await
        .expect("attach 瞬间应立即向 agy 注入 worker 规范")
        .expect("宿主指令通道不应关闭");
    match init_cmd {
        HostBridgeDownstream::Prompt {
            session_id,
            backend,
            text,
            ..
        } => {
            assert_eq!(session_id, "agy-live-2");
            assert_eq!(backend, "agy");
            assert!(
                text.contains("<worker-protocol ")
                    && text.contains("sai bot report --bot dev --worker ")
                    && text.contains("--kind progress")
                    && text.contains("--kind blocker"),
                "注入内容应包含完整 sai bot report CLI 通信规范，实际: {text}"
            );
        }
        other => panic!("首个下行指令应为一次性 <worker-protocol> Prompt，实际: {other:?}"),
    }
    host_client.mirror_acp_event(
        "agy-live-2",
        "agy",
        &tmp.to_string_lossy(),
        &AcpEvent::PromptFinished {
            prompt_id: 0,
            stop_reason: "end_turn".into(),
            usage: None,
        },
    );
    tokio::time::sleep(Duration::from_millis(50)).await;

    // 5. 启动模拟外部 agy 宿主处理下行指令：后续 Send 不得重复注入规范，且在轮次中调用 CLI 汇报接口实时触达 Bot
    let responder_client = host_client.clone();
    let responder_cwd = tmp.to_string_lossy().into_owned();
    let bridge_for_perm = bridge.clone();
    let wid_for_perm = wid.clone();
    let lock_for_report = lock_path.clone();
    let host_task = tokio::spawn(async move {
        while let Some(cmd) = down_rx.recv().await {
            match cmd {
                HostBridgeDownstream::Prompt {
                    session_id,
                    backend,
                    text,
                    ..
                } => {
                    assert_eq!(session_id, "agy-live-2");
                    assert_eq!(backend, "agy");
                    assert!(
                        !text.contains("<worker-protocol "),
                        "后续 Send 不得重复注入 <worker-protocol>"
                    );
                    // 模拟 agy 在轮次未结束时调用 `sai bot report` 上报中期进展，断言服务端成功受理并唤醒父 Bot
                    let cli = crate::ipc::attach::AttachClient::discover(Some(&lock_for_report))
                        .await
                        .expect("发现测试网关 server.lock 失败");
                    let rpt_msg = cli
                        .report_worker_to_bot(
                            "dev",
                            &wid_for_perm,
                            None,
                            "progress",
                            "已完成第 1 阶段日志排查",
                        )
                        .await
                        .expect("轮次中向父 Bot 上报进展应成功");
                    assert!(rpt_msg.contains("dev") && rpt_msg.contains("progress"));
                    responder_client.mirror_acp_event(
                        &session_id,
                        &backend,
                        &responder_cwd,
                        &AcpEvent::PermissionRequested(PermissionRequest {
                            rpc_id: serde_json::json!(99),
                            session_id: session_id.clone(),
                            tool_call_id: "tc-agy-1".into(),
                            title: "运行 pytest".into(),
                            kind: "execute".into(),
                            raw_input: None,
                            options: vec![PermissionOption {
                                option_id: "allow".into(),
                                name: "允许".into(),
                                kind: "allow_once".into(),
                            }],
                            audit_escalation: None,
                        }),
                    );
                    tokio::time::sleep(Duration::from_millis(40)).await;
                    bridge_for_perm.answer_permission(
                        wid_for_perm.clone(),
                        serde_json::json!(99),
                        Some("allow".into()),
                    );
                }
                HostBridgeDownstream::AnswerPermission {
                    session_id,
                    backend,
                    option_id,
                    ..
                } => {
                    assert_eq!(option_id.as_deref(), Some("allow"));
                    responder_client.mirror_acp_event(
                        &session_id,
                        &backend,
                        &responder_cwd,
                        &AcpEvent::Update {
                            session_id: session_id.clone(),
                            update: sai_core::acp::SessionUpdate::AgentMessageChunk(
                                "agy 已完成调试".into(),
                            ),
                        },
                    );
                    responder_client.mirror_acp_event(
                        &session_id,
                        &backend,
                        &responder_cwd,
                        &AcpEvent::PromptFinished {
                            prompt_id: 1,
                            stop_reason: "end_turn".into(),
                            usage: None,
                        },
                    );
                    break;
                }
                _ => {}
            }
        }
    });

    // 6. Bot 向已纳管的 agy Worker 发送带 wait=true 的指令，必须阻塞等待直到权限放行并拿到最终回复
    let send_resp = bridge
        .dispatch(WorkerRpcRequest::Send {
            target: wid.clone(),
            prompt: "排查测试失败原因".into(),
            timeout_secs: Some(5),
            wait: true,
        })
        .await;
    match send_resp {
        WorkerRpcResponse::Ok { reply, .. } => {
            assert_eq!(reply.as_deref(), Some("agy 已完成调试"));
        }
        other => panic!("向纳管 agy Worker 发送 wait=true 应返回回复，实际: {other:?}"),
    }
    let _ = tokio::time::timeout(Duration::from_secs(2), host_task).await;

    // 6.5 验证父 Bot 实际在轮次中收到了 <worker-event ... kind="progress"> 中期汇报
    let mut got_mid_report = false;
    for _ in 0..30 {
        if seen_prompts
            .lock()
            .unwrap()
            .iter()
            .any(|p| p.contains("kind=\"progress\"") && p.contains("已完成第 1 阶段日志排查"))
        {
            got_mid_report = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        got_mid_report,
        "父 Bot 应实时收到来自 agy Worker 的轮次中 progress 汇报"
    );

    // 7. 解除纳管（Worker -> 普通会话）：原 agy 会话仍在线且 is_worker 恢复为 false
    let detach_resp = bridge
        .dispatch(WorkerRpcRequest::Detach { target: Some(wid) })
        .await;
    assert!(matches!(detach_resp, WorkerRpcResponse::Ok { .. }));
    let after = bridge.list_live_sessions();
    let agy_after = after
        .iter()
        .find(|s| s.session_id == "agy-live-2")
        .expect("解除纳管后 agy 普通会话应继续保持在线");
    assert!(!agy_after.is_worker);
    assert_eq!(agy_after.worker_id, None);

    host_client.shutdown();
    server.shutdown().await;
    let _ = std::fs::remove_dir_all(&tmp);
}
