//! 【个人助手】【权限切换回归】覆盖在线切换、跨端同步、持久化及重启。

use super::*;
use crate::protocol::stream::ClientSessionCommand;
use sai_core::kernel::personal::BotPermissionMode;

/// 【个人助手】【校验快照】接收会话中心、Bot 会话和预期模式，等待模式字段与配置选项同步。
async fn expect_mode(hub: &SessionHub, sid: &str, expected: &str) {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let view = hub.session_snapshot(sid).unwrap();
            let option = view.config_options.iter().find(|o| o.id == "mode").unwrap();
            assert!(
                option
                    .options
                    .iter()
                    .any(|o| o.value == "yolo" && o.name == "Full")
            );
            if view.current_mode.as_deref() == Some(expected) && option.current_value == expected {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
}

/// 【个人助手】【模式持久化】无参数，检查设置命令、桌面档案修改及冷启动的模式保持一致。
#[tokio::test]
async fn full_access_is_persisted_and_restored_on_reconnect() {
    let dir = temp_bot_dir("settings");
    let sched = make_scheduler(&dir);
    let config = BotConfig::new_workspace("assistant", "Assistant", "").unwrap();
    sched.bots.create_bot(config, "", "").unwrap();
    let launch = BuiltinLaunchConfig {
        models_path: Some(dir.join("models.json")),
        personal_root: Some(dir.clone()),
        ..BuiltinLaunchConfig::default()
    };
    for restart in [false, true] {
        let hub = SessionHub::new(
            dir.clone(),
            Vec::new(),
            "builtin".into(),
            launch.clone(),
            Arc::new(PushQueueManager::new()),
        );
        let bot = BotSupervisor::new(
            sched.clone(),
            hub.clone(),
            Some(Arc::new(RecordingStubLlm::new(vec![]))),
            launch.clone(),
            dir.clone(),
            dir.join("manifest.json"),
            0,
        );
        let sid = bot.start_bot("assistant").unwrap();
        if !restart {
            expect_mode(&hub, &sid, "accept-edits").await;
            // 1. 使用和网页相同的配置命令，确认最新档案的其他字段没有丢失
            let mut config = sched.bots.load_bot("assistant").unwrap().unwrap().config;
            config.description = "updated".into();
            sched.bots.save_config(&mut config).unwrap();
            hub.dispatch_command(
                &sid,
                ClientSessionCommand::SetConfigOption {
                    config_id: "mode".into(),
                    value: "yolo".into(),
                },
            )
            .unwrap();
            expect_mode(&hub, &sid, "yolo").await;
            let saved = sched.bots.load_bot("assistant").unwrap().unwrap().config;
            assert_eq!(saved.description, "updated");
            assert_eq!(saved.permission_mode, BotPermissionMode::FullAccess);
        } else {
            // 2. 重启后仍为 Full，桌面端修改和另一种设置指令也要更新网页快照
            expect_mode(&hub, &sid, "yolo").await;
            let mut config = sched.bots.load_bot("assistant").unwrap().unwrap().config;
            config.permission_mode = BotPermissionMode::ReadOnly;
            sched.bots.save_config(&mut config).unwrap();
            expect_mode(&hub, &sid, "plan").await;
            hub.dispatch_command(
                &sid,
                ClientSessionCommand::SetMode {
                    mode_id: "full".into(),
                },
            )
            .unwrap();
            expect_mode(&hub, &sid, "yolo").await;
            hub.dispatch_command(
                &sid,
                ClientSessionCommand::SetMode {
                    mode_id: "default".into(),
                },
            )
            .unwrap();
            expect_mode(&hub, &sid, "default").await;
            assert_eq!(
                sched
                    .bots
                    .load_bot("assistant")
                    .unwrap()
                    .unwrap()
                    .config
                    .permission_mode,
                BotPermissionMode::Ask
            );
        }
        bot.shutdown_all();
    }
    let _ = std::fs::remove_dir_all(dir);
}

/// 【个人助手】【消息授权】无参数，验证拒绝微信冷启动、授权立即生效和撤销后不再调用模型，无返回值。
#[tokio::test]
async fn live_bot_respects_connector_and_guest_settings() {
    let dir = temp_bot_dir("guest-settings");
    let sched = make_scheduler(&dir);
    let mut cfg = BotConfig::new_safe("studio", "Studio", "").unwrap();
    cfg.preferences.wechat_enabled = false;
    cfg.who_can_ask.push("guest".into());
    sched.bots.create_bot(cfg.clone(), "", "").unwrap();
    let launch = BuiltinLaunchConfig {
        models_path: Some(dir.join("models.json")),
        personal_root: Some(dir.clone()),
        ..Default::default()
    };
    let hub = SessionHub::new(
        dir.clone(),
        vec![],
        "builtin".into(),
        launch.clone(),
        Arc::new(PushQueueManager::new()),
    );
    let llm = Arc::new(RecordingStubLlm::new(vec!["来自测试"]));
    let bot = BotSupervisor::new(
        sched.clone(),
        hub,
        Some(llm.clone()),
        launch,
        dir.clone(),
        dir.join("manifest.json"),
        0,
    );
    let send = || {
        bot.deliver_inbound(
            "studio",
            BotInboundMessage {
                channel: "wechat".into(),
                sender_id: "guest".into(),
                text: "一条测试消息".into(),
                is_local_owner: false,
                dedup_key: None,
                context_token: Some("ctx".into()),
            },
        )
    };
    assert!(send().is_err());
    cfg.preferences.wechat_enabled = true;
    sched.bots.save_config(&mut cfg).unwrap();
    let mut replies = bot.subscribe_outbound();
    send().unwrap();
    let first = tokio::time::timeout(Duration::from_secs(5), replies.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(first,BotOutboundEvent::Reply{text,..} if text.contains("来自测试")));
    cfg.preferences.sharing_paused = true;
    sched.bots.save_config(&mut cfg).unwrap();
    send().unwrap();
    let second = tokio::time::timeout(Duration::from_secs(5), replies.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(second,BotOutboundEvent::Reply{text,..} if text.contains("who_can_ask")));
    assert_eq!(llm.recorded_requests().len(), 1);
    cfg.enabled = false;
    sched.bots.save_config(&mut cfg).unwrap();
    assert!(send().is_err());
    bot.shutdown_all();
    let _ = std::fs::remove_dir_all(dir);
}
