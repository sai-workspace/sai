//! 【侧边栏】【子会话回归】从终端点击事件验证子标签、Markdown 时间线与主会话隔离。

use super::*;
use crate::personal::child_sync::ChildSnapshot;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use sai_core::worker::runtime::WorkerDetailSnapshot;
use std::sync::Arc;

/// 【侧边栏】【验证点击】构造归属同一 Bot 的子代理和守护进程 Worker，返回两者的侧栏坐标及应用
fn bot_sidebar() -> (App, u16, u16) {
    use sai_core::acp::{AcpEvent, SessionUpdate};
    theme::init(ThemePreset::MiyuLavender, true);
    let mut app = App::new(None, "/workspace/sandbox".into(), None, true, false);
    app.connecting = false;
    app.active_bot = Some(("alpha".into(), "Alpha Bot".into()));
    app.transcript.session_id = Some("bot_alpha".into());
    app.editor.set_text("未发送的主会话草稿");
    app.handle_acp_event(AcpEvent::Update {
        session_id: "bot_alpha".into(),
        update: SessionUpdate::ToolCall {
            call_id: "spawn".into(),
            name: "worker".into(),
            title: "worker spawn winc-fixer".into(),
            kind: "other".into(),
            status: "completed".into(),
            raw_input: Some(serde_json::json!({"action":"spawn", "name":"winc-fixer"})),
            output: Some("已启动 Worker `winc-fixer` (w-1) [codex]".into()),
            diffs: vec![],
            images: vec![],
        },
    });
    app.handle_daemon_attach_event(DaemonAttachEvent::SingleBotWorkersRefreshed {
        bot_id: "alpha".into(),
        workers: vec![make_worker_summary(
            "w-1",
            "winc-fixer",
            "bot_alpha",
            "/workspace/Winc",
            Some("sess-w1-live"),
            "running",
        )],
    });
    let mut term = Terminal::new(TestBackend::new(160, 55)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let sidebar = &app.last_hits.sidebar;
    let key = daemon_worker_slot_key("alpha", "w-1");
    let worker = sidebar
        .session_rows
        .iter()
        .find(|(_, s)| s == &key)
        .expect("Worker 行")
        .0;
    let sub = sidebar.subagent_rows.first().expect("子代理行").0;
    (app, worker, sub)
}

/// 【侧边栏】【验证点击】模拟在应用 app 的侧栏第 row 行单击
fn click_row(app: &mut App, row: u16) {
    click_at(app, app.last_hits.sidebar.area.x + 2, row);
}

/// 【侧边栏】【验证点击】模拟单击应用 app 中 column 列、row 行的目标
fn click_at(app: &mut App, column: u16, row: u16) {
    use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
    for kind in [
        MouseEventKind::Moved,
        MouseEventKind::Down(MouseButton::Left),
        MouseEventKind::Up(MouseButton::Left),
    ] {
        app.handle_mouse(MouseEvent {
            kind,
            row,
            column,
            modifiers: KeyModifiers::NONE,
        });
    }
}

/// 【侧边栏】【模拟快照】根据请求编号 generation 和父会话 parent 构造包含 Markdown 正文的子会话事件
fn snapshot(generation: u64, parent: &str) -> DaemonAttachEvent {
    let mut tr = sai_core::transcript::Transcript::new();
    tr.session_id = Some("sess-w1-live".into());
    tr.push_user("查看工作区".into(), vec![]);
    tr.upsert_tool(
        "status".into(),
        Some("Bash".into()),
        Some("git status".into()),
        Some("execute".into()),
        Some("completed".into()),
        Some(serde_json::json!({"command":"git status"})),
        Some("worker-detail-output".into()),
        vec![],
    );
    tr.append_assistant("## 子任务结论\n\n**文本已渲染**\n\n```rust\nfn verify() {}\n```");
    tr.collapse_completed_turns();
    DaemonAttachEvent::ChildSnapshot(Box::new(ChildSnapshot {
        generation,
        result: Ok(Some(WorkerDetailSnapshot {
            config_options: vec![],
            summary: make_worker_summary(
                "w-1",
                "winc-fixer",
                parent,
                "/workspace/Winc",
                Some("sess-w1-live"),
                "running",
            ),
            busy: true,
            pending_permission: None,
            recent_lines: vec![],
            transcript: Arc::new(tr),
        })),
    }))
}

/// 【侧边栏】【供应商】无参数，验证子标签只展示自身供应商，切回后恢复主会话供应商，无返回值。
#[test]
fn sidebar_provider_is_scoped_to_the_visible_tab() {
    use crate::acp::ConfigOption;
    let (mut app, worker, _) = bot_sidebar();
    let model = |value: &str| ConfigOption {
        id: "model".into(),
        category: String::new(),
        name: "Model".into(),
        current_value: value.into(),
        options: Vec::new(),
    };
    app.config_options = vec![model("parent-cloud/main")];
    app.tier = Some("parent-cloud".into());
    let mut term = Terminal::new(TestBackend::new(132, 42)).unwrap();
    let mut sidebar = |app: &mut App| {
        term.draw(|f| app.render(f)).unwrap();
        let area = app.last_hits.sidebar.area;
        (area.y..area.bottom())
            .map(|y| {
                app.last_hits
                    .screen_snapshot
                    .slice_row_text(y, area.x, area.right())
            })
            .collect::<String>()
    };

    // 1. 【侧边栏】【供应商】子标签尚未收到快照时不显示主会话供应商
    click_row(&mut app, worker);
    assert!(!sidebar(&mut app).contains("parent-cloud"));
    let DaemonAttachEvent::ChildSnapshot(mut update) =
        snapshot(app.child_tabs.generation, "bot_alpha")
    else {
        unreachable!()
    };
    let detail = update.result.as_mut().unwrap().as_mut().unwrap();
    detail.config_options = vec![model("worker-cloud/child")];
    app.apply_child_snapshot(*update);
    let side = sidebar(&mut app);
    assert!(side.contains("worker-cloud") && !side.contains("parent-cloud"));

    // 2. 【侧边栏】【供应商】切回主会话后不保留子标签供应商
    app.select_child_tab(None);
    let side = sidebar(&mut app);
    assert!(side.contains("parent-cloud") && !side.contains("worker-cloud"));
}

/// 【侧边栏】【子标签导航】验证 Worker 和子代理都能打开子标签，返回和关闭不改变主会话
#[test]
fn sidebar_rows_share_interactive_child_tab_and_render_markdown() {
    for use_subagent in [true, false] {
        let (mut app, worker, sub) = bot_sidebar();
        click_row(&mut app, if use_subagent { sub } else { worker });
        assert_eq!(app.child_tabs.current().unwrap().title, "winc-fixer");
        assert_eq!(app.child_tabs.tabs.len(), 1);
        app.handle_daemon_attach_event(snapshot(app.child_tabs.generation, "bot_alpha"));
        let mut term = Terminal::new(TestBackend::new(160, 55)).unwrap();
        term.draw(|f| app.render(f)).unwrap();
        let text = buffer_text(&term);
        assert!(
            text.contains("子会话 · winc-fixer")
                && text.contains("文本已渲染")
                && text.contains("verify"),
            "{text}"
        );
        assert!(!text.contains("**文本已渲染**"));
        assert_eq!(
            app.child_tabs
                .current()
                .unwrap()
                .transcript
                .session_id
                .as_deref(),
            Some("sess-w1-live")
        );
        assert_eq!(app.transcript.session_id.as_deref(), Some("bot_alpha"));
        assert!(text.contains("Enter 发送给 Worker w-1"));
        assert!(!text.contains("未发送的主会话草稿"));
        app.handle_key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE));
        app.handle_paste("追加指令".into());
        assert_eq!(app.child_tabs.current().unwrap().editor.text(), "q追加指令");
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(app.editor.text(), "未发送的主会话草稿");
        assert_eq!(app.child_tabs.current().unwrap().editor.text(), "q追加指令");
        assert!(
            app.toast
                .as_ref()
                .is_some_and(|(msg, err, _)| *err && msg.contains("尚未连接"))
        );
        click_row(&mut app, if use_subagent { worker } else { sub });
        assert_eq!(app.child_tabs.tabs.len(), 1);
        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(app.child_tabs.current().is_none());
        term.draw(|f| app.render(f)).unwrap();
        assert!(buffer_text(&term).contains("未发送的主会话草稿"));
        app.handle_key(KeyEvent::new(KeyCode::Char('1'), KeyModifiers::ALT));
        assert_eq!(app.child_tabs.current().unwrap().title, "winc-fixer");
        app.handle_key(KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL));
        assert!(app.child_tabs.tabs.is_empty());
        assert_eq!(app.build_sidebar_workers().len(), 1);
    }
}

