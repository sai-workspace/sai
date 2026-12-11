//! 【侧边栏】【跨目录子代理可见性与归属隔离专项测试】
//! 覆盖：
//! 1. 当前 Bot 派发的跨 `cwd` 子代理会话在侧栏可见，非子代理及其他 Bot 的跨 `cwd` 会话保持隐藏；
//! 2. 守护进程托管的当前 Bot 跨 `cwd` 子 Worker 出现在侧栏「Workers」分区并严格隔离他 Bot；
//! 3. 嵌套孙子代理通过父链路归属当前 Bot 可跨目录展示；
//! 4. 普通非 Bot 会话同样仅放行自身派发的跨目录子代理，无关目录会话不泄露。

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use tokio::sync::mpsc;
use unicode_width::UnicodeWidthStr;

use sai_core::acp::{AcpCommand, SessionSummary};
use sai_core::worker::{WorkerPermissionPolicy, WorkerSummary};

use crate::backend::BackendHandle;
use crate::personal::daemon_attach::DaemonAttachEvent;
use crate::theme::{self, ThemePreset};

use super::App;
use super::sidebar_scope::daemon_worker_slot_key;

/// 构造指定工作目录、ID 与父会话关系的测试用 `SessionSummary`。
fn make_summary(id: &str, cwd: &str, title: &str, parent: Option<&str>) -> SessionSummary {
    SessionSummary {
        session_id: id.into(),
        cwd: cwd.into(),
        title: title.into(),
        updated_at: "2026-12-11T06:00:00Z".into(),
        backend: "builtin".into(),
        parent_session_id: parent.map(ToOwned::to_owned),
    }
}

/// 构造测试用守护进程 `WorkerSummary`。
fn make_worker_summary(
    worker_id: &str,
    name: &str,
    parent_session_id: &str,
    cwd: &str,
    session_id: Option<&str>,
    status: &str,
) -> WorkerSummary {
    WorkerSummary {
        worker_id: worker_id.into(),
        name: name.into(),
        status: status.into(),
        acp: "codex".into(),
        acp_cmd: "codex".into(),
        model: "gpt-5.4".into(),
        cwd: cwd.into(),
        parent_session_id: parent_session_id.into(),
        session_id: session_id.map(ToOwned::to_owned),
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
        duration_ms: Some(12_000),
        tool_calls_count: 2,
        changed_files: Vec::new(),
        diff_stat: None,
        exit_reason: None,
        artifact_path: None,
        last_reply: None,
        last_error: None,
    }
}

