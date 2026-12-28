//! 【用量统计】【终端回归】真实渲染、命令补全、范围切换和额度入口隔离。

use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use sai_core::kernel::ai::{AssistantMessage, LlmMessage, LlmUsage, WireApi};
use sai_core::kernel::session::jsonl_store::JsonlSessionStore;
use sai_core::kernel::session::{SessionEntryKind, SessionTree, generate_session_id};

use super::{Action, Period, UiLang};
use crate::app::App;
use crate::usage::tests::render_screen;

/// 【用量统计】【等待读取】为 app 推进实际定时器直到收到结果，无返回值。
fn settle(app: &mut App) {
    let start = Instant::now();
    while app.is_usage_loading() {
        app.tick_timers();
        assert!(start.elapsed() < Duration::from_secs(5));
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// 【用量统计】【模拟按键】将 code 作为无修饰按键交给 app，无返回值。
fn press(app: &mut App, code: KeyCode) {
    app.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
}

/// 【用量统计】【点击控件】在 app 最近一帧中找到 action 并发送真实鼠标事件，无返回值。
fn click(app: &mut App, action: Action) {
    let r = app
        .usage_page
        .as_ref()
        .unwrap()
        .hits
        .iter()
        .find(|(_, a)| *a == action)
        .unwrap()
        .0;
    assert!(app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: r.x,
        row: r.y,
        modifiers: KeyModifiers::NONE
    }));
}

