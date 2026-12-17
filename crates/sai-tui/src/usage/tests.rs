//! 【AGY 额度查询】【单元测试】校验 JSON/纯文本解析、ANSI 与 spinner 清洗、
//! 1970 纪元零点识别、双语倒计时与剪贴板摘要格式化。

use std::time::{Duration, Instant};

use chrono::{DateTime, Local, Utc};

use crate::i18n::UiLang;

use super::format::{
    format_clipboard_summary, format_freshness, format_percent, format_reset_summary,
    format_window_label,
};
use super::parse::{parse_usage_json, parse_usage_text, strip_ansi_and_cr};
use super::{UsageSnapshot, UsageSource, UsageWindow};

const SAMPLE_JSON: &str = r#"{"conversation_id":"","status":"SUCCESS","response":"Gemini Models\tWeekly Limit Remaining\t87%\t2026-12-12T21:54:59Z\n","command":{"name":"usage","data":{"description":"Within each group, models share a weekly limit and a 5-hour limit.","groups":[{"name":"Gemini Models","description":"Models within this group: Gemini 4 Neon, Gemini 4 Carbon","buckets":[{"id":"gemini-weekly","name":"Weekly Limit Remaining","window":"weekly","remaining_fraction":0.870545,"reset_time":"2026-12-12T21:54:59Z"},{"id":"gemini-5h","name":"Five Hour Limit Remaining","window":"5h","remaining_fraction":0.986261,"reset_time":"2026-12-08T11:16:48Z"}]},{"name":"Claude and GPT models","description":"Models within this group: Claude Opus 5.5, Claude Sonnet 5.5","buckets":[{"id":"3p-weekly","name":"Weekly Limit Remaining","window":"weekly","remaining_fraction":0.9441,"reset_time":"2026-12-12T14:01:52Z"},{"id":"3p-5h","name":"Five Hour Limit Remaining","window":"5h","remaining_fraction":1,"reset_time":"1970-01-01T00:00:00Z"}]}]}}}"#;

#[test]
fn parse_json_extracts_groups_models_and_filters_epoch_zero() {
    let parsed = parse_usage_json(SAMPLE_JSON).expect("parse agy usage json");
    assert_eq!(parsed.groups.len(), 2);

    let gemini = &parsed.groups[0];
    assert_eq!(gemini.name, "Gemini Models");
    assert_eq!(gemini.models, vec!["Gemini 4 Neon", "Gemini 4 Carbon"]);
    assert_eq!(gemini.buckets.len(), 2);
    assert_eq!(gemini.buckets[0].window, UsageWindow::Weekly);
    assert!((gemini.buckets[0].remaining_fraction - 0.870545).abs() < 1e-6);
    assert!(gemini.buckets[0].reset_at.is_some());

    let claude = &parsed.groups[1];
    assert_eq!(claude.name, "Claude and GPT models");
    assert_eq!(claude.buckets[1].window, UsageWindow::FiveHour);
    assert_eq!(claude.buckets[1].reset_at, None);
    assert_eq!(claude.buckets[1].raw_reset, None);
}

#[test]
fn parse_text_strips_spinner_ansi_and_handles_epoch_sentinel() {
    let raw = "\r\x1b[2K⠋ Fetching usage...\r\x1b[2KQuota:\n\
Gemini Models          Weekly Limit Remaining     97%   2026-12-14 09:45 CST\n\
Gemini Models          Five Hour Limit Remaining  96%   2026-12-08 15:18 CST\n\
Claude and GPT models  Weekly Limit Remaining     100%  1970-01-01 08:00 CST\n\
Claude and GPT models  Five Hour Limit Remaining  100%  1970-01-01 08:00 CST\n";

    let cleaned = strip_ansi_and_cr(raw);
    assert!(!cleaned.contains("Fetching usage"));

    let parsed = parse_usage_text(raw).expect("parse fallback text");
    assert_eq!(parsed.groups.len(), 2);
    assert_eq!(parsed.groups[0].name, "Gemini Models");
    assert_eq!(parsed.groups[0].buckets.len(), 2);
    assert_eq!(
        parsed.groups[0].buckets[0].raw_reset.as_deref(),
        Some("2026-12-14 09:45 CST")
    );
    assert!((parsed.groups[0].buckets[0].remaining_fraction - 0.97).abs() < 1e-6);

    // 1970-01-01 08:00 CST 纪元占位应被清洗为空，不再暴露错误日期
    assert_eq!(parsed.groups[1].buckets[0].reset_at, None);
    assert_eq!(parsed.groups[1].buckets[0].raw_reset, None);
    assert_eq!(parsed.groups[1].buckets[1].reset_at, None);
    assert_eq!(parsed.groups[1].buckets[1].raw_reset, None);
}

