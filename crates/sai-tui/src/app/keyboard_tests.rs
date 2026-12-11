use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::*;

#[test]
fn ctrl_a_ctrl_e_and_ctrl_g_shortcuts_work_on_multiline_input() {
    let mut app = App::new(None, r"D:\Code\agy-tui".into(), None, true, true);
    app.editor.set_text("line1\nline2\nline3");

    // Ctrl+A 回到整个输入框最开头（即便在多行末尾）
    app.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL));
    assert_eq!(app.editor.text_before_cursor(), "");

    // Ctrl+E 回到整个输入框最末尾
    app.handle_key(KeyEvent::new(KeyCode::Char('e'), KeyModifiers::CONTROL));
    assert_eq!(app.editor.text_before_cursor(), "line1\nline2\nline3");

    // 兼容 ASCII 控制字符形式（0x01 / 0x05 / 0x07）
    app.handle_key(KeyEvent::new(KeyCode::Char('\x01'), KeyModifiers::NONE));
    assert_eq!(app.editor.text_before_cursor(), "");
    app.handle_key(KeyEvent::new(KeyCode::Char('\x05'), KeyModifiers::NONE));
    assert_eq!(app.editor.text_before_cursor(), "line1\nline2\nline3");

    // Ctrl+G 触发外部编辑器挂起标志，回调替换后光标落在末尾
    assert!(!app.external_editor_pending);
    app.handle_key(KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL));
    assert!(app.external_editor_pending);
    app.external_editor_pending = false;

    let initial = app.prepare_external_editor_buffer();
    assert_eq!(initial, "line1\nline2\nline3");
    app.apply_external_editor_result(Ok("外部编辑后的新内容\n第二行".into()));
    assert_eq!(app.editor.text(), "外部编辑后的新内容\n第二行");
    assert_eq!(
        app.editor.text_before_cursor(),
        "外部编辑后的新内容\n第二行"
    );
}

#[test]
fn shift_enter_and_lf_insert_newline_without_submitting() {
    let mut app = App::new(None, r"D:\Code\agy-tui".into(), None, true, true);
    let initial_entries = app.transcript.entries.len();
    app.editor.set_text("第一行");

    // 1. Kitty 键盘增强协议上报的 Shift+Enter 插入换行，不提交消息
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT));
    assert_eq!(app.editor.text(), "第一行\n");
    assert_eq!(app.transcript.entries.len(), initial_entries);

    // 2. 终端直接发送的裸 LF（\n）同样插入换行，不提交消息
    app.handle_key(KeyEvent::new(KeyCode::Char('\n'), KeyModifiers::NONE));
    assert_eq!(app.editor.text(), "第一行\n\n");
    assert_eq!(app.transcript.entries.len(), initial_entries);

    // 3. 裸修饰键事件被忽略，不清空输入
    app.handle_key(KeyEvent::new(
        KeyCode::Modifier(crossterm::event::ModifierKeyCode::LeftShift),
        KeyModifiers::SHIFT,
    ));
    assert_eq!(app.editor.text(), "第一行\n\n");
}
