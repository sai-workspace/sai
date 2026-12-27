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
        .last_hits
        .overlay
        .usage_modal
        .footer_actions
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
        let mut hits = super::UsageModalHits::default();
        term.draw(|frame| {
            super::selector(
                frame,
                ratatui::layout::Rect::new(0, 0, width, 1),
                Period::Month,
                UiLang::Semantic,
                &super::HoverTarget::None,
                &mut hits,
            );
        })
        .unwrap();
        let (range, _) = hits
            .footer_actions
            .iter()
            .find(|(_, action)| *action == Action::UsagePeriod(Period::Month))
            .unwrap();
        let cell = &term.backend().buffer()[(range.x + 1, range.y)];
        assert_eq!(cell.symbol(), "3");
        assert_eq!(cell.bg, palette.accent);
        assert_eq!(cell.fg, palette.on_accent, "width={width}");
    }
}
/// 【用量统计】【操作回归】无参数，验证本地会话启动路径、数据刷新、鼠标、窄屏和英文界面。
#[test]
fn usage_stats_modal_tracks_periods_refresh_and_quota() {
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
    settle(&mut app);
    assert!(render_screen(&mut app, 90, 24).contains("所选时段暂无用量"));
    // 1. 首次打开后写入数据，刷新应复用原来的弹窗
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
        "2.5K",
        "Demo / Local",
        "2,500",
    ] {
        assert!(wide.contains(label), "{label}\n{wide}");
    }
    click(&mut app, Action::UsagePeriod(Period::Today));
    let today = render_screen(&mut app, 90, 24);
    assert!(today.contains("00h") && today.contains("23h"), "{today}");
    click(&mut app, Action::UsageBucket(10));
    assert!(render_screen(&mut app, 90, 24).contains("10:00–10:59"));
    press(&mut app, KeyCode::Right);
    let narrow = render_screen(&mut app, 44, 14);
    assert!(narrow.contains("缓存读取"), "{narrow}");
    press(&mut app, KeyCode::End);
    assert!(render_screen(&mut app, 44, 14).contains("Demo / Local"));
    assert_eq!(
        app.usage_modal
            .as_ref()
            .unwrap()
            .stats
            .as_ref()
            .unwrap()
            .period,
        Period::Week
    );
    // 2. 缩放、关闭和重新进入统计不能触发外部额度请求
    for (w, h) in [(12, 6), (26, 9), (53, 14), (1, 1)] {
        let _ = render_screen(&mut app, w, h);
    }
    press(&mut app, KeyCode::Esc);
    assert!(app.usage_modal.is_none());
    app.tool_labels = UiLang::Semantic;
    app.submit_text("/usage stats".into());
    settle(&mut app);
    let en = render_screen(&mut app, 104, 30);
    assert!(
        en.contains("Usage statistics") && en.contains("Cache read") && en.contains("Hit 80%"),
        "{en}"
    );
    assert!(!app.usage_cache.loading);
    click(&mut app, Action::UsageSwitch);
    assert!(render_screen(&mut app, 100, 28).contains("AGY Account Quota"));
    press(&mut app, KeyCode::Char('s'));
    settle(&mut app);
    assert!(render_screen(&mut app, 100, 28).contains("Usage statistics"));
    std::fs::remove_dir_all(dir).unwrap();
}
