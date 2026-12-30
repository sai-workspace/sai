//! 【会话管理】【TUI 删除流程】验证 /sessions 面板、删除二次确认、冷会话文件删除与活跃会话拒绝。

use std::path::{Path, PathBuf};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::Terminal;
use ratatui::backend::TestBackend;

use crate::acp::SessionSummary;
use crate::app::App;
use crate::i18n::UiLang;
use crate::kernel::session::{SessionTree, jsonl_store::JsonlSessionStore};
use crate::session_discovery::DiscoveryRoots;
use crate::theme::{self, ThemePreset};
use crate::ui::overlay::{PickerKind, ResumeScope};

use super::picker_sessions::set_test_delete_roots;

/// 【测试辅助】【隔离清理】测试结束时重置删除根目录并清理临时会话目录。
struct TestGuard {
    root: PathBuf,
}

impl Drop for TestGuard {
    fn drop(&mut self) {
        set_test_delete_roots(None);
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// 【测试辅助】【会话夹具】在指定目录 root 下写入 ID 为 id 的内置 JSONL 会话文件并返回路径。
fn create_session(root: &Path, id: &str) -> PathBuf {
    let store = JsonlSessionStore::new(root.to_path_buf());
    let mut tree = SessionTree::new("/workspace/project".into(), None);
    tree.header.id = id.to_string();
    store.create(&tree).expect("create session fixture")
}

/// 【测试辅助】【会话摘要】构造指定 ID、标题与时间的会话摘要。
fn summary(id: &str, title: &str, updated_at: &str) -> SessionSummary {
    SessionSummary {
        session_id: id.to_string(),
        cwd: "/workspace/project".into(),
        title: title.to_string(),
        updated_at: updated_at.to_string(),
        backend: "builtin".into(),
        parent_session_id: None,
    }
}

/// 【测试辅助】【键事件】构造无修饰键按键事件。
fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

/// 【测试辅助】【选择条目】在会话选择器中按会话 ID 定位并选中对应条目。
fn select_session(app: &mut App, session_id: &str) {
    let picker = app.picker.as_mut().expect("session picker open");
    let pos = picker
        .filtered()
        .iter()
        .position(|(_, item)| item.id == session_id)
        .unwrap_or_else(|| panic!("session {session_id} not in picker"));
    picker.selected = pos;
}

/// 【会话管理】【删除确认】无参数，验证冷会话经删除确认后同时移除文件与列表项，无返回值。
#[test]
fn sessions_picker_deletes_cold_session_after_confirmation() {
    theme::init(ThemePreset::MiyuLavender, true);
    let root = std::env::temp_dir().join(format!("sai-tui-sessions-{:x}", rand::random::<u64>()));
    let _guard = TestGuard { root: root.clone() };
    set_test_delete_roots(Some(DiscoveryRoots {
        builtin_sessions: Some(root.clone()),
        ..Default::default()
    }));
    let cold_one = create_session(&root, "cold-session-1");
    let cold_two = create_session(&root, "cold-session-2");

    let mut app = App::new(None, "/workspace/project".into(), None, true, false);
    app.connecting = false;
    app.tool_labels = UiLang::Zh;
    app.transcript.session_id = Some("running-session".into());
    app.recent_sessions = vec![
        summary("cold-session-1", "待删除会话", "2026-01-02T00:00:00+00:00"),
        summary("cold-session-2", "保留会话", "2026-01-03T00:00:00+00:00"),
    ];

    // 1. /sessions 打开会话管理面板并支持 Tab 切换范围与搜索过滤
    app.submit_text("/sessions".into());
    let picker = app.picker.as_ref().expect("picker should open");
    assert_eq!(picker.kind, PickerKind::Sessions);
    assert_eq!(picker.title, "会话管理");
    let initial_scope = picker.scope;
    app.handle_picker_key(key(KeyCode::Tab));
    assert_ne!(app.picker.as_ref().unwrap().scope, initial_scope);
    app.picker.as_mut().unwrap().scope = ResumeScope::CurrentDir;

    // 2. Delete 进入删除确认态，n 取消后文件保持不变
    select_session(&mut app, "cold-session-1");
    app.handle_picker_key(key(KeyCode::Delete));
    assert_eq!(
        app.picker.as_ref().unwrap().pending_delete.as_deref(),
        Some("cold-session-1")
    );
    app.handle_picker_key(key(KeyCode::Char('n')));
    assert!(app.picker.as_ref().unwrap().pending_delete.is_none());
    assert!(cold_one.exists() && cold_two.exists());

    // 3. Ctrl+D 再次进入确认态，Enter 确认后删除目标文件并刷新列表
    app.handle_picker_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL));
    assert_eq!(
        app.picker.as_ref().unwrap().pending_delete.as_deref(),
        Some("cold-session-1")
    );
    app.handle_picker_key(key(KeyCode::Enter));
    assert!(app.picker.is_some(), "picker should stay open after delete");
    assert!(!cold_one.exists(), "deleted session file should be removed");
    assert!(cold_two.exists(), "other session file must be kept");
    assert!(
        app.recent_sessions
            .iter()
            .all(|item| item.session_id != "cold-session-1")
    );
    assert!(
        app.picker
            .as_ref()
            .unwrap()
            .items
            .iter()
            .all(|item| item.id != "cold-session-1")
    );
    let (toast, error, _) = app.toast.clone().expect("delete success toast");
    assert!(!error && toast.contains("已删除会话"), "{toast}");
}

