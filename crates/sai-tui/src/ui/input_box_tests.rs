//! 【终端界面】【输入框回归测试】验证队列/插话提示以及失去输入焦点时的边框、占位符、正文与芯片降暗效果。

use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::style::Modifier;
use unicode_width::UnicodeWidthStr;

use crate::app::{App, QueuedMode};
use crate::theme::{self, ThemePreset};
use crate::ui::HoverTarget;
use crate::ui::overlay::{PickerItem, PickerKind, PickerState};

/// 将测试缓冲区整屏转为多行纯文本用于断言文本展示。
///
/// 参数:
/// - `buf`: ratatui 渲染帧缓冲区
/// - `width`: 屏幕列数
/// - `height`: 屏幕行数
///
/// 返回:
/// - 按行拼接后的纯文本快照
fn buffer_text(buf: &ratatui::buffer::Buffer, width: u16, height: u16) -> String {
    let mut out = String::new();
    for y in 0..height {
        let mut x = 0;
        while x < width {
            let sym = buf[(x, y)].symbol();
            out.push_str(sym);
            x += u16::try_from(sym.width()).unwrap_or(1).max(1);
        }
        out.push('\n');
    }
    out
}

/// 构造最小化模态选择器，用于模拟输入框被阻断型弹窗夺走输入焦点。
fn sample_help_picker() -> PickerState {
    PickerState::new(
        PickerKind::Help,
        "帮助",
        vec![PickerItem {
            id: "k1".into(),
            label: "快捷键".into(),
            detail: "说明".into(),
            meta: String::new(),
            active: false,
            same_cwd: false,
        }],
        0,
    )
}

#[test]
fn queued_message_and_steer_mode_render_in_input_box_and_footer() {
    theme::init(ThemePreset::MiyuLavender, true);
    let mut app = App::new(None, "/tmp/demo".into(), None, false, true);
    app.connecting = false;
    app.transcript.session_id = Some("sess-1".into());
    app.busy = true;
    app.queued_mode = QueuedMode::Queue;
    app.submit_text("后续再排查测试".into());

    let backend = TestBackend::new(100, 30);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| app.render(f)).unwrap();
    let single_queued_screen = buffer_text(terminal.backend().buffer(), 100, 30);
    assert!(
        single_queued_screen.contains("待发 1 条: 后续再排查测试"),
        "input border should show queued preview:\n{single_queued_screen}"
    );
    assert!(
        !single_queued_screen.contains("Ctrl+S 立即插话 · ↑ 撤回"),
        "single queued message should not show top-right hint:\n{single_queued_screen}"
    );
    assert!(
        single_queued_screen.contains("队列 1"),
        "footer should show queued count:\n{single_queued_screen}"
    );

    // 1. 存在多条队列时，输入框右上角才展示快捷操作提示
    app.submit_text("第二条排队消息".into());
    terminal.draw(|f| app.render(f)).unwrap();
    let multi_queued_screen = buffer_text(terminal.backend().buffer(), 100, 30);
    assert!(
        multi_queued_screen.contains("待发 2 条: 后续再排查测试"),
        "input border should update queued count:\n{multi_queued_screen}"
    );
    assert!(
        multi_queued_screen.contains("Ctrl+S 立即插话 · ↑ 撤回"),
        "multiple queued messages should show top-right hint:\n{multi_queued_screen}"
    );

    // 2. 切换即时插话模式后底栏应同步展示对应徽标
    app.queued_mode = QueuedMode::SendImmediately;
    terminal.draw(|f| app.render(f)).unwrap();
    let steer_screen = buffer_text(terminal.backend().buffer(), 100, 30);
    assert!(
        steer_screen.contains("即时插话"),
        "footer should show steer mode badge:\n{steer_screen}"
    );
}

