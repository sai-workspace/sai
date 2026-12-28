use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use unicode_width::UnicodeWidthStr;

use crate::app::App;
use crate::i18n::UiLang;
use crate::theme::{self, ThemePreset};

/// 将无修饰键的 code 转换为测试按键事件。
fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

/// 构造已连接的测试应用，无需参数。
fn make_app() -> App {
    theme::init(ThemePreset::MiyuLavender, true);
    let mut app = App::new(None, "/tmp/sai-slash-test".into(), None, true, false);
    app.connecting = false;
    app.transcript.session_id = Some("sess-slash-1".into());
    app
}

/// 按宽度 w 和高度 h 绘制 app，返回终端缓冲区的可见文本。
fn screen_text(app: &mut App, w: u16, h: u16) -> String {
    let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let buf = term.backend().buffer();
    let mut out = String::new();
    for y in 0..h {
        let mut x = 0u16;
        while x < w {
            let sym = buf[(x, y)].symbol();
            out.push_str(sym);
            x = x.saturating_add(sym.width().max(1) as u16);
        }
        out.push('\n');
    }
    out
}

/// 参考旧版 `sai`：`Tab` 先补全主命令并带空格展开子命令，再次 `Tab` 补全参数，完整命令按 `Enter` 提交。
#[test]
fn command_and_subcommand_completion_separates_tab_acceptance_from_enter_submission() {
    let mut app = make_app();

    // 1. `/go` + Tab -> `/goal ` 并立即展开子命令列表
    app.editor.set_text("/go");
    app.handle_key(key(KeyCode::Tab));
    assert_eq!(app.editor.text(), "/goal ");
    let menu = app
        .active_completion_menu()
        .expect("/goal 后应立刻展示子命令菜单");
    let labels: Vec<&str> = menu.items.iter().map(|i| i.label.as_str()).collect();
    assert_eq!(
        labels,
        vec!["/goal edit", "/goal pause", "/goal resume", "/goal clear"]
    );

    // 2. 向下选中 `/goal pause` 后按 Tab 补全为 `/goal pause`（无多余尾随空格）
    app.handle_key(key(KeyCode::Down));
    app.handle_key(key(KeyCode::Tab));
    assert_eq!(app.editor.text(), "/goal pause");

    // 3. `/hel` + Enter 先补全为 `/help`（无尾随空格），再按 Enter 才打开帮助弹窗
    app.editor.set_text("/hel");
    app.handle_key(key(KeyCode::Enter));
    assert_eq!(app.editor.text(), "/help");
    assert!(
        app.picker.is_none(),
        "首次 Enter 仅补全不完整命令，不应提前提交"
    );
    app.handle_key(key(KeyCode::Enter));
    assert!(
        app.picker.is_some(),
        "完整命令再次按 Enter 应立即打开帮助弹窗"
    );
}

/// 【终端补全】【默认确认】被动高亮不会将完整基础命令改成子命令。
#[test]
fn passive_highlight_preserves_complete_base_command() {
    for raw in [
        "/goal",
        "/goal ",
        "/GOAL   ",
        "/jev ",
        "/theme ",
        "/context ",
    ] {
        for sel in [0usize, 1, 2, 99] {
            let mut app = make_app();
            app.editor.set_text(raw);
            let menu = app
                .active_completion_menu()
                .unwrap_or_else(|| panic!("expected completion menu for `{raw}`"));
            let item = &menu.items[sel.min(menu.items.len() - 1)];
            let outcome = app.slash_enter_action(item);
            assert_eq!(
                outcome,
                super::SlashAction::RunInput,
                "complete command `{raw}` with selected={sel} must submit directly on Enter"
            );
        }
    }
}

/// 验证二级子命令前缀过滤、别名透传、需后续参数尾随空格与光标行中保护。
#[test]
fn subcommand_filtering_aliases_trailing_space_and_midline_cursor_guard() {
    let mut app = make_app();

    // 1. 多词子命令前缀匹配：`/jev ro` -> Tab -> `/jev routing on`
    app.editor.set_text("/jev ro");
    let menu = app
        .active_completion_menu()
        .expect("expected /jev ro matches");
    let labels: Vec<&str> = menu.items.iter().map(|i| i.label.as_str()).collect();
    assert_eq!(labels, vec!["/jev routing on", "/jev routing off"]);
    app.handle_key(key(KeyCode::Down));
    app.handle_key(key(KeyCode::Tab));
    assert_eq!(app.editor.text(), "/jev routing off");

    // 2. 命令别名 `/prompt ` 与 `/ctx ` 自动继承对应子命令列表
    app.editor.set_text("/prompt f");
    app.handle_key(key(KeyCode::Tab));
    assert_eq!(app.editor.text(), "/prompt file ");

    app.editor.set_text("/ctx ");
    let ctx_menu = app
        .active_completion_menu()
        .expect("expected /ctx subcommands");
    assert_eq!(ctx_menu.items[0].label, "/ctx 200k");
    assert!(ctx_menu.items.iter().any(|item| item.label == "/ctx info"));

    // 3. 完整叶子子命令带尾随空格（如 `/prompt-config reset `）按 Enter 不得误升级为 `reset all`
    app.editor.set_text("/prompt-config reset ");
    let reset_menu = app
        .active_completion_menu()
        .expect("expected /prompt-config reset all candidate");
    assert_eq!(reset_menu.items[0].label, "/prompt-config reset all");
    assert_eq!(
        app.slash_enter_action(&reset_menu.items[0]),
        super::SlashAction::RunInput
    );

    // 4. 光标位于行中时关闭斜杠补全，按 Tab 不会覆盖尾部文本
    app.editor.set_text("/goal pause");
    for _ in 0..7 {
        app.editor.move_left();
    }
    assert!(app.active_completion_menu().is_none());
    app.handle_key(key(KeyCode::Tab));
    assert_eq!(app.editor.text(), "/goal pause");
}

