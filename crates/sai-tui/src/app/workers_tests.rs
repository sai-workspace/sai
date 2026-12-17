//! 【Worker 编排】【端到端测试】验证 ACP 别名解析、本地控制通道鉴权、模型配置时序、
//! 权限策略（ask/auto/deny）、Turn 结束自动回传创建者、`--wait` 同步等待以及侧边栏独立分区渲染与热切换。

use std::collections::{HashSet, VecDeque};
use std::time::Instant;

use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use serde_json::json;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, oneshot};

use crate::acp::{
    AcpCommand, AcpEvent, ConfigChoice, ConfigOption, PermissionOption, PermissionRequest,
    SessionUpdate,
};
use crate::backend::BackendHandle;
use crate::background::BackgroundTracker;
use crate::input::InputEditor;
use crate::theme::{self, ThemePreset};
use crate::transcript::Transcript;
use crate::worker::server::WorkerControlServer;
use crate::worker::{
    WorkerControlCall, WorkerPermissionPolicy, WorkerRpcEnvelope, WorkerRpcRequest,
    WorkerRpcResponse, resolve_acp_spec, worker_slot_key,
};

use super::session_slot::{SessionLiveStatus, SessionSlot, WorkerMeta};
use super::{App, QueuedMessage};

/// 在测试中向 `App` 注入一个绑定模拟 `AcpClient` 的 Worker 槽位。
#[allow(clippy::too_many_arguments)]
fn insert_test_worker(
    app: &mut App,
    name: &str,
    acp_label: &str,
    requested_model: Option<&str>,
    parent_session_id: &str,
    permission_policy: WorkerPermissionPolicy,
    oneshot: bool,
    initial_prompt: Option<&str>,
) -> (String, String, u64, mpsc::UnboundedReceiver<AcpCommand>) {
    let (worker_id, _) = app.workers.alloc_worker_id();
    let slot_key = worker_slot_key(&worker_id);
    let (tx, rx) = mpsc::unbounded_channel::<AcpCommand>();
    let backend_id = app
        .workers
        .register_test_backend(BackendHandle::dummy_for_test(tx), slot_key.clone());

    let mut queued = VecDeque::new();
    if let Some(p) = initial_prompt {
        queued.push_back(QueuedMessage {
            text: p.to_string(),
            images: Vec::new(),
            already_displayed: false,
            from_user: false,
        });
    }
    let meta = WorkerMeta {
        worker_id: worker_id.clone(),
        slot_key: slot_key.clone(),
        name: name.to_string(),
        parent_session_id: parent_session_id.to_string(),
        acp_label: acp_label.to_string(),
        acp_cmd: format!("{acp_label}-acp"),
        role: None,
        group: None,
        scope: None,
        requested_model: requested_model.map(ToOwned::to_owned),
        requested_effort: None,
        requested_mode: None,
        permission_policy,
        timeout_secs: None,
        oneshot,
        depth: 1,
        pending_config_acks: 0,
        closed: false,
        turns_completed: 0,
        consumed_turn: 0,
        turn_started_at: initial_prompt.map(|_| Instant::now()),
        last_duration_ms: None,
        tool_calls_count: 0,
        exit_reason: None,
        last_artifact_path: None,
        changed_files: Vec::new(),
        diff_stat: None,
        waiting_approval_since: None,
        approval_alerted: false,
        current_action: None,
        last_reply: None,
        last_error: None,
        recent_human_messages: Vec::new(),
    };
    let mut transcript = Transcript::new();
    transcript.title = Some(name.to_string());
    let slot = SessionSlot {
        session_id: String::new(),
        backend_id,
        worker: Some(meta),
        worktree: None,
        active_bot: None,
        cwd: "/tmp/worker-proj".into(),
        transcript,
        editor: InputEditor::new(),
        pending_images: Vec::new(),
        image_seq: 0,
        config_options: Vec::new(),
        modes: Vec::new(),
        current_mode: "default".into(),
        fallback_model_name: requested_model.unwrap_or("连接中…").into(),
        background: BackgroundTracker::default(),
        subagents: app.subagents.fresh_with_same_root(),
        todo_call_ids: HashSet::new(),
        todo_bar_expanded: true,
        busy: false,
        queued_messages: queued,
        in_flight_prompts: Vec::new(),
        async_turn_last_event: None,
        async_turn_saw_usage: false,
        connecting: true,
        pending_resume: None,
        scroll: 0,
        auto_follow: true,
        permission: None,
        elicitation: None,
        current_goal: None,
        has_unread_done: false,
        last_activity_at: Instant::now(),
        updated_at: chrono::Utc::now().to_rfc3339(),
    };
    app.parallel_sessions.insert(slot_key.clone(), slot);
    (worker_id, slot_key, backend_id, rx)
}