#[test]
fn formatting_is_bilingual_and_hides_epoch_zero() {
    let parsed = parse_usage_json(SAMPLE_JSON).expect("parse sample");
    let now: DateTime<Utc> = DateTime::parse_from_rfc3339("2026-12-08T06:22:00Z")
        .unwrap()
        .with_timezone(&Utc);

    let g5h = &parsed.groups[0].buckets[1];
    assert_eq!(format_window_label(g5h, UiLang::Zh), "5小时额度");
    assert_eq!(format_window_label(g5h, UiLang::Semantic), "5-Hour");
    assert_eq!(format_percent(g5h.remaining_fraction), "99%");
    assert_eq!(format_percent(0.045), "4.5%");

    let (zh_reset, zh_idle) = format_reset_summary(g5h, now, UiLang::Zh);
    assert!(!zh_idle);
    assert!(zh_reset.contains("4小时55分后"), "got: {zh_reset}");
    let (en_reset, en_idle) = format_reset_summary(g5h, now, UiLang::Semantic);
    assert!(!en_idle);
    assert!(en_reset.contains("in 4h 55m"), "got: {en_reset}");
    assert!(
        !en_reset
            .chars()
            .any(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c))
    );

    let c5h = &parsed.groups[1].buckets[1];
    let (zh_full, is_idle) = format_reset_summary(c5h, now, UiLang::Zh);
    assert!(is_idle);
    assert_eq!(zh_full, "满额 · 未计周期");
    let (en_full, is_idle_en) = format_reset_summary(c5h, now, UiLang::Semantic);
    assert!(is_idle_en);
    assert_eq!(en_full, "Full · idle");

    assert_eq!(format_freshness(Duration::from_secs(2), UiLang::Zh), "刚刚");
    assert_eq!(
        format_freshness(Duration::from_secs(18), UiLang::Semantic),
        "18s ago"
    );

    let snap = UsageSnapshot {
        groups: parsed.groups,
        source: UsageSource::JsonSubcommand,
        fetched_at: Instant::now(),
        fetched_wall: Local::now(),
        elapsed_ms: 1200,
    };
    let summary = format_clipboard_summary(&snap, now, UiLang::Zh);
    assert!(summary.contains("Gemini Models"));
    assert!(summary.contains("满额 · 未计周期"));
    assert!(!summary.contains("1970"));
}

pub(super) fn render_screen(app: &mut crate::app::App, width: u16, height: u16) -> String {
    use unicode_width::UnicodeWidthStr;
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height))
        .expect("init test terminal");
    term.draw(|f| app.render(f)).expect("render frame");
    let buf = term.backend().buffer();
    let mut out = String::new();
    for y in 0..height {
        let mut x = 0u16;
        while x < width {
            let sym = buf[(x, y)].symbol();
            out.push_str(sym);
            let step = u16::try_from(sym.width().max(1)).unwrap_or(1);
            x = x.saturating_add(step);
        }
        out.push('\n');
    }
    out
}