/// 【终端】【消息速览】子标签跳转不能移动主会话，也不能改变主会话跟随状态。
#[test]
fn message_overview_jumps_only_in_active_child() {
    let (mut app, worker, _) = bot_sidebar();
    app.show_message_overview = true;
    click_row(&mut app, worker);
    app.handle_daemon_attach_event(snapshot(app.child_tabs.generation, "bot_alpha"));
    let tab = app.child_tabs.current_mut().unwrap();
    let transcript = Arc::make_mut(&mut tab.transcript);
    for n in 1..15 {
        transcript.push_user(format!("子会话消息 {n}"), vec![]);
        transcript.append_assistant("已收到");
    }
    let mut term = Terminal::new(TestBackend::new(140, 35)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let parent = (app.scroll, app.auto_follow);
    let hits = &app.last_hits.overview;
    let (x, y) = (hits.area.x, hits.ticks[1].row);
    let target = app.last_hits.entry_starts[&hits.ticks[1].entry];
    click_at(&mut app, x, y);
    term.draw(|f| app.render(f)).unwrap();
    let tab = app.child_tabs.current().unwrap();
    assert_eq!((tab.scroll, tab.follow), (target, false));
    assert_eq!((app.scroll, app.auto_follow), parent);
}

/// 【侧边栏】【快照隔离】拒绝其他 Bot 的快照以及关闭后迟到的旧响应
#[test]
fn stale_and_foreign_snapshots_cannot_replace_child() {
    let (mut app, worker, _) = bot_sidebar();
    click_row(&mut app, worker);
    let old = app.child_tabs.generation;
    app.select_child_tab(None);
    app.select_child_tab(Some(0));
    app.handle_daemon_attach_event(snapshot(old, "bot_alpha"));
    app.handle_daemon_attach_event(snapshot(app.child_tabs.generation, "bot_beta"));
    assert!(
        app.child_tabs
            .current()
            .unwrap()
            .transcript
            .entries
            .is_empty()
    );
    app.handle_daemon_attach_event(snapshot(app.child_tabs.generation, "bot_alpha"));
    assert!(
        !app.child_tabs
            .current()
            .unwrap()
            .transcript
            .entries
            .is_empty()
    );
    app.active_bot = Some(("beta".into(), "Beta".into()));
    let mut term = Terminal::new(TestBackend::new(56, 20)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    assert!(app.child_tabs.tabs.is_empty());
    assert!(!buffer_text(&term).contains("文本已渲染"));
}

/// 【侧边栏】【多标签导航】验证同一 Bot 下多个 Worker 之间的鼠标切换和标签关闭
#[test]
fn mouse_can_return_to_parent_switch_and_close_child_tabs() {
    let (mut app, worker, _) = bot_sidebar();
    click_row(&mut app, worker);
    app.handle_daemon_attach_event(snapshot(app.child_tabs.generation, "bot_alpha"));
    app.personal_live
        .cached_bot_workers
        .get_mut("alpha")
        .unwrap()
        .push(make_worker_summary(
            "w-2",
            "review",
            "bot_alpha",
            "/other",
            None,
            "starting",
        ));
    app.switch_or_load_session(daemon_worker_slot_key("alpha", "w-2"));
    assert_eq!(app.child_tabs.tabs.len(), 2);
    let mut term = Terminal::new(TestBackend::new(100, 25)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    assert!(!buffer_text(&term).contains("文本已渲染"));
    let pos = app.last_hits.child_tab_hits[1].0;
    click_at(&mut app, pos.x, pos.y);
    term.draw(|f| app.render(f)).unwrap();
    assert!(buffer_text(&term).contains("文本已渲染"));
    let close = app.last_hits.child_tab_hits[4].0;
    click_at(&mut app, close.x, close.y);
    assert_eq!(app.child_tabs.tabs.len(), 1);
    assert_eq!(app.child_tabs.active, Some(0));
    let parent = app.last_hits.child_tab_hits[0].0;
    click_at(&mut app, parent.x, parent.y);
    assert!(app.child_tabs.current().is_none());
    assert_eq!(app.transcript.session_id.as_deref(), Some("bot_alpha"));
}

/// 【侧边栏】【验证投递回执】迟到回执只能清空原目标的未修改草稿，失败保留原文
#[test]
fn child_send_ack_is_scoped_to_request_and_draft() {
    let (mut app, worker, _) = bot_sidebar();
    click_row(&mut app, worker);
    app.handle_paste("复查".into());
    app.child_tabs.current_mut().unwrap().pending_send = Some(1);
    app.finish_child_send("beta", "w-1", Some(1), "复查", true, String::new());
    app.finish_child_send("alpha", "w-2", Some(1), "复查", true, String::new());
    app.finish_child_send("alpha", "w-1", Some(2), "复查", true, String::new());
    assert_eq!(app.child_tabs.current().unwrap().pending_send, Some(1));
    app.finish_child_send("alpha", "w-1", Some(1), "复查", false, "忙碌".into());
    assert_eq!(app.child_tabs.current().unwrap().editor.text(), "复查");
    app.child_tabs.current_mut().unwrap().pending_send = Some(2);
    app.handle_paste("补充".into());
    app.finish_child_send("alpha", "w-1", Some(2), "复查", true, String::new());
    assert_eq!(app.child_tabs.current().unwrap().editor.text(), "复查补充");
    app.child_tabs.current_mut().unwrap().pending_send = Some(3);
    app.select_child_tab(None);
    app.finish_child_send("alpha", "w-1", Some(3), "复查补充", true, String::new());
    assert!(app.child_tabs.tabs[0].editor.is_empty());
    assert_eq!(app.editor.text(), "未发送的主会话草稿");
}

/// 【侧边栏】【验证只读状态】移除 Worker 后隐藏输入区并阻止按键落入主会话
#[test]
fn removed_worker_is_read_only() {
    let (mut app, worker, _) = bot_sidebar();
    click_row(&mut app, worker);
    app.apply_child_snapshot(ChildSnapshot {
        generation: app.child_tabs.generation,
        result: Ok(None),
    });
    app.handle_paste("忽略".into());
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    let mut term = Terminal::new(TestBackend::new(80, 24)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    assert!(buffer_text(&term).contains("只读"));
    assert!(app.child_tabs.current().unwrap().editor.is_empty());
    assert_eq!(app.editor.text(), "未发送的主会话草稿");
}

/// 【侧边栏】【子会话快捷键】无参数，验证子标签独立搜索与退出确认不影响主会话草稿，无返回值。
#[test]
fn worker_history_and_ctrl_c_stay_in_the_child_view() {
    let (mut app, worker, _) = bot_sidebar();
    click_row(&mut app, worker);
    let editor = &mut app.child_tabs.current_mut().unwrap().editor;
    editor.set_text("检查任务");
    editor.take_and_record();
    editor.set_text("原草稿");
    app.handle_key(KeyEvent::new(KeyCode::Char('h'), KeyModifiers::CONTROL));
    app.handle_paste("任务".into());
    assert_eq!(app.picker.as_ref().unwrap().filtered().len(), 1);
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(app.child_tabs.current().unwrap().editor.text(), "检查任务");
    app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    assert_eq!(app.child_tabs.current().unwrap().editor.text(), "原草稿");
    app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
    assert_eq!(
        app.picker.as_ref().unwrap().kind,
        crate::ui::overlay::PickerKind::Quit
    );
    app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert_eq!(app.child_tabs.current().unwrap().editor.text(), "原草稿");
    app.handle_key(KeyEvent::new(KeyCode::Char('h'), KeyModifiers::CONTROL));
    app.select_child_tab(None);
    assert!(app.picker.is_none());
    assert_eq!(app.editor.text(), "未发送的主会话草稿");
}

/// 【终端会话】【子标签同步】刷新快照后保持工具展开，点击待办不触发主会话工具
#[test]
fn worker_refresh_preserves_expanded_tool_and_inbox_entry() {
    let (mut app, worker, _) = bot_sidebar();
    click_row(&mut app, worker);
    app.personal_live.pending_inbox_count = 2;
    app.handle_daemon_attach_event(snapshot(app.child_tabs.generation, "bot_alpha"));
    let mut term = Terminal::new(TestBackend::new(100, 35)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    assert!(
        buffer_text(&term).contains("git status"),
        "{}",
        buffer_text(&term)
    );
    let tr = &app.child_tabs.current().unwrap().transcript;
    let id = tr
        .entries
        .iter()
        .find(|e| matches!(e.kind, crate::transcript::EntryKind::Tool { .. }))
        .unwrap()
        .id;
    let row = app
        .last_hits
        .body_rows
        .iter()
        .find(|(_, entry, toggle, _)| *entry == id && *toggle)
        .unwrap()
        .0;
    let x = app.last_hits.body.x + 1;
    click_at(&mut app, x, row);
    app.handle_daemon_attach_event(snapshot(app.child_tabs.generation, "bot_alpha"));
    term.draw(|f| app.render(f)).unwrap();
    assert!(
        buffer_text(&term).contains("worker-detail-output"),
        "{}",
        buffer_text(&term)
    );
    assert!(app.build_sidebar_workers().iter().any(|w| w.is_current));
    let rect = app.last_hits.footer.personal_inbox;
    assert!(rect.width > 0);
    let dir = std::env::temp_dir().join(format!("sai-child-hub-{}", std::process::id()));
    use sai_core::kernel::personal::{BotRuntimeScheduler, BotStore, InboxStore, SecretsBroker};
    app.personal_live.test_scheduler = Some(BotRuntimeScheduler::new(
        BotStore::new(dir.clone()),
        InboxStore::new(dir.join("inbox.json")),
        SecretsBroker::new(dir.join("secrets")),
    ));
    click_at(&mut app, rect.x, rect.y);
    assert_eq!(
        app.personal_hub.as_ref().unwrap().active_tab,
        crate::personal::PersonalTab::Inbox
    );
    assert!(app.child_tabs.current().is_some());
    let _ = std::fs::remove_dir_all(dir);
}

/// 【子会话】【交互回归】验证审批、模型与思考等级都绑定子标签，父会话状态保持独立
#[test]
fn worker_approval_and_model_controls_are_live_and_session_scoped() {
    use crate::ui::overlay::PickerKind;
    use sai_core::acp::{ConfigChoice, ConfigOption, PermissionOption, PermissionRequest};
    let (mut app, worker, _) = bot_sidebar();
    click_row(&mut app, worker);
    let mut term = Terminal::new(TestBackend::new(132, 42)).unwrap();
    let DaemonAttachEvent::ChildSnapshot(mut update) =
        snapshot(app.child_tabs.generation, "bot_alpha")
    else {
        unreachable!()
    };
    let detail = update.result.as_mut().unwrap().as_mut().unwrap();
    detail.summary.status = "waiting_permission".into();
    detail.pending_permission = Some(PermissionRequest {
        rpc_id: serde_json::json!(13),
        session_id: "sess-w1-live".into(),
        tool_call_id: "pending".into(),
        title: "Bash".into(),
        kind: "execute".into(),
        raw_input: Some(serde_json::json!({"command":"sleep 120"})),
        audit_escalation: None,
        options: ["allow_once", "reject_once"]
            .into_iter()
            .map(|s| PermissionOption {
                option_id: s.into(),
                name: s.into(),
                kind: s.into(),
            })
            .collect(),
    });
    let mut parent = detail.pending_permission.clone().unwrap();
    parent.rpc_id = serde_json::json!(98);
    parent.title = "parent command".into();
    app.permission = Some((parent, 1));
    detail.config_options = [("model", "WorkerModel"), ("thought_level", "High")]
        .into_iter()
        .map(|(key, name)| ConfigOption {
            id: format!("custom_{key}"),
            category: key.into(),
            name: key.into(),
            current_value: "v1".into(),
            options: vec![ConfigChoice {
                value: "v1".into(),
                name: name.into(),
                description: "child only".into(),
            }],
        })
        .collect();
    app.apply_child_snapshot(*update);
    term.draw(|f| app.render(f)).unwrap();
    let body = buffer_text(&term);
    for text in ["sleep 120", "git status", "WorkerModel", "High"] {
        assert!(body.contains(text), "{body}");
    }
    assert!(!body.contains("parent command"));
    let option = app.last_hits.overlay.permission.options[0].0;
    click_at(&mut app, option.x + 1, option.y);
    assert!(
        app.toast
            .as_ref()
            .is_some_and(|(m, ..)| m.contains("未连接当前 Bot"))
    );
    assert_eq!(app.permission.as_ref().unwrap().0.rpc_id, 98);
    assert_eq!(app.permission.as_ref().unwrap().1, 1);
    app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    assert_eq!(
        app.child_tabs
            .current()
            .unwrap()
            .controls
            .permission
            .as_ref()
            .unwrap()
            .1,
        1
    );
    for (model, kind) in [(true, PickerKind::Model), (false, PickerKind::Effort)] {
        term.draw(|f| app.render(f)).unwrap();
        let hits = &app.last_hits.footer;
        let button = if model { hits.model } else { hits.effort };
        assert!(button.width > 0);
        click_at(&mut app, button.x + 1, button.y);
        assert!(app.picker.as_ref().is_some_and(|p| p.kind == kind));
        term.draw(|f| app.render(f)).unwrap();
        assert!(buffer_text(&term).contains("child only"));
        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    }
    assert_eq!(app.editor.text(), "未发送的主会话草稿");
}

/// 【TUI】【子会话上下文】无参数，验证查看 Worker 明细只读取子会话并保留主会话草稿，无返回值。
#[test]
fn context_inspector_stays_in_active_worker() {
    let (mut app, worker, _) = bot_sidebar();
    click_row(&mut app, worker);
    app.handle_daemon_attach_event(snapshot(app.child_tabs.generation, "bot_alpha"));
    app.transcript.push_user("主会话独有内容".into(), vec![]);
    app.transcript.context_window = 256_000;
    app.handle_paste("/ctx info".into());
    app.handle_key(KeyCode::Enter.into());
    let mut term = Terminal::new(TestBackend::new(112, 24)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let view = app.context_inspector.as_ref().expect("子会话上下文面板");
    assert!(view.owner.child.is_some());
    assert_ne!(view.report.capacity, 256_000);
    let items = &view.report.items;
    assert!(items.iter().any(|i| i.text == "worker-detail-output"));
    assert!(items.iter().all(|i| !i.text.contains("主会话独有内容")));
    app.handle_key(KeyCode::Char('q').into());
    assert!(app.child_tabs.current().unwrap().editor.is_empty());
    assert_eq!(app.editor.text(), "未发送的主会话草稿");
}
