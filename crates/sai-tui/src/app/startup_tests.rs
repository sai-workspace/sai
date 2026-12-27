//! 【终端启动】【回归测试】覆盖内置内核与外部后端的启动提示和会话请求顺序。

use super::App;
use crate::acp::{AcpCommand, AcpEvent, BackendHandle};
use crate::i18n::UiLang;
use crate::kernel::{
    BuiltinLaunchConfig,
    session::{SessionEntryKind, SessionTree, jsonl_store::JsonlSessionStore},
};
use ratatui::{Terminal, backend::TestBackend};
use std::time::Duration;
use tokio::sync::mpsc;
use unicode_width::UnicodeWidthStr;

/// 【终端退出】【外部恢复】仅列出后端能定位的历史会话，避免回显完整外部命令。
#[test]
fn external_resume_hints_require_a_listed_id_and_a_named_backend() {
    let mut app = App::new(None, ".".into(), None, false, false);
    app.connecting = false;
    app.primary_host.is_builtin = false;
    app.primary_host.current_spec = "custom --key hidden".into();
    app.backend_key = "codex".into();
    app.tool_labels = UiLang::Semantic;
    app.transcript.session_id = Some("known-1".into());
    app.transcript.push_user("hello".into(), vec![]);
    assert!(crate::cli_resume::hint(&app).is_none());
    app.recent_sessions.push(crate::acp::SessionSummary {
        session_id: "known-1".into(),
        cwd: crate::cli_resume::directory(&std::env::temp_dir()).unwrap(),
        title: String::new(),
        updated_at: String::new(),
        backend: String::new(),
        parent_session_id: None,
    });
    let hint = crate::cli_resume::hint(&app).unwrap();
    assert!(hint.contains("  sai --resume known-1 --acp codex --cwd "));
    assert!(!hint.contains("--key hidden"));
    app.backend_key = "command-deadbeef".into();
    assert!(crate::cli_resume::hint(&app).is_none());
    app.backend_key = "codex".into();
    app.transcript.session_id = Some("bad;id".into());
    app.recent_sessions[0].session_id = "bad;id".into();
    assert!(crate::cli_resume::hint(&app).is_none());
}

/// 【终端退出】【外部工作区】恢复命令优先使用明确记录的绝对目录，路径必须可安全复制。
#[test]
fn external_resume_hints_keep_the_historical_directory() {
    // 1. 【终端退出】【构造历史】当前目录与会话目录不同，路径含空格、单引号和美元符号
    let root = std::env::temp_dir().join(format!("sai-resume-hint-{:x}", rand::random::<u64>()));
    #[cfg(unix)]
    let project = root.join("project's $work \\space");
    #[cfg(windows)]
    let project = root.join("project's $work space");
    std::fs::create_dir_all(&project).unwrap();
    let root_cwd = crate::cli_resume::directory(&root).unwrap();
    let project_cwd = crate::cli_resume::directory(&project).unwrap();
    let mut app = App::new(None, root_cwd.clone(), None, false, false);
    app.connecting = false;
    app.primary_host.is_builtin = false;
    app.primary_host.current_spec = "codex-acp".into();
    app.backend_key = "codex".into();
    app.tool_labels = UiLang::Semantic;
    app.transcript.session_id = Some("known-2".into());
    app.transcript.push_user("hello".into(), vec![]);
    app.recent_sessions.push(crate::acp::SessionSummary {
        session_id: "known-2".into(),
        cwd: project_cwd.clone(),
        title: String::new(),
        updated_at: String::new(),
        backend: String::new(),
        parent_session_id: None,
    });

    // 2. 【终端退出】【验证复制】用 Shell 解析提示并检查实际参数，而不是只检查引号外观
    let hint = crate::cli_resume::hint(&app).unwrap();
    #[cfg(unix)]
    {
        let command = hint.strip_prefix("Resume session  ").unwrap();
        let output = std::process::Command::new("sh")
            .args([
                "-c",
                &format!("sai() {{ printf '%s\\n' \"$@\"; }}; {command}"),
            ])
            .current_dir(&root)
            .output()
            .unwrap();
        assert!(output.status.success(), "{hint}");
        assert_eq!(
            String::from_utf8(output.stdout)
                .unwrap()
                .lines()
                .collect::<Vec<_>>(),
            [
                "--resume",
                "known-2",
                "--acp",
                "codex",
                "--cwd",
                &project_cwd
            ]
        );
    }
    #[cfg(windows)]
    assert!(hint.ends_with(&format!("--cwd '{}'", project_cwd.replace('\'', "''"))));

    // 3. 【终端退出】【拒绝无效目录】失效或含控制字符的目录不生成提示，缺省时使用已知的当前目录
    app.recent_sessions[0].cwd = root.join("missing").to_string_lossy().into_owned();
    assert!(crate::cli_resume::hint(&app).is_none());
    app.recent_sessions[0].cwd = ".".into();
    assert!(crate::cli_resume::hint(&app).is_none());
    #[cfg(unix)]
    {
        let multiline = root.join("one\ntwo");
        std::fs::create_dir(&multiline).unwrap();
        app.recent_sessions[0].cwd = multiline.to_string_lossy().into_owned();
        assert!(crate::cli_resume::hint(&app).is_none());
    }
    app.recent_sessions[0].cwd = root_cwd;
    let explicit = crate::cli_resume::hint(&app).unwrap();
    app.recent_sessions[0].cwd.clear();
    assert_eq!(crate::cli_resume::hint(&app), Some(explicit));
    std::fs::remove_dir_all(root).unwrap();
}

