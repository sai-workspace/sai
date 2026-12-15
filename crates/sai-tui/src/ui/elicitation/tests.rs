use ratatui::Terminal;
use ratatui::backend::TestBackend;
use unicode_width::UnicodeWidthStr;

use crate::acp::{
    AcpEvent, ElicitationField, ElicitationFieldKind, ElicitationOption, ElicitationRequest,
    SessionUpdate,
};
use crate::app::App;
use crate::theme::{self, ThemePreset};

fn buffer_to_text(buf: &ratatui::buffer::Buffer, w: u16, h: u16) -> String {
    let mut rendered = String::new();
    for y in 0..h {
        let mut x = 0;
        while x < w {
            let sym = buf[(x, y)].symbol();
            rendered.push_str(sym);
            x += u16::try_from(sym.width()).unwrap_or(1).max(1);
        }
        rendered.push('\n');
    }
    rendered
}

/// 【代理提问】【测试场景】用 count 个输入题生成可编辑草稿，返回已打开表单的终端应用。
fn draft_app(count: usize) -> App {
    let mut app = App::new(None, "/tmp/sai-question".into(), None, true, false);
    app.connecting = false;
    let fields = (1..=count)
        .map(|n| ElicitationField {
            key: format!("q{n}"),
            title: format!("发布计划 {n}"),
            description: String::new(),
            required: true,
            kind: ElicitationFieldKind::Text {
                default: format!("答复 {n}"),
            },
            other_key: None,
            other_title: String::new(),
        })
        .collect();
    app.handle_acp_event(AcpEvent::ElicitationRequested(ElicitationRequest {
        rpc_id: serde_json::json!(3),
        session_id: "qa".into(),
        elicitation_id: "qa".into(),
        mode: "form".into(),
        message: String::new(),
        url: None,
        fields,
    }));
    app
}

/// 【代理提问】【点击测试】模拟点击 app 的 rect 中央。
fn click(app: &mut App, rect: ratatui::layout::Rect) {
    use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
    for kind in [
        MouseEventKind::Down(MouseButton::Left),
        MouseEventKind::Up(MouseButton::Left),
    ] {
        app.handle_mouse(MouseEvent {
            kind,
            column: rect.x + rect.width / 2,
            row: rect.y + rect.height / 2,
            modifiers: KeyModifiers::NONE,
        });
    }
}

/// 【代理提问】【鼠标核对】下一题、核对和返回修改均保留当前表单与输入焦点。
#[test]
fn elicitation_review_clicks_restore_drafts() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let mut app = draft_app(2);
    let mut term = Terminal::new(TestBackend::new(80, 24)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let confirm = app.last_hits.overlay.elicitation.footer_actions[0].0;
    assert_eq!(
        term.backend().buffer()[(confirm.x + 1, confirm.y)].symbol(),
        "E"
    );
    click(&mut app, confirm);
    assert_eq!(app.elicitation.as_ref().unwrap().active_field, 1);
    term.draw(|f| app.render(f)).unwrap();
    let tab = app.last_hits.overlay.elicitation.review_tab.unwrap();
    click(&mut app, tab);
    term.draw(|f| app.render(f)).unwrap();
    let text = buffer_to_text(term.backend().buffer(), 80, 24);
    assert!(
        text.contains("核对回答") && text.contains("答复 2"),
        "{text}"
    );
    let row = app.last_hits.overlay.elicitation.review_rows[0].0;
    click(&mut app, row);
    app.handle_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE));
    let state = app.elicitation.as_ref().unwrap();
    assert_eq!(state.active_field, 0);
    assert_eq!(state.answers[0].text, "答复 1r");
    assert_eq!(state.answers[1].text, "答复 2");
    assert!(state.review_scroll.is_none());
}