/// 将测试终端缓冲区渲染为纯文本（正确跳过全角 CJK 占位尾格）便于断言侧边栏可见内容。
fn buffer_text(term: &Terminal<TestBackend>) -> String {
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

#[test]
fn cross_cwd_bot_child_sessions_show_while_unrelated_and_other_bot_cross_cwd_stay_hidden() {
    theme::init(ThemePreset::MiyuLavender, true);
    let mut app = App::new(None, "/workspace/sandbox".into(), None, true, false);
    app.connecting = false;
    app.active_bot = Some(("alpha".into(), "Alpha Bot".into()));
    app.transcript.session_id = Some("bot_alpha".into());

    app.recent_sessions = vec![
        make_summary("sess-same-dir", "/workspace/sandbox", "同目录普通会话", None),
        make_summary(
            "sess-alpha-child",
            "/workspace/winc-app",
            "Alpha跨目录子代理",
            Some("bot_alpha"),
        ),
        make_summary(
            "sess-alpha-legacy",
            "/workspace/other-repo",
            "Alpha历史前缀子代理",
            Some("bot:alpha"),
        ),
        make_summary(
            "sess-unrelated-cross",
            "/workspace/winc-app",
            "无关跨目录普通会话",
            None,
        ),
        make_summary(
            "sess-beta-child",
            "/workspace/winc-app",
            "Beta跨目录子代理",
            Some("bot_beta"),
        ),
        make_summary("bot_alpha", "/workspace/sandbox", "Bot: Alpha", None),
    ];

    let ids: Vec<String> = app
        .build_sidebar_sessions()
        .into_iter()
        .map(|s| s.session_id)
        .collect();
    assert_eq!(
        ids,
        vec![
            "sess-same-dir".to_string(),
            "sess-alpha-child".to_string(),
            "sess-alpha-legacy".to_string(),
        ],
        "仅同目录会话与当前 Bot 自己派发的跨目录子代理应展示，无关会话与他 Bot 子代理必须隐藏"
    );

    // 校验真实侧栏渲染也严格体现可见与隐藏边界
    let mut term = Terminal::new(TestBackend::new(136, 36)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let rendered = buffer_text(&term);
    assert!(
        rendered.contains("Alpha跨目录"),
        "当前 Bot 跨目录子代理必须出现在渲染后的侧边栏中:\n{rendered}"
    );
    assert!(
        !rendered.contains("无关跨目录普通会话"),
        "无关跨目录会话不得出现在侧边栏中:\n{rendered}"
    );
    assert!(
        !rendered.contains("Beta跨目录子代理"),
        "其他 Bot 的跨目录子代理不得出现在当前 Bot 侧边栏中:\n{rendered}"
    );
}

#[test]
fn daemon_bot_cross_cwd_workers_appear_only_for_active_bot_and_handle_click_safely() {
    theme::init(ThemePreset::MiyuLavender, true);
    let (tx, mut rx) = mpsc::unbounded_channel::<AcpCommand>();
    let mut app = App::new(
        Some(BackendHandle::dummy_for_test(tx)),
        "/workspace/sandbox".into(),
        None,
        true,
        false,
    );
    app.connecting = false;
    app.active_bot = Some(("alpha".into(), "Alpha Bot".into()));
    app.transcript.session_id = Some("bot_alpha".into());

    // 1. 注入来自守护进程的 Bot Workers 快照（包含跨目录直属 Worker、伪造他 Bot 条目与他 Bot 缓存）
    let mut map = std::collections::HashMap::new();
    map.insert(
        "alpha".to_string(),
        vec![
            make_worker_summary(
                "w-1",
                "winc-fixer",
                "bot_alpha",
                "/workspace/Winc",
                Some("sess-w1-live"),
                "running",
            ),
            make_worker_summary(
                "w-mismatched",
                "spoofed-beta",
                "bot_beta",
                "/workspace/Winc",
                Some("sess-spoof"),
                "running",
            ),
        ],
    );
    map.insert(
        "beta".to_string(),
        vec![make_worker_summary(
            "w-9",
            "beta-worker",
            "bot_beta",
            "/workspace/secret-repo",
            Some("sess-w9"),
            "running",
        )],
    );
    app.handle_daemon_attach_event(DaemonAttachEvent::BotWorkersRefreshed(map));

    // 同时在 recent_sessions 中放入同名底层会话与无关跨目录会话
    app.recent_sessions = vec![
        make_summary(
            "sess-w1-live",
            "/workspace/Winc",
            "winc-fixer",
            Some("bot_alpha"),
        ),
        make_summary("sess-stranger", "/workspace/Winc", "外部仓库会话", None),
    ];

    // 2. 验证 Workers 分区展示当前 Bot 的跨目录 Worker，且不泄露其他 Bot 或不匹配父 ID 的条目
    let workers = app.build_sidebar_workers();
    assert_eq!(workers.len(), 1);
    assert_eq!(workers[0].name, "winc-fixer");
    assert_eq!(workers[0].slot_key, daemon_worker_slot_key("alpha", "w-1"));
    assert_eq!(workers[0].current_action.as_deref(), Some("Winc"));

    // 3. 已在 Workers 分区展示的底层会话不在 Sessions 重复占行，且无关跨目录会话保持隐藏
    assert!(
        app.build_sidebar_sessions().is_empty(),
        "重复 Worker 会话与无关跨目录会话均不应出现在 Sessions 分区"
    );

    // 4. 【侧边栏】【打开子标签】保留主会话，禁止向主后端发送无效 LoadSession
    app.switch_or_load_session(workers[0].slot_key.clone());
    assert!(
        rx.try_recv().is_err(),
        "点击守护进程托管 Worker 不应向主后端发送 LoadSession"
    );
    let child = app.child_tabs.current().expect("应打开只读子标签");
    assert_eq!(child.title, "winc-fixer");
    assert!(child.status.contains("Winc"));
    assert_eq!(app.transcript.session_id.as_deref(), Some("bot_alpha"));

    // 5. 切离 Bot 回到普通非 Bot 会话后，原 Bot 的守护进程 Worker 不再泄露到侧边栏
    app.active_bot = None;
    app.transcript.session_id = Some("sess-normal-1".into());
    assert!(
        app.build_sidebar_workers().is_empty(),
        "离开 Bot 会话后不应继续展示该 Bot 的守护进程 Workers"
    );
    assert!(
        app.build_sidebar_sessions().is_empty(),
        "离开 Bot 后原 Bot 的跨目录子代理不应泄露给普通会话"
    );
}

#[test]
fn nested_grandchild_and_normal_session_cross_cwd_children_respect_strict_ownership() {
    let mut app = App::new(None, "/repo/main".into(), None, true, false);
    app.connecting = false;

    // 1. Bot -> w-1 -> grandchild 的跨目录孙子会话通过父链路被当前 Bot 放行
    app.active_bot = Some(("alpha".into(), "Alpha Bot".into()));
    app.transcript.session_id = Some("bot_alpha".into());
    app.handle_daemon_attach_event(DaemonAttachEvent::SingleBotWorkersRefreshed {
        bot_id: "alpha".into(),
        workers: vec![make_worker_summary(
            "w-1",
            "parent-worker",
            "bot_alpha",
            "/repo/sub-a",
            Some("sess-w1"),
            "idle",
        )],
    });
    app.recent_sessions = vec![
        make_summary(
            "sess-grandchild",
            "/repo/sub-b",
            "嵌套孙子代理",
            Some("worker:w-1"),
        ),
        make_summary(
            "sess-other-dir-noise",
            "/repo/sub-b",
            "同目录无关会话",
            None,
        ),
    ];
    let bot_sids: Vec<String> = app
        .build_sidebar_sessions()
        .into_iter()
        .map(|s| s.session_id)
        .collect();
    assert_eq!(bot_sids, vec!["sess-grandchild".to_string()]);

    // 2. 普通非 Bot 会话仅放行自己派发的跨目录子会话，隐藏无父级或归属他人的跨目录会话
    app.active_bot = None;
    app.transcript.session_id = Some("sess-root".into());
    app.recent_sessions = vec![
        make_summary("sess-root-same", "/repo/main", "当前目录历史", None),
        make_summary(
            "sess-root-child",
            "/repo/other",
            "当前会话跨目录子代理",
            Some("sess-root"),
        ),
        make_summary(
            "sess-unrelated",
            "/repo/other",
            "外部目录无关会话",
            None,
        ),
        make_summary(
            "sess-other-parent-child",
            "/repo/other",
            "他人子代理",
            Some("sess-someone-else"),
        ),
    ];
    let normal_sids: Vec<String> = app
        .build_sidebar_sessions()
        .into_iter()
        .map(|s| s.session_id)
        .collect();
    assert_eq!(
        normal_sids,
        vec![
            "sess-root-same".to_string(),
            "sess-root-child".to_string(),
        ]
    );
}

#[path = "child_tabs_tests.rs"]
mod child_tabs_tests;