/// 【终端启动】【等待输入】验证初次启动期间的提交提示和模型、模式入口不误报外部服务。
#[test]
fn builtin_pending_actions_do_not_report_acp() {
    for lang in [UiLang::Zh, UiLang::Semantic] {
        let mut app = App::new(None, ".".into(), None, false, false);
        app.tool_labels = lang;
        for input in ["hello", "/model", "/mode"] {
            app.submit_text(input.into());
            let (message, _, _) = app.toast.take().unwrap();
            assert!(!message.contains("ACP"), "{message}");
        }
    }
}

/// 【终端启动】【后台扫描】占用唯一的阻塞线程，验证会话指令无需等待历史扫描结束。
#[test]
fn history_scan_does_not_block_commands() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()
        .unwrap();
    runtime.block_on(async {
        let dir = std::env::temp_dir().join(format!("sai-history-{:x}", rand::random::<u64>()));
        let launch = BuiltinLaunchConfig {
            sessions_dir: Some(dir.join("sessions")),
            models_path: Some(dir.join("models.json")),
            personal_root: Some(dir.clone()),
            ..Default::default()
        };
        let (tx, mut rx) = mpsc::unbounded_channel();
        let client = BackendHandle::spawn_builtin(".".into(), vec![], launch, tx).unwrap();
        assert!(matches!(
            rx.recv().await,
            Some(AcpEvent::Initialized { .. })
        ));
        client.send(AcpCommand::NewSession { cwd: ".".into() });
        let Some(AcpEvent::SessionReady { session_id, .. }) = rx.recv().await else {
            panic!("会话未就绪")
        };
        let (release, blocked) = std::sync::mpsc::channel::<()>();
        let guard =
            tokio::task::spawn_blocking(move || blocked.recv_timeout(Duration::from_secs(5)));
        client.send(AcpCommand::ListSessions { cwd: None });
        client.send(AcpCommand::Prompt {
            prompt_id: 1,
            session_id,
            text: "/session".into(),
            images: vec![],
        });
        loop {
            match tokio::time::timeout(Duration::from_secs(3), rx.recv())
                .await
                .unwrap()
                .unwrap()
            {
                AcpEvent::PromptFinished { prompt_id: 1, .. } => break,
                AcpEvent::SessionsListed(_) => panic!("首条指令排在全量扫描之后"),
                _ => (),
            }
        }
        release.send(()).unwrap();
        guard.await.unwrap().unwrap();
        assert!(matches!(
            tokio::time::timeout(Duration::from_secs(3), rx.recv())
                .await
                .unwrap(),
            Some(AcpEvent::SessionsListed(_))
        ));
        client.shutdown().await;
        let _ = std::fs::remove_dir_all(dir);
    });
}

/// 【终端启动】【读取画面】渲染 app，返回屏幕上的可见文字。
pub(super) fn screen(app: &mut App) -> String {
    let mut term = Terminal::new(TestBackend::new(140, 32)).unwrap();
    term.draw(|frame| app.render(frame)).unwrap();
    let buffer = term.backend().buffer();
    let mut text = String::new();
    for row in 0..buffer.area.height {
        let mut col = 0;
        while col < buffer.area.width {
            let symbol = buffer[(col, row)].symbol();
            text.push_str(symbol);
            col += symbol.width().max(1) as u16;
        }
        text.push('\n');
    }
    text
}

/// 【终端启动】【显示后端】验证中英文首页与对话状态行均区分内置和外部后端。
#[test]
fn connecting_status_matches_backend() {
    for (lang, label) in [
        (UiLang::Zh, "内置内核"),
        (UiLang::Semantic, "built-in kernel"),
    ] {
        let mut app = App::new(None, ".".into(), None, false, false);
        app.tool_labels = lang;
        for chat in [false, true] {
            if chat {
                app.transcript.push_user("hello".into(), vec![]);
            }
            app.primary_host.is_builtin = true;
            let text = screen(&mut app);
            assert!(!text.contains("ACP"), "{}", text.trim());
            assert!(text.contains(label), "{}", text.trim());
            assert!(
                !text.contains("连接中…") && !text.contains("Connecting…"),
                "{text}"
            );
            app.primary_host.is_builtin = false;
            assert!(screen(&mut app).contains("ACP"));
        }
    }
}