/// 【终端启动】【子代理侧栏】已就绪的内置子代理没有 ACP 标记，外部子代理保留协议名。
#[test]
fn startup_worker_badge_matches_backend() {
    for (label, badge) in [("builtin", "Built-in"), ("codex", "ACP codex")] {
        let mut app = App::new(None, ".".into(), None, true, false);
        app.tool_labels = crate::i18n::UiLang::Semantic;
        let (_, key, _, _rx) = insert_test_worker(
            &mut app,
            "coder",
            label,
            Some("test"),
            "parent",
            WorkerPermissionPolicy::Ask,
            false,
            None,
        );
        let slot = app.parallel_sessions.get_mut(&key).unwrap();
        slot.connecting = false;
        slot.session_id = "worker-session".into();
        app.switch_or_load_session(key);
        let text = super::startup_tests::screen(&mut app);
        assert!(text.contains(badge) && text.contains("Parent"), "{text}");
        assert_eq!(text.contains("ACP"), label == "codex", "{text}");
    }
}

/// 【子代理】【终端并行上限】无参数，验证启动中占用名额、拒绝时队列不变，空闲后允许投递，无返回值。
#[test]
fn parallel_limit_refuses_before_enqueue() {
    let root = std::env::temp_dir().join(format!("sai-parallel-{:x}", rand::random::<u64>()));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("agent.json"), r#"{"subagent":{"maxParallel":1}}"#).unwrap();
    let mut app = App::new(None, "/tmp".into(), None, false, false);
    app.primary_host.builtin_launch.models_path = Some(root.join("models.json"));
    let (id, key, _, _rx) = insert_test_worker(
        &mut app,
        "worker",
        "builtin",
        None,
        "parent",
        WorkerPermissionPolicy::Ask,
        false,
        None,
    );
    let send = |app: &mut App| {
        let (reply, mut rx) = oneshot::channel();
        let request = WorkerRpcRequest::Send {
            target: id.clone(),
            prompt: "任务".into(),
            timeout_secs: None,
            wait: false,
        };
        app.handle_worker_control_call(WorkerControlCall { request, reply });
        rx.try_recv().unwrap()
    };
    assert!(
        matches!(send(&mut app), WorkerRpcResponse::Err {message} if message.contains("maxParallel=1"))
    );
    let slot = app.parallel_sessions.get_mut(&key).unwrap();
    assert!(slot.queued_messages.is_empty());
    slot.connecting = false;
    slot.session_id = "worker-session".into();
    assert!(matches!(send(&mut app), WorkerRpcResponse::Ok { .. }));
    assert_eq!(app.running_workers(), 1);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn resolve_acp_spec_handles_aliases_and_custom_commands() {
    let agy = resolve_acp_spec(Some("agy"), "codex-acp");
    assert_eq!(agy.program, "agy");
    assert_eq!(agy.args, vec!["acp"]);
    assert_eq!(agy.label, "agy");

    let codex = resolve_acp_spec(Some("codex"), "agy acp");
    assert_eq!(codex.program, "codex-acp");
    assert!(codex.args.is_empty());
    assert_eq!(codex.label, "codex");

    let claude = resolve_acp_spec(Some("claude"), "agy acp");
    assert!(claude.program == "claude-agent-acp" || claude.program == "claude-code-acp");
    assert_eq!(claude.label, "claude");

    let custom = resolve_acp_spec(Some("my-agent --mode \"fast run\" --acp"), "agy acp");
    assert_eq!(custom.program, "my-agent");
    assert_eq!(custom.args, vec!["--mode", "fast run", "--acp"]);
    assert_eq!(custom.label, "my-agent");

    let inherited = resolve_acp_spec(None, "codex-acp --profile dev");
    assert_eq!(inherited.program, "codex-acp");
    assert_eq!(inherited.args, vec!["--profile", "dev"]);
    assert_eq!(inherited.label, "codex");
}

#[tokio::test]
async fn worker_control_server_authenticates_and_roundtrips() {
    let (call_tx, mut call_rx) = mpsc::unbounded_channel::<WorkerControlCall>();
    let mut srv = WorkerControlServer::start(call_tx).await.unwrap();

    // 1. 错误令牌必须被拒绝
    let mut bad = TcpStream::connect(&srv.addr).await.unwrap();
    let bad_env = WorkerRpcEnvelope {
        token: "wrong-token".into(),
        request: WorkerRpcRequest::List,
    };
    let mut bytes = serde_json::to_vec(&bad_env).unwrap();
    bytes.push(b'\n');
    bad.write_all(&bytes).await.unwrap();
    let mut bad_line = String::new();
    BufReader::new(bad).read_line(&mut bad_line).await.unwrap();
    let bad_resp: WorkerRpcResponse = serde_json::from_str(bad_line.trim()).unwrap();
    assert!(matches!(bad_resp, WorkerRpcResponse::Err { .. }));

    // 2. 正确令牌应转发给主循环并返回结构化结果
    let addr = srv.addr.clone();
    let token = srv.token.clone();
    let client_task = tokio::spawn(async move {
        let mut s = TcpStream::connect(&addr).await.unwrap();
        let env = WorkerRpcEnvelope {
            token,
            request: WorkerRpcRequest::List,
        };
        let mut b = serde_json::to_vec(&env).unwrap();
        b.push(b'\n');
        s.write_all(&b).await.unwrap();
        let mut line = String::new();
        BufReader::new(s).read_line(&mut line).await.unwrap();
        serde_json::from_str::<WorkerRpcResponse>(line.trim()).unwrap()
    });

    let call = call_rx.recv().await.unwrap();
    assert!(matches!(call.request, WorkerRpcRequest::List));
    let _ = call.reply.send(WorkerRpcResponse::Ok {
        message: "ok-list".into(),
        worker: None,
        workers: Vec::new(),
        reply: None,
        capabilities: None,
    });

    let ok_resp = client_task.await.unwrap();
    assert!(matches!(ok_resp, WorkerRpcResponse::Ok { message, .. } if message == "ok-list"));
    srv.shutdown();
}

#[test]
fn worker_model_config_turn_reply_and_sidebar_separation() {
    theme::init(ThemePreset::CatppuccinMocha, true);
    let (primary_tx, mut primary_rx) = mpsc::unbounded_channel::<AcpCommand>();
    let mut app = App::new(
        Some(BackendHandle::dummy_for_test(primary_tx)),
        "/tmp/main-repo".into(),
        None,
        true,
        false,
    );
    app.handle_acp_event(AcpEvent::SessionReady {
        session_id: "sess-parent".into(),
        config_options: Vec::new(),
        modes: Vec::new(),
        current_mode: Some("default".into()),
        current_model_name: Some("Gemini 3 Pro".into()),
        tier: None,
        is_load: false,
    });
    app.transcript.title = Some("主协调会话".into());
    while primary_rx.try_recv().is_ok() {}

    // 1. 创建使用 codex + gpt-5.4 模型的 Worker（带初始任务）
    let (_wid, slot_key, backend_id, mut worker_rx) = insert_test_worker(
        &mut app,
        "coder",
        "codex",
        Some("gpt-5.4"),
        "sess-parent",
        WorkerPermissionPolicy::Auto,
        false,
        Some("实现排序函数并给出结论"),
    );

    // 2. 握手 -> NewSession -> SessionReady（返回多模型列表）-> 应先切换模型再发 Prompt
    app.handle_worker_acp_event(
        backend_id,
        AcpEvent::Initialized {
            agent_name: "codex-acp".into(),
            agent_version: "1.0".into(),
        },
    );
    assert!(matches!(
        worker_rx.try_recv().unwrap(),
        AcpCommand::NewSession { cwd } if cwd == "/tmp/worker-proj"
    ));

    let model_opt = ConfigOption {
        id: "model".into(),
        name: "Model".into(),
        category: "model".into(),
        current_value: "gpt-4.1".into(),
        options: vec![
            ConfigChoice {
                value: "gpt-4.1".into(),
                name: "GPT-4.1".into(),
                description: String::new(),
            },
            ConfigChoice {
                value: "gpt-5.4".into(),
                name: "GPT-5.4".into(),
                description: String::new(),
            },
        ],
    };
    app.handle_worker_acp_event(
        backend_id,
        AcpEvent::SessionReady {
            session_id: "codex-sess-99".into(),
            config_options: vec![model_opt.clone()],
            modes: Vec::new(),
            current_mode: None,
            current_model_name: Some("GPT-4.1".into()),
            tier: None,
            is_load: false,
        },
    );
    // 应先下发模型切换命令，此时尚未发出首条 Prompt
    match worker_rx.try_recv().unwrap() {
        AcpCommand::SetConfigOption {
            session_id,
            config_id,
            value,
        } => {
            assert_eq!(session_id, "codex-sess-99");
            assert_eq!(config_id, "model");
            assert_eq!(value, "gpt-5.4");
        }
        other => panic!("expected SetConfigOption, got {other:?}"),
    }
    assert!(
        worker_rx.try_recv().is_err(),
        "等待模型配置确认前不应提前发送 Prompt"
    );

    // 3. 收到 ConfigUpdated 后自动派发首条 Prompt
    let mut updated_opt = model_opt;
    updated_opt.current_value = "gpt-5.4".into();
    app.handle_worker_acp_event(backend_id, AcpEvent::ConfigUpdated(vec![updated_opt]));
    let worker_prompt_id = match worker_rx.try_recv().unwrap() {
        AcpCommand::Prompt {
            prompt_id,
            session_id,
            text,
            ..
        } => {
            assert_eq!(session_id, "codex-sess-99");
            assert_eq!(text, "实现排序函数并给出结论");
            prompt_id
        }
        other => panic!("expected Worker Prompt, got {other:?}"),
    };

    // 4. Worker 策略为 Auto：收到权限请求应自动选择允许项
    app.handle_worker_acp_event(
        backend_id,
        AcpEvent::PermissionRequested(PermissionRequest {
            rpc_id: json!(88),
            session_id: "codex-sess-99".into(),
            tool_call_id: "call-1".into(),
            title: "Run cargo test".into(),
            kind: "execute".into(),
            raw_input: None,
            options: vec![
                PermissionOption {
                    option_id: "allow_once".into(),
                    name: "Allow once".into(),
                    kind: "allow_once".into(),
                },
                PermissionOption {
                    option_id: "reject_once".into(),
                    name: "Deny".into(),
                    kind: "reject_once".into(),
                },
            ],
            audit_escalation: None,
        }),
    );
    match worker_rx.try_recv().unwrap() {
        AcpCommand::AnswerPermission { rpc_id, option_id } => {
            assert_eq!(rpc_id, json!(88));
            assert_eq!(option_id.as_deref(), Some("allow_once"));
        }
        other => panic!("expected auto AnswerPermission, got {other:?}"),
    }

    // 5. Worker 输出多段正文后结束 Turn -> 仅将最后一条正文回传给创建者 sess-parent
    app.handle_worker_acp_event(
        backend_id,
        AcpEvent::Update {
            session_id: "codex-sess-99".into(),
            update: SessionUpdate::AgentMessageChunk("中间过程说明".into()),
        },
    );
    app.handle_worker_acp_event(
        backend_id,
        AcpEvent::Update {
            session_id: "codex-sess-99".into(),
            update: SessionUpdate::ToolCall {
                call_id: "t1".into(),
                name: "run_command".into(),
                title: "cargo test".into(),
                kind: "execute".into(),
                status: "completed".into(),
                raw_input: None,
                output: Some("ok".into()),
                diffs: Vec::new(),
                images: Vec::new(),
            },
        },
    );
    app.handle_worker_acp_event(
        backend_id,
        AcpEvent::Update {
            session_id: "codex-sess-99".into(),
            update: SessionUpdate::AgentMessageChunk(
                "最终结论：排序函数已完成且单测全部通过。".into(),
            ),
        },
    );
    app.handle_worker_acp_event(
        backend_id,
        AcpEvent::PromptFinished {
            prompt_id: worker_prompt_id,
            stop_reason: "end_turn".into(),
            usage: None,
        },
    );

    // 验证创建者 sess-parent 收到自动回传的最后一条正文
    match primary_rx.try_recv().unwrap() {
        AcpCommand::Prompt {
            session_id, text, ..
        } => {
            assert_eq!(session_id, "sess-parent");
            assert!(text.contains("[Worker 回复]"));
            assert!(text.contains("name=coder"));
            assert!(text.contains("acp=codex"));
            assert!(text.contains("model=GPT-5.4"));
            assert!(text.contains("最终结论：排序函数已完成且单测全部通过。"));
            assert!(!text.contains("中间过程说明"));
        }
        other => panic!("expected parent reply Prompt, got {other:?}"),
    }

    // 6. 验证侧边栏将 Worker 单独列出且不混入「最近会话」，并支持点击无缝热切换
    let sidebar_workers = app.build_sidebar_workers();
    let sidebar_sessions = app.build_sidebar_sessions();
    assert_eq!(sidebar_workers.len(), 1);
    assert_eq!(sidebar_workers[0].name, "coder");
    assert_eq!(sidebar_workers[0].acp_label, "codex");
    assert_eq!(sidebar_workers[0].model_label, "GPT-5.4");
    assert!(sidebar_sessions.iter().all(|s| s.session_id != slot_key));

    let mut term = Terminal::new(TestBackend::new(120, 36)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let buf = term.backend().buffer();
    let mut rendered = String::new();
    for y in 0..36u16 {
        for x in 0..120u16 {
            rendered.push_str(buf[(x, y)].symbol());
        }
        rendered.push('\n');
    }
    assert!(
        rendered
            .lines()
            .any(|l| l.contains("Workers") && l.trim_end().ends_with('1')),
        "expected Workers header with count 1:\n{rendered}"
    );
    assert!(rendered.contains("coder"));
    assert!(rendered.contains("codex · GPT-5.4"));

    // 点击侧栏 Worker 行切入前台查看
    let worker_row_y = app
        .last_hits
        .sidebar
        .session_rows
        .iter()
        .find(|(_, id)| id == &slot_key)
        .map(|(y, _)| *y)
        .expect("worker row hit must exist");
    let click_x = app.last_hits.sidebar.area.x + 4;
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: click_x,
        row: worker_row_y,
        modifiers: crossterm::event::KeyModifiers::NONE,
    });
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Up(MouseButton::Left),
        column: click_x,
        row: worker_row_y,
        modifiers: crossterm::event::KeyModifiers::NONE,
    });
    assert_eq!(app.active_backend_id, backend_id);
    assert_eq!(
        app.active_worker.as_ref().map(|w| w.name.as_str()),
        Some("coder")
    );
    assert!(
        app.transcript
            .entries
            .iter()
            .any(|e| e.text.contains("最终结论：排序函数已完成且单测全部通过。"))
    );
}

