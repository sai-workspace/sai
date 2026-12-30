//! 【权限路由】【隔离验证】验证审批请求与选项核对、卡片消费时机及跨端解决广播。

use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use sai_bots::hub::SessionHub;
use sai_bots::hub::bridge::{HostBridgeCommand, stable_request_id};
use sai_bots::protocol::stream::ClientSessionCommand;
use sai_core::acp::{AcpEvent, ElicitationRequest, PermissionOption, PermissionRequest};
use serde_json::json;
use tokio::sync::mpsc;

fn temp_dir() -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("sai_bots_perm_{stamp}"));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn permission(session_id: &str) -> PermissionRequest {
    PermissionRequest {
        rpc_id: json!("rpc-1"),
        session_id: session_id.to_owned(),
        tool_call_id: "call-1".to_owned(),
        title: "Bash".to_owned(),
        kind: "bash".to_owned(),
        raw_input: None,
        options: vec![
            PermissionOption {
                option_id: "allow_once".to_owned(),
                name: "本次允许".to_owned(),
                kind: "allow_once".to_owned(),
            },
            PermissionOption {
                option_id: "reject_once".to_owned(),
                name: "拒绝".to_owned(),
                kind: "reject_once".to_owned(),
            },
        ],
        audit_escalation: None,
    }
}

/// 【权限路由】【审批核对】验证错误请求或选项不消费卡片，且发送失败保留卡片。
#[tokio::test]
async fn permission_dispatch_validates_before_consume() {
    let cwd = temp_dir();
    let cwd_str = cwd.to_string_lossy().into_owned();
    let hub = SessionHub::new(cwd.clone(), Vec::new(), "builtin".to_owned());
    let (tx, mut rx) = mpsc::unbounded_channel();
    hub.register_host_sink("host-1".to_owned(), tx);
    hub.upsert_host_session(
        "host-1", "winc", "sess-1", "builtin", &cwd_str, "会话", false, None, None,
    );
    let req = permission("sess-1");
    let request_id = stable_request_id(&req.rpc_id, &req.tool_call_id);
    hub.ingest_host_event(
        "host-1",
        "winc",
        "sess-1",
        "builtin",
        &cwd_str,
        &AcpEvent::PermissionRequested(req),
    );

    let wrong_request = hub.dispatch_command(
        "sess-1",
        ClientSessionCommand::AnswerPermission {
            request_id: "rpc_missing".to_owned(),
            option_id: Some("allow_once".to_owned()),
        },
    );
    assert!(wrong_request.is_err());
    let invalid_option = hub.dispatch_command(
        "sess-1",
        ClientSessionCommand::AnswerPermission {
            request_id: request_id.clone(),
            option_id: Some("allow_always".to_owned()),
        },
    );
    assert!(invalid_option.is_err());
    let snapshot = hub.session_snapshot("sess-1").unwrap();
    assert_eq!(snapshot.pending_permissions.len(), 1);
    assert_eq!(snapshot.pending_permissions[0].request_id, request_id);

    let ok = hub.dispatch_command(
        "sess-1",
        ClientSessionCommand::AnswerPermission {
            request_id: request_id.clone(),
            option_id: Some("allow_once".to_owned()),
        },
    );
    assert!(ok.is_ok());
    assert!(
        hub.session_snapshot("sess-1")
            .unwrap()
            .pending_permissions
            .is_empty()
    );
    match rx.recv().await.unwrap() {
        HostBridgeCommand::AnswerPermission {
            rpc_id, option_id, ..
        } => {
            assert_eq!(rpc_id, json!("rpc-1"));
            assert_eq!(option_id.as_deref(), Some("allow_once"));
        }
        _ => panic!("应收到审批下发指令"),
    }

    // 宿主通道已断开时投递失败，不能提前消费待审批卡片
    let (dead_tx, dead_rx) = mpsc::unbounded_channel();
    drop(dead_rx);
    hub.register_host_sink("host-dead".to_owned(), dead_tx);
    hub.upsert_host_session(
        "host-dead",
        "winc",
        "sess-dead",
        "builtin",
        &cwd_str,
        "离线会话",
        false,
        None,
        None,
    );
    let dead_req = permission("sess-dead");
    let dead_id = stable_request_id(&dead_req.rpc_id, &dead_req.tool_call_id);
    hub.ingest_host_event(
        "host-dead",
        "winc",
        "sess-dead",
        "builtin",
        &cwd_str,
        &AcpEvent::PermissionRequested(dead_req),
    );
    let failed = hub.dispatch_command(
        "sess-dead",
        ClientSessionCommand::AnswerPermission {
            request_id: dead_id,
            option_id: Some("allow_once".to_owned()),
        },
    );
    assert!(failed.is_err());
    assert_eq!(
        hub.session_snapshot("sess-dead")
            .unwrap()
            .pending_permissions
            .len(),
        1
    );
    let _ = std::fs::remove_dir_all(cwd);
}

