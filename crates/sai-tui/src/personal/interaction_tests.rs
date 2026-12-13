//! 【个人助手】【交互回归】验证运行中会话、收件箱与控制中心之间的鼠标路由。

use super::*;
use crate::app::App;
use crate::personal::hits::Action;
use crossterm::event::{
    MouseButton::Left,
    MouseEvent,
    MouseEventKind::{self, Down, ScrollDown, Up},
};
use ratatui::layout::Rect;
use sai_core::kernel::personal::{
    InboxOption, InboxResolutionKind, NeedsYouItem, NeedsYouKind, NeedsYouStatus,
};

/// 【个人助手】【测试数据】按请求 payload 生成属于测试 Bot 的待处理项
fn request(payload: NeedsYouKind) -> NeedsYouItem {
    NeedsYouItem {
        id: String::new(),
        bot_id: "studio".into(),
        bot_name: "Studio".into(),
        title: "选择检查范围".into(),
        detail: "只检查本次改动，还是检查整个工作区？".into(),
        payload,
        created_at: Utc::now(),
        session_id: None,
        routine_id: None,
        expires_at: None,
        status: NeedsYouStatus::Pending,
        resolution: None,
    }
}

/// 【个人助手】【模拟鼠标】将 kind 发送到 app 上指定的 rect
fn send(app: &mut App, rect: Rect, kind: MouseEventKind) {
    assert!(!rect.is_empty());
    app.handle_mouse(MouseEvent {
        kind,
        column: rect.x + rect.width / 2,
        row: rect.y,
        modifiers: KeyModifiers::NONE,
    });
}

/// 【个人助手】【模拟点击】单击 app 中目标区域 rect
fn click(app: &mut App, rect: Rect) {
    send(app, rect, Down(Left));
    send(app, rect, Up(Left));
}

/// 【个人助手】【查找按钮】从 app 最近一帧取得 action 对应坐标
fn target(app: &App, action: Action) -> Rect {
    app.last_hits
        .personal_hub
        .targets
        .iter()
        .find(|t| t.1 == action)
        .unwrap_or_else(|| panic!("缺少操作 {action:?}"))
        .0
}

/// 【个人助手】【底栏跳转】验证运行中会话、问题回复、按下后刷新和草稿隔离
#[test]
fn running_bot_inbox_clicks_respect_questions_and_snapshot_changes() {
    let dir = temp_tui_personal_dir("inbox-mouse");
    let sched = make_scheduler(&dir);
    sched
        .bots
        .create_bot(
            BotConfig::new_safe("studio", "Studio", "代码助手").unwrap(),
            "检查项目",
            "记忆",
        )
        .unwrap();
    let question = sched
        .inbox
        .enqueue(request(NeedsYouKind::Question {
            options: vec![InboxOption {
                id: "changes".into(),
                label: "本次改动".into(),
                primary: true,
            }],
        }))
        .unwrap();
    let mut app = App::new(None, dir.to_string_lossy().into_owned(), None, true, false);
    app.personal_live.test_scheduler = Some(sched.clone());
    app.personal_live.pending_inbox_count = 1;
    app.active_bot = Some(("studio".into(), "Studio".into()));
    app.transcript.session_id = Some("bot_studio".into());
    app.busy = true;
    app.editor.set_text("保留聊天草稿");
    let mut terminal = Terminal::new(TestBackend::new(96, 24)).unwrap();
    terminal.draw(|f| app.render(f)).unwrap();
    let inbox = app.last_hits.footer.personal_inbox;
    click(&mut app, inbox);
    assert_eq!(
        app.personal_hub.as_ref().unwrap().active_tab,
        PersonalTab::Inbox
    );
    terminal.draw(|f| app.render(f)).unwrap();
    assert!(
        !app.last_hits
            .personal_hub
            .targets
            .iter()
            .any(|t| t.1 == Action::Key(KeyCode::Char('a')))
    );
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    app.handle_paste("单独回复".into());
    terminal.draw(|f| app.render(f)).unwrap();
    assert!(app.last_hits.personal_hub.cursor.is_some());
    let cancel = target(&app, Action::Key(KeyCode::Esc));
    click(&mut app, cancel);
    terminal.draw(|f| app.render(f)).unwrap();
    let option = target(&app, Action::Answer(0));
    send(&mut app, option, Down(Left));
    sched
        .enqueue_look_around_suggestion("studio", "Studio", "新建议", "核查", None)
        .unwrap();
    app.personal_hub.as_mut().unwrap().refresh();
    terminal.draw(|f| app.render(f)).unwrap();
    send(&mut app, option, Up(Left));
    assert_eq!(sched.inbox.list_pending_now(None).unwrap().len(), 2);
    let option = target(&app, Action::Answer(0));
    click(&mut app, option);
    let resolved = sched
        .inbox
        .get(&question.id)
        .unwrap()
        .unwrap()
        .resolution
        .unwrap()
        .kind;
    assert_eq!(
        resolved,
        InboxResolutionKind::Answer {
            option_id: Some("changes".into()),
            text: "本次改动".into()
        }
    );
    assert_eq!(app.personal_live.pending_inbox_count, 1);
    terminal.draw(|f| app.render(f)).unwrap();
    let chat = target(&app, Action::Key(KeyCode::Char('c')));
    click(&mut app, chat);
    assert!(app.personal_hub.is_none());
    assert_eq!(app.editor.text(), "保留聊天草稿");
    assert!(app.busy);
    terminal.draw(|f| app.render(f)).unwrap();
    let bots = app.last_hits.footer.personal_bots;
    click(&mut app, bots);
    assert_eq!(
        app.personal_hub.as_ref().unwrap().active_tab,
        PersonalTab::Bots
    );
    let _ = std::fs::remove_dir_all(dir);
}