/// 【代理提问】【窄屏核对】多题时保留当前题号和核对入口，末行可见且翻页不影响草稿。
#[test]
fn elicitation_review_tracks_narrow_tabs_and_scroll() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let mut app = draft_app(15);
    let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
    for _ in 0..14 {
        app.handle_key(key(KeyCode::Tab));
    }
    let mut term = Terminal::new(TestBackend::new(42, 15)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let hits = &app.last_hits.overlay.elicitation;
    assert!(hits.tabs.iter().any(|(_, i)| *i == 14));
    assert!(hits.review_tab.is_some());
    app.handle_key(key(KeyCode::Tab));
    term.draw(|f| app.render(f)).unwrap();
    assert!(app.last_hits.overlay.elicitation.max_scroll > 0);
    app.handle_key(key(KeyCode::End));
    term.draw(|f| app.render(f)).unwrap();
    let text = buffer_to_text(term.backend().buffer(), 42, 15);
    assert!(text.contains("答复 15"), "{text}");
    app.handle_key(key(KeyCode::Esc));
    let state = app.elicitation.as_ref().unwrap();
    assert_eq!(state.active_field, 14);
    assert!(state.review_scroll.is_none());
    assert_eq!(state.answers[14].scroll_offset, 0);
    app.handle_key(key(KeyCode::Tab));
    app.handle_key(key(KeyCode::Char('2')));
    assert_eq!(app.elicitation.as_ref().unwrap().active_field, 1);
}