/// 【会话管理】【批量删除】验证 Space、筛选中的 Ctrl+Space、Ctrl+A 和批量确认完整流程。
#[test]
fn sessions_picker_multiselects_filtered_history_and_deletes_as_a_batch() {
    theme::init(ThemePreset::MiyuLavender, true);
    let root = std::env::temp_dir().join(format!("sai-tui-sessions-{:x}", rand::random::<u64>()));
    let _guard = TestGuard { root: root.clone() };
    set_test_delete_roots(Some(DiscoveryRoots {
        builtin_sessions: Some(root.clone()),
        ..Default::default()
    }));
    let cold_one = create_session(&root, "cold-session-1");
    let cold_two = create_session(&root, "cold-session-2");

    let mut app = App::new(None, "/workspace/project".into(), None, true, false);
    app.connecting = false;
    app.tool_labels = UiLang::Zh;
    app.transcript.session_id = Some("running-session".into());
    app.recent_sessions = vec![
        summary("running-session", "活跃会话", "2026-01-04T00:00:00+00:00"),
        summary("cold-session-1", "待删除一", "2026-01-02T00:00:00+00:00"),
        summary("cold-session-2", "待删除二", "2026-01-03T00:00:00+00:00"),
    ];
    app.submit_text("/sessions".into());

    // 1. 点击第一条冷历史会话行切换多选背景，且仍留在管理器中
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).expect("创建测试终端");
    terminal
        .draw(|frame| app.render(frame))
        .expect("绘制管理器");
    let cold_one_index = app
        .picker
        .as_ref()
        .unwrap()
        .filtered()
        .iter()
        .position(|(_, item)| item.id == "cold-session-1")
        .expect("第一条冷会话应显示在列表中");
    let row = app
        .last_hits
        .overlay
        .picker
        .items
        .iter()
        .find(|(_, index)| *index == cold_one_index)
        .expect("冷历史会话应有整行热区")
        .0;
    let row_col = row.x + row.width / 2;
    let row_row = row.y;
    for kind in [
        MouseEventKind::Down(MouseButton::Left),
        MouseEventKind::Up(MouseButton::Left),
    ] {
        app.handle_mouse(MouseEvent {
            kind,
            column: row_col,
            row: row_row,
            modifiers: KeyModifiers::NONE,
        });
    }
    assert_eq!(app.picker.as_ref().unwrap().kind, PickerKind::Sessions);
    assert!(
        app.picker
            .as_ref()
            .unwrap()
            .selected_session_ids
            .contains("cold-session-1")
    );

    // 2. 空筛选下按 Space 取消后重新勾选第一条冷历史会话
    select_session(&mut app, "cold-session-1");
    app.handle_picker_key(key(KeyCode::Char(' ')));
    assert!(
        !app.picker
            .as_ref()
            .unwrap()
            .selected_session_ids
            .contains("cold-session-1")
    );
    app.handle_picker_key(key(KeyCode::Char(' ')));
    assert!(
        app.picker
            .as_ref()
            .unwrap()
            .selected_session_ids
            .contains("cold-session-1")
    );

    // 3. 搜索第二条会话后按 Ctrl+Space 勾选，Ctrl+A 只切换当前筛选结果
    for ch in "cold-session-2".chars() {
        app.handle_picker_key(key(KeyCode::Char(ch)));
    }
    assert_eq!(app.picker.as_ref().unwrap().query, "cold-session-2");
    app.handle_picker_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::CONTROL));
    assert_eq!(
        app.picker.as_ref().unwrap().selected_session_ids.len(),
        2,
        "筛选勾选应保留此前已选会话"
    );
    app.handle_picker_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL));
    assert!(
        !app.picker
            .as_ref()
            .unwrap()
            .selected_session_ids
            .contains("cold-session-2")
    );
    app.handle_picker_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL));

    // 4. 删除确认列出两个目标，取消不改文件，再次确认后只移除两条冷会话
    app.handle_picker_key(key(KeyCode::Delete));
    let picker = app.picker.as_ref().unwrap();
    assert_eq!(picker.pending_delete_many.len(), 2);
    assert!(
        picker
            .pending_delete_many
            .iter()
            .any(|id| id == "cold-session-1")
    );
    assert!(
        picker
            .pending_delete_many
            .iter()
            .any(|id| id == "cold-session-2")
    );
    app.handle_picker_key(key(KeyCode::Char('n')));
    assert!(app.picker.as_ref().unwrap().pending_delete_many.is_empty());
    assert!(cold_one.exists() && cold_two.exists());

    app.handle_picker_key(key(KeyCode::Delete));
    app.handle_picker_key(key(KeyCode::Enter));
    assert!(!cold_one.exists() && !cold_two.exists());
    assert!(
        app.picker
            .as_ref()
            .unwrap()
            .items
            .iter()
            .any(|item| { item.id == "running-session" })
    );
    let (toast, error, _) = app.toast.clone().expect("批量删除成功提示");
    assert!(!error && toast.contains("已删除 2 个会话"), "{toast}");
}