/// 【用量统计】【选中样式】无参数，验证宽屏快捷键提示不会覆盖当前时段的前景色和背景色，无返回值。
#[test]
fn usage_stats_range_hint_preserves_selected_colors() {
    use ratatui::{Terminal, backend::TestBackend};

    crate::theme::init(crate::theme::ThemePreset::MiyuLavender, true);
    let palette = crate::theme::palette();
    let mut term = Terminal::new(TestBackend::new(96, 1)).unwrap();
    for width in [36, 96] {
        let mut stats = super::StatsState::default();
        term.draw(|frame| {
            super::selector(
                frame,
                ratatui::layout::Rect::new(0, 0, width, 1),
                UiLang::Semantic,
                &mut stats,
            );
        })
        .unwrap();
        let (range, _) = stats
            .hits
            .iter()
            .find(|(_, action)| *action == Action::Period(Period::Month))
            .unwrap();
        let cell = &term.backend().buffer()[(range.x + 1, range.y)];
        assert_eq!(cell.symbol(), "3");
        assert_eq!(cell.bg, palette.accent);
        assert_eq!(cell.fg, palette.on_accent, "width={width}");
    }
}
/// 【用量统计】【操作回归】无参数，验证本地会话启动路径、数据刷新、鼠标、窄屏和英文界面。
#[test]
fn usage_stats_page_tracks_periods_refresh_and_quota() {
    crate::theme::init(crate::theme::ThemePreset::MiyuLavender, true);
    let dir = std::env::temp_dir().join(generate_session_id());
    let mut app = App::new(None, "/tmp/stats".into(), None, true, false);
    app.connecting = false;
    app.primary_host.builtin_launch.sessions_dir = Some(dir.clone());
    app.editor.insert_str("/stat");
    assert!(
        app.active_completion_menu()
            .unwrap()
            .items
            .iter()
            .any(|row| row.label == "/stats")
    );
    app.editor.clear();
    app.submit_text("/stats".into());
    assert!(!app.usage_cache.loading);
    assert!(app.usage_modal.is_none(), "用量统计应直接打开独立页面");
    settle(&mut app);
    assert!(render_screen(&mut app, 90, 24).contains("所选时段暂无用量"));
    // 1. 首次打开后写入数据，刷新应复用当前页面
    let mut tree = SessionTree::new("/tmp/stats".into(), None);
    tree.append(SessionEntryKind::Message {
        message: LlmMessage::Assistant(AssistantMessage {
            content: Vec::new(),
            api: WireApi::OpenAiResponses,
            provider: "Local".into(),
            model: "Demo".into(),
            usage: LlmUsage {
                input: 2000,
                output: 500,
                cache_read: 8000,
                thought: 75,
                cost_usd: 0.12,
                ..Default::default()
            },
            stop_reason: Default::default(),
            error_message: None,
            timestamp: 1,
        }),
    });
    JsonlSessionStore::new(dir.clone()).create(&tree).unwrap();
    click(&mut app, Action::Refresh);
    settle(&mut app);
    let wide = render_screen(&mut app, 106, 30);
    for label in [
        "用量统计",
        "30 天",
        "≈$0.12",
        "命中率 80%",
        "缓存读取",
        "Demo / Local",
        "1.05万",
        "输入 1万",
        "输出 500",
        "每次 1.05万",
    ] {
        assert!(wide.contains(label), "{label}\n{wide}");
    }
    click(&mut app, Action::Period(Period::Today));
    let today = render_screen(&mut app, 90, 24);
    assert!(today.contains("00h") && today.contains("23h"), "{today}");
    click(&mut app, Action::Bucket(10));
    assert!(render_screen(&mut app, 90, 24).contains("10:00–10:59"));
    press(&mut app, KeyCode::Right);
    let narrow = render_screen(&mut app, 44, 14);
    assert!(narrow.contains("缓存读取"), "{narrow}");
    let mut mouse = MouseEvent {
        kind: MouseEventKind::ScrollDown,
        column: 4,
        row: 4,
        modifiers: KeyModifiers::NONE,
    };
    assert!(app.handle_mouse(mouse));
    assert_eq!(app.usage_page.as_ref().unwrap().scroll, 3);
    press(&mut app, KeyCode::Home);
    click(&mut app, Action::Details);
    let details = render_screen(&mut app, 44, 14);
    assert!(
        details.contains("Demo / Local")
            && details.contains("缓存写入 0")
            && details.contains("Token 10,500")
            && details.contains("新输入 2,000"),
        "{details}"
    );
    press(&mut app, KeyCode::Char('d'));
    press(&mut app, KeyCode::Char(']'));
    let chart = render_screen(&mut app, 44, 14);
    assert!(chart.contains("输入 0  输出 0"), "{chart}");
    let page = app.usage_page.as_ref().unwrap();
    let r = page
        .hits
        .iter()
        .find(|(_, a)| *a == Action::Bucket(2))
        .unwrap()
        .0;
    mouse.column = r.x;
    mouse.row = r.y;
    mouse.kind = MouseEventKind::Moved;
    assert!(app.handle_mouse(mouse));
    let page = app.usage_page.as_ref().unwrap();
    assert_eq!(page.selected, Some(0));
    let range = page.report().unwrap().series[2].range.clone();
    assert!(render_screen(&mut app, 44, 14).contains(&range));
    mouse.column = 0;
    assert!(app.handle_mouse(mouse));
    assert_eq!(app.usage_page.as_ref().unwrap().hover, None);
    press(&mut app, KeyCode::End);
    assert!(render_screen(&mut app, 44, 14).contains("Demo / Local"));
    assert_eq!(app.usage_page.as_ref().unwrap().period, Period::Week);
    // 2. 缩放、关闭和重新进入统计不能触发外部额度请求
    for (w, h) in [(12, 6), (26, 9), (53, 14), (1, 1)] {
        let _ = render_screen(&mut app, w, h);
    }
    press(&mut app, KeyCode::Esc);
    assert!(app.usage_modal.is_none());
    assert!(app.usage_page.is_none());
    app.tool_labels = UiLang::Semantic;
    app.submit_text("/usage stats".into());
    settle(&mut app);
    let en = render_screen(&mut app, 104, 30);
    assert!(
        en.contains("Usage statistics")
            && en.contains("Cache read")
            && en.contains("Hit 80%")
            && en.contains("10.5K")
            && en.contains("Input 10K"),
        "{en}"
    );
    assert!(!app.usage_cache.loading);
    click(&mut app, Action::Quota);
    assert!(render_screen(&mut app, 100, 28).contains("AGY Account Quota"));
    press(&mut app, KeyCode::Char('s'));
    settle(&mut app);
    assert!(render_screen(&mut app, 100, 28).contains("Usage statistics"));
    std::fs::remove_dir_all(dir).unwrap();
}