#[test]
fn input_box_dims_border_placeholder_and_text_when_modal_steals_focus() {
    theme::init(ThemePreset::MiyuLavender, true);
    let mut app = App::new(None, "/tmp/demo".into(), None, false, true);
    app.connecting = false;
    app.transcript.session_id = Some("sess-1".into());

    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();

    // 1. 聚焦空输入框：边框与占位符不应带 DIM 修饰符
    terminal.draw(|f| app.render(f)).unwrap();
    let box_rect = app.last_hits.input_area;
    let text_rect = app.last_hits.input_text_area;
    let focused_border = terminal.backend().buffer()[(box_rect.x, box_rect.y)].style();
    let focused_placeholder = terminal.backend().buffer()[(text_rect.x, text_rect.y)].style();
    assert!(!focused_border.add_modifier.contains(Modifier::DIM));
    assert!(!focused_placeholder.add_modifier.contains(Modifier::DIM));

    // 2. 打开模态弹窗夺走输入焦点：空输入框边框与占位符必须叠加 DIM 修饰符
    app.picker = Some(sample_help_picker());
    terminal.draw(|f| app.render(f)).unwrap();
    let unfocused_border = terminal.backend().buffer()[(box_rect.x, box_rect.y)].style();
    let unfocused_placeholder = terminal.backend().buffer()[(text_rect.x, text_rect.y)].style();
    assert!(
        unfocused_border.add_modifier.contains(Modifier::DIM),
        "unfocused input box border must apply Modifier::DIM, got {unfocused_border:?}"
    );
    assert!(
        unfocused_placeholder.add_modifier.contains(Modifier::DIM),
        "unfocused placeholder must apply Modifier::DIM, got {unfocused_placeholder:?}"
    );

    // 3. 输入草稿与粘贴芯片后保持失焦：正文与粘贴芯片均需降暗并附加 DIM 修饰符
    app.editor.set_text("hello");
    assert!(
        app.editor
            .insert_pasted_text(&"pasted-line\n".repeat(12))
            .is_some(),
        "long paste should fold into a paste chip"
    );
    terminal.draw(|f| app.render(f)).unwrap();
    let buf = terminal.backend().buffer();
    let text_cell = buf[(text_rect.x, text_rect.y)].style();
    let chip_cell = buf[(text_rect.x + 5, text_rect.y)].style();
    assert!(
        text_cell.add_modifier.contains(Modifier::DIM),
        "unfocused draft text must apply Modifier::DIM, got {text_cell:?}"
    );
    assert!(
        chip_cell.add_modifier.contains(Modifier::DIM),
        "unfocused paste chip must apply Modifier::DIM, got {chip_cell:?}"
    );
    assert_eq!(
        chip_cell.fg,
        Some(theme::palette().dim),
        "unfocused paste chip should step down from accent to dim, got {chip_cell:?}"
    );
}

#[test]
fn terminal_focus_lost_and_gained_dims_home_and_chat_input_box() {
    theme::init(ThemePreset::MiyuLavender, true);

    // 1. 启动首页：接收 FocusLost 后必须隐藏光标并对边框、提示符与占位符施加 DIM，FocusGained 后完整恢复
    let mut home_app = App::new(None, "/tmp/demo".into(), None, false, false);
    home_app.connecting = false;
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();

    terminal.draw(|f| home_app.render(f)).unwrap();
    assert!(home_app.last_hits.cursor_pos.is_some());
    let home_box = home_app.last_hits.input_area;
    let home_text = home_app.last_hits.input_text_area;
    let prompt_x = home_box.x + 2;

    assert!(home_app.handle_terminal_event(&Event::FocusLost, false));
    assert!(!home_app.terminal_focused);
    assert!(
        !home_app.handle_terminal_event(&Event::FocusLost, false),
        "duplicate FocusLost should not trigger redundant redraw"
    );

    terminal.draw(|f| home_app.render(f)).unwrap();
    assert!(home_app.last_hits.cursor_pos.is_none());
    let buf = terminal.backend().buffer();
    assert!(
        buf[(home_box.x, home_box.y)]
            .style()
            .add_modifier
            .contains(Modifier::DIM)
    );
    assert!(
        buf[(prompt_x, home_text.y)]
            .style()
            .add_modifier
            .contains(Modifier::DIM)
    );
    assert_eq!(buf[(prompt_x, home_text.y)].fg, theme::palette().faint);
    assert!(
        buf[(home_text.x, home_text.y)]
            .style()
            .add_modifier
            .contains(Modifier::DIM)
    );

    assert!(home_app.handle_terminal_event(&Event::FocusGained, false));
    assert!(home_app.terminal_focused);
    terminal.draw(|f| home_app.render(f)).unwrap();
    assert!(home_app.last_hits.cursor_pos.is_some());
    let buf = terminal.backend().buffer();
    assert!(
        !buf[(home_box.x, home_box.y)]
            .style()
            .add_modifier
            .contains(Modifier::DIM)
    );
    assert_eq!(buf[(prompt_x, home_text.y)].fg, theme::palette().accent);

    // 2. 对话页即时插话态与悬停态：FocusLost 同步清悬停，边框、顶部标题与输入正文统一降暗
    let mut chat_app = App::new(None, "/tmp/demo".into(), None, false, true);
    chat_app.connecting = false;
    chat_app.busy = true;
    chat_app.queued_mode = QueuedMode::SendImmediately;
    chat_app.editor.set_text("steer draft");
    chat_app.hover = HoverTarget::BottomButton;

    terminal.draw(|f| chat_app.render(f)).unwrap();
    let chat_box = chat_app.last_hits.input_area;
    let chat_text = chat_app.last_hits.input_text_area;
    assert_eq!(
        terminal.backend().buffer()[(chat_box.x, chat_box.y)].fg,
        theme::palette().warn,
        "focused steer border should use warn color"
    );

    assert!(chat_app.handle_terminal_event(&Event::FocusLost, false));
    assert_eq!(chat_app.hover, HoverTarget::None);
    terminal.draw(|f| chat_app.render(f)).unwrap();
    assert!(chat_app.last_hits.cursor_pos.is_none());
    let buf = terminal.backend().buffer();
    assert_eq!(buf[(chat_box.x, chat_box.y)].fg, theme::palette().faint);
    assert!(
        buf[(chat_box.x, chat_box.y)]
            .style()
            .add_modifier
            .contains(Modifier::DIM)
    );
    assert_eq!(buf[(chat_text.x, chat_text.y)].fg, theme::palette().dim);
    assert!(
        buf[(chat_text.x, chat_text.y)]
            .style()
            .add_modifier
            .contains(Modifier::DIM)
    );
    let title_cell = (chat_box.x + 1..chat_box.right().saturating_sub(1))
        .map(|x| &buf[(x, chat_box.y)])
        .find(|c| c.symbol() == "▸")
        .expect("steer title marker should be rendered on top border");
    assert_eq!(title_cell.fg, theme::palette().faint);
    assert!(title_cell.style().add_modifier.contains(Modifier::DIM));
}

