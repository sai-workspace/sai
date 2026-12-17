//! 【微信接入】【端到端集成测试】验证原样回输 ACP、回合末条正文推送、状态同步、
//! 权限卡/提问卡微信适配、未启用会话完全隔离以及 TUI 扫码二维码弹窗渲染。

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use serde_json::json;
use tokio::sync::mpsc;
use unicode_width::UnicodeWidthStr;

use super::wechat::WechatLoginOverlay;
use super::{App, UserPrefs};
use crate::acp::{
    AcpCommand, AcpEvent, ConfigChoice, ConfigOption, ElicitationField, ElicitationFieldKind,
    ElicitationOption, ElicitationRequest, ModeInfo, PermissionOption, PermissionRequest, PlanItem,
    SessionSummary, SessionUpdate,
};
use crate::backend::BackendHandle;
use crate::clipboard::LoadedImage;
use crate::theme::{self, ThemePreset};
use crate::wechat::ipc::{ClientToBroker, InstanceActivity, OutboundKind};
use crate::wechat::login::{WechatLoginPhase, render_qrcode_lines};
use crate::wechat::{WechatBridgeHandle, WechatBridgeState, WechatEvent};

fn make_img(b64: &str) -> LoadedImage {
    LoadedImage {
        mime_type: "image/png".into(),
        byte_len: b64.len(),
        base64_data: b64.into(),
        path: None,
    }
}

fn drain_cmds(rx: &mut mpsc::UnboundedReceiver<ClientToBroker>) -> Vec<ClientToBroker> {
    let mut out = Vec::new();
    while let Ok(cmd) = rx.try_recv() {
        out.push(cmd);
    }
    out
}