/// 【会话管理】【活跃保护】无参数，验证当前活跃会话与并行活跃会话均无法进入删除确认态，无返回值。
#[test]
fn active_session_delete_is_rejected() {
    theme::init(ThemePreset::MiyuLavender, true);
    let root = std::env::temp_dir().join(format!("sai-tui-sessions-{:x}", rand::random::<u64>()));
    let _guard = TestGuard { root: root.clone() };
    set_test_delete_roots(Some(DiscoveryRoots {
        builtin_sessions: Some(root.clone()),
        ..Default::default()
    }));
    let cold = create_session(&root, "cold-session-1");

    let mut app = App::new(None, "/workspace/project".into(), None, true, false);
    app.connecting = false;
    app.tool_labels = UiLang::Zh;
    app.transcript.session_id = Some("running-session".into());
    app.recent_sessions = vec![
        summary(
            "running-session",
            "正在运行的会话",
            "2026-01-04T00:00:00+00:00",
        ),
        summary("cold-session-1", "冷会话", "2026-01-02T00:00:00+00:00"),
    ];
    app.submit_text("/sessions".into());

    // 1. 选中当前活跃会话发起删除应被拒绝并提示
    select_session(&mut app, "running-session");
    app.handle_picker_key(key(KeyCode::Delete));
    assert!(app.picker.as_ref().unwrap().pending_delete.is_none());
    let (toast, error, _) = app.toast.clone().expect("active delete rejection toast");
    assert!(error && toast.contains("无法删除活跃会话"), "{toast}");
    assert!(
        app.recent_sessions
            .iter()
            .any(|s| s.session_id == "running-session")
    );

    // 2. 冷会话可以进入确认态，Esc 取消后恢复普通选择状态
    select_session(&mut app, "cold-session-1");
    app.handle_picker_key(key(KeyCode::Delete));
    assert_eq!(
        app.picker.as_ref().unwrap().pending_delete.as_deref(),
        Some("cold-session-1")
    );
    app.handle_picker_key(key(KeyCode::Esc));
    assert!(app.picker.as_ref().unwrap().pending_delete.is_none());
    assert!(cold.exists());
}

