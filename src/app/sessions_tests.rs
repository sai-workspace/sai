//! 【并行会话】【端到端集成测试】验证单实例多并行会话管理、运行中零阻塞无缝切换、
//! 后台流式更新/权限待输入路由、草稿保留以及右侧边栏四种状态的清晰视觉区分。

use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use serde_json::json;
use tokio::sync::mpsc;
use unicode_width::UnicodeWidthStr;

use crate::acp::{
    AcpCommand, AcpEvent, PermissionOption, PermissionRequest, SessionSummary, SessionUpdate,
};
use crate::backend::BackendHandle;
use crate::theme::{self, ThemePreset};

use super::{App, SessionLiveStatus};

fn screen_text(term: &Terminal<TestBackend>) -> String {
    let buf = term.backend().buffer();
    let mut out = String::new();
    for y in 0..buf.area.height {
        let mut x = 0u16;
        while x < buf.area.width {
            let sym = buf[(x, y)].symbol();
            out.push_str(sym);
            x += u16::try_from(sym.width()).unwrap_or(1).max(1);
        }
        out.push('\n');
    }
    out
}

fn click_cell(app: &mut App, col: u16, row: u16) {
    let down = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: col,
        row,
        modifiers: crossterm::event::KeyModifiers::NONE,
    };
    let up = MouseEvent {
        kind: MouseEventKind::Up(MouseButton::Left),
        column: col,
        row,
        modifiers: crossterm::event::KeyModifiers::NONE,
    };
    app.handle_mouse(down);
    app.handle_mouse(up);
}