/// 【权限路由】【跨端解决】验证普通会话按稳定请求编号移除权限与提问卡片。
#[tokio::test]
async fn desktop_resolution_matches_stable_request_id() {
    let cwd = temp_dir();
    let cwd_str = cwd.to_string_lossy().into_owned();
    let hub = SessionHub::new(cwd.clone(), Vec::new(), "builtin".to_owned());
    hub.upsert_host_session(
        "host-2", "winc", "sess-2", "builtin", &cwd_str, "会话", false, None, None,
    );
    let permission = permission("sess-2");
    let permission_id = stable_request_id(&permission.rpc_id, &permission.tool_call_id);
    let elicitation = ElicitationRequest {
        rpc_id: json!("bot_review_1"),
        session_id: "sess-2".to_owned(),
        elicitation_id: "bot_review_1".to_owned(),
        mode: "form".to_owned(),
        message: "确认".to_owned(),
        url: None,
        fields: Vec::new(),
    };
    let elicitation_id = stable_request_id(&elicitation.rpc_id, &elicitation.elicitation_id);
    hub.ingest_host_event(
        "host-2",
        "winc",
        "sess-2",
        "builtin",
        &cwd_str,
        &AcpEvent::PermissionRequested(permission),
    );
    hub.ingest_host_event(
        "host-2",
        "winc",
        "sess-2",
        "builtin",
        &cwd_str,
        &AcpEvent::ElicitationRequested(elicitation),
    );
    assert_eq!(elicitation_id, "rpc_bot_review_1");
    let mut events = hub.subscribe_session("sess-2").unwrap().1;
    hub.mark_desktop_decision_resolved("sess-2", &permission_id, false);
    hub.mark_desktop_decision_resolved("sess-2", &elicitation_id, true);
    let snapshot = hub.session_snapshot("sess-2").unwrap();
    assert!(snapshot.pending_permissions.is_empty());
    assert!(snapshot.pending_elicitations.is_empty());
    let mut resolved = 0;
    while let Ok(event) = events.try_recv() {
        if matches!(
            event,
            sai_bots::protocol::stream::ServerSessionEvent::PermissionResolved { .. }
                | sai_bots::protocol::stream::ServerSessionEvent::ElicitationResolved { .. }
        ) {
            resolved += 1;
        }
    }
    assert_eq!(resolved, 2);
    let _ = std::fs::remove_dir_all(cwd);
}

/// 【会话列表】【在线登记】验证列会话仅返回已登记会话，不读取磁盘历史。
#[tokio::test]
async fn list_sessions_returns_registered_overviews_only() {
    let cwd = temp_dir();
    let cwd_str = cwd.to_string_lossy().into_owned();
    let hub = SessionHub::new(cwd.clone(), Vec::new(), "builtin".to_owned());
    assert!(hub.list_sessions().is_empty());
    hub.upsert_host_session(
        "host-list",
        "winc",
        "sess-list",
        "builtin",
        &cwd_str,
        "已登记会话",
        false,
        None,
        None,
    );
    let sessions = hub.list_sessions();
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].session_id, "sess-list");
    assert!(sessions[0].live);
    let _ = std::fs::remove_dir_all(cwd);
}

