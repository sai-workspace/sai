//! 【Codex 额度】【回归测试】验证额度换算、双语渲染与后端缓存隔离。

use std::time::Instant;

use chrono::Utc;
use serde_json::json;

use super::codex::{matches_backend, snapshot};
use super::format::{format_clipboard_summary, format_window_label};
use super::tests::render_screen;
use super::{UsageDetail, UsageProvider, UsageSnapshot, UsageSource, UsageWindow};
use crate::acp::quota::{QuotaError, QuotaStatus};
use crate::app::App;
use crate::i18n::UiLang;

/// 【Codex 额度】【模拟响应】返回滚动窗口、独立模型组和积分共存的快照。
fn sample() -> UsageSnapshot {
    let status = serde_json::from_value(json!({"pools":[
        {"poolId":"codex","state":"available","meters":[
            {"meterId":"primary","usedPercent":13,"window":"PT5H","resetsAt":"2030-04-09T12:45:00+08:00"},
            {"meterId":"secondary","usedPercent":95.5,"window":"P7D","resetsAt":"1970-01-01T00:00:00Z"}
        ]},
        {"poolId":"other","label":"Extra","meters":[
            {"meterId":"primary","usedPercent":110,"window":"PT300M"}
        ]},
        {"poolId":"credits","label":"Credits","meters":[
            {"meterId":"balance","remaining":12.5,"unit":"credits"},
            {"meterId":"spend_cap","used":25,"limit":100,"unit":"USD","window":"P1M"}
        ]}
    ]})).unwrap();
    snapshot(&status, Instant::now()).unwrap()
}

/// 【Codex 额度】【换算窗口】验证余量、时区、越界值和金额不会相互混淆。
#[test]
fn parses_windows_balances_and_spend_caps() {
    let data = sample();
    assert_eq!(data.source, UsageSource::CodexAcp);
    assert_eq!(data.groups.len(), 3);
    let primary = &data.groups[0].buckets[0];
    assert_eq!(primary.window, UsageWindow::FiveHour);
    assert_eq!(primary.remaining_fraction, 0.87);
    assert_eq!(
        primary.reset_at.unwrap().to_rfc3339(),
        "2030-04-09T04:45:00+00:00"
    );
    let weekly = &data.groups[0].buckets[1];
    assert!(weekly.reset_at.is_none());
    assert_eq!(format_window_label(weekly, UiLang::Zh), "每周额度");
    assert_eq!(data.groups[1].buckets[0].remaining_fraction, 0.0);
    let credits = &data.groups[2];
    assert_eq!(credits.buckets.len(), 1);
    assert_eq!(credits.buckets[0].remaining_fraction, 0.75);
    assert_eq!(
        credits.details[0],
        UsageDetail::Balance(12.5, "credits".into())
    );
    for (lang, expected) in [
        (UiLang::Zh, "剩余 12.5 积分"),
        (UiLang::Semantic, "Remaining 12.5 credits"),
    ] {
        let text = format_clipboard_summary(&data, Utc::now(), lang);
        assert!(text.contains("Codex") && text.contains("87%") && text.contains("4.5%"));
        assert!(text.contains(expected) && text.contains("25 / 100 USD"));
        assert!(!text.contains("1970") && !text.contains("AGY"));
    }
}

/// 【Codex 额度】【缺失与异常】没有限额时不绘制虚假满额进度，空账号明确返回不可用。
#[test]
fn missing_limits_and_empty_accounts_are_not_reported_as_full() {
    let empty = QuotaStatus { pools: vec![] };
    assert_eq!(
        snapshot(&empty, Instant::now()).unwrap_err(),
        QuotaError::Unavailable
    );
    let data = serde_json::from_value(json!({"pools":[
        {"poolId":"credits","state":"available","meters":[
            {"meterId":"spend_cap","used":10,"unit":"USD","window":"P1M"}
        ]},
        {"poolId":"other","state":"exhausted","meters":[]},
        {"poolId":"empty","meters":[{"meterId":"unknown"}]}
    ]}))
    .unwrap();
    let snap = snapshot(&data, Instant::now()).unwrap();
    assert_eq!(snap.groups.len(), 2);
    assert!(snap.groups.iter().all(|g| g.buckets.is_empty()));
    assert_eq!(snap.groups[1].details, [UsageDetail::Exhausted]);
    assert!(!format_clipboard_summary(&snap, Utc::now(), UiLang::Semantic).contains('%'));
}