#[test]
fn parallel_sessions_switch_seamlessly_and_distinguish_running_waiting_active_and_inactive_states() {
    theme::init(ThemePreset::CatppuccinMocha, true);
    let (tx, mut rx) = mpsc::unbounded_channel();

    let mut app = App::new(
        Some(BackendHandle::dummy_for_test(tx)),
        "/repo/agy-tui".into(),
        None,
        true,
        false,
    );
    app.connecting = false;
    app.transcript.session_id = Some("sess-a".into());
    app.transcript.title = Some("重构路由模块".into());
    app.recent_sessions = vec![
        SessionSummary {
            session_id: "sess-a".into(),
            cwd: "/repo/agy-tui".into(),
            title: "重构路由模块".into(),
            updated_at: chrono::Utc::now().to_rfc3339(),
        },
        SessionSummary {
            session_id: "sess-cold".into(),
            cwd: "/repo/agy-tui".into(),
            title: "历史冷会话归档".into(),
            updated_at: (chrono::Utc::now() - chrono::Duration::hours(3)).to_rfc3339(),
        },
    ];

    // 1. 会话 A 发起运行中请求，再执行 `/new` 在同一实例下开启并行会话 B（A 保持后台运行）
    app.submit_text("帮我重构路由器".into());
    let pid_a = match rx.try_recv().unwrap() {
        AcpCommand::Prompt {
            prompt_id,
            session_id,
            ..
        } => {
            assert_eq!(session_id, "sess-a");
            prompt_id
        }
        other => panic!("expected Prompt for sess-a, got {other:?}"),
    };
    assert!(app.busy);

    app.submit_text("/new".into());
    assert!(matches!(rx.try_recv().unwrap(), AcpCommand::NewSession { .. }));
    assert!(app.parallel_sessions.contains_key("sess-a"));
    assert_eq!(
        app.session_live_status_for("sess-a"),
        SessionLiveStatus::Running
    );

    // 2. 会话 B 就绪，发起任务并输入未发草稿；同时会话 A 在后台接收流式正文与权限审批进入「待输入」
    app.handle_acp_event(AcpEvent::SessionReady {
        session_id: "sess-b".into(),
        config_options: Vec::new(),
        modes: Vec::new(),
        current_mode: None,
        current_model_name: None,
        tier: None,
        is_load: false,
    });
    let _ = rx.try_recv(); // 忽略 SessionReady 触发的 ListSessions
    app.transcript.title = Some("排查样式问题".into());
    app.submit_text("检查主题配色".into());
    let _pid_b = match rx.try_recv().unwrap() {
        AcpCommand::Prompt {
            prompt_id,
            session_id,
            ..
        } => {
            assert_eq!(session_id, "sess-b");
            prompt_id
        }
        other => panic!("expected Prompt for sess-b, got {other:?}"),
    };
    app.editor.insert_str("尚未发送的草稿内容");

    // 会话 A 后台流式正文不污染前台会话 B
    app.handle_acp_event(AcpEvent::Update {
        session_id: "sess-a".into(),
        update: SessionUpdate::AgentMessageChunk("正在分析路由状态机…".into()),
    });
    assert!(
        !app.transcript
            .entries
            .iter()
            .any(|e| e.text.contains("正在分析路由状态机")),
        "background update must not leak into foreground transcript"
    );

    // 会话 A 在后台触发权限审批 -> 立即切换为 WaitingInput（待输入）
    app.handle_acp_event(AcpEvent::PermissionRequested(PermissionRequest {
        rpc_id: json!(99),
        session_id: "sess-a".into(),
        tool_call_id: "tc-a".into(),
        title: "执行 cargo test".into(),
        kind: "execute".into(),
        raw_input: None,
        options: vec![PermissionOption {
            option_id: "allow".into(),
            name: "允许".into(),
            kind: "allow_once".into(),
        }],
    }));
    assert!(app.permission.is_none(), "foreground B must not hijack A's permission");
    assert_eq!(
        app.session_live_status_for("sess-a"),
        SessionLiveStatus::WaitingInput
    );
    assert_eq!(
        app.session_live_status_for("sess-b"),
        SessionLiveStatus::Running
    );
    assert_eq!(
        app.session_live_status_for("sess-cold"),
        SessionLiveStatus::Inactive
    );

    // 3. 渲染整屏校验右侧边栏清晰区分「待输入(◈)」「运行中(◐/◓/◑/◒)」「未激活(○)」
    let mut term = Terminal::new(TestBackend::new(130, 32)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let frame1 = screen_text(&term);
    assert!(frame1.contains("1待输入"), "missing waiting summary:\n{frame1}");
    assert!(frame1.contains("1运行"), "missing running summary:\n{frame1}");
    assert!(
        frame1.contains("◈") && frame1.contains("待输入"),
        "missing WaitingInput badge:\n{frame1}"
    );
    assert!(
        frame1.contains("运行中"),
        "missing Running badge:\n{frame1}"
    );
    assert!(
        frame1.contains("○") && frame1.contains("历史冷会话"),
        "missing Inactive cold session:\n{frame1}"
    );

    // 4. 在会话 B 仍在运行的情况下直接点击右侧边栏中的会话 A -> 零 RPC 瞬间无缝切换！
    let row_a = app
        .last_hits
        .sidebar
        .session_rows
        .iter()
        .find(|(_, sid)| sid == "sess-a")
        .map(|(y, _)| *y)
        .expect("sess-a should be clickable in sidebar");
    let side_col = app.last_hits.sidebar.area.x + 4;
    click_cell(&mut app, side_col, row_a);
    assert!(rx.try_recv().is_err(), "warm switch must not send LoadSession RPC");
    assert_eq!(app.transcript.session_id.as_deref(), Some("sess-a"));
    assert!(
        app.permission.is_some(),
        "switching to sess-a should restore its pending permission drawer"
    );
    assert!(
        app.transcript
            .entries
            .iter()
            .any(|e| e.text.contains("正在分析路由状态机")),
        "sess-a should retain background streamed text"
    );

    // 5. 切回会话 B -> 精确还原 B 的未发草稿；同时会话 A 在后台完成后标为「已完成」
    term.draw(|f| app.render(f)).unwrap();
    let row_b = app
        .last_hits
        .sidebar
        .session_rows
        .iter()
        .find(|(_, sid)| sid == "sess-b")
        .map(|(y, _)| *y)
        .expect("sess-b should be clickable in sidebar");
    click_cell(&mut app, side_col, row_b);
    assert_eq!(app.transcript.session_id.as_deref(), Some("sess-b"));
    assert_eq!(app.editor.text(), "尚未发送的草稿内容");

    app.handle_acp_event(AcpEvent::PromptFinished {
        prompt_id: pid_a,
        stop_reason: "end_turn".into(),
        usage: None,
    });
    assert_eq!(
        app.session_live_status_for("sess-a"),
        SessionLiveStatus::ActiveIdle { unread_done: true }
    );
    term.draw(|f| app.render(f)).unwrap();
    let frame2 = screen_text(&term);
    assert!(
        frame2.contains("◉") && frame2.contains("已完成"),
        "completed background session should show ActiveIdle unread_done badge:\n{frame2}"
    );
}

#[test]
fn thought_level_preference_persists_and_auto_applies_on_session_ready_and_model_switch() {
    use crate::acp::{ConfigChoice, ConfigOption};
    use crate::app::UserPrefs;

    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut app = App::new(
        Some(BackendHandle::dummy_for_test(tx)),
        "/tmp/agy-tui".into(),
        None,
        true,
        false,
    );
    app.preferred_thought_level = Some("xhigh".into());

    let make_opts = |model_val: &str, effort_val: &str| {
        vec![
            ConfigOption {
                id: "model".into(),
                name: "Model".into(),
                category: "model".into(),
                current_value: model_val.into(),
                options: vec![
                    ConfigChoice {
                        value: "gemini-4".into(),
                        name: "Gemini 4".into(),
                        description: String::new(),
                    },
                    ConfigChoice {
                        value: "gemini-5".into(),
                        name: "Gemini 5".into(),
                        description: String::new(),
                    },
                ],
            },
            ConfigOption {
                id: "thought_level".into(),
                name: "Thought Level".into(),
                category: "thought_level".into(),
                current_value: effort_val.into(),
                options: vec![
                    ConfigChoice {
                        value: "high".into(),
                        name: "High".into(),
                        description: String::new(),
                    },
                    ConfigChoice {
                        value: "xhigh".into(),
                        name: "XHigh".into(),
                        description: String::new(),
                    },
                ],
            },
        ]
    };

    // 1. 新会话就绪时后端返回默认 high，应自动下发持久化的 xhigh 且同一会话+模型只发一次
    app.handle_acp_event(AcpEvent::SessionReady {
        session_id: "sess-1".into(),
        config_options: make_opts("gemini-4", "high"),
        modes: Vec::new(),
        current_mode: None,
        current_model_name: None,
        tier: None,
        is_load: false,
    });
    let mut cmds = Vec::new();
    while let Ok(cmd) = rx.try_recv() {
        cmds.push(cmd);
    }
    assert!(
        cmds.iter().any(|c| matches!(
            c,
            AcpCommand::SetConfigOption { session_id, config_id, value }
                if session_id == "sess-1" && config_id == "thought_level" && value == "xhigh"
        )),
        "SessionReady must auto-apply persisted thought_level=xhigh, got: {cmds:?}"
    );

    // 2. 相同会话+模型再次收到 ConfigUpdated 不会重复循环下发
    app.handle_acp_event(AcpEvent::ConfigUpdated(make_opts("gemini-4", "high")));
    assert!(rx.try_recv().is_err(), "same session+model must not loop SetConfigOption");

    // 3. 切换到新模型后若后端重置为 high，应再次自动恢复为 xhigh
    app.handle_acp_event(AcpEvent::ConfigUpdated(make_opts("gemini-5", "high")));
    match rx.try_recv() {
        Ok(AcpCommand::SetConfigOption {
            session_id,
            config_id,
            value,
        }) => {
            assert_eq!(session_id, "sess-1");
            assert_eq!(config_id, "thought_level");
            assert_eq!(value, "xhigh");
        }
        other => panic!("switching model should re-apply thought_level=xhigh, got: {other:?}"),
    }

    // 4. 显式修改思考等级会同步更新内存偏好，且 prefs.json 反序列化兼容旧版缺省字段
    app.set_config_option("thought_level", "high");
    assert_eq!(app.preferred_thought_level.as_deref(), Some("high"));
    let legacy: UserPrefs = serde_json::from_str(r#"{"theme":"nord"}"#).unwrap();
    assert_eq!(legacy.thought_level, None);
    let saved: UserPrefs =
        serde_json::from_str(r#"{"theme":"nord","thought_level":"xhigh"}"#).unwrap();
    assert_eq!(saved.thought_level.as_deref(), Some("xhigh"));
}

#[test]
fn thought_level_preference_clamps_to_nearest_available_option_across_models() {
    use crate::acp::{ConfigChoice, ConfigOption};

    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut app = App::new(
        Some(BackendHandle::dummy_for_test(tx)),
        "/tmp/sai".into(),
        None,
        true,
        false,
    );
    app.preferred_thought_level = Some("xhigh".into());

    let make_opts = |model_val: &str, effort_val: &str, levels: &[(&str, &str)]| {
        vec![
            ConfigOption {
                id: "model".into(),
                name: "Model".into(),
                category: "model".into(),
                current_value: model_val.into(),
                options: vec![ConfigChoice {
                    value: model_val.into(),
                    name: model_val.into(),
                    description: String::new(),
                }],
            },
            ConfigOption {
                id: "thought_level".into(),
                name: "Thinking".into(),
                category: "thought_level".into(),
                current_value: effort_val.into(),
                options: levels
                    .iter()
                    .map(|(v, n)| ConfigChoice {
                        value: (*v).into(),
                        name: (*n).into(),
                        description: String::new(),
                    })
                    .collect(),
            },
        ]
    };

    // 1. 持久化偏好为 xhigh，目标模型仅支持 off/low/high/max（如 deepseek-v4.1-flash）时，不应静默跳过而应就近收敛到 high
    app.handle_acp_event(AcpEvent::SessionReady {
        session_id: "sess-ds".into(),
        config_options: make_opts(
            "local/workbuddy/deepseek-v4.1-flash",
            "off",
            &[
                ("off", "Off"),
                ("low", "Low"),
                ("high", "High"),
                ("max", "Max"),
            ],
        ),
        modes: Vec::new(),
        current_mode: None,
        current_model_name: None,
        tier: None,
        is_load: false,
    });
    let mut cmds = Vec::new();
    while let Ok(cmd) = rx.try_recv() {
        cmds.push(cmd);
    }
    assert!(
        cmds.iter().any(|c| matches!(
            c,
            AcpCommand::SetConfigOption { session_id, config_id, value }
                if session_id == "sess-ds" && config_id == "thought_level" && value == "high"
        )),
        "xhigh preference must clamp to nearest non-off level (high), got: {cmds:?}"
    );

    // 2. 偏好为 minimal 且模型仅有 off/high 时，应优先收敛至非 Off 的 high 而非静默关闭
    app.preferred_thought_level = Some("minimal".into());
    app.handle_acp_event(AcpEvent::ConfigUpdated(make_opts(
        "local/workbuddy/custom",
        "off",
        &[("off", "Off"), ("high", "High")],
    )));
    match rx.try_recv() {
        Ok(AcpCommand::SetConfigOption {
            config_id, value, ..
        }) => {
            assert_eq!(config_id, "thought_level");
            assert_eq!(value, "high");
        }
        other => panic!("minimal preference must prefer non-off high, got: {other:?}"),
    }
}