#[test]
fn usage_modal_renders_loading_cached_narrow_and_english_cleanly() {
    crate::theme::init(crate::theme::ThemePreset::MiyuLavender, true);
    let mut app = crate::app::App::new(None, "/tmp/sai-usage-test".into(), None, true, false);
    app.connecting = false;
    app.transcript.session_id = Some("sess-usage-01".into());

    // 1. 执行 `/usage` 立即进入异步加载态，渲染加载弹窗
    app.submit_text("/usage".into());
    assert!(app.usage_modal.is_some());
    assert!(app.usage_cache.loading);
    let loading_screen = render_screen(&mut app, 100, 28);
    assert!(
        loading_screen.contains("AGY 账号额度"),
        "got:\n{loading_screen}"
    );
    assert!(
        loading_screen.contains("正在查询 AGY 账号额度"),
        "got:\n{loading_screen}"
    );

    // 2. 注入解析快照后立即渲染模型分组、进度条与「满额 · 未计周期」，严禁暴露 1970
    let parsed = parse_usage_json(SAMPLE_JSON).expect("parse sample");
    app.apply_usage_result_for_test(Ok(UsageSnapshot {
        groups: parsed.groups,
        source: UsageSource::JsonSubcommand,
        fetched_at: Instant::now(),
        fetched_wall: Local::now(),
        elapsed_ms: 850,
    }));
    let wide = render_screen(&mut app, 100, 28);
    assert!(wide.contains("Gemini Models"), "got:\n{wide}");
    assert!(wide.contains("Claude and GPT models"), "got:\n{wide}");
    assert!(wide.contains("满额 · 未计周期"), "got:\n{wide}");
    assert!(!wide.contains("1970"), "epoch sentinel leaked:\n{wide}");

    // 3. 窄矮终端（52x18）渲染稳定无越界，自动展示滚动条并支持滚至底部查看 100% 桶
    let narrow = render_screen(&mut app, 52, 18);
    assert!(narrow.contains("87%"), "got:\n{narrow}");
    assert!(app.last_hits.overlay.usage_modal.max_scroll > 0);
    app.handle_key(crossterm::event::KeyEvent::new(
        crossterm::event::KeyCode::End,
        crossterm::event::KeyModifiers::NONE,
    ));
    let narrow_bottom = render_screen(&mut app, 52, 18);
    assert!(narrow_bottom.contains("100%"), "got:\n{narrow_bottom}");
    assert!(
        narrow_bottom.contains("满额 · 未计周期"),
        "got:\n{narrow_bottom}"
    );

    // 4. 关闭后 60s 内再次 `/usage` 命中 SWR 缓存（loading 保持 false）
    app.handle_key(crossterm::event::KeyEvent::new(
        crossterm::event::KeyCode::Esc,
        crossterm::event::KeyModifiers::NONE,
    ));
    assert!(app.usage_modal.is_none());
    app.submit_text("/usage".into());
    assert!(app.usage_modal.is_some());
    assert!(
        !app.usage_cache.loading,
        "fresh SWR cache should not refetch"
    );

    // 5. 英文界面零中文泄漏
    app.tool_labels = UiLang::Semantic;
    let en = render_screen(&mut app, 100, 28);
    assert!(en.contains("AGY Account Quota"), "got:\n{en}");
    assert!(en.contains("Full · idle"), "got:\n{en}");
    let popup = app.last_hits.overlay.usage_modal.popup;
    assert!(popup.width > 0 && popup.height > 0);
    // 仅检查弹窗内部区域不含任何中文字符
    let popup_lines: String = en
        .lines()
        .skip(usize::from(popup.y))
        .take(usize::from(popup.height))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        !popup_lines
            .chars()
            .any(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c)),
        "unexpected CJK in English usage modal:\n{popup_lines}"
    );
}

#[test]
fn usage_slash_completion_and_force_refresh_work() {
    crate::theme::init(crate::theme::ThemePreset::MiyuLavender, true);
    let mut app = crate::app::App::new(None, "/tmp/sai-usage-comp".into(), None, true, false);
    app.connecting = false;

    app.editor.insert_str("/us");
    let menu = app.active_completion_menu().expect("slash menu for /us");
    assert!(
        menu.items.iter().any(|i| i.label == "/usage"),
        "expected /usage in completion menu"
    );

    app.editor.clear();
    app.editor.insert_str("/usage ");
    let sub = app
        .active_completion_menu()
        .expect("subcommand menu for /usage ");
    assert!(sub.items.iter().any(|i| i.label == "/usage refresh"));
    assert!(sub.items.iter().any(|i| i.label == "/usage copy"));

    // `/usage refresh` 即使在缓存有效时也强制刷新
    let parsed = parse_usage_json(SAMPLE_JSON).expect("parse sample");
    app.apply_usage_result_for_test(Ok(UsageSnapshot {
        groups: parsed.groups,
        source: UsageSource::JsonSubcommand,
        fetched_at: Instant::now(),
        fetched_wall: Local::now(),
        elapsed_ms: 400,
    }));
    app.submit_text("/usage refresh".into());
    assert!(app.usage_modal.is_some());
    assert!(app.usage_cache.loading);
    assert!(app.usage_cache.snapshot.is_some());
}

#[tokio::test]
#[ignore = "calls live local agy CLI over network"]
async fn live_agy_usage_query_smoke() {
    let snap = super::fetch_agy_usage(super::resolve_agy_program())
        .await
        .expect("live agy usage query should succeed");
    assert!(!snap.groups.is_empty(), "expected at least one quota group");
    assert_eq!(snap.source, UsageSource::JsonSubcommand);
    for g in &snap.groups {
        assert!(!g.buckets.is_empty());
        for b in &g.buckets {
            assert!((0.0..=1.0).contains(&b.remaining_fraction));
            if let Some(raw) = &b.raw_reset {
                assert!(!raw.contains("1970-01-01"));
            }
        }
    }
}
