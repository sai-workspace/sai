use super::*;

/// 【常驻 Bot】【连接测试】无参数，验证配置更新、消息收发和停止操作，无返回值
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
    // 【常驻 Bot】【思考等级】按内核提供的选项修改等级，并验证服务端回传新值
    tokio::time::timeout(Duration::from_secs(3), async {
        use crate::protocol::stream::{ClientSessionCommand, ServerSessionEvent};
        let mut expected = None;
        while let Some(event) = ev_rx.recv().await {
            match event {
                ServerSessionEvent::Snapshot { snapshot } => {
                    let level = snapshot
                        .config_options
                        .iter()
                        .find(|o| o.id == "thought_level")
                        .unwrap();
                    let choice = level
                        .options
                        .iter()
                        .find(|v| v.value != level.current_value)
                        .unwrap();
                    expected = Some(choice.value.clone());
                    cmd_tx
                        .send(ClientSessionCommand::SetConfigOption {
                            config_id: level.id.clone(),
                            value: choice.value.clone(),
                        })
                        .unwrap();
                }
                ServerSessionEvent::ConfigOptions { options } if expected.is_some() => {
                    let level = options.iter().find(|o| o.id == "thought_level").unwrap();
                    assert_eq!(Some(&level.current_value), expected.as_ref());
                    return;
                }
                _ => {}
            }
        }
        panic!("思考等级更新前连接已断开");
    })
    .await
    .expect("未收到思考等级更新");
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