#[test]
fn terminal_input_recovers_focus_while_hover_and_scroll_stay_unfocused() {
    theme::init(ThemePreset::MiyuLavender, true);
    let mut app = App::new(None, "/tmp/demo".into(), None, false, true);
    app.connecting = false;

    assert!(app.handle_terminal_event(&Event::FocusLost, false));
    assert!(!app.terminal_focused);

    // 1. 失焦态的鼠标移动与滚轮不得误将终端恢复为聚焦态
    let _ = app.handle_terminal_event(
        &Event::Mouse(MouseEvent {
            kind: MouseEventKind::Moved,
            column: 5,
            row: 5,
            modifiers: KeyModifiers::NONE,
        }),
        false,
    );
    assert!(!app.terminal_focused);

    let _ = app.handle_terminal_event(
        &Event::Mouse(MouseEvent {
            kind: MouseEventKind::ScrollUp,
            column: 5,
            row: 5,
            modifiers: KeyModifiers::NONE,
        }),
        false,
    );
    assert!(!app.terminal_focused);

    // 2. 收到按键、粘贴或鼠标按下时自动兜底恢复焦点
    assert!(app.handle_terminal_event(
        &Event::Key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE)),
        false,
    ));
    assert!(app.terminal_focused);
    assert_eq!(app.editor.text(), "x");

    assert!(app.handle_terminal_event(&Event::FocusLost, false));
    assert!(app.handle_terminal_event(&Event::Paste("yz".into()), false));
    assert!(app.terminal_focused);
    assert_eq!(app.editor.text(), "xyz");

    assert!(app.handle_terminal_event(&Event::FocusLost, false));
    assert!(app.handle_terminal_event(
        &Event::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 5,
            row: 5,
            modifiers: KeyModifiers::NONE,
        }),
        false,
    ));
    assert!(app.terminal_focused);
}

/// 【输入框】【滚动事件】将位置 (column, row) 上的 kind 事件发送给 app，返回是否需要重绘。
fn mouse(app: &mut App, kind: MouseEventKind, column: u16, row: u16) -> bool {
    app.handle_terminal_event(
        &Event::Mouse(MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }),
        false,
    )
}