#[test]
fn wechat_bridge_end_to_end_turn_final_reply_cards_and_state_sync() {
    let (acp_tx, mut acp_rx) = mpsc::unbounded_channel();
    let (broker_tx, mut broker_rx) = mpsc::unbounded_channel();

    let mut app = App::new(
        Some(BackendHandle::dummy_for_test(acp_tx)),
        "/tmp/agy-tui".into(),
        None,
        false,
        false,
    );
    app.connecting = false;
    app.transcript.session_id = Some("sess-wx".into());
    app.wechat.enabled = true;
    app.wechat.bridge = Some(WechatBridgeHandle::dummy_for_test(broker_tx));

    // 1. 普通微信纯文本原样进入 ACP Prompt（不修改任何提示词）且上报 Busy 状态
    app.handle_wechat_event(WechatEvent::Inbound {
        from_user_id: "wx-user-1".into(),
        context_token: Some("ctx-2".into()),
        text: "请检查 main.rs".into(),
        images: Vec::new(),
    });
    let pid1 = match acp_rx.try_recv().unwrap() {
        AcpCommand::Prompt {
            prompt_id,
            text,
            images,
            ..
        } => {
            assert_eq!(text, "请检查 main.rs");
            assert!(images.is_empty());
            prompt_id
        }
        other => panic!("expected Prompt, got {other:?}"),
    };
    let cmds = drain_cmds(&mut broker_rx);
    assert!(cmds.iter().any(|c| matches!(
        c,
        ClientToBroker::UpdateState {
            activity: InstanceActivity::Busy,
            ..
        }
    )));

    // 2. 回合包含思考、首段正文、工具调用与最终正文；回合结束时仅向 Broker 推送最后一条正文并恢复 Idle
    app.handle_acp_event(AcpEvent::Update {
        session_id: "sess-wx".into(),
        update: SessionUpdate::AgentThoughtChunk("思考过程".into()),
    });
    app.handle_acp_event(AcpEvent::Update {
        session_id: "sess-wx".into(),
        update: SessionUpdate::AgentMessageChunk("先读一下文件".into()),
    });
    app.handle_acp_event(AcpEvent::Update {
        session_id: "sess-wx".into(),
        update: SessionUpdate::ToolCall {
            call_id: "c1".into(),
            name: "read_file".into(),
            title: "src/main.rs".into(),
            kind: "read".into(),
            status: "completed".into(),
            raw_input: None,
            output: Some("ok".into()),
            diffs: Vec::new(),
            images: Vec::new(),
        },
    });
    app.handle_acp_event(AcpEvent::Update {
        session_id: "sess-wx".into(),
        update: SessionUpdate::AgentMessageChunk("最终结论：一切正常。".into()),
    });
    app.handle_acp_event(AcpEvent::PromptFinished {
        prompt_id: pid1,
        stop_reason: "end_turn".into(),
        usage: None,
    });
    let turn_cmds = drain_cmds(&mut broker_rx);
    let outbound_replies: Vec<&String> = turn_cmds
        .iter()
        .filter_map(|c| match c {
            ClientToBroker::SendOutbound {
                kind: OutboundKind::TurnReply,
                text,
            } => Some(text),
            _ => None,
        })
        .collect();
    assert_eq!(outbound_replies, vec![&"最终结论：一切正常。".to_string()]);
    assert!(turn_cmds.iter().any(|c| matches!(
        c,
        ClientToBroker::UpdateState {
            activity: InstanceActivity::Idle,
            ..
        }
    )));

    // 3. 经由 Broker `/end` 合并后的图文入站消息原样提交至 ACP
    app.handle_wechat_event(WechatEvent::Inbound {
        from_user_id: "wx-user-1".into(),
        context_token: Some("ctx-5".into()),
        text: "看看这个报错".into(),
        images: vec![make_img("IMG_A")],
    });
    let pid2 = match acp_rx.try_recv().unwrap() {
        AcpCommand::Prompt {
            prompt_id,
            text,
            images,
            ..
        } => {
            assert_eq!(text, "看看这个报错");
            assert_eq!(images.len(), 1);
            assert_eq!(images[0].base64_data, "IMG_A");
            prompt_id
        }
        other => panic!("expected Prompt with image, got {other:?}"),
    };
    app.handle_acp_event(AcpEvent::PromptFinished {
        prompt_id: pid2,
        stop_reason: "end_turn".into(),
        usage: None,
    });
    let _ = drain_cmds(&mut broker_rx);

    // 4. 权限卡推送、WaitingPermission 状态同步与微信端回复审批
    app.handle_acp_event(AcpEvent::PermissionRequested(PermissionRequest {
        rpc_id: json!(11),
        session_id: "sess-wx".into(),
        tool_call_id: "tc1".into(),
        title: "执行构建".into(),
        kind: "execute".into(),
        raw_input: Some(json!({ "CommandLine": "cargo build" })),
        options: vec![
            PermissionOption {
                option_id: "allow_once".into(),
                name: "允许".into(),
                kind: "allow_once".into(),
            },
            PermissionOption {
                option_id: "reject_once".into(),
                name: "拒绝".into(),
                kind: "reject_once".into(),
            },
        ],
        audit_escalation: None,
    }));
    let perm_cmds = drain_cmds(&mut broker_rx);
    assert!(perm_cmds.iter().any(|c| matches!(
        c,
        ClientToBroker::UpdateState {
            activity: InstanceActivity::WaitingPermission,
            ..
        }
    )));
    assert!(perm_cmds.iter().any(|c| matches!(
        c,
        ClientToBroker::SendOutbound {
            kind: OutboundKind::PermissionCard,
            text,
        } if text.contains("[权限确认] 执行构建")
    )));
    app.handle_wechat_event(WechatEvent::Inbound {
        from_user_id: "wx-user-1".into(),
        context_token: Some("ctx-6".into()),
        text: "1".into(),
        images: Vec::new(),
    });
    match acp_rx.try_recv().unwrap() {
        AcpCommand::AnswerPermission { rpc_id, option_id } => {
            assert_eq!(rpc_id, json!(11));
            assert_eq!(option_id.as_deref(), Some("allow_once"));
        }
        other => panic!("expected AnswerPermission, got {other:?}"),
    }
    let after_perm = drain_cmds(&mut broker_rx);
    assert!(after_perm.iter().any(|c| matches!(
        c,
        ClientToBroker::UpdateState {
            activity: InstanceActivity::Idle,
            ..
        }
    )));
    assert!(after_perm.iter().any(|c| matches!(
        c,
        ClientToBroker::SendDirect { text, .. } if text.contains("已提交权限选择")
    )));

    // 5. 提问卡推送、WaitingElicitation 状态同步与微信端回复提交
    app.handle_acp_event(AcpEvent::ElicitationRequested(ElicitationRequest {
        rpc_id: json!(12),
        session_id: "sess-wx".into(),
        elicitation_id: "el-1".into(),
        mode: "form".into(),
        message: "选择输出格式".into(),
        url: None,
        fields: vec![ElicitationField {
            key: "format".into(),
            title: "输出格式".into(),
            description: String::new(),
            required: true,
            kind: ElicitationFieldKind::SingleSelect(vec![
                ElicitationOption {
                    value: "json".into(),
                    label: "JSON".into(),
                    description: String::new(),
                },
                ElicitationOption {
                    value: "md".into(),
                    label: "Markdown".into(),
                    description: String::new(),
                },
            ]),
            other_key: None,
            other_title: String::new(),
        }],
    }));
    let q_cmds = drain_cmds(&mut broker_rx);
    assert!(q_cmds.iter().any(|c| matches!(
        c,
        ClientToBroker::UpdateState {
            activity: InstanceActivity::WaitingElicitation,
            ..
        }
    )));
    assert!(q_cmds.iter().any(|c| matches!(
        c,
        ClientToBroker::SendOutbound {
            kind: OutboundKind::ElicitationCard,
            text,
        } if text.contains("[提问] 输出格式")
    )));
    app.handle_wechat_event(WechatEvent::Inbound {
        from_user_id: "wx-user-1".into(),
        context_token: Some("ctx-7".into()),
        text: "2".into(),
        images: Vec::new(),
    });
    match acp_rx.try_recv().unwrap() {
        AcpCommand::AnswerElicitation {
            rpc_id,
            action,
            content,
        } => {
            assert_eq!(rpc_id, json!(12));
            assert_eq!(action, "accept");
            assert_eq!(content, Some(json!({ "format": "md" })));
        }
        other => panic!("expected AnswerElicitation, got {other:?}"),
    }

    // 6. 二维码弹窗渲染与 UserPrefs wechat_enabled 缺省兼容
    theme::init(ThemePreset::CatppuccinMocha, true);
    let qr_lines = render_qrcode_lines("https://ilinkai.weixin.qq.com/qr/demo").unwrap();
    app.wechat.login_overlay = Some(WechatLoginOverlay::new_for_test(
        WechatLoginPhase::Waiting,
        "https://ilinkai.weixin.qq.com/qr/demo".into(),
        qr_lines,
        "请使用手机微信扫描二维码并确认登录".into(),
    ));
    let mut term = Terminal::new(TestBackend::new(100, 40)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let buf = term.backend().buffer();
    let mut screen = String::new();
    for y in 0..40u16 {
        let mut x = 0u16;
        while x < 100 {
            let sym = buf[(x, y)].symbol();
            screen.push_str(sym);
            x += u16::try_from(sym.width()).unwrap_or(1).max(1);
        }
        screen.push('\n');
    }
    assert!(
        screen.contains("微信扫码接入"),
        "missing QR modal title:\n{screen}"
    );
    assert!(
        screen.contains('▀') || screen.contains('▄') || screen.contains('█'),
        "missing rendered QR blocks:\n{screen}"
    );

    let legacy: UserPrefs = serde_json::from_str(r#"{"theme":"nord"}"#).unwrap();
    assert!(!legacy.wechat_enabled);
}

#[test]
fn opt_out_session_does_not_connect_or_participate_in_wechat_routing() {
    let (acp_tx, mut acp_rx) = mpsc::unbounded_channel();
    let (wx_ev_tx, _wx_ev_rx) = mpsc::unbounded_channel();

    let mut app = App::new(
        Some(BackendHandle::dummy_for_test(acp_tx)),
        "/tmp/isolated".into(),
        None,
        false,
        false,
    );
    app.connecting = false;
    app.transcript.session_id = Some("sess-isolated".into());
    app.init_wechat(wx_ev_tx, false, false);

    // 1. 未启用会话绝不拉起或连接 Broker
    assert!(!app.wechat.enabled);
    assert!(app.wechat.bridge.is_none());
    assert_eq!(app.wechat.state, WechatBridgeState::Disabled);

    // 2. 即使意外收到入站事件也不回输给 ACP
    app.handle_wechat_event(WechatEvent::Inbound {
        from_user_id: "wx-user-1".into(),
        context_token: None,
        text: "不应被接收".into(),
        images: Vec::new(),
    });
    assert!(acp_rx.try_recv().is_err());
}

fn direct_texts(cmds: &[ClientToBroker]) -> Vec<&str> {
    cmds.iter()
        .filter_map(|c| match c {
            ClientToBroker::SendDirect { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

#[test]
fn wechat_text_conversation_supports_model_workspace_new_resume_and_controls() {
    let (acp_tx, mut acp_rx) = mpsc::unbounded_channel();
    let (broker_tx, mut broker_rx) = mpsc::unbounded_channel();

    let ws_a = std::env::temp_dir().join(format!("agy_wx_ws_a_{}", std::process::id()));
    let ws_b = std::env::temp_dir().join(format!("agy_wx_ws_b_{}", std::process::id()));
    let _ = std::fs::create_dir_all(&ws_a);
    let _ = std::fs::create_dir_all(&ws_b);
    let ws_a_str = std::fs::canonicalize(&ws_a)
        .unwrap_or(ws_a.clone())
        .to_string_lossy()
        .into_owned();
    let ws_b_str = std::fs::canonicalize(&ws_b)
        .unwrap_or(ws_b.clone())
        .to_string_lossy()
        .into_owned();

    let mut app = App::new(
        Some(BackendHandle::dummy_for_test(acp_tx)),
        ws_a_str.clone(),
        None,
        false,
        false,
    );
    app.connecting = false;
    app.transcript.session_id = Some("sess-init-1".into());
    app.transcript.title = Some("初始任务".into());
    app.config_options = vec![
        ConfigOption {
            id: "model".into(),
            name: "Model".into(),
            category: "model".into(),
            current_value: "gemini-4-neon".into(),
            options: vec![
                ConfigChoice {
                    value: "gemini-4-neon".into(),
                    name: "Gemini 4 Neon".into(),
                    description: String::new(),
                },
                ConfigChoice {
                    value: "claude-sonnet-4".into(),
                    name: "Claude Sonnet 4".into(),
                    description: "均衡快速".into(),
                },
            ],
        },
        ConfigOption {
            id: "thought_level".into(),
            name: "Thought".into(),
            category: "thought_level".into(),
            current_value: "medium".into(),
            options: vec![
                ConfigChoice {
                    value: "medium".into(),
                    name: "Medium".into(),
                    description: String::new(),
                },
                ConfigChoice {
                    value: "high".into(),
                    name: "High".into(),
                    description: String::new(),
                },
            ],
        },
    ];
    app.modes = vec![
        ModeInfo {
            id: "default".into(),
            name: "Default".into(),
            description: String::new(),
        },
        ModeInfo {
            id: "plan".into(),
            name: "Plan".into(),
            description: "只读规划".into(),
        },
    ];
    app.wechat.enabled = true;
    app.wechat.bridge = Some(WechatBridgeHandle::dummy_for_test(broker_tx));

    let send_wx = |app: &mut App, msg: &str| {
        app.handle_wechat_event(WechatEvent::Inbound {
            from_user_id: "wx-user-1".into(),
            context_token: Some("ctx-1".into()),
            text: msg.into(),
            images: Vec::new(),
        });
    };

    // 1. 文本交互换模型：先发 /model 获取编号菜单，再回复 2 切换模型并收到异步生效回执
    send_wx(&mut app, "/model");
    let cmds = drain_cmds(&mut broker_rx);
    assert!(cmds.iter().any(|c| matches!(
        c,
        ClientToBroker::UpdateState {
            activity: InstanceActivity::WaitingDialog,
            ..
        }
    )));
    let texts = direct_texts(&cmds);
    assert!(
        texts
            .iter()
            .any(|t| t.contains("[切换模型]") && t.contains("2. Claude Sonnet 4"))
    );

    send_wx(&mut app, "2");
    match acp_rx.try_recv().unwrap() {
        AcpCommand::SetConfigOption {
            config_id, value, ..
        } => {
            assert_eq!(config_id, "model");
            assert_eq!(value, "claude-sonnet-4");
        }
        other => panic!("expected SetConfigOption model, got {other:?}"),
    }
    let mut updated_opts = app.config_options.clone();
    updated_opts[0].current_value = "claude-sonnet-4".into();
    // 【终端启动】【交错回执】后台历史扫描完成不得清除模型切换确认
    app.handle_acp_event(AcpEvent::SessionsListed(Vec::new()));
    app.handle_acp_event(AcpEvent::ConfigUpdated(updated_opts));
    let after_model = drain_cmds(&mut broker_rx);
    assert!(
        direct_texts(&after_model)
            .iter()
            .any(|t| t.contains("已切换模型：Claude Sonnet 4"))
    );
    assert!(after_model.iter().any(|c| matches!(
        c,
        ClientToBroker::UpdateState {
            model: Some(m),
            ..
        } if m == "Claude Sonnet 4"
    )));

    // 2. 一步直切思考等级与执行模式
    send_wx(&mut app, "/effort high");
    assert!(matches!(
        acp_rx.try_recv().unwrap(),
        AcpCommand::SetConfigOption { config_id, value, .. }
            if config_id == "thought_level" && value == "high"
    ));
    let _ = drain_cmds(&mut broker_rx);

    send_wx(&mut app, "/mode plan");
    assert!(matches!(
        acp_rx.try_recv().unwrap(),
        AcpCommand::SetMode { mode_id, .. } if mode_id == "plan"
    ));
    let mode_cmds = drain_cmds(&mut broker_rx);
    assert!(
        direct_texts(&mode_cmds)
            .iter()
            .any(|t| t.contains("已切换执行模式：Plan"))
    );

    // 3. 指定工作区创建新会话（/new <ws_b>）并校验 cwd 同步给 Broker 与异步回执
    send_wx(&mut app, &format!("/new {ws_b_str}"));
    match acp_rx.try_recv().unwrap() {
        AcpCommand::NewSession { cwd } => assert_eq!(cwd, ws_b_str),
        other => panic!("expected NewSession in ws_b, got {other:?}"),
    }
    let ws_cmds = drain_cmds(&mut broker_rx);
    assert!(ws_cmds.iter().any(|c| matches!(
        c,
        ClientToBroker::UpdateState {
            cwd: Some(c),
            ..
        } if c == &ws_b_str
    )));
    app.handle_acp_event(AcpEvent::SessionReady {
        session_id: "sess-ws-b-99".into(),
        config_options: Vec::new(),
        modes: Vec::new(),
        current_mode: None,
        current_model_name: None,
        tier: None,
        is_load: false,
    });
    // 清空 SessionReady 自动发出的 ListSessions
    let _ = acp_rx.try_recv();
    let ready_cmds = drain_cmds(&mut broker_rx);
    assert!(
        direct_texts(&ready_cmds)
            .iter()
            .any(|t| t.contains("已创建新会话") && t.contains(&ws_b_str))
    );

    // 4. 文本交互切换历史会话（/resume -> SessionsListed -> 回复 all -> 回复 2 -> LoadSession -> SessionReady）
    send_wx(&mut app, "/resume");
    assert!(matches!(
        acp_rx.try_recv().unwrap(),
        AcpCommand::ListSessions { cwd: None }
    ));
    // 【终端启动】【交错回执】配置刷新也不能清除正在等待的历史菜单
    app.handle_acp_event(AcpEvent::ConfigUpdated(Vec::new()));
    app.handle_acp_event(AcpEvent::SessionsListed(vec![
        SessionSummary {
            session_id: "sess-ws-b-99".into(),
            cwd: ws_b_str.clone(),
            title: "当前B目录会话".into(),
            updated_at: chrono::Utc::now().to_rfc3339(),
            backend: String::new(),
            parent_session_id: None,
        },
        SessionSummary {
            session_id: "sess-ws-a-77".into(),
            cwd: ws_a_str.clone(),
            title: "历史A目录调试".into(),
            updated_at: (chrono::Utc::now() - chrono::Duration::hours(1)).to_rfc3339(),
            backend: String::new(),
            parent_session_id: None,
        },
    ]));
    let list_cmds = drain_cmds(&mut broker_rx);
    assert!(
        direct_texts(&list_cmds)
            .iter()
            .any(|t| t.contains("[切换会话]") && t.contains("当前B目录会话"))
    );

    send_wx(&mut app, "all");
    let all_cmds = drain_cmds(&mut broker_rx);
    assert!(
        direct_texts(&all_cmds)
            .iter()
            .any(|t| t.contains("历史A目录调试"))
    );

    send_wx(&mut app, "2");
    match acp_rx.try_recv().unwrap() {
        AcpCommand::LoadSession { session_id, cwd } => {
            assert_eq!(session_id, "sess-ws-a-77");
            assert_eq!(cwd, ws_a_str);
        }
        other => panic!("expected LoadSession sess-ws-a-77, got {other:?}"),
    }
    app.transcript.title = Some("历史A目录调试".into());
    app.handle_acp_event(AcpEvent::SessionReady {
        session_id: "sess-ws-a-77".into(),
        config_options: Vec::new(),
        modes: Vec::new(),
        current_mode: None,
        current_model_name: None,
        tier: None,
        is_load: true,
    });
    let _ = acp_rx.try_recv();
    let loaded_cmds = drain_cmds(&mut broker_rx);
    assert!(
        direct_texts(&loaded_cmds)
            .iter()
            .any(|t| t.contains("已切换会话") && t.contains(&ws_a_str))
    );

    // 5. 状态 / 任务 / 队列 / 帮助 / 中断指令
    app.transcript.update_plan(vec![PlanItem {
        content: "完善微信指令".into(),
        status: "completed".into(),
    }]);
    send_wx(&mut app, "/status");
    send_wx(&mut app, "/todo");
    send_wx(&mut app, "/queue steer");
    send_wx(&mut app, "/help");
    let info_cmds = drain_cmds(&mut broker_rx);
    let info_texts = direct_texts(&info_cmds);
    assert!(
        info_texts
            .iter()
            .any(|t| t.contains("[会话状态]") && t.contains("Claude Sonnet 4"))
    );
    assert!(
        info_texts
            .iter()
            .any(|t| t.contains("[任务清单]") && t.contains("[x] 完善微信指令"))
    );
    assert!(info_texts.iter().any(|t| t.contains("队列策略已切换为")));
    assert!(
        info_texts
            .iter()
            .any(|t| t.contains("[微信指令帮助]") && t.contains("/new"))
    );

    app.busy = true;
    send_wx(&mut app, "/stop");
    assert!(matches!(
        acp_rx.try_recv().unwrap(),
        AcpCommand::Cancel { .. }
    ));

    let _ = std::fs::remove_dir_all(&ws_a);
    let _ = std::fs::remove_dir_all(&ws_b);
}