/// 【终端启动】【恢复失败】旧后端的迟到事件不得打断恢复，失败后只补发一次历史查询。
#[test]
fn failed_resume_releases_startup_and_refreshes_history() {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut app = App::new(
        Some(BackendHandle::dummy_for_test(tx)),
        ".".into(),
        Some("missing".into()),
        false,
        false,
    );
    app.primary_host.epoch = 2;
    app.tool_labels = UiLang::Zh;
    app.handle_primary_acp_event(1, AcpEvent::Error("stale".into()));
    assert!(app.connecting && rx.try_recv().is_err());
    let pending = screen(&mut app);
    assert!(
        pending.contains("正在恢复会话") && !pending.contains("ACP"),
        "{pending}"
    );
    app.handle_primary_acp_event(2, AcpEvent::Error("找不到会话".into()));
    assert!(!app.connecting && app.pending_resume.is_none());
    assert!(matches!(
        rx.try_recv(),
        Ok(AcpCommand::ListSessions { cwd: None })
    ));
    assert!(rx.try_recv().is_err());
    let failed = screen(&mut app);
    assert!(
        !failed.contains("正在恢复会话") && !failed.contains("连接中…"),
        "{failed}"
    );
}

/// 【终端启动】【外部后端】外部连接保留启动查询顺序，常驻 Bot 使用独立提示。
#[test]
fn external_startup_and_persistent_bot_keep_distinct_status() {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut app = App::new(
        Some(BackendHandle::dummy_for_test(tx)),
        ".".into(),
        None,
        false,
        false,
    );
    app.primary_host.is_builtin = false;
    app.handle_primary_acp_event(
        0,
        AcpEvent::Initialized {
            agent_name: "external".into(),
            agent_version: String::new(),
        },
    );
    assert!(matches!(
        rx.try_recv(),
        Ok(AcpCommand::ListSessions { cwd: None })
    ));
    assert!(matches!(rx.try_recv(), Ok(AcpCommand::NewSession { .. })));
    app.active_backend_id = 1;
    app.active_bot = Some(("studio".into(), "Studio".into()));
    for (lang, label) in [
        (UiLang::Zh, "接入常驻 Bot"),
        (UiLang::Semantic, "persistent Bot"),
    ] {
        app.tool_labels = lang;
        let text = screen(&mut app);
        assert!(text.contains(label) && !text.contains("ACP"), "{text}");
    }
}