/// 【输入框】【草稿回看】无参数，验证首页与对话页的点击、拖动、滚轮和编辑光标互不干扰，无返回值。
#[test]
fn input_scrollbar_browses_draft_without_moving_caret_or_transcript() {
    use MouseButton::Left;
    use MouseEventKind::{Down, Drag, ScrollDown, Up};

    let draft = (0..15)
        .map(|i| format!("草稿-{i:02}"))
        .collect::<Vec<_>>()
        .join("\n");
    for demo in [false, true] {
        let mut app = App::new(None, "/tmp".into(), None, false, demo);
        app.connecting = false;
        app.editor.set_text(&draft);
        let mut term = Terminal::new(TestBackend::new(90, 28)).unwrap();
        term.draw(|frame| app.render(frame)).unwrap();
        let text = app.last_hits.input_text_area;
        let col = text.right();
        let body = (app.scroll, app.auto_follow);
        assert_eq!(term.backend().buffer()[(col, text.y)].symbol(), "│");
        assert_eq!(
            term.backend().buffer()[(col, text.bottom() - 1)].symbol(),
            "┃"
        );
        // 1. 点击轨道可直接回到首行，重绘与松手均不改变真实插入位置
        assert!(mouse(&mut app, Down(Left), col, text.y));
        term.draw(|frame| app.render(frame)).unwrap();
        assert!(buffer_text(term.backend().buffer(), 90, 28).contains("草稿-00"));
        assert!(app.selection.is_none());
        assert!(mouse(&mut app, Up(Left), col, text.y));
        term.draw(|frame| app.render(frame)).unwrap();
        assert_eq!(term.backend().buffer()[(col, text.y)].symbol(), "┃");
        assert!(app.last_hits.cursor_pos.is_none());
        assert_eq!(app.editor.text_before_cursor(), draft);

        // 2. 连续滚轮事件累加，抓住滑块第二行时不应改变阅读位置，拖出轨道也能回到底部
        assert!(mouse(&mut app, ScrollDown, text.x, text.y));
        assert!(mouse(&mut app, ScrollDown, col, text.y));
        term.draw(|frame| app.render(frame)).unwrap();
        let screen = buffer_text(term.backend().buffer(), 90, 28);
        assert!(
            screen
                .lines()
                .nth(text.y.into())
                .unwrap()
                .contains("草稿-06")
        );
        let thumb = (text.y..text.bottom())
            .find(|&y| term.backend().buffer()[(col, y)].symbol() == "┃")
            .unwrap();
        assert!(mouse(&mut app, Down(Left), col, thumb + 1));
        term.draw(|frame| app.render(frame)).unwrap();
        assert!(
            buffer_text(term.backend().buffer(), 90, 28)
                .lines()
                .nth(text.y.into())
                .unwrap()
                .contains("草稿-06")
        );
        assert!(mouse(&mut app, Drag(Left), text.x, text.bottom() + 1));
        assert!(mouse(&mut app, Up(Left), text.x, text.bottom() + 1));
        term.draw(|frame| app.render(frame)).unwrap();
        assert!(buffer_text(term.backend().buffer(), 90, 28).contains("草稿-14"));
        assert!(app.last_hits.cursor_pos.is_some());
        assert_eq!((app.scroll, app.auto_follow), body);
        assert_eq!(app.editor.text(), draft);
        assert!(app.selection.is_none());

        // 3. 光标在视口上方时也要隐藏，键盘输入应回到原光标处
        app.editor.move_to_start();
        term.draw(|frame| app.render(frame)).unwrap();
        assert!(mouse(&mut app, Down(Left), col, text.bottom() - 1));
        assert!(mouse(&mut app, Up(Left), col, text.bottom() - 1));
        term.draw(|frame| app.render(frame)).unwrap();
        assert!(app.last_hits.cursor_pos.is_none());
        app.handle_key(KeyCode::Char('甲').into());
        term.draw(|frame| app.render(frame)).unwrap();
        assert!(buffer_text(term.backend().buffer(), 90, 28).contains("甲草稿-00"));
        assert_eq!(app.editor.text(), format!("甲{draft}"));
        assert!(app.last_hits.cursor_pos.is_some());
    }
}