/// 【配置校验】【模式授权】验证普通会话仅放行已声明的配置选项与模式。
#[tokio::test]
async fn ordinary_session_config_and_mode_must_be_declared() {
    use sai_core::acp::{ConfigChoice, ConfigOption, ModeInfo};

    let cwd = temp_dir();
    let cwd_str = cwd.to_string_lossy().into_owned();
    let hub = SessionHub::new(cwd.clone(), Vec::new(), "builtin".to_owned());
    let (tx, mut rx) = mpsc::unbounded_channel();
    hub.register_host_sink("host-cfg".to_owned(), tx);
    hub.upsert_host_session(
        "host-cfg",
        "winc",
        "sess-cfg",
        "builtin",
        &cwd_str,
        "配置会话",
        false,
        None,
        None,
    );
    // 内核尚未声明配置前全部拒绝
    assert!(
        hub.dispatch_command(
            "sess-cfg",
            ClientSessionCommand::SetConfigOption {
                config_id: "model".to_owned(),
                value: "m1".to_owned(),
            },
        )
        .is_err()
    );
    let ready = AcpEvent::SessionReady {
        session_id: "sess-cfg".to_owned(),
        config_options: vec![
            ConfigOption {
                id: "model".to_owned(),
                name: "Model".to_owned(),
                category: "model".to_owned(),
                current_value: "m1".to_owned(),
                options: vec![
                    ConfigChoice {
                        value: "m1".to_owned(),
                        name: "M1".to_owned(),
                        description: String::new(),
                    },
                    ConfigChoice {
                        value: "m2".to_owned(),
                        name: "M2".to_owned(),
                        description: String::new(),
                    },
                ],
            },
            ConfigOption {
                id: "mode".to_owned(),
                name: "Mode".to_owned(),
                category: "mode".to_owned(),
                current_value: "default".to_owned(),
                options: vec![ConfigChoice {
                    value: "default".to_owned(),
                    name: "Default".to_owned(),
                    description: String::new(),
                }],
            },
            ConfigOption {
                id: "__bind_bot__".to_owned(),
                name: "Internal".to_owned(),
                category: "internal".to_owned(),
                current_value: "bot1".to_owned(),
                options: vec![ConfigChoice {
                    value: "bot1".to_owned(),
                    name: "Bot1".to_owned(),
                    description: String::new(),
                }],
            },
        ],
        modes: vec![ModeInfo {
            id: "default".to_owned(),
            name: "Default".to_owned(),
            description: String::new(),
        }],
        current_mode: Some("default".to_owned()),
        current_model_name: Some("M1".to_owned()),
        tier: None,
        is_load: false,
    };
    hub.ingest_host_event("host-cfg", "winc", "sess-cfg", "builtin", &cwd_str, &ready);
    for (config_id, value) in [
        ("__bind_bot__", "bot1"),
        ("__reload_title__", "1"),
        ("model", "unknown"),
        ("temperature", "0.5"),
    ] {
        assert!(
            hub.dispatch_command(
                "sess-cfg",
                ClientSessionCommand::SetConfigOption {
                    config_id: config_id.to_owned(),
                    value: value.to_owned(),
                },
            )
            .is_err()
        );
    }
    assert!(rx.try_recv().is_err());
    hub.dispatch_command(
        "sess-cfg",
        ClientSessionCommand::SetConfigOption {
            config_id: "model".to_owned(),
            value: "m2".to_owned(),
        },
    )
    .unwrap();
    match rx.try_recv().unwrap() {
        HostBridgeCommand::SetConfigOption {
            config_id, value, ..
        } => {
            assert_eq!(config_id, "model");
            assert_eq!(value, "m2");
        }
        _ => panic!("应收到配置下发指令"),
    }
    assert!(
        hub.dispatch_command(
            "sess-cfg",
            ClientSessionCommand::SetMode {
                mode_id: "yolo".to_owned(),
            },
        )
        .is_err()
    );
    assert!(
        hub.dispatch_command(
            "sess-cfg",
            ClientSessionCommand::SetMode {
                mode_id: "plan".to_owned(),
            },
        )
        .is_err()
    );
    assert!(rx.try_recv().is_err());
    hub.dispatch_command(
        "sess-cfg",
        ClientSessionCommand::SetMode {
            mode_id: "default".to_owned(),
        },
    )
    .unwrap();
    match rx.try_recv().unwrap() {
        HostBridgeCommand::SetMode { mode_id, .. } => assert_eq!(mode_id, "default"),
        _ => panic!("应收到模式下发指令"),
    }
    let _ = std::fs::remove_dir_all(cwd);
}