#[test]
fn elicitation_drawer_handles_single_write_in_and_multi_select_without_blocking() {
    theme::init(ThemePreset::MiyuLavender, true);
    let mut app = App::new(None, r"D:\Code\agy-tui".into(), None, true, true);
    app.connecting = false;
    app.busy = true;

    // 1. ask_question 工具进入进行中时，绝不能被误标为后台运行任务
    app.handle_acp_event(AcpEvent::Update {
        session_id: "demo-8a9f2c11".into(),
        update: SessionUpdate::ToolCall {
            call_id: "ask_1".into(),
            name: "ask_question".into(),
            title: "Confirm deployment target".into(),
            kind: "other".into(),
            status: "in_progress".into(),
            raw_input: None,
            output: None,
            diffs: Vec::new(),
            images: Vec::new(),
        },
    });
    assert!(!app.has_background_tasks());

    // 2. 收到 elicitation/create 请求后渲染提问抽屉并支持单选 Write-in + 多选勾选 + 组装校验
    app.handle_acp_event(AcpEvent::ElicitationRequested(ElicitationRequest {
        rpc_id: serde_json::json!(42),
        session_id: "demo-8a9f2c11".into(),
        elicitation_id: String::new(),
        mode: "form".into(),
        message: "The agent has 2 questions.".into(),
        url: None,
        fields: vec![
            ElicitationField {
                key: "q0".into(),
                title: "Which target?".into(),
                description: String::new(),
                required: true,
                kind: ElicitationFieldKind::SingleSelect(vec![
                    ElicitationOption {
                        value: "prod".into(),
                        label: "Production".into(),
                        description: String::new(),
                    },
                    ElicitationOption {
                        value: "Other".into(),
                        label: "Other".into(),
                        description: String::new(),
                    },
                ]),
                other_key: Some("q0_other".into()),
                other_title: "Custom".into(),
            },
            ElicitationField {
                key: "q1".into(),
                title: "Select checks".into(),
                description: String::new(),
                required: true,
                kind: ElicitationFieldKind::MultiSelect {
                    options: vec![
                        ElicitationOption {
                            value: "unit".into(),
                            label: "Unit tests".into(),
                            description: String::new(),
                        },
                        ElicitationOption {
                            value: "lint".into(),
                            label: "Clippy".into(),
                            description: String::new(),
                        },
                    ],
                    min_items: Some(1),
                    max_items: None,
                },
                other_key: None,
                other_title: String::new(),
            },
        ],
    }));

    let backend = TestBackend::new(120, 36);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| app.render(f)).unwrap();
    let drawer_view = buffer_to_text(terminal.backend().buffer(), 120, 36);
    assert!(
        drawer_view.contains("代理提问 (1/2)") && drawer_view.contains("Which target?"),
        "expected elicitation drawer:\n{drawer_view}"
    );

    // 按 2 选中 Other（因伴随 q0_other 且为空，自动进入自定义输入），键入 staging 后按 Enter 推进到第 2 题
    app.handle_key(crossterm::event::KeyEvent::new(
        crossterm::event::KeyCode::Char('2'),
        crossterm::event::KeyModifiers::NONE,
    ));
    for ch in "staging".chars() {
        app.handle_key(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Char(ch),
            crossterm::event::KeyModifiers::NONE,
        ));
    }
    app.handle_key(crossterm::event::KeyEvent::new(
        crossterm::event::KeyCode::Enter,
        crossterm::event::KeyModifiers::NONE,
    ));
    assert_eq!(app.elicitation.as_ref().unwrap().active_field, 1);

    // 第 2 题空格勾选第 1 项并按方向下+空格勾选第 2 项
    app.handle_key(crossterm::event::KeyEvent::new(
        crossterm::event::KeyCode::Char(' '),
        crossterm::event::KeyModifiers::NONE,
    ));
    app.handle_key(crossterm::event::KeyEvent::new(
        crossterm::event::KeyCode::Down,
        crossterm::event::KeyModifiers::NONE,
    ));
    app.handle_key(crossterm::event::KeyEvent::new(
        crossterm::event::KeyCode::Char(' '),
        crossterm::event::KeyModifiers::NONE,
    ));
    let built = app.elicitation.as_ref().unwrap().build_content().unwrap();
    assert_eq!(
        built,
        serde_json::json!({
            "q0": "Other",
            "q0_other": "staging",
            "q1": ["unit", "lint"]
        })
    );

    // 3. 【代理提问】【核对草稿】核对页复用归档标签，返回后仍可继续勾选
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    app.handle_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE));
    terminal.draw(|f| app.render(f)).unwrap();
    let review = buffer_to_text(terminal.backend().buffer(), 120, 36);
    assert!(
        review.contains("自定义: staging") && review.contains("Unit tests、Clippy"),
        "{review}"
    );
    app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert_eq!(
        app.elicitation.as_ref().unwrap().build_content().unwrap(),
        built
    );
    // 4. 【代理提问】【单选改答】从核对页返回自填题并改选普通选项，旧文本不应与预设项同时提交
    for code in [
        KeyCode::Char('r'),
        KeyCode::Char('1'),
        KeyCode::Esc,
        KeyCode::Char('1'),
    ] {
        app.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
    }
    let state = app.elicitation.as_ref().unwrap();
    assert_eq!(
        state.build_content().unwrap(),
        serde_json::json!({"q0":"prod", "q1":["unit", "lint"]})
    );
    assert!(state.answers[0].text.is_empty());
    // Esc 取消并关闭提问抽屉
    app.handle_key(crossterm::event::KeyEvent::new(
        crossterm::event::KeyCode::Esc,
        crossterm::event::KeyModifiers::NONE,
    ));
    assert!(app.elicitation.is_none());
}

