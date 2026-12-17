//! 【代理提问】【时间线问答卡片单元测试】覆盖展开细则、零截断回放与防文字重复回归。

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use serde_json::json;
use unicode_width::UnicodeWidthStr;

use crate::acp::{
    AcpEvent, ElicitationField, ElicitationFieldKind, ElicitationOption, ElicitationRequest,
    SessionUpdate,
};
use crate::app::App;
use crate::theme::{self, ThemePreset};

/// 将测试终端缓冲区导出为逐行纯文本快照。
///
/// 参数:
/// - `term`: 离屏测试终端
///
/// 返回:
/// - 完整屏幕纯文本
fn screen_text(term: &Terminal<TestBackend>) -> String {
    let buf = term.backend().buffer();
    let area = buf.area;
    let mut out = String::new();
    for y in 0..area.height {
        let mut x = 0;
        while x < area.width {
            let sym = buf[(x, y)].symbol();
            out.push_str(sym);
            x += u16::try_from(sym.width()).unwrap_or(1).max(1);
        }
        out.push('\n');
    }
    out
}

#[test]
fn answering_elicitation_renders_expanded_qa_details_in_transcript_without_truncation() {
    theme::init(ThemePreset::MiyuLavender, true);
    let mut app = App::new(None, "/tmp/agy-tui".into(), None, true, false);
    app.connecting = false;
    app.busy = true;
    app.transcript.session_id = Some("sess-qa".into());
    app.transcript
        .push_user("帮我规划发布方案".into(), Vec::new());

    // 1. 收到 ask_question 工具调用与 elicitation/create 请求
    app.handle_acp_event(AcpEvent::Update {
        session_id: "sess-qa".into(),
        update: SessionUpdate::ToolCall {
            call_id: "ask_qa_1".into(),
            name: "ask_question".into(),
            title: "Ask User Question".into(),
            kind: "other".into(),
            status: "in_progress".into(),
            raw_input: None,
            output: None,
            diffs: Vec::new(),
            images: Vec::new(),
        },
    });
    app.handle_acp_event(AcpEvent::ElicitationRequested(ElicitationRequest {
        rpc_id: json!(17),
        session_id: "sess-qa".into(),
        elicitation_id: "el-qa".into(),
        mode: "form".into(),
        message: "The agent has 2 questions.".into(),
        url: None,
        fields: vec![
            ElicitationField {
                key: "q0".into(),
                title: "请选择目标发布环境？".into(),
                description: "用于确定灰度比例与回滚策略".into(),
                required: true,
                kind: ElicitationFieldKind::SingleSelect(vec![
                    ElicitationOption {
                        value: "prod".into(),
                        label: "生产环境".into(),
                        description: String::new(),
                    },
                    ElicitationOption {
                        value: "Other".into(),
                        label: "Other".into(),
                        description: String::new(),
                    },
                ]),
                other_key: Some("q0_other".into()),
                other_title: "自定义".into(),
            },
            ElicitationField {
                key: "q1".into(),
                title: "需要附带哪些自动化检查？".into(),
                description: String::new(),
                required: true,
                kind: ElicitationFieldKind::MultiSelect {
                    options: vec![
                        ElicitationOption {
                            value: "unit".into(),
                            label: "单元测试".into(),
                            description: String::new(),
                        },
                        ElicitationOption {
                            value: "lint".into(),
                            label: "静态检查".into(),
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

    // 2. 第 1 题选自定义并输入灰度说明，第 2 题勾选两项并回车提交
    app.handle_key(KeyEvent::new(KeyCode::Char('2'), KeyModifiers::NONE));
    for ch in "预发灰度5%".chars() {
        app.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    app.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE));
    app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    app.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE));
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(app.elicitation.is_none());

    // 3. 模拟服务端稍后回传极简 ToolCallUpdate，不应覆盖已归档的完整问答细则
    app.handle_acp_event(AcpEvent::Update {
        session_id: "sess-qa".into(),
        update: SessionUpdate::ToolCallUpdate {
            call_id: "ask_qa_1".into(),
            name: None,
            title: None,
            kind: None,
            status: Some("completed".into()),
            raw_input: None,
            output: Some("ok".into()),
            diffs: Vec::new(),
            images: Vec::new(),
        },
    });

    let mut term = Terminal::new(TestBackend::new(100, 32)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let text = screen_text(&term);
    for expected in [
        "提问",
        "2 个问题",
        "问1 请选择目标发布环境？",
        "用于确定灰度比例与回滚策略",
        "自定义: 预发灰度5%",
        "问2 需要附带哪些自动化检查？",
        "单元测试",
        "静态检查",
    ] {
        assert!(
            text.contains(expected),
            "post-answer transcript card must render expanded Q&A detail {expected:?}:\n{text}"
        );
    }
    assert_eq!(
        text.matches("请选择目标发布环境？").count(),
        1,
        "expanded multi-question card must not repeat Q1 in header:\n{text}"
    );

    // 4. 点击提问卡片标题行支持手动收起，收起后标题应恢复显示首题摘要
    let header_y = app
        .last_hits
        .body_rows
        .iter()
        .find(|(_, _, toggleable, _)| *toggleable)
        .map(|(y, _, _, _)| *y)
        .expect("question card header should be toggleable");
    let click_x = app.last_hits.body.x + 2;
    for kind in [
        MouseEventKind::Down(MouseButton::Left),
        MouseEventKind::Up(MouseButton::Left),
    ] {
        app.handle_mouse(MouseEvent {
            kind,
            column: click_x,
            row: header_y,
            modifiers: KeyModifiers::NONE,
        });
    }
    term.draw(|f| app.render(f)).unwrap();
    let collapsed = screen_text(&term);
    assert!(
        !collapsed.contains("预发灰度5%"),
        "clicking header should collapse Q&A details:\n{collapsed}"
    );
    assert!(
        collapsed.contains("请选择目标发布环境？"),
        "collapsed header should show first question summary:\n{collapsed}"
    );
}

#[test]
fn single_question_expanded_card_never_duplicates_question_or_intro_message() {
    theme::init(ThemePreset::MiyuLavender, true);
    let mut app = App::new(None, "/tmp/agy-tui".into(), None, true, false);
    app.connecting = false;
    app.busy = true;
    app.transcript.session_id = Some("sess-dedup".into());
    app.transcript
        .push_user("发一道单选测试题".into(), Vec::new());

    // 1. 复现单题带顶层说明场景：message="这是一个测试提问"，题干="这是一道测试单选题，请选择任意选项。"
    app.handle_acp_event(AcpEvent::Update {
        session_id: "sess-dedup".into(),
        update: SessionUpdate::ToolCall {
            call_id: "ask_dedup_1".into(),
            name: "ask_question".into(),
            title: "这是一道测试单选题，请选择任意选项。".into(),
            kind: "question".into(),
            status: "in_progress".into(),
            raw_input: None,
            output: None,
            diffs: Vec::new(),
            images: Vec::new(),
        },
    });
    app.handle_acp_event(AcpEvent::ElicitationRequested(ElicitationRequest {
        rpc_id: json!(21),
        session_id: "sess-dedup".into(),
        elicitation_id: "el-dedup".into(),
        mode: "form".into(),
        message: "这是一个测试提问".into(),
        url: None,
        fields: vec![ElicitationField {
            key: "q0".into(),
            title: "这是一道测试单选题，请选择任意选项。".into(),
            description: String::new(),
            required: true,
            kind: ElicitationFieldKind::SingleSelect(vec![
                ElicitationOption {
                    value: "a".into(),
                    label: "选项 A".into(),
                    description: String::new(),
                },
                ElicitationOption {
                    value: "b".into(),
                    label: "选项 B".into(),
                    description: String::new(),
                },
            ]),
            other_key: None,
            other_title: String::new(),
        }],
    }));
    app.handle_key(KeyEvent::new(KeyCode::Char('1'), KeyModifiers::NONE));
    assert!(app.elicitation.is_none());

    // 2. 展开态下题干与顶层说明均只能出现一次，绝不能同时在标题行和正文重复渲染
    let mut term = Terminal::new(TestBackend::new(100, 28)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let expanded_view = screen_text(&term);
    assert_eq!(
        expanded_view
            .matches("这是一道测试单选题，请选择任意选项。")
            .count(),
        1,
        "expanded single-question card must not duplicate question text in header and body:\n{expanded_view}"
    );
    assert_eq!(
        expanded_view.matches("这是一个测试提问").count(),
        1,
        "intro message must appear exactly once:\n{expanded_view}"
    );
    assert!(
        expanded_view.contains("选项 A"),
        "answer must remain visible:\n{expanded_view}"
    );

    // 3. 手动折叠后，标题行应回退展示单题题干摘要
    let header_y = app
        .last_hits
        .body_rows
        .iter()
        .find(|(_, _, toggleable, _)| *toggleable)
        .map(|(y, _, _, _)| *y)
        .expect("single question header should be toggleable");
    let click_x = app.last_hits.body.x + 2;
    for kind in [
        MouseEventKind::Down(MouseButton::Left),
        MouseEventKind::Up(MouseButton::Left),
    ] {
        app.handle_mouse(MouseEvent {
            kind,
            column: click_x,
            row: header_y,
            modifiers: KeyModifiers::NONE,
        });
    }
    term.draw(|f| app.render(f)).unwrap();
    let collapsed_view = screen_text(&term);
    assert_eq!(
        collapsed_view
            .matches("这是一道测试单选题，请选择任意选项。")
            .count(),
        1,
        "collapsed header should show question text once:\n{collapsed_view}"
    );
}

#[test]
fn resumed_ask_question_tool_renders_full_questions_and_long_answers_without_folding() {
    theme::init(ThemePreset::MiyuLavender, true);
    let mut app = App::new(None, "/tmp/agy-tui".into(), None, true, false);
    app.connecting = false;
    app.auto_follow = false;
    app.transcript.session_id = Some("sess-resume-qa".into());
    app.transcript.push_user("继续历史会话".into(), Vec::new());

    // 构造 12 道问答（超过普通工具 24 行截断上限），模拟会话恢复时仅收到 ToolCall
    let questions: Vec<_> = (0..12)
        .map(|i| {
            json!({
                "question": format!("历史确认问题第 {:02} 题", i + 1),
                "options": ["选项A", "选项B"]
            })
        })
        .collect();
    let mut ans_map = serde_json::Map::new();
    for i in 0..12 {
        ans_map.insert(format!("q{i}"), json!(format!("历史回答内容_{:02}", i + 1)));
    }
    app.handle_acp_event(AcpEvent::Update {
        session_id: "sess-resume-qa".into(),
        update: SessionUpdate::ToolCall {
            call_id: "ask_hist_1".into(),
            name: "ask_question".into(),
            title: "Ask User Question".into(),
            kind: "question".into(),
            status: "completed".into(),
            raw_input: Some(json!({ "questions": questions })),
            output: Some(serde_json::Value::Object(ans_map).to_string()),
            diffs: Vec::new(),
            images: Vec::new(),
        },
    });

    let mut term = Terminal::new(TestBackend::new(100, 64)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let text = screen_text(&term);
    assert!(
        text.contains("历史确认问题第 01 题")
            && text.contains("历史回答内容_01")
            && text.contains("历史确认问题第 12 题")
            && text.contains("历史回答内容_12"),
        "resumed ask_question card must expand all 12 Q&A pairs without 24-line folding:\n{text}"
    );
    assert_eq!(
        text.matches("历史确认问题第 01 题").count(),
        1,
        "resumed expanded multi-question card must not repeat Q1 in header:\n{text}"
    );
    assert!(
        !text.contains("剩余"),
        "question details must never be auto-folded:\n{text}"
    );
}