/// 【Codex 额度】【识别入口】支持别名、直接启动、npm 启动，排除名称相似的其他后端。
#[test]
fn recognizes_aliases_and_npx_without_matching_unrelated_commands() {
    assert!(matches_backend("codex", "wrapper"));
    assert!(matches_backend("codex-acp", "custom"));
    assert!(matches_backend("custom", "/opt/bin/codex-acp"));
    assert!(matches_backend(
        "custom",
        "npx -y @agentclientprotocol/codex-acp@latest"
    ));
    assert!(!matches_backend("builtin", "builtin"));
    assert!(!matches_backend("agy", "agy acp --project /tmp/codex"));
    assert!(!matches_backend(
        "custom",
        "npx @agentclientprotocol/codex-acp-other"
    ));
}

/// 【Codex 额度】【双语与缓存】在窄屏、状态选择器和切换主后端时均显示当前连接的数据。
#[test]
fn quota_commands_and_status_follow_the_active_connection() {
    let mut app = App::new(None, ".".into(), None, true, false);
    app.primary_host.current_spec = "npx -y @agentclientprotocol/codex-acp".into();
    app.primary_host.is_builtin = false;
    app.primary_host.epoch = 1;
    app.connecting = false;
    app.transcript.session_id = Some("codex-test".into());
    app.submit_text("/quota".into());
    assert_eq!(app.usage_cache.provider, UsageProvider::Codex);
    let loading = render_screen(&mut app, 96, 28);
    assert!(loading.contains("正在查询 Codex 账号额度"));
    app.apply_usage_result_for_test(Ok(sample()));
    let narrow = render_screen(&mut app, 52, 18);
    assert!(narrow.contains("5小时额度") && narrow.contains("87%"));
    app.tool_labels = UiLang::Semantic;
    let en = render_screen(&mut app, 108, 35);
    assert!(en.contains("Codex Quota Remaining") && en.contains("Weekly"));
    assert!(en.contains("Remaining 12.5 credits") && !en.contains("AGY"));
    app.usage_modal = None;
    app.submit_text("/status".into());
    let usage = app
        .picker
        .as_ref()
        .unwrap()
        .items
        .iter()
        .find(|i| i.id == "usage")
        .unwrap();
    assert!(usage.label.contains("Codex"));
    assert!(usage.detail.contains("5-Hour 87%") && usage.detail.contains("Weekly 4.5%"));
    app.picker = None;
    app.submit_text("/usage".into());
    assert!(!app.usage_cache.loading);
    app.submit_text("/usage refresh".into());
    assert!(app.usage_cache.loading && app.usage_cache.snapshot.is_some());
    app.primary_host.epoch += 1;
    app.submit_text("/usage copy".into());
    assert!(app.usage_cache.snapshot.is_none());
    app.apply_usage_result_for_test(Ok(sample()));
    app.primary_host.current_spec = "agy acp".into();
    app.primary_host.epoch += 1;
    app.submit_text("/usage".into());
    assert_eq!(app.usage_cache.provider, UsageProvider::Agy);
    assert!(app.usage_cache.loading && app.usage_cache.snapshot.is_none());
    app.workers
        .backend_info
        .insert(2, ("codex".into(), "wrapper".into()));
    app.active_backend_id = 2;
    app.submit_text("/usage".into());
    assert_eq!(app.usage_cache.provider, UsageProvider::Codex);
}
