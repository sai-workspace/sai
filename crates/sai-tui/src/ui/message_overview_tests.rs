//! 【终端】【消息速览】验证实际终端帧的轮次定位、悬停摘要和可选偏好。

use crate::app::App;
use crate::i18n::UiLang;
use crate::theme::{self, ThemePreset};
use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::{Terminal, backend::TestBackend, layout::Rect};
use sai_core::acp::TurnMetrics;
use sai_core::prefs::UserPrefs;
use unicode_width::UnicodeWidthStr;

/// 【终端】【速览夹具】构造含 count 轮消息的主会话，返回应用。
fn setup(count: usize) -> App {
    theme::init(ThemePreset::MiyuLavender, true);
    let mut app = App::new(None, "workspace".into(), None, true, false);
    app.connecting = false;
    app.transcript.session_id = Some("overview".into());
    app.tool_labels = UiLang::Zh;
    for n in 1..=count {
        app.transcript.push_user(format!("**提问 {n}**"), vec![]);
        app.transcript.append_assistant(&format!(
            "## 回复 {n}\n\n| 任务 | 进度 |\n| --- | --- |\n| 编译 | 完成 |"
        ));
    }
    app
}

/// 【终端】【读取预览】返回终端 term 在 area 内的可见文字，每个宽字符只读取一次。
fn capture(term: &Terminal<TestBackend>, area: Rect) -> String {
    let mut output = String::new();
    for row in area.y..area.bottom() {
        let mut col = area.x;
        while col < area.right() {
            let cell = term.backend().buffer()[(col, row)].symbol();
            col += cell.width().max(1) as u16;
            output.push_str(cell);
        }
        output.push('\n');
    }
    output
}

/// 【终端】【鼠标操作】向应用 app 的第 index 个可见刻度发送事件 kind。
fn mouse(app: &mut App, index: usize, kind: MouseEventKind) {
    let hits = &app.last_hits.overview;
    let column = hits.area.x + 1;
    let row = hits.ticks[index].row;
    app.handle_mouse(MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    });
}