/// 【个人助手】【窄屏滚动】验证滚动、选择和切换页面不等同于批准
#[test]
fn compact_list_tracks_selection_and_only_explicit_buttons_resolve() {
    let dir = temp_tui_personal_dir("compact");
    let sched = make_scheduler(&dir);
    for n in 0..12 {
        let mut item = request(NeedsYouKind::Approval {
            tool_name: "Bash".into(),
            target_summary: "git status".into(),
            irreversible: None,
        });
        item.title = format!("核对改动 {n}");
        item.detail = "待核对的工作区文件\n".repeat(30);
        sched.inbox.enqueue(item).unwrap();
    }
    let mut app = App::new(None, dir.to_string_lossy().into_owned(), None, true, false);
    app.personal_hub = Some(PersonalHubState::open_with_scheduler(
        sched.clone(),
        PersonalTab::Bots,
    ));
    let mut term = Terminal::new(TestBackend::new(48, 16)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let inbox = target(&app, Action::Key(KeyCode::Char('2')));
    click(&mut app, inbox);
    for _ in 0..15 {
        term.draw(|f| app.render(f)).unwrap();
        let list = app.last_hits.personal_hub.list;
        send(&mut app, list, ScrollDown);
    }
    term.draw(|f| app.render(f)).unwrap();
    let selected = target(&app, Action::Select(11));
    click(&mut app, selected);
    let detail = app.last_hits.personal_hub.detail;
    send(&mut app, detail, ScrollDown);
    let state = app.personal_hub.as_ref().unwrap();
    assert!(state.detail_scroll > 0);
    assert_eq!(state.inbox_items.len(), 12);
    let id = state.inbox_items[11].id.clone();
    let deny = target(&app, Action::Key(KeyCode::Char('d')));
    click(&mut app, deny);
    assert!(matches!(
        sched
            .inbox
            .get(&id)
            .unwrap()
            .unwrap()
            .resolution
            .unwrap()
            .kind,
        InboxResolutionKind::Deny { .. }
    ));
    assert_eq!(app.personal_live.pending_inbox_count, 11);
    let _ = std::fs::remove_dir_all(dir);
}

/// 【个人助手】【原生工具回放】验证主会话默认展示完整工具入口，并允许收起和再次打开
#[test]
fn bot_tool_output_opens_in_place_after_a_completed_turn() {
    let mut app = App::new(None, "/tmp".into(), None, false, false);
    app.active_bot = Some(("studio".into(), "Studio".into()));
    app.transcript.session_id = Some("bot_studio".into());
    app.transcript.push_user("检查仓库".into(), vec![]);
    let tool = app.transcript.upsert_tool(
        "cmd".into(),
        Some("Bash".into()),
        Some("git status".into()),
        Some("execute".into()),
        Some("completed".into()),
        Some(serde_json::json!({"command":"git status"})),
        Some("bot-detail-output".into()),
        vec![],
    );
    app.transcript.append_assistant("检查完成。");
    app.transcript.collapse_completed_turns();
    assert!(!app.transcript.active_turn_folds().is_empty());
    let mut term = Terminal::new(TestBackend::new(90, 26)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let y = app
        .last_hits
        .body_rows
        .iter()
        .find(|(_, id, toggle, _)| *id == tool && *toggle)
        .unwrap()
        .0;
    click(&mut app, Rect::new(5, y, 1, 1));
    term.draw(|f| app.render(f)).unwrap();
    let text = term
        .backend()
        .buffer()
        .content
        .iter()
        .map(|cell| cell.symbol())
        .collect::<String>();
    assert!(text.contains("bot-detail-output"), "{text}");
    let y = *app.last_hits.turn_fold_rows.keys().max().unwrap();
    let anchor = app.last_hits.turn_fold_rows[&y];
    click(&mut app, Rect::new(5, y, 1, 1));
    term.draw(|f| app.render(f)).unwrap();
    assert!(app.transcript.is_turn_fold_collapsed(anchor));
    // 1. 折叠后保留间隔行，工具按钮与输出正文必须同时消失
    assert!(
        !app.last_hits
            .body_rows
            .iter()
            .any(|(_, id, clickable, _)| *id == tool && *clickable)
    );
    let text = term
        .backend()
        .buffer()
        .content
        .iter()
        .map(|cell| cell.symbol())
        .collect::<String>();
    assert!(!text.contains("bot-detail-output"));
    let y = *app.last_hits.turn_fold_rows.keys().next().unwrap();
    click(&mut app, Rect::new(5, y, 1, 1));
    term.draw(|f| app.render(f)).unwrap();
    assert!(
        app.last_hits
            .body_rows
            .iter()
            .any(|(_, id, clickable, _)| *id == tool && *clickable)
    );
}

/// 【个人助手】【底栏点击】验证跨刷新点击、档案排版和新建时取消，使用隔离目录
#[test]
fn bot_controls_survive_live_ticks_and_render_rich_profiles() {
    for width in [48, 122] {
        let dir = temp_tui_personal_dir("bot-controls");
        let scheduler = make_scheduler(&dir);
        scheduler
            .bots
            .create_bot(
                BotConfig::new_safe("studio", "Studio", "").unwrap(),
                "## 角色标题\n\n- **检查工作区**",
                "记住 `sample.txt`",
            )
            .unwrap();
        let mut app = App::new(None, dir.to_string_lossy().into_owned(), None, true, false);
        app.personal_live.test_scheduler = Some(scheduler);
        app.show_personal_tab(PersonalTab::Bots);
        let mut term = Terminal::new(TestBackend::new(width, 42)).unwrap();
        term.draw(|f| app.render(f)).unwrap();
        let text = term
            .backend()
            .buffer()
            .content
            .iter()
            .map(|c| c.symbol().trim())
            .collect::<String>();
        for word in ["角色标题", "检查工作区", "sample.txt"] {
            assert!(text.contains(word), "{text}");
        }
        for word in ["##角色标题", "**检查工作区", "回滚记忆", "`sample.txt`"] {
            assert!(!text.contains(word), "{text}");
        }
        for key in [
            KeyCode::Char('m'),
            KeyCode::Char(' '),
            KeyCode::Char('n'),
            KeyCode::Esc,
        ] {
            let rect = target(&app, Action::Key(key));
            send(&mut app, rect, Down(Left));
            app.personal_hub.as_mut().unwrap().refresh();
            term.draw(|f| app.render(f)).unwrap();
            send(&mut app, rect, Up(Left));
            term.draw(|f| app.render(f)).unwrap();
        }
        let state = app.personal_hub.as_ref().unwrap();
        assert_eq!(
            state.bots[0].config.permission_mode,
            BotPermissionMode::AcceptEdits
        );
        assert!(!state.bots[0].config.enabled);
        assert_eq!(
            state.prompt,
            crate::personal::state::PersonalPromptMode::None
        );
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// 【子会话】【角标回归】无参数，验证跨端回执后及时清空角标，旧计数不能覆盖新结果
#[tokio::test]
async fn remote_review_updates_count_immediately() {
    let dir = temp_tui_personal_dir("remote-review");
    let scheduler = make_scheduler(&dir);
    let item = scheduler
        .inbox
        .enqueue(request(NeedsYouKind::Approval {
            tool_name: "worker_permission".into(),
            target_summary: "test".into(),
            irreversible: None,
        }))
        .unwrap();
    let mut app = App::new(None, dir.to_string_lossy().into_owned(), None, true, false);
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    app.personal_live.test_scheduler = Some(scheduler.clone());
    app.personal_live.daemon_tx = Some(tx);
    app.refresh_review_count();
    let old = rx.recv().await.unwrap();
    app.refresh_review_count();
    app.handle_daemon_attach_event(rx.recv().await.unwrap());
    assert_eq!(app.personal_live.pending_inbox_count, 1);
    scheduler
        .inbox
        .resolve(&item.id, InboxResolutionKind::ApproveOnce, "wechat")
        .unwrap();
    app.handle_acp_event(sai_core::acp::AcpEvent::PermissionResolved {
        session_id: "bot_studio".into(),
        rpc_id: "bot_review_test".into(),
    });
    app.handle_daemon_attach_event(rx.recv().await.unwrap());
    app.handle_daemon_attach_event(old);
    assert_eq!(app.personal_live.pending_inbox_count, 0);
    let _ = std::fs::remove_dir_all(dir);
}
