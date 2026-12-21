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