/// 【用量统计】【页面隔离】无参数，从状态菜单进入后验证输入、滚动和返回均不改变原有对话，无返回值。
#[test]
fn usage_stats_status_route_isolates_chat_and_retries_read_errors() {
    let dir = std::env::temp_dir().join(generate_session_id());
    std::fs::write(&dir, "not a directory").unwrap();
    let mut app = App::new(None, "/tmp/stats".into(), None, true, false);
    app.connecting = false;
    app.primary_host.builtin_launch.sessions_dir = Some(dir.clone());
    app.submit_text("/status".into());
    let picker = app.picker.as_mut().unwrap();
    picker.selected = picker
        .items
        .iter()
        .position(|row| row.id == "stats")
        .unwrap();
    app.editor.insert_str("draft to keep");
    app.scroll = 17;
    app.sidebar_scroll = 8;
    press(&mut app, KeyCode::Enter);
    settle(&mut app);
    let screen = render_screen(&mut app, 80, 24);
    assert!(screen.contains("读取历史失败"), "{screen}");
    assert!(app.picker.is_none() && app.usage_modal.is_none());
    assert!(!screen.contains("draft to keep"));
    assert!(app.last_hits.input_area.is_empty() && app.last_hits.cursor_pos.is_none());
    assert!(app.last_hits.overlay.usage_modal.popup.is_empty());
    app.handle_paste("hidden input".into());
    press(&mut app, KeyCode::Char('x'));
    let mut mouse = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 0,
        row: 23,
        modifiers: KeyModifiers::NONE,
    };
    app.handle_mouse(mouse);
    mouse.kind = MouseEventKind::ScrollUp;
    app.handle_mouse(mouse);
    assert!(app.usage_page.is_some());
    std::fs::remove_file(&dir).unwrap();
    press(&mut app, KeyCode::Char('r'));
    settle(&mut app);
    assert!(render_screen(&mut app, 80, 24).contains("所选时段暂无用量"));
    press(&mut app, KeyCode::Char('1'));
    press(&mut app, KeyCode::BackTab);
    assert_eq!(app.usage_page.as_ref().unwrap().period, Period::All);
    click(&mut app, Action::Back);
    assert!(app.usage_page.is_none() && !app.usage_cache.loading);
    assert_eq!(app.editor.text(), "draft to keep");
    assert_eq!((app.scroll, app.sidebar_scroll), (17, 8));
}

/// 【用量统计】【纯缓存趋势】无参数，验证缓存读写归入输入，低于最小柱高的缓存命中也不显示为输出，无返回值。
#[test]
fn usage_stats_cached_buckets_are_drawn_as_input() {
    use sai_core::usage_stats::{Bucket, Report, Totals};

    crate::theme::init(crate::theme::ThemePreset::MiyuLavender, true);
    let bucket = |read, write| Bucket {
        label: "00h".into(),
        range: "00:00–00:59".into(),
        totals: Totals {
            calls: 1,
            read,
            write,
            ..Default::default()
        },
    };
    let report = Report {
        totals: Totals {
            calls: 2,
            read: 8001,
            write: 2000,
            ..Default::default()
        },
        providers: vec![],
        models: vec![],
        series: vec![bucket(8000, 2000), bucket(1, 0)],
    };
    let mut chart = super::rows::Content::default();
    super::chart::append(&mut chart, &report, 84, 2, Some(0), UiLang::Zh);
    assert!(chart.lines[0].to_string().contains("峰值 1万"));
    let reading = chart.lines[chart.reading.unwrap()].to_string();
    assert!(reading.contains("输入 10,000  输出 0"), "{reading}");
    let input_color = chart.lines[0].spans[0].style.fg;
    let bottom = &chart.lines[2].spans;
    assert_eq!(bottom[0].style.fg, input_color);
    assert_eq!(bottom[2].style.fg, input_color);
}

/// 【用量统计】【单位边界】无参数，验证中文进位、英文缩写和极大整数显示，无返回值。
#[test]
fn usage_stats_localizes_token_units() {
    use super::rows::tokens;
    for (value, label) in [
        (9_999, "9,999"),
        (10_000, "1万"),
        (19_732, "1.97万"),
        (99_995_000, "1亿"),
        (u64::MAX, "1845京"),
    ] {
        assert_eq!(tokens(value, UiLang::Zh), label);
    }
    assert_eq!(tokens(2_500, UiLang::Semantic), "2.5K");
}
