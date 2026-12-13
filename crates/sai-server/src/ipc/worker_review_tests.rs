//! 【子会话】【审批联调】使用真实本地网关和隔离的宿主通道，不调用外部服务。
use super::*;
use crate::hub::bridge::HostBridgeCommand;
use crate::personal::bot_actor::BotOutboundEvent;
use sai_core::acp::{PermissionOption, PermissionRequest};
use sai_core::kernel::personal::{
    execute_channel_action, parse_channel_inbox_command, short_inbox_id,
};

/// 【子会话】【跨端审批】不进入子标签，分别从主会话和微信裁决，核对宿主只执行一次
#[tokio::test]
async fn parent_and_wechat_resolve_the_original_worker_request() {
    let root = temp_test_dir("parent-review");
    let scheduler = build_scheduler(&root);
    let mut cfg = BotConfig::new_safe("alpha", "Alpha", "测试").unwrap();
    cfg.auto_start = false;
    cfg.look_around.enabled = false;
    cfg.memory_upkeep.enabled = false;
    cfg.preferences.wechat_enabled = true;
    scheduler.bots.create_bot(cfg, "测试", "").unwrap();
    let (server, client) = start_test_server(&root, Arc::new(FixedRepliesLlm::new(vec![]))).await;
    let mut notifications = server.bot_supervisor().subscribe_outbound();
    let (host, mut commands) = mpsc::unbounded_channel();
    server.hub().register_host_sink("test".into(), host);
    let inject = |ev| {
        server.hub().ingest_host_event(
            "test",
            "winc",
            "child",
            "mock",
            &root.to_string_lossy(),
            &ev,
        )
    };
    inject(AcpEvent::SessionReady {
        session_id: "child".into(),
        config_options: vec![],
        modes: vec![],
        current_mode: None,
        current_model_name: None,
        tier: None,
        is_load: false,
    });
    client.start_bot("alpha").await.unwrap();
    client
        .attach_session_to_bot("alpha", "child", Some("check"))
        .await
        .unwrap();
    let id = client
        .list_bot_workers("alpha")
        .await
        .unwrap()
        .workers
        .remove(0)
        .worker_id;
    let (tx, mut parent) = mpsc::unbounded_channel();
    let backend = spawn_daemon_backend(client.clone(), tx);
    backend.send(AcpCommand::LoadSession {
        session_id: "bot_alpha".into(),
        cwd: root.to_string_lossy().into_owned(),
    });
    tokio::time::timeout(Duration::from_secs(8), async {
        while !matches!(parent.recv().await.unwrap(), AcpEvent::SessionReady { .. }) {}
        for n in 1..=3 {
            // 1. 原后端把拒绝放在第一项，批准必须匹配 allow_once
            let command = format!("printf test-{n}");
            inject(AcpEvent::PermissionRequested(PermissionRequest {
                session_id: "child".into(),
                tool_call_id: format!("call-{n}"),
                rpc_id: serde_json::json!(n),
                title: "bash: printf".into(),
                kind: "execute".into(),
                raw_input: Some(serde_json::json!({"command":command})),
                options: [("no", "reject_once"), ("yes", "allow_once")]
                    .into_iter()
                    .map(|(id, kind)| PermissionOption {
                        option_id: id.into(),
                        kind: kind.into(),
                        name: id.into(),
                    })
                    .collect(),
                audit_escalation: None,
            }));
            let req = loop {
                if let AcpEvent::PermissionRequested(req) = parent.recv().await.unwrap() {
                    break req;
                }
            };
            assert_eq!(req.session_id, "bot_alpha");
            assert_eq!(req.raw_input.unwrap()["command"], command);
            let items = scheduler.inbox.list_pending_now(Some("alpha")).unwrap();
            assert_eq!(items.len(), 1);
            let short = short_inbox_id(&items[0].id);
            let BotOutboundEvent::ApprovalCard { channel, text, .. } =
                notifications.recv().await.unwrap()
            else {
                panic!("缺少微信审批")
            };
            assert_eq!(channel, "worker_owner");
            assert!(text.contains(short) && text.contains(&command));
            // 2. 任意入口处理，其他入口按原请求编号撤下
            match n {
                1 => {
                    backend.send(AcpCommand::AnswerPermission {
                        rpc_id: req.rpc_id.clone(),
                        option_id: Some("allow_once".into()),
                    });
                }
                2 => {
                    let action = parse_channel_inbox_command(&format!("/deny {short}")).unwrap();
                    execute_channel_action(&scheduler, action, "wechat-daemon").unwrap();
                }
                _ => client
                    .resolve_worker_request(
                        "alpha",
                        &id,
                        &serde_json::json!(n),
                        true,
                        Some("yes".into()),
                    )
                    .await
                    .unwrap(),
            }
            let reply = loop {
                if let HostBridgeCommand::AnswerPermission {
                    session_id,
                    rpc_id,
                    option_id,
                    ..
                } = commands.recv().await.unwrap()
                {
                    assert_eq!(session_id, "child");
                    assert_eq!(rpc_id, n);
                    break option_id;
                }
            };
            assert_eq!(reply.as_deref(), (n != 2).then_some("yes"));
            loop {
                if let AcpEvent::PermissionResolved { session_id, rpc_id } =
                    parent.recv().await.unwrap()
                {
                    assert_eq!(session_id, "bot_alpha");
                    assert_eq!(rpc_id, req.rpc_id);
                    break;
                }
            }
            let BotOutboundEvent::ApprovalCard { text, .. } = notifications.recv().await.unwrap()
            else {
                panic!("缺少微信回执")
            };
            assert!(
                text.contains(short)
                    && text.contains(if n == 2 { "已拒绝" } else { "已批准" })
            );
            assert!(scheduler.inbox.list_pending_now(None).unwrap().is_empty());
            assert!(
                client
                    .resolve_worker_request(
                        "alpha",
                        &id,
                        &serde_json::json!(n),
                        true,
                        Some("yes".into())
                    )
                    .await
                    .is_err()
            );
            assert!(commands.try_recv().is_err());
        }
    })
    .await
    .unwrap();
    server.shutdown().await;
    let _ = std::fs::remove_dir_all(root);
}