/// 【终端启动】【历史扫描】使用隔离目录和真实内核，验证首个会话不会等待历史会话列表。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn builtin_history_arrives_after_ready() {
    let dir = std::env::temp_dir().join(format!("sai-startup-{:x}", rand::random::<u64>()));
    let sessions = dir.join("sessions");
    let store = JsonlSessionStore::new(sessions.clone());
    let mut tree = SessionTree::new(".".into(), None);
    tree.append(SessionEntryKind::SessionInfo {
        title: "old".into(),
        source: None,
    });
    // 1. 【终端启动】【准备历史】写入可回放的正文，分别验证新建、完整 ID 和前缀恢复
    tree.append(SessionEntryKind::Message {
        message: crate::kernel::build_user_llm_message("saved message".into(), vec![]),
    });
    tree.header.id = "previous".into();
    store.create(&tree).unwrap();
    let launch = BuiltinLaunchConfig {
        sessions_dir: Some(sessions),
        models_path: Some(dir.join("models.json")),
        personal_root: Some(dir.join("personal")),
        ..Default::default()
    };
    for resume in [None, Some("previous"), Some("prev")] {
        let mut app = open_with_history(launch.clone(), resume).await;
        assert_eq!(app.recent_sessions.len(), 1);
        assert_eq!(app.recent_sessions[0].session_id, "previous");
        if resume.is_some() {
            assert_eq!(app.transcript.session_id.as_deref(), Some("previous"));
            assert_eq!(app.transcript.title.as_deref(), Some("old"), "{resume:?}");
            assert!(screen(&mut app).contains("saved message"), "{resume:?}");
            // 2. 【终端启动】【核对命令】短前缀恢复也必须打印完整 ID，后台和临时会话无恢复提示
            app.tool_labels = UiLang::Zh;
            assert_eq!(
                crate::cli_resume::hint(&app).as_deref(),
                Some("恢复会话  sai --resume previous --builtin")
            );
            app.tool_labels = UiLang::Semantic;
            assert_eq!(
                crate::cli_resume::hint(&app).as_deref(),
                Some("Resume session  sai --resume previous --builtin")
            );
            app.active_backend_id = 1;
            assert!(crate::cli_resume::hint(&app).is_none());
            app.active_backend_id = 0;
            app.primary_host.builtin_launch.ephemeral = true;
            assert!(crate::cli_resume::hint(&app).is_none());
        } else {
            assert!(crate::cli_resume::hint(&app).is_none());
        }
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// 【终端启动】【真实内核】按 launch 启动并可选恢复 resume，收到首份历史列表后返回终端状态。
async fn open_with_history(launch: BuiltinLaunchConfig, resume: Option<&str>) -> App {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let backend = BackendHandle::spawn_builtin(".".into(), vec![], launch.clone(), tx).unwrap();
    let mut app = App::new(
        Some(backend),
        ".".into(),
        resume.map(str::to_owned),
        false,
        false,
    );
    app.primary_host.builtin_launch = launch;
    // 1. 【终端启动】【验证时序】先收到当前会话就绪，再收到历史列表
    loop {
        let event = tokio::time::timeout(Duration::from_secs(15), rx.recv())
            .await
            .unwrap()
            .unwrap();
        if let AcpEvent::Error(reason) = &event {
            panic!("{reason}");
        }
        let listed = matches!(event, AcpEvent::SessionsListed(_));
        if listed {
            assert!(!app.connecting && app.transcript.session_id.is_some());
        }
        app.handle_primary_acp_event(0, event);
        if listed {
            break;
        }
    }
    app.client.take().unwrap().shutdown().await;
    app
}

/// 【终端启动】【本地助手】默认 Bot 绑定失败时，内核仍会创建普通会话，终端应接收其就绪事件。
#[tokio::test]
async fn missing_local_bot_does_not_discard_session_ready() {
    let root = std::env::temp_dir().join(format!("sai-startup-bot-{:x}", rand::random::<u64>()));
    let launch = BuiltinLaunchConfig {
        ephemeral: true,
        models_path: Some(root.join("models.json")),
        personal_root: Some(root.clone()),
        default_bot_id: Some("missing".into()),
        ..Default::default()
    };
    let (tx, mut rx) = mpsc::unbounded_channel();
    let backend = BackendHandle::spawn_builtin(".".into(), vec![], launch.clone(), tx).unwrap();
    let mut app = App::new(Some(backend), ".".into(), None, false, false);
    app.primary_host.builtin_launch = launch;
    // 1. 【终端启动】【验证回退】核对错误和就绪事件，两者均应送达终端
    let mut error = false;
    let mut ready = false;
    while !ready || !error {
        let event = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .unwrap()
            .unwrap();
        let failed = matches!(event, AcpEvent::Error(_));
        error |= failed;
        ready |= matches!(event, AcpEvent::SessionReady { .. });
        app.handle_primary_acp_event(0, event);
        if failed {
            assert!(!app.connecting, "报错后不应继续显示启动状态");
        }
    }
    app.client.take().unwrap().shutdown().await;
    let _ = std::fs::remove_dir_all(root);
    assert!(
        app.toast
            .as_ref()
            .is_some_and(|(message, _, _)| message.contains("missing"))
    );
    assert!(!app.connecting && app.transcript.session_id.is_some());
}

/// 【终端启动】【会话优先】新建和恢复会话均无需等待目录扫描，就绪后只请求一次历史列表。
#[test]
fn builtin_opens_session_before_listing_history() {
    for resume in [None, Some("previous".to_owned())] {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut app = App::new(
            Some(BackendHandle::dummy_for_test(tx)),
            ".".into(),
            resume.clone(),
            false,
            false,
        );
        app.handle_primary_acp_event(
            0,
            AcpEvent::Initialized {
                agent_name: "sai-kernel".into(),
                agent_version: String::new(),
            },
        );
        match (resume.as_deref(), rx.try_recv().unwrap()) {
            (None, AcpCommand::NewSession { .. }) => (),
            (Some(sid), AcpCommand::LoadSession { session_id, .. }) => assert_eq!(sid, session_id),
            (_, first) => panic!("首条请求不应阻塞会话启动 {first:?}"),
        }
        assert!(rx.try_recv().is_err());
        app.handle_primary_acp_event(
            0,
            AcpEvent::SessionReady {
                session_id: resume.as_deref().unwrap_or("new").into(),
                config_options: vec![],
                modes: vec![],
                current_mode: None,
                current_model_name: None,
                tier: None,
                is_load: resume.is_some(),
            },
        );
        assert!(!app.connecting);
        assert!(matches!(rx.try_recv(), Ok(AcpCommand::ListSessions { .. })));
        assert!(rx.try_recv().is_err());
    }
}
