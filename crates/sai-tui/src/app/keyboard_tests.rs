use crate::acp::AcpCommand;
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
fn empty_input_left_opens_tree_and_up_recalls_persistable_history() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let client = crate::backend::BackendHandle::dummy_for_test(tx);
    let mut app = App::new(Some(client), "/tmp".into(), None, true, false);
    app.connecting = false;
    app.transcript.session_id = Some("session-input-shortcuts".into());

    app.editor.set_text("第一条输入");
    app.editor.take_and_record();
    app.editor.set_text("");
    app.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
    assert_eq!(app.editor.text(), "第一条输入");

    app.editor.set_text("");
    app.handle_key(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE));
    assert!(matches!(
        rx.try_recv().expect("tree command should be sent"),
        AcpCommand::InspectSessionTree { session_id } if session_id == "session-input-shortcuts"
    ));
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

/// 【终端】【历史导航】无参数，验证上下键跳过新旧历史中的连续命令，保留正文内的斜杠并恢复草稿，无返回值。
#[test]
fn history_arrows_skip_commands_in_both_directions() {
    let mut app = App::new(None, "/tmp".into(), None, true, false);
    // 1. 【终端】【恢复历史】混合重启前的记录和本次会话的新输入
    app.editor
        .set_history(["/new", "解释 /model", "  /goal pause", "/custom arg"].map(String::from));
    for text in ["继续", "/status"] {
        app.editor.set_text(text);
        app.editor.take_and_record();
    }
    app.editor.set_text("草稿");

    // 2. 【终端】【双向浏览】最早一条之前不再移动，最新一条之后回到原草稿
    for (key, expected) in [
        (KeyCode::Up, "继续"),
        (KeyCode::Up, "解释 /model"),
        (KeyCode::Up, "解释 /model"),
        (KeyCode::Down, "继续"),
        (KeyCode::Down, "草稿"),
    ] {
        app.handle_key(key.into());
        assert_eq!(app.editor.text(), expected);
    }
}

/// 【终端】【历史导航】无参数，验证历史只有命令时，折叠的长命令也不会覆盖空输入或草稿，无返回值。
#[test]
fn history_arrows_ignore_command_only_history_including_pasted_commands() {
    let mut app = App::new(None, "/tmp".into(), None, true, false);
    app.editor.set_history(["/help".into()]);
    let command = format!("/goal {}", "任务".repeat(120));
    assert!(app.editor.insert_pasted_text(&command).is_some());
    app.editor.take_and_record();
    for draft in ["", "未发送"] {
        app.editor.set_text(draft);
        for key in [KeyCode::Up, KeyCode::Down] {
            app.handle_key(key.into());
            assert_eq!(app.editor.text(), draft);
        }
    }
    assert_eq!(app.editor.history_texts(), ["/help", command.as_str()]);
}

/// 【终端】【历史筛选】无参数，验证键入和粘贴筛选、取消、重复合并及多行草稿恢复，无返回值。
#[test]
fn ctrl_h_filters_and_recalls_without_submitting() {
    let mut app = App::new(None, "/tmp".into(), None, true, false);
    let prompt = "第一行\n  Second line";
    app.transcript.push_user(prompt.into(), vec![]);
    app.editor.set_text(prompt);
    app.editor.take_and_record();
    app.editor.set_text("/status");
    app.editor.take_and_record();
    app.editor.set_text("未发草稿");

    // 1. 【终端】【快捷键】兼容原始控制字符，选择器不能修改底层输入
    app.handle_key(KeyEvent::new(KeyCode::Char('\x08'), KeyModifiers::NONE));
    let picker = app.picker.as_ref().unwrap();
    assert_eq!(picker.kind, PickerKind::InputHistory);
    assert_eq!(picker.items.len(), 2);
    assert_eq!(picker.selected_item().unwrap().label, "/status");
    app.handle_paste("不存在".into());
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(app.picker.is_some());
    app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert_eq!(app.editor.text(), "未发草稿");

    // 2. 【终端】【回填输入】回车只恢复正文，向下浏览跳过 /status 并返回原草稿
    app.handle_key(KeyEvent::new(KeyCode::Char('h'), KeyModifiers::CONTROL));
    app.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::NONE));
    app.handle_paste("econd".into());
    assert_eq!(app.picker.as_ref().unwrap().filtered().len(), 1);
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(app.picker.is_none());
    assert_eq!(app.editor.text_before_cursor(), prompt);
    assert_eq!(app.transcript.entries.len(), 1);
    app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    assert_eq!(app.editor.text(), "未发草稿");
}