/// 【输入框】【折行回看】无参数，验证缩放时跟随原文，失焦释放滑块，粘贴和历史回填后恢复光标，无返回值。
#[test]
fn input_scrollbar_respects_reflow_focus_and_history() {
    use MouseButton::Left;
    use MouseEventKind::{Down, Drag, Up};

    let mut app = App::new(None, "/tmp".into(), None, false, false);
    app.connecting = false;
    app.editor.set_history(["历史记录".into()]);
    let draft = format!("{}定位{}", "界".repeat(80), "文".repeat(198));
    app.editor.set_text(&draft);
    // 1. 宽屏每行 40 列，点击轨道中间，标记应当出现在第一个可见位置
    let mut term = Terminal::new(TestBackend::new(52, 25)).unwrap();
    term.draw(|frame| app.render(frame)).unwrap();
    let text = app.last_hits.input_text_area;
    assert_eq!(text.width, 40);
    assert!(mouse(&mut app, Down(Left), text.right(), text.y + 3));
    term.draw(|frame| app.render(frame)).unwrap();
    assert_eq!(term.backend().buffer()[(text.x, text.y)].symbol(), "定");
    app.handle_terminal_event(&Event::FocusLost, false);
    app.handle_terminal_event(&Event::FocusGained, false);
    mouse(&mut app, Drag(Left), text.right(), 0);

    // 2. 宽度减半后同一段文字仍处于首行，历史前进和后退均按新的插入位置显示
    let mut narrow = Terminal::new(TestBackend::new(28, 25)).unwrap();
    narrow.draw(|frame| app.render(frame)).unwrap();
    let text = app.last_hits.input_text_area;
    assert_eq!(text.width, 20);
    assert_eq!(narrow.backend().buffer()[(text.x, text.y)].symbol(), "定");
    assert!(app.last_hits.cursor_pos.is_none());
    app.editor.history_prev();
    narrow.draw(|frame| app.render(frame)).unwrap();
    assert_eq!(app.editor.text(), "历史记录");
    assert!(app.last_hits.input_scrollbar.is_none());
    assert!(app.last_hits.cursor_pos.is_some());
    app.editor.history_next();
    narrow.draw(|frame| app.render(frame)).unwrap();
    assert_eq!(app.editor.text(), draft);
    assert!(app.last_hits.cursor_pos.is_some());
    assert!(mouse(&mut app, Down(Left), text.right(), text.y));
    assert!(mouse(&mut app, Up(Left), text.right(), text.y));
    app.handle_terminal_event(&Event::Paste("追加".into()), false);
    narrow.draw(|frame| app.render(frame)).unwrap();
    assert!(app.last_hits.cursor_pos.is_some());
    assert_eq!(app.editor.text(), format!("{draft}追加"));
}

/// 【输入框】【补全菜单】无参数，拖动滑块经过候选行后松手不能插入文件名，无返回值。
#[test]
fn input_scrollbar_keeps_drag_until_release_over_completion() {
    use MouseButton::Left;
    use MouseEventKind::{Down, Drag, Up};

    let mut app = App::new(None, "/tmp".into(), None, false, true);
    app.connecting = false;
    let generation = app.completion_cache.mark_files_scanning(&app.cwd);
    assert!(app.completion_cache.apply_scanned_files(
        &app.cwd,
        generation,
        vec!["example.rs".into()],
        true
    ));
    let draft = format!("起点\n{}@ex", "正文\n".repeat(25));
    app.editor.set_text(&draft);
    let mut term = Terminal::new(TestBackend::new(86, 28)).unwrap();
    term.draw(|frame| app.render(frame)).unwrap();
    let rail = app.last_hits.input_scrollbar.unwrap().area;
    let item = app.last_hits.overlay.completion.items[0].0;
    assert!(mouse(&mut app, Down(Left), rail.x, rail.bottom() - 1));
    mouse(&mut app, Drag(Left), item.x, item.y);
    mouse(&mut app, Up(Left), item.x, item.y);
    term.draw(|frame| app.render(frame)).unwrap();
    assert_eq!(app.editor.text(), draft);
    assert!(buffer_text(term.backend().buffer(), 86, 28).contains("起点"));
    assert!(app.last_hits.cursor_pos.is_none());
    // 1. 松开滑块后重新单击候选项，应当可以继续补全
    mouse(&mut app, Down(Left), item.x, item.y);
    mouse(&mut app, Up(Left), item.x, item.y);
    assert!(app.editor.text().ends_with("@example.rs "));
    assert!(app.last_hits.input_scrollbar.is_some());
}