/// 【会话管理】【错误提示】无参数，验证确认删除不存在或已删除会话时保持列表并提示错误，无返回值。
#[test]
fn deleting_missing_session_reports_error() {
    theme::init(ThemePreset::MiyuLavender, true);
    let root = std::env::temp_dir().join(format!("sai-tui-sessions-{:x}", rand::random::<u64>()));
    let _guard = TestGuard { root: root.clone() };
    set_test_delete_roots(Some(DiscoveryRoots {
        builtin_sessions: Some(root.clone()),
        ..Default::default()
    }));

    let mut app = App::new(None, "/workspace/project".into(), None, true, false);
    app.connecting = false;
    app.tool_labels = UiLang::Zh;
    app.transcript.session_id = Some("running-session".into());
    app.recent_sessions = vec![summary(
        "missing-session",
        "不存在的会话",
        "2026-01-02T00:00:00+00:00",
    )];
    app.submit_text("/sessions".into());
    select_session(&mut app, "missing-session");
    app.handle_picker_key(key(KeyCode::Delete));
    app.handle_picker_key(key(KeyCode::Char('Y')));
    assert!(app.picker.is_some());
    assert!(app.picker.as_ref().unwrap().pending_delete.is_none());
    assert_eq!(app.recent_sessions.len(), 1);
    let (toast, error, _) = app.toast.clone().expect("delete failure toast");
    assert!(error && toast.contains("未能删除"), "{toast}");
}

/// 【会话管理】【多选背景】验证常规与透明主题下选中行都有区别于光标行的可见背景。
///
/// 参数:
/// - 无。
///
/// 返回:
/// - 无返回值。
#[test]
fn sessions_picker_multiselect_background_is_visible_and_distinct() {
    for paint_bg in [true, false] {
        theme::init(ThemePreset::MiyuLavender, paint_bg);
        let root =
            std::env::temp_dir().join(format!("sai-tui-sessions-{:x}", rand::random::<u64>()));
        let _guard = TestGuard { root: root.clone() };
        set_test_delete_roots(Some(DiscoveryRoots {
            builtin_sessions: Some(root.clone()),
            ..Default::default()
        }));
        let _cold = create_session(&root, "cold-session-1");
        let mut app = App::new(None, "/workspace/project".into(), None, true, false);
        app.connecting = false;
        app.tool_labels = UiLang::Zh;
        app.transcript.session_id = Some("running-session".into());
        app.recent_sessions = vec![
            summary("running-session", "活跃会话", "2026-01-04T00:00:00+00:00"),
            summary("cold-session-1", "待删除一", "2026-01-02T00:00:00+00:00"),
        ];
        app.submit_text("/sessions".into());
        select_session(&mut app, "cold-session-1");
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).expect("创建测试终端");
        terminal
            .draw(|frame| app.render(frame))
            .expect("绘制未选中列表");
        let cold_pos = app
            .picker
            .as_ref()
            .unwrap()
            .filtered()
            .iter()
            .position(|(_, item)| item.id == "cold-session-1")
            .expect("冷会话应位于筛选列表中");
        let row_rect = app
            .last_hits
            .overlay
            .picker
            .items
            .iter()
            .find(|(_, index)| *index == cold_pos)
            .expect("冷会话应有整行热区")
            .0;
        let before = terminal.backend().buffer()[(row_rect.x + 6, row_rect.y)].bg;

        app.handle_picker_key(key(KeyCode::Char(' ')));
        terminal
            .draw(|frame| app.render(frame))
            .expect("绘制选中列表");
        let after = terminal.backend().buffer()[(row_rect.x + 6, row_rect.y)].bg;
        let expected = theme::multi_select_bg();
        assert_ne!(
            expected,
            ratatui::style::Color::Reset,
            "透明模式也应提供可见多选背景"
        );
        assert_eq!(after, expected, "选中行应使用多选强调背景");
        assert_ne!(before, after, "多选背景需要与普通光标行背景区分");

        // 兼容旧终端 Ctrl+Space 产生的 NUL 键码，避免筛选状态下多选无响应
        app.handle_picker_key(key(KeyCode::Null));
        assert!(
            !app.picker
                .as_ref()
                .unwrap()
                .selected_session_ids
                .contains("cold-session-1"),
            "NUL 键码应能切换多选状态"
        );
    }
}