/// 【终端】【粘贴历史】无参数，验证长粘贴可按正文搜索并恢复原子块，不重用旧图片，无返回值。
#[test]
fn history_reuses_pasted_blocks_but_not_old_image_tokens() {
    let mut app = App::new(None, "/tmp".into(), None, true, false);
    let text = "长文本".repeat(128);
    app.editor.insert_pasted_text(&text);
    app.editor.insert_image_atom("[图片 #1]".into());
    let (_, sent) = app.editor.take_and_record();
    assert!(sent.contains("[图片 #1]"));
    app.handle_key(KeyEvent::new(KeyCode::Char('h'), KeyModifiers::CONTROL));
    app.handle_paste("长文本".into());
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(app.editor.expanded_text().trim(), text);
    assert_eq!(app.editor.atom_spans().len(), 1);
    assert_eq!(app.editor.atom_spans()[0].kind, AtomKind::PastedText);
}

/// 【终端】【历史会话】无参数，验证空记录、恢复的用户消息和会话切换隔离，无返回值。
#[test]
fn ctrl_h_includes_restored_user_messages_only_in_their_own_session() {
    let mut app = App::new(None, "/tmp".into(), None, true, false);
    let history = KeyEvent::new(KeyCode::Char('h'), KeyModifiers::CONTROL);
    app.handle_key(history);
    assert!(app.picker.as_ref().unwrap().items.is_empty());
    app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    app.transcript.push_user("问题\n  细节".into(), vec![]);
    app.transcript.append_assistant("答复");
    app.editor.set_text("新草稿");
    app.handle_key(history);
    assert_eq!(app.picker.as_ref().unwrap().items.len(), 1);
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(app.editor.text(), "问题\n  细节");
    app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    assert_eq!(app.editor.text(), "新草稿");
    app.handle_key(history);
    app.clear_foreground_for_new_load(None, "/tmp".into());
    assert!(app.picker.is_none());
    assert!(app.editor.is_empty());
}

/// 【TUI】【图片编号】用 data 构造可区分载荷的测试附件，返回内存中的 PNG 图片。
fn composer_image_fixture(data: &str) -> crate::clipboard::LoadedImage {
    crate::clipboard::LoadedImage {
        mime_type: "image/png".into(),
        base64_data: data.into(),
        path: None,
        byte_len: 3,
    }
}

/// 【TUI】【图片编号】无参数，验证反复删除和粘贴始终复用首个编号，无返回值。
#[test]
fn composer_image_reuses_number_after_keyboard_removal() {
    let mut app = App::new(None, "/tmp".into(), None, false, false);
    app.editor.set_text("说明 ");
    for _ in 0..12 {
        app.attach_images(vec![composer_image_fixture("AQID")]);
        assert_eq!(app.editor.text(), "说明 [图片 #1]");
        app.handle_key(KeyCode::Backspace.into());
        assert!(app.pending_images.is_empty());
    }
    app.editor.set_text("引用 [图片 #1] ");
    app.attach_images(vec![composer_image_fixture("AQID")]);
    assert_eq!(app.editor.text(), "引用 [图片 #1] [图片 #2]");
    app.handle_key(KeyCode::Left.into());
    app.handle_key(KeyCode::Delete.into());
    assert_eq!(app.editor.text(), "引用 [图片 #1] ");
    assert!(app.pending_images.is_empty());
}

/// 【TUI】【图片编号】无参数，验证替换中间图片后标签和发送顺序一致，新草稿重新编号，无返回值。
#[test]
fn composer_image_replacement_preserves_payload_order() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let client = crate::backend::BackendHandle::dummy_for_test(tx);
    let mut app = App::new(Some(client), "/tmp".into(), None, false, false);
    app.connecting = false;
    app.transcript.session_id = Some("image-test".into());
    app.attach_images(vec![
        composer_image_fixture("AQID"),
        composer_image_fixture("BAUG"),
        composer_image_fixture("BwgJ"),
    ]);
    for code in [KeyCode::Left, KeyCode::Left, KeyCode::Backspace] {
        app.handle_key(code.into());
    }
    assert_eq!(app.pending_images.len(), 2);
    assert_eq!(app.pending_images[1].label, "[图片 #3]");
    app.attach_images(vec![composer_image_fixture("CgsM")]);
    assert_eq!(app.editor.text(), "[图片 #1] [图片 #2] [图片 #3]");
    app.handle_key(KeyCode::Enter.into());
    let crate::acp::AcpCommand::Prompt { images, .. } = rx.try_recv().unwrap() else {
        panic!("未发送图片");
    };
    let data: Vec<_> = images.iter().map(|img| img.base64_data.as_str()).collect();
    assert_eq!(data, ["AQID", "CgsM", "BwgJ"]);
    app.attach_images(vec![composer_image_fixture("AQID")]);
    assert_eq!(app.editor.text(), "[图片 #1]");
}

/// 【TUI】【图片语言】验证英文界面生成 `[Image #N]` 占位文本。
#[test]
fn composer_image_uses_english_placeholder_in_english_ui() {
    let mut app = App::new(None, "/tmp".into(), None, false, false);
    app.tool_labels = crate::i18n::UiLang::Semantic;
    app.attach_images(vec![composer_image_fixture("AQID")]);
    assert_eq!(app.editor.text(), "[Image #1]");
}