/// 【输入框】【鼠标边界】无参数，验证附件行、阻断弹窗和无溢出输入框不会误触滚动条，无返回值。
#[test]
fn input_scrollbar_excludes_images_and_respects_overlays() {
    use crate::app::PendingImage;
    use crate::clipboard::LoadedImage;
    use MouseButton::Left;
    use MouseEventKind::{Down, ScrollUp, Up};

    let mut app = App::new(None, "/tmp".into(), None, false, false);
    app.connecting = false;
    app.transcript.append_assistant(&"正文\n\n".repeat(48));
    app.editor.set_text("草稿\n".repeat(18));
    let label = String::from("[图片 #1]");
    app.editor.insert_image_atom(label.clone());
    app.pending_images.push(PendingImage {
        label,
        image: LoadedImage {
            mime_type: "image/png".into(),
            base64_data: "AQID".into(),
            path: None,
            byte_len: 3,
        },
    });
    let mut term = Terminal::new(TestBackend::new(100, 30)).unwrap();
    term.draw(|frame| app.render(frame)).unwrap();
    let text = app.last_hits.input_text_area;
    let bar = app.last_hits.input_scrollbar.unwrap();
    assert_eq!(bar.area.y, text.y);
    assert_eq!(bar.area.bottom(), text.bottom());
    assert!(bar.area.y > app.last_hits.composer_images[0].rect.bottom());
    // 1. 附件所在行仍按选区处理，弹窗期间点击原轨道不改变草稿
    assert!(mouse(&mut app, Down(Left), bar.area.x, text.y - 2));
    assert!(app.selection.is_some());
    mouse(&mut app, Up(Left), bar.area.x, text.y - 2);
    app.picker = Some(sample_help_picker());
    term.draw(|frame| app.render(frame)).unwrap();
    mouse(&mut app, Down(Left), bar.area.x, text.y);
    mouse(&mut app, Up(Left), bar.area.x, text.y);
    app.picker = None;
    term.draw(|frame| app.render(frame)).unwrap();
    assert!(app.last_hits.cursor_pos.is_some());
    assert_eq!(app.pending_images.len(), 1);
    // 2. 单行草稿没有滚动条，滚轮仍能浏览聊天正文
    app.editor.set_text("短草稿");
    term.draw(|frame| app.render(frame)).unwrap();
    assert!(app.last_hits.input_scrollbar.is_none());
    let text = app.last_hits.input_text_area;
    let before = app.scroll;
    assert!(mouse(&mut app, ScrollUp, text.x, text.y));
    assert!(app.scroll < before);
}

#[test]
fn terminal_blur_suppresses_modal_cursor_and_dims_overflow_scrollbar_and_transparent_theme() {
    // 1. 透明主题下失焦态仍可通过 Modifier::DIM 降暗正文、粘贴芯片与溢出滚动条
    theme::init(ThemePreset::MiyuLavender, false);
    let mut app = App::new(None, "/tmp/demo".into(), None, false, true);
    app.connecting = false;
    let multiline = (1..=12)
        .map(|i| format!("line-{i}"))
        .collect::<Vec<_>>()
        .join("\n");
    app.editor.set_text(multiline);
    assert!(
        app.editor
            .insert_pasted_text(&"chunk\n".repeat(12))
            .is_some()
    );
    assert!(app.handle_terminal_event(&Event::FocusLost, false));

    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    terminal.draw(|f| app.render(f)).unwrap();
    let box_rect = app.last_hits.input_area;
    let bar_x = box_rect.right().saturating_sub(2);
    let bar_y = box_rect.y + 1;
    let bar_cell = &terminal.backend().buffer()[(bar_x, bar_y)];
    assert!(
        matches!(bar_cell.symbol(), "┃" | "│"),
        "expected mini scrollbar glyph at ({bar_x}, {bar_y}), got {:?}",
        bar_cell.symbol()
    );
    assert!(
        bar_cell.style().add_modifier.contains(Modifier::DIM),
        "unfocused input scrollbar must apply Modifier::DIM, got {:?}",
        bar_cell.style()
    );

    // 2. 模态弹窗开启期间终端失焦：同样抑制弹窗自身的硬件光标
    let picker = PickerState::new(
        PickerKind::Model,
        "选择模型",
        vec![PickerItem::simple("m1", "Model 1", "demo", true)],
        0,
    );
    app.picker = Some(picker);
    app.handle_terminal_event(&Event::FocusGained, false);
    terminal.draw(|f| app.render(f)).unwrap();
    assert!(
        app.last_hits.cursor_pos.is_some(),
        "focused searchable picker should expose modal cursor"
    );

    app.handle_terminal_event(&Event::FocusLost, false);
    terminal.draw(|f| app.render(f)).unwrap();
    assert!(
        app.last_hits.cursor_pos.is_none(),
        "terminal blur must suppress modal hardware cursor too"
    );
}