#[test]
fn worker_wait_and_oneshot_do_not_duplicate_parent_reply() {
    let (primary_tx, mut primary_rx) = mpsc::unbounded_channel::<AcpCommand>();
    let mut app = App::new(
        Some(BackendHandle::dummy_for_test(primary_tx)),
        "/tmp/main-repo".into(),
        None,
        true,
        false,
    );
    app.handle_acp_event(AcpEvent::SessionReady {
        session_id: "sess-parent".into(),
        config_options: Vec::new(),
        modes: Vec::new(),
        current_mode: None,
        current_model_name: None,
        tier: None,
        is_load: false,
    });
    while primary_rx.try_recv().is_ok() {}

    let (wid, slot_key, backend_id, mut worker_rx) = insert_test_worker(
        &mut app,
        "oneshot-check",
        "claude",
        None,
        "sess-parent",
        WorkerPermissionPolicy::Ask,
        true,
        Some("检查版本"),
    );
    let (wait_tx, mut wait_rx) = oneshot::channel::<WorkerRpcResponse>();
    app.workers
        .wait_replies
        .entry(wid)
        .or_default()
        .push(wait_tx);

    app.handle_worker_acp_event(
        backend_id,
        AcpEvent::SessionReady {
            session_id: "claude-sess-1".into(),
            config_options: Vec::new(),
            modes: Vec::new(),
            current_mode: None,
            current_model_name: Some("Claude Sonnet 4.6".into()),
            tier: None,
            is_load: false,
        },
    );
    let pid = match worker_rx.try_recv().unwrap() {
        AcpCommand::Prompt { prompt_id, .. } => prompt_id,
        other => panic!("expected Prompt, got {other:?}"),
    };
    app.handle_worker_acp_event(
        backend_id,
        AcpEvent::Update {
            session_id: "claude-sess-1".into(),
            update: SessionUpdate::AgentMessageChunk("v0.2.1 正常".into()),
        },
    );
    app.handle_worker_acp_event(
        backend_id,
        AcpEvent::PromptFinished {
            prompt_id: pid,
            stop_reason: "end_turn".into(),
            usage: None,
        },
    );

    // 1. --wait 等待者直接收到正文
    let resp = wait_rx.try_recv().unwrap();
    match resp {
        WorkerRpcResponse::Ok { reply, .. } => {
            assert_eq!(reply.as_deref(), Some("v0.2.1 正常"));
        }
        other => panic!("expected Ok reply, got {other:?}"),
    }
    // 2. 已由 --wait 消费，不应重复向父会话发送 Prompt
    assert!(primary_rx.try_recv().is_err());
    // 3. --oneshot 完成后进程关闭，槽位保持只读 Inactive 供侧栏复盘
    let slot = app.parallel_sessions.get(&slot_key).unwrap();
    assert!(slot.worker.as_ref().unwrap().closed);
    assert_eq!(slot.live_status(), SessionLiveStatus::Inactive);
}