#[test]
fn elicitation_drawer_wraps_long_question_and_options_without_clipping_and_scrolls_overflow() {
    use crossterm::event::{
        KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
    };

    theme::init(ThemePreset::MiyuLavender, true);
    let mut app = App::new(None, "/tmp/agy-tui".into(), None, true, false);
    app.connecting = false;
    app.transcript
        .push_user("请确认发布细则".into(), Vec::new());

    let req = ElicitationRequest {
        rpc_id: serde_json::json!(99),
        session_id: "sess-wrap".into(),
        elicitation_id: "el-wrap".into(),
        mode: "form".into(),
        message: "The agent has 1 question.".into(),
        url: None,
        fields: vec![ElicitationField {
            key: "q0".into(),
            title: "这是一段超过单行宽度的详细提问标题，用于确认是否需要在不截断任何字符的前提下完整折行展示末尾标识_TITLE_END".into(),
            description: "补充背景第一行说明\n补充背景第二行完整内容_DESC_END".into(),
            required: true,
            kind: ElicitationFieldKind::SingleSelect(vec![
                ElicitationOption {
                    value: "opt1".into(),
                    label: "方案一：保持现有模块拆分并补充完整说明".into(),
                    description: "附带超长选项细则说明，确保即使超过终端单行宽度也完整折行展示_OPT1_END".into(),
                },
                ElicitationOption {
                    value: "opt2".into(),
                    label: "方案二：启用全量折行与自适应抽屉高度_OPT2_END".into(),
                    description: "第二选项补充说明文字，用于验证多行选项任意一行均可点击选中_OPT2_DESC".into(),
                },
                ElicitationOption {
                    value: "opt3".into(),
                    label: "方案三：保留原有行为_OPT3_END".into(),
                    description: String::new(),
                },
            ]),
            other_key: None,
            other_title: String::new(),
        }],
    };
    app.handle_acp_event(AcpEvent::ElicitationRequested(req));

    // 1. 常规高度下抽屉按真实折行行数自动增高，问题标题、两行说明与全部长选项说明完整可见且无滚动折叠
    let mut term = Terminal::new(TestBackend::new(80, 36)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let full_view = buffer_to_text(term.backend().buffer(), 80, 36);
    for marker in [
        "TITLE_END",
        "DESC_END",
        "OPT1_END",
        "OPT2_END",
        "OPT2_DESC",
        "OPT3_END",
    ] {
        assert!(
            full_view.contains(marker),
            "elicitation drawer must wrap without clipping {marker}:\n{full_view}"
        );
    }
    assert_eq!(app.last_hits.overlay.elicitation.max_scroll, 0);
    let opt2_rect = app.last_hits.overlay.elicitation.options[1].0;
    assert!(
        opt2_rect.height >= 2,
        "wrapped option with description should span multiple clickable rows: {opt2_rect:?}"
    );

    // 2. 极矮终端下抽屉溢出时明确展示顶部滚动提示并支持滚轮与 PageUp 完整翻阅
    let mut short_term = Terminal::new(TestBackend::new(70, 14)).unwrap();
    short_term.draw(|f| app.render(f)).unwrap();
    assert!(
        app.last_hits.overlay.elicitation.max_scroll > 0,
        "short terminal should trigger scrollable viewport"
    );
    let short_view = buffer_to_text(short_term.backend().buffer(), 70, 14);
    assert!(
        short_view.contains("还有"),
        "overflowing drawer must display explicit scroll hint:\n{short_view}"
    );
    let area = app.last_hits.overlay.elicitation.area;
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::ScrollDown,
        column: area.x + 2,
        row: area.y + 2,
        modifiers: KeyModifiers::NONE,
    });
    short_term.draw(|f| app.render(f)).unwrap();
    assert!(app.last_hits.overlay.elicitation.scroll_offset > 0);
    app.handle_key(KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE));
    short_term.draw(|f| app.render(f)).unwrap();
    assert_eq!(app.last_hits.overlay.elicitation.scroll_offset, 0);

    // 3. 在常规高度下点击第 2 项折行后的第 2 行，应直接命中并提交第 2 项
    term.draw(|f| app.render(f)).unwrap();
    let opt2 = app.last_hits.overlay.elicitation.options[1].0;
    for kind in [
        MouseEventKind::Down(MouseButton::Left),
        MouseEventKind::Up(MouseButton::Left),
    ] {
        app.handle_mouse(MouseEvent {
            kind,
            column: opt2.x + 2,
            row: opt2.y + 1,
            modifiers: KeyModifiers::NONE,
        });
    }
    assert!(
        app.elicitation.is_none(),
        "clicking wrapped row of option 2 should submit"
    );
}