/// 验证输入文字变化后高亮下标重置为 0，以及英文模式下子命令补全抽屉零中文残留。
#[test]
fn editing_resets_selection_and_english_subcommand_drawer_has_no_cjk() {
    let mut app = make_app();
    app.editor.set_text("/");
    app.handle_key(key(KeyCode::Down));
    app.handle_key(key(KeyCode::Down));
    app.handle_key(key(KeyCode::Down));
    assert_eq!(app.completion_selected, 3);

    // 继续键入字母后高亮必须回到第 0 项
    app.handle_key(key(KeyCode::Char('g')));
    assert_eq!(app.completion_selected, 0);

    // 英文界面下渲染子命令抽屉，不得出现任何中文字符
    app.tool_labels = UiLang::Semantic;
    app.editor.set_text("/jev ");
    let view = screen_text(&mut app, 110, 32);
    assert!(
        view.contains("Command Args"),
        "missing EN args title:\n{view}"
    );
    assert!(
        view.contains("/jev routing on"),
        "missing subcommand:\n{view}"
    );
    assert!(
        !view.chars().any(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c)),
        "CJK leaked in EN subcommand completion menu:\n{view}"
    );
}

/// 验证斜杠菜单鼠标点选：需后续参数的子命令补全到输入框，可执行命令单击直达执行，并验证长列表居中滚动与范围指示。
#[test]
fn mouse_click_and_scrolling_range_work_for_slash_completion() {
    let mut app = make_app();

    // 1. 长列表滚动到中间时顶栏显示范围与上下翻页指示
    app.editor.set_text("/");
    for _ in 0..12 {
        app.handle_key(key(KeyCode::Down));
    }
    let scrolled = screen_text(&mut app, 110, 32);
    assert!(
        scrolled.contains("▲▼"),
        "scrolling into middle of slash command menu should display ▲▼ indicators:\n{scrolled}"
    );

    // 2. 点击需要额外参数的子命令 `/skills show` -> 填入 `/skills show ` 等待继续键入名称
    app.editor.set_text("/skills sh");
    let sub_menu = app
        .active_completion_menu()
        .expect("expected /skills sh subcommand");
    app.accept_command_completion_click(&sub_menu, 0);
    assert_eq!(app.editor.text(), "/skills show ");

    // 3. 点击可执行叶子子命令 `/lang en` -> 直接生效切换为英文界面
    app.editor.set_text("/lang e");
    let lang_menu = app.active_completion_menu().expect("expected /lang en");
    app.accept_command_completion_click(&lang_menu, 0);
    assert_eq!(app.tool_labels, UiLang::Semantic);
    assert!(app.editor.is_empty());

    // 4. 点击基础命令 `/help` -> 直接打开帮助弹窗
    app.editor.set_text("/hel");
    let help_menu = app.active_completion_menu().expect("expected /hel menu");
    app.accept_command_completion_click(&help_menu, 0);
    assert!(
        app.picker.is_some(),
        "clicking /help should open help picker"
    );
}

/// 【终端补全】【键盘导航】按顺序将 keys 交给 app 的实际按键入口，不返回值。
fn press(app: &mut App, keys: &[KeyCode]) {
    for &code in keys {
        app.handle_key(key(code));
    }
}

/// 【终端补全】【参数确认】主命令补全后，重绘不应丢失上下键选择，历史只记录实际执行项。
#[test]
fn tab_then_down_enter_applies_the_selected_argument_once() {
    let mut app = make_app();
    app.editor.set_history([]);
    app.editor.set_text("/la");
    press(&mut app, &[KeyCode::Tab, KeyCode::Down]);
    assert_eq!(app.editor.text(), "/lang ");
    let _ = screen_text(&mut app, 110, 32);
    assert_eq!(app.completion_selected, 1);
    app.handle_key(key(KeyCode::Enter));
    assert_eq!(app.editor.history_texts(), ["/lang en"]);
    assert_eq!(app.tool_labels, UiLang::Semantic);
    assert!(app.editor.is_empty() && app.picker.is_none());
}