#[test]
fn direct_user_takeover_in_worker_tab_attaches_recent_user_messages_to_parent_callback() {
    let (primary_tx, mut primary_rx) = mpsc::unbounded_channel::<AcpCommand>();
    let mut app = App::new(
        Some(BackendHandle::dummy_for_test(primary_tx)),
        "/tmp/main-repo".into(),
        None,
        true,
        false,
    );
    app.handle_acp_event(AcpEvent::SessionReady {
        session_id: "sess-main".into(),
        config_options: Vec::new(),
        modes: Vec::new(),
        current_mode: None,
        current_model_name: None,
        tier: None,
        is_load: false,
    });
    while primary_rx.try_recv().is_ok() {}
    let (wid, slot_key, backend_id, mut worker_rx) = insert_test_worker(
        &mut app,
        "coder",
        "codex",
        None,
        "sess-main",
        WorkerPermissionPolicy::Ask,
        false,
        None,
    );
    app.handle_worker_acp_event(
        backend_id,
        AcpEvent::SessionReady {
            session_id: "codex-sess-1".into(),
            config_options: Vec::new(),
            modes: Vec::new(),
            current_mode: None,
            current_model_name: Some("Codex".into()),
            tier: None,
            is_load: false,
        },
    );

    // 1. 父会话经 RPC Send 下发任务完成：不应误附带用户接管消息区块
    let (tx, _rx) = oneshot::channel();
    app.handle_worker_control_call(WorkerControlCall {
        request: WorkerRpcRequest::Send {
            target: wid,
            prompt: "按原计划实现接口".into(),
            timeout_secs: None,
            wait: false,
        },
        reply: tx,
    });
    let pid1 = match worker_rx.try_recv().unwrap() {
        AcpCommand::Prompt { prompt_id, .. } => prompt_id,
        other => panic!("expected Prompt, got {other:?}"),
    };
    app.handle_worker_acp_event(
        backend_id,
        AcpEvent::Update {
            session_id: "codex-sess-1".into(),
            update: SessionUpdate::AgentMessageChunk("接口已完成".into()),
        },
    );
    app.handle_worker_acp_event(
        backend_id,
        AcpEvent::PromptFinished {
            prompt_id: pid1,
            stop_reason: "end_turn".into(),
            usage: None,
        },
    );
    let rpc_callback = match primary_rx.try_recv().expect("父会话应收到首轮回调") {
        AcpCommand::Prompt { text, .. } => text,
        other => panic!("expected Prompt callback, got {other:?}"),
    };
    assert!(!rpc_callback.contains("近期用户直接接管消息"));
    app.in_flight_prompts.clear();
    app.busy = false;

    // 2. 用户切入 Worker 标签页直接发送人工指令并完成回合：回传父会话必须附带该近期用户消息
    app.switch_or_load_session(slot_key);
    app.submit_text("先别改登录了，帮我查支付回调超时日志".into());
    let pid2 = match worker_rx.try_recv().unwrap() {
        AcpCommand::Prompt { prompt_id, .. } => prompt_id,
        other => panic!("expected user takeover Prompt, got {other:?}"),
    };
    app.handle_worker_acp_event(
        backend_id,
        AcpEvent::Update {
            session_id: "codex-sess-1".into(),
            update: SessionUpdate::AgentMessageChunk("已定位到支付回调超时原因".into()),
        },
    );
    app.handle_worker_acp_event(
        backend_id,
        AcpEvent::PromptFinished {
            prompt_id: pid2,
            stop_reason: "end_turn".into(),
            usage: None,
        },
    );
    let parent_msg = match primary_rx
        .try_recv()
        .expect("父会话应收到用户接管后的 Worker 回执")
    {
        AcpCommand::Prompt { text, .. } => text,
        other => panic!("expected Prompt callback, got {other:?}"),
    };
    assert!(parent_msg.contains("近期用户直接接管消息"));
    assert!(parent_msg.contains("先别改登录了，帮我查支付回调超时日志"));
    assert!(parent_msg.contains("已定位到支付回调超时原因"));
}
