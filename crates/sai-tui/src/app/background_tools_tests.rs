//! 【终端】【工具转后台测试】验证命令、快捷键、会话隔离与状态提示。

use super::*;
use crate::acp::SessionUpdate;
use crate::app::QueuedMode;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{Terminal, backend::TestBackend};
use tokio::sync::mpsc;

const ALT_B: KeyEvent = KeyEvent::new(KeyCode::Char('b'), KeyModifiers::ALT);

/// 【终端】【测试会话】返回正在搜索的主会话和接收内核命令的通道。
fn searching_app() -> (App, mpsc::UnboundedReceiver<AcpCommand>) {
    let (tx, rx) = mpsc::unbounded_channel();
    let mut app = App::new(
        Some(BackendHandle::dummy_for_test(tx)),
        "/tmp".into(),
        None,
        false,
        false,
    );
    app.connecting = false;
    app.busy = true;
    app.queued_mode = QueuedMode::Queue;
    app.transcript.session_id = Some("main-search".into());
    app.handle_session_update(SessionUpdate::ToolCall {
        call_id: "search".into(),
        name: "web_search".into(),
        title: "搜索文档".into(),
        kind: "search".into(),
        status: "in_progress".into(),
        raw_input: None,
        output: None,
        diffs: vec![],
        images: vec![],
    });
    (app, rx)
}

/// 【终端】【请求断言】验证通道 rx 只收到一次当前主会话的移交请求。
fn assert_request(rx: &mut mpsc::UnboundedReceiver<AcpCommand>) {
    assert!(
        matches!(rx.try_recv(), Ok(AcpCommand::SetConfigOption { session_id, config_id, value })
        if session_id == "main-search" && config_id == "__background_tool__" && value.is_empty())
    );
    assert!(rx.try_recv().is_err());
}

/// 【终端】【命令兼容】验证搜索期间 `/bg` 仍切换背景，Ctrl+B 仍切换侧边栏。
#[test]
fn bg_and_ctrl_b_keep_display_controls() {
    let (mut app, mut rx) = searching_app();
    let background = crate::theme::paint_bg();
    let sidebar = app.show_sidebar;
    app.editor.set_text("/bg");
    let menu = app.active_completion_menu().unwrap();
    assert!(menu.items.iter().any(|item| item.label == "/bg"));
    app.completion_selected = menu
        .items
        .iter()
        .position(|item| item.label == "/bg-tools")
        .unwrap();
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert_ne!(crate::theme::paint_bg(), background);
    app.handle_key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::CONTROL));
    assert_ne!(app.show_sidebar, sidebar);
    assert!(rx.try_recv().is_err() && app.queued_messages.is_empty());
}

/// 【终端】【即时命令】验证回车提交完整命令时不改动原队列，也不提前标记工具状态。
#[test]
fn slash_command_bypasses_queue() {
    let (mut app, mut rx) = searching_app();
    app.submit_text("稍后处理".into());
    app.editor.set_text("/bg-tools");
    let menu = app.active_completion_menu().unwrap();
    assert!(
        menu.items
            .iter()
            .any(|item| item.label == "/bg-tools" && item.description.contains("Alt+B"))
    );
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert_request(&mut rx);
    assert_eq!(app.queued_messages.len(), 1);
    assert_eq!(app.queued_messages[0].text, "稍后处理");
    assert!(app.busy && app.editor.is_empty() && app.background.has_backgroundable_tool());
}

/// 【终端】【提示断言】按给定宽度 width 绘制 app 并返回是否展示移交快捷键。
fn shows_shortcut(app: &mut App, width: u16) -> bool {
    let mut term = Terminal::new(TestBackend::new(width, 24)).unwrap();
    term.draw(|frame| app.render(frame)).unwrap();
    term.backend()
        .buffer()
        .content
        .iter()
        .map(|cell| cell.symbol())
        .collect::<String>()
        .contains("Alt+B")
}

/// 【终端】【快捷键】验证草稿保护、窄屏提示和无名称后台确认。
#[test]
fn shortcut_and_hint_follow_editor_and_tool_state() {
    let (mut app, mut rx) = searching_app();
    app.editor.set_text("草稿");
    app.handle_key(ALT_B);
    assert_eq!(app.editor.text(), "草稿");
    assert!(rx.try_recv().is_err());
    assert!(!shows_shortcut(&mut app, 100));
    app.editor.clear();
    assert!(!shows_shortcut(&mut app, 48));
    assert!(shows_shortcut(&mut app, 100));
    app.handle_key(ALT_B);
    assert_request(&mut rx);
    app.handle_session_update(SessionUpdate::ToolCallUpdate {
        call_id: "search".into(),
        name: None,
        title: None,
        kind: None,
        status: None,
        raw_input: Some(serde_json::json!({"background":true})),
        output: None,
        diffs: vec![],
        images: vec![],
    });
    assert!(app.background.has_running());
    assert!(!shows_shortcut(&mut app, 100));
    app.handle_key(ALT_B);
    app.submit_text("/bg-tools".into());
    assert!(rx.try_recv().is_err() && app.queued_messages.is_empty());
}

/// 【终端】【会话隔离】验证不支持的会话或错误参数不会下发指令或排队。
#[test]
fn rejects_other_sessions_and_arguments() {
    let (mut app, mut rx) = searching_app();
    app.submit_text("/bg-tools search".into());
    app.primary_host.is_builtin = false;
    app.handle_key(ALT_B);
    app.submit_text("/bg-tools".into());
    app.primary_host.is_builtin = true;
    app.active_backend_id = 1;
    app.submit_text("/bg-tools".into());
    app.active_backend_id = 0;
    app.active_bot = Some(("alpha".into(), "Alpha".into()));
    app.submit_text("/bg-tools".into());
    app.active_bot = None;
    app.child_tabs.active = Some(0);
    app.submit_text("/bg-tools".into());
    app.child_tabs.active = None;
    app.connecting = true;
    app.submit_text("/bg-tools".into());
    assert!(rx.try_recv().is_err());
    assert!(app.queued_messages.is_empty());
}