/// 【终端补全】【首项确认】主动选回第一项与未操作的默认高亮含义不同。
#[test]
fn returning_to_first_item_still_confirms_it() {
    let mut app = make_app();
    app.editor.set_text("/lang ");
    press(&mut app, &[KeyCode::Down, KeyCode::Up, KeyCode::Enter]);
    assert_eq!(app.editor.history_texts().last().unwrap(), "/lang zh");
    assert!(app.picker.is_none());
}

/// 【终端补全】【命令确认】完整命令和前缀都应一次回车执行主动选中的另一个命令。
#[test]
fn enter_prefers_selected_command_over_exact_name_or_prefix() {
    for raw in ["/stats", "/st"] {
        let mut app = make_app();
        app.editor.set_text(raw);
        let menu = app.active_completion_menu().unwrap();
        assert_eq!(menu.items[1].label, "/status");
        press(&mut app, &[KeyCode::Down, KeyCode::Enter]);
        assert_eq!(
            app.editor.history_texts().last().map(String::as_str),
            Some("/status"),
            "{raw}"
        );
        assert!(app.picker.is_some() && app.editor.is_empty());
    }
}

/// 【终端补全】【等待参数】缺少技能名称时只补齐命令与空格，不能提交原始输入。
#[test]
fn enter_on_argument_placeholder_leaves_editable_text() {
    let mut app = make_app();
    app.editor.set_text("/skills ");
    let history = app.editor.history_texts();
    press(&mut app, &[KeyCode::Down, KeyCode::Down, KeyCode::Enter]);
    assert_eq!(app.editor.text(), "/skills show ");
    assert_eq!(app.editor.history_texts(), history);
    assert_eq!(app.completion_selected, 0);
}

/// 【终端补全】【清理选择】编辑、移动光标、关闭菜单或再次补全后，不能沿用上一次的主动选择。
#[test]
fn selection_does_not_survive_edit_cancel_or_tab() {
    for keys in [
        &[KeyCode::Char('e'), KeyCode::Backspace][..],
        &[KeyCode::Left, KeyCode::Right],
        &[KeyCode::Esc],
    ] {
        let mut app = make_app();
        app.editor.set_text("/lang ");
        app.handle_key(key(KeyCode::Down));
        press(&mut app, keys);
        app.handle_key(key(KeyCode::Enter));
        assert_eq!(
            app.editor.history_texts().last().unwrap(),
            "/lang ",
            "{keys:?}"
        );
        assert!(app.picker.is_some());
    }
    let mut app = make_app();
    app.editor.set_text("/la");
    press(
        &mut app,
        &[KeyCode::Down, KeyCode::Up, KeyCode::Tab, KeyCode::Enter],
    );
    assert_eq!(app.editor.history_texts().last().unwrap(), "/lang ");
    assert!(app.picker.is_some());
}

/// 【终端补全】【回车提示】核对默认提示、主动选择和需继续输入参数时的实际动作。
#[test]
fn enter_hint_matches_the_pending_action() {
    let mut app = make_app();
    app.editor.set_text("/skills ");
    assert!(screen_text(&mut app, 120, 32).contains("Enter 执行原文"));
    app.handle_key(key(KeyCode::Down));
    assert!(screen_text(&mut app, 120, 32).contains("Enter 执行所选"));
    app.handle_key(key(KeyCode::Down));
    assert!(screen_text(&mut app, 120, 32).contains("Enter 补全"));
    app.tool_labels = UiLang::Semantic;
    assert!(screen_text(&mut app, 120, 32).contains("Enter Complete"));
}

/// 【终端补全】【滚轮选择】菜单内向下滚动后，回车应执行新高亮的参数。
#[test]
fn wheel_then_enter_confirms_selected_argument() {
    use crossterm::event::{MouseEvent, MouseEventKind};
    let mut app = make_app();
    app.editor.set_text("/lang ");
    let _ = screen_text(&mut app, 110, 32);
    let area = app.last_hits.overlay.completion.items[0].0;
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::ScrollDown,
        column: area.x,
        row: area.y,
        modifiers: KeyModifiers::NONE,
    });
    app.handle_key(key(KeyCode::Enter));
    assert_eq!(app.editor.history_texts().last().unwrap(), "/lang en");
    assert_eq!(app.tool_labels, UiLang::Semantic);
}

/// 【终端补全】【切换草稿】粘贴、替换草稿或切换会话后，即使候选名称相同也不能沿用旧选择。
#[test]
fn selection_is_scoped_to_the_current_draft_and_session() {
    for reset_session in [false, true] {
        let mut app = make_app();
        app.editor.set_text("/lang ");
        app.handle_key(key(KeyCode::Down));
        if reset_session {
            app.reset_transient_view_state();
        } else {
            app.handle_paste(" ".to_owned());
        }
        app.handle_key(key(KeyCode::Enter));
        assert!(app.picker.is_some());
        assert_eq!(app.editor.history_texts().last().unwrap().trim(), "/lang");
    }
}