/// 【终端】【设置兼容】旧配置默认隐藏，命令可重复设置并独立于侧栏。
#[test]
fn opt_in_and_preferences_round_trip() {
    let mut prefs: UserPrefs = serde_json::from_str("{}").unwrap();
    assert!(!prefs.show_message_overview);
    let mut app = setup(3);
    let mut term = Terminal::new(TestBackend::new(130, 29)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    assert!(app.last_hits.overview.ticks.is_empty());
    app.submit_text("/overview".into());
    app.submit_text("/overview on".into());
    app.submit_text("/overview invalid".into());
    assert!(app.show_message_overview && app.show_sidebar);
    prefs.show_message_overview = app.show_message_overview;
    let json = serde_json::to_string(&prefs).unwrap();
    app.submit_text("/overview off".into());
    assert!(!app.show_message_overview);
    app.apply_reloaded_user_prefs(serde_json::from_str(&json).unwrap());
    assert!(app.show_message_overview);
    app.submit_text("/sidebar".into());
    term.draw(|f| app.render(f)).unwrap();
    assert!(!app.show_sidebar);
    assert_eq!(app.last_hits.overview.total, 3);
}

/// 【终端】【跳转定位】不同宽度下悬停只预览，单击跳到对应用户消息并保留输入草稿。
#[test]
fn hover_and_click_use_measured_rows_and_stay_inside_main_pane() {
    for width in [32, 80, 120, 160] {
        let mut app = setup(7);
        app.show_message_overview = true;
        app.editor.set_text("未发送草稿");
        let mut term = Terminal::new(TestBackend::new(width, 34)).unwrap();
        term.draw(|f| app.render(f)).unwrap();
        let rail = &app.last_hits.overview;
        assert_eq!(rail.ticks.len(), 7);
        assert!(rail.area.x >= app.last_hits.scrollbar.right());
        assert!(rail.area.right() <= app.last_hits.main_area.right());
        let target = app.last_hits.entry_starts[&rail.ticks[1].entry];
        let old = app.scroll;
        mouse(&mut app, 1, MouseEventKind::Moved);
        term.draw(|f| app.render(f)).unwrap();
        let popup = app.last_hits.overview.popup.unwrap();
        assert!(popup.bottom() <= app.last_hits.body.bottom());
        let card = capture(&term, popup);
        assert!(
            card.contains("2/7") && card.contains("提问 2") && card.contains("回复 2"),
            "{card}"
        );
        assert!(!card.contains("---") && !card.contains("**"));
        assert_eq!(app.scroll, old);
        mouse(&mut app, 1, MouseEventKind::Down(MouseButton::Left));
        mouse(&mut app, 1, MouseEventKind::Up(MouseButton::Left));
        term.draw(|f| app.render(f)).unwrap();
        assert!(!app.auto_follow);
        assert_eq!(app.scroll, target);
        assert!(app.last_hits.overview.popup.is_none());
        assert_eq!(app.editor.text(), "未发送草稿");
    }
}

/// 【终端】【速览边框】无参数，验证悬停时四角和两侧实际输出完整，移开后背景文字恢复，无返回值。
#[test]
fn overview_border_survives_wide_text_and_restores_it_on_leave() {
    let mut crossed_corner = false;
    for width in [80, 81, 120, 121] {
        // 1. 相邻两种宽度使浮层左边缘分别落在汉字的起始列和占位列
        let mut app = setup(0);
        app.show_message_overview = true;
        app.transcript.push_user("查看统计".into(), vec![]);
        app.transcript.append_assistant(&"统计".repeat(600));
        let mut term = Terminal::new(TestBackend::new(width, 28)).unwrap();
        term.draw(|f| app.render(f)).unwrap();
        let body = app.last_hits.body;
        let original = capture(&term, body);
        let background = term.backend().buffer().clone();
        mouse(&mut app, 0, MouseEventKind::Moved);
        term.draw(|f| app.render(f)).unwrap();
        let popup = app.last_hits.overview.popup.unwrap();
        crossed_corner |= background[(popup.x - 1, popup.y)].symbol().width() > 1;

        // 2. 检查差分实际发出的边框和选区快照，避免只看绘制前的缓冲区
        for y in popup.y..popup.bottom() {
            let (left, right) = if y == popup.y {
                ("╭", "╮")
            } else if y == popup.bottom() - 1 {
                ("╰", "╯")
            } else {
                ("│", "│")
            };
            for (x, expected) in [(popup.x, left), (popup.right() - 1, right)] {
                assert_eq!(
                    term.backend().buffer()[(x, y)].symbol(),
                    expected,
                    "width={width}, ({x},{y})"
                );
                assert!(
                    app.last_hits
                        .screen_snapshot
                        .row_cells(y)
                        .any(|cell| cell == (x, 1, expected))
                );
            }
        }

        // 3. 移开鼠标，整个正文应恢复到打开速览前的内容
        app.handle_mouse(MouseEvent {
            kind: MouseEventKind::Moved,
            column: body.x,
            row: body.y,
            modifiers: KeyModifiers::NONE,
        });
        term.draw(|f| app.render(f)).unwrap();
        assert!(app.last_hits.overview.popup.is_none());
        assert_eq!(capture(&term, body), original);
    }
    assert!(crossed_corner, "样本必须覆盖汉字跨过左上角的情形");
}

/// 【终端】【长会话】滚轮查看早期轮次时正文保持原位，点击后恢复按正文位置定位。
#[test]
fn overflow_wheel_pages_independently() {
    let mut app = setup(60);
    app.show_message_overview = true;
    let mut term = Terminal::new(TestBackend::new(86, 22)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let first = app.last_hits.overview.first;
    assert!(first > 1);
    let old = app.scroll;
    for _ in 0..2 {
        mouse(&mut app, 0, MouseEventKind::ScrollUp);
    }
    term.draw(|f| app.render(f)).unwrap();
    assert_eq!(app.last_hits.overview.first, first - 2);
    assert_eq!(old, app.scroll);
    assert!(app.auto_follow);
    let target = app.last_hits.entry_starts[&app.last_hits.overview.ticks[0].entry];
    mouse(&mut app, 0, MouseEventKind::Up(MouseButton::Left));
    term.draw(|f| app.render(f)).unwrap();
    assert_eq!(app.scroll, target);
}

/// 【终端】【显示宽度】三档宽度共用输入与正文边界，每条提问独占刻度，阅读位置保持高亮。
#[test]
fn display_width_preserves_active_tick_and_sidebar() {
    let mut app = setup(6);
    let mut term = Terminal::new(TestBackend::new(188, 36)).unwrap();
    app.show_message_overview = true;
    for (label, width) in [("较窄", 84), ("wide", 116), ("铺满", 147)] {
        app.submit_text(format!("/width {label}"));
        term.draw(|f| app.render(f)).unwrap();
        let hits = &app.last_hits;
        assert_eq!(hits.body.width, width);
        assert_eq!(hits.input_area.width, width);
        assert_eq!(hits.overview.ticks.len(), 6);
        assert!(hits.overview.area.right() <= hits.sidebar.area.x);
        assert_eq!(capture(&term, hits.overview.area).matches("━━━").count(), 1);
    }
    mouse(&mut app, 1, MouseEventKind::Up(MouseButton::Left));
    term.draw(|f| app.render(f)).unwrap();
    let rail = &app.last_hits.overview;
    let tick = Rect::new(rail.area.x, rail.ticks[1].row, 3, 1);
    assert_eq!(capture(&term, tick).trim(), "━━━");
}

/// 【终端】【布局降级】极小窗口和弹窗不显示刻度，恢复宽度后可预览错误摘要。
#[test]
fn hide_for_small_views_and_modal_overlays() {
    let mut app = setup(0);
    app.transcript.push_user("Invalid input".into(), vec![]);
    app.transcript.push_notice("Missing file", true);
    app.tool_labels = UiLang::Semantic;
    app.show_message_overview = true;
    for (w, h) in [(31, 25), (60, 8)] {
        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        term.draw(|f| app.render(f)).unwrap();
        assert!(app.last_hits.overview.ticks.is_empty());
    }
    let mut term = Terminal::new(TestBackend::new(100, 30)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    mouse(&mut app, 0, MouseEventKind::Moved);
    term.draw(|f| app.render(f)).unwrap();
    let card = capture(&term, app.last_hits.overview.popup.unwrap());
    assert!(
        card.contains("Error") && card.contains("Missing file"),
        "{card}"
    );
    app.submit_text("/help".into());
    term.draw(|f| app.render(f)).unwrap();
    assert!(app.last_hits.overview.ticks.is_empty());
}

/// 【终端】【速览时间】验证右侧卡片保留用户标题、助手摘要并追加持久化结束时间。
#[test]
fn preview_card_renders_turn_metrics() {
    let mut app = setup(1);
    app.show_message_overview = true;
    let assistant_id = app
        .transcript
        .entries
        .iter()
        .find(|entry| {
            matches!(
                entry.kind,
                sai_core::transcript::EntryKind::Assistant { .. }
            )
        })
        .map(|entry| entry.id)
        .unwrap();
    app.transcript.turn_metrics.insert(
        assistant_id,
        TurnMetrics {
            finished_at_ms: 1_700_000_000_000,
            elapsed_ms: 2_400,
            ttft_ms: Some(320),
            tokens_per_second: Some(42.5),
            output_tokens: 102,
            context_tokens: 8_192,
            cache_hit_percent: Some(75),
            model_label: "test-model".into(),
            stop_reason: "end_turn".into(),
        },
    );
    let mut term = Terminal::new(TestBackend::new(120, 30)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    mouse(&mut app, 0, MouseEventKind::Moved);
    term.draw(|f| app.render(f)).unwrap();
    let card = capture(&term, app.last_hits.overview.popup.unwrap());
    let expected_time = chrono::DateTime::from_timestamp_millis(1_700_000_000_000)
        .unwrap()
        .with_timezone(&chrono::Local)
        .format("%H:%M")
        .to_string();
    assert!(card.contains("提问 1"), "{card}");
    assert!(card.contains("回复 1"), "{card}");
    assert!(card.contains(&expected_time), "{card}");
    assert!(!card.contains("test-model"), "{card}");
    assert!(!card.contains("TTFT"), "{card}");
    assert!(!card.contains("tok/s"), "{card}");
    assert!(!card.contains("ctx"), "{card}");
}
