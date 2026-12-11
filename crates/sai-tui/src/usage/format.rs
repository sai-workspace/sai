//! 【账号额度】【双语展示与剪贴板格式化】负责将额度余量、周期标签、本地化重置时间、
//! 倒计时与缓存新鲜度整理为紧凑双语文本及可复制摘要。

use std::time::Duration;

use chrono::{DateTime, Datelike, Local, Utc};

use crate::i18n::{UiLang, is_en, t};

use super::{UsageBucket, UsageDetail, UsageProvider, UsageSnapshot, UsageSource, UsageWindow};

impl UsageProvider {
    /// 【账号额度】【面板标题】按 lang 返回当前后端的标题，明确百分比表示剩余量。
    pub fn heading(self, lang: UiLang) -> &'static str {
        match self {
            Self::Codex => t(lang, "Codex 剩余额度", "Codex Quota Remaining"),
            Self::Agy => t(lang, "AGY 账号额度", "AGY Account Quota"),
        }
    }
}

/// 【账号额度】【分组标题】根据 lang 翻译已知分组 name，保留后端的自定义名称。
pub fn group_title(name: &str, lang: UiLang) -> &str {
    match name {
        "Credits" => t(lang, "积分", "Credits"),
        _ => name,
    }
}

/// 【账号额度】【格式化明细】按 lang 展示 detail 的余额、计费上限或明确状态。
pub fn format_detail(detail: &UsageDetail, lang: UiLang) -> String {
    let unit_label = |unit: &str| match unit {
        "credits" => t(lang, "积分", "credits").to_owned(),
        _ => unit.to_owned(),
    };
    match detail {
        UsageDetail::Balance(value, unit) => format!(
            "{} {value} {}",
            t(lang, "剩余", "Remaining"),
            unit_label(unit)
        ),
        UsageDetail::Spend(used, limit, unit) => {
            let amount = match limit {
                Some(limit) => format!("{used} / {limit}"),
                None => used.to_string(),
            };
            format!(
                "{} {amount} {}",
                t(lang, "本月已用", "Spent this month"),
                unit_label(unit)
            )
        }
        UsageDetail::Available => t(lang, "可用", "Available").into(),
        UsageDetail::Exhausted => t(lang, "已用完", "Exhausted").into(),
        UsageDetail::Unavailable => t(lang, "不可用", "Unavailable").into(),
    }
}

/// 将 `0.0..=1.0` 的剩余比例格式化为紧凑百分比（极低余量保留 1 位小数，避免误报 0%）。
///
/// 参数:
/// - `fraction`: 剩余比例
///
/// 返回:
/// - 形如 `"97%"` 或 `"4.5%"` 的百分比文本
pub fn format_percent(fraction: f64) -> String {
    let pct = (fraction.clamp(0.0, 1.0)) * 100.0;
    if pct > 0.0 && pct < 10.0 && (pct - pct.round()).abs() >= 0.05 {
        format!("{pct:.1}%")
    } else {
        format!("{:.0}%", pct.round())
    }
}

/// 返回额度周期的紧凑双语标签。
///
/// 参数:
/// - `bucket`: 额度桶
/// - `lang`: 当前界面语言风格
///
/// 返回:
/// - 本地化的短标签（如 `"每周额度"` / `"5小时额度"` / `"Weekly"` / `"5-Hour"`）
pub fn format_window_label(bucket: &UsageBucket, lang: UiLang) -> String {
    match &bucket.window {
        UsageWindow::Weekly => t(lang, "每周额度", "Weekly").to_string(),
        UsageWindow::FiveHour => t(lang, "5小时额度", "5-Hour").to_string(),
        UsageWindow::Monthly => t(lang, "每月额度", "Monthly").into(),
        UsageWindow::Primary => t(lang, "主额度", "Primary").into(),
        UsageWindow::Secondary => t(lang, "次额度", "Secondary").into(),
        UsageWindow::Other(other) => {
            if other.is_empty() {
                bucket.name.clone()
            } else {
                other.clone()
            }
        }
    }
}

/// 将重置时间格式化为「倒计时 + 本地时刻」或「满额未计周期」，彻底消除 `1970-01-01` 噪音。
///
/// 参数:
/// - `bucket`: 额度桶
/// - `now_utc`: 当前 UTC 时间（支持测试注入确定性时钟）
/// - `lang`: 当前界面语言风格
///
/// 返回:
/// - `(显示文本, 是否为满额未计周期状态)`
pub fn format_reset_summary(
    bucket: &UsageBucket,
    now_utc: DateTime<Utc>,
    lang: UiLang,
) -> (String, bool) {
    let en = is_en(lang);
    if let Some(reset_utc) = bucket.reset_at {
        let local_reset = reset_utc.with_timezone(&Local);
        let local_now = now_utc.with_timezone(&Local);
        let clock = if local_reset.year() == local_now.year() {
            local_reset.format("%m-%d %H:%M").to_string()
        } else {
            local_reset.format("%Y-%m-%d %H:%M").to_string()
        };
        let secs = reset_utc.signed_duration_since(now_utc).num_seconds();
        let rel = format_countdown(secs, en);
        return (format!("{rel} ({clock})"), false);
    }
    if let Some(raw) = &bucket.raw_reset {
        return (raw.clone(), false);
    }
    if bucket.remaining_fraction >= 0.995 {
        return (t(lang, "满额 · 未计周期", "Full · idle").to_string(), true);
    }
    ("—".to_string(), false)
}

/// 将剩余秒数转换为自然倒计时短语。
fn format_countdown(secs: i64, en: bool) -> String {
    if secs <= 60 {
        return if en {
            "resetting soon".to_string()
        } else {
            "即将刷新".to_string()
        };
    }
    let total_mins = (secs + 30) / 60;
    let days = total_mins / (24 * 60);
    let hours = (total_mins % (24 * 60)) / 60;
    let mins = total_mins % 60;

    if days > 0 {
        if en {
            if hours > 0 {
                format!("in {days}d {hours}h")
            } else {
                format!("in {days}d")
            }
        } else if hours > 0 {
            format!("{days}天{hours}小时后")
        } else {
            format!("{days}天后")
        }
    } else if hours > 0 {
        if en {
            if mins > 0 {
                format!("in {hours}h {mins}m")
            } else {
                format!("in {hours}h")
            }
        } else if mins > 0 {
            format!("{hours}小时{mins}分后")
        } else {
            format!("{hours}小时后")
        }
    } else if en {
        format!("in {mins}m")
    } else {
        format!("{mins}分钟后")
    }
}

/// 格式化上次刷新距今的相对耗时徽标（如 `"刚刚"`、`"18秒前"`、`"2分钟前"`）。
///
/// 参数:
/// - `elapsed`: 距上次成功查询已过去的时间
/// - `lang`: 当前界面语言风格
///
/// 返回:
/// - 双语相对时间短语
pub fn format_freshness(elapsed: Duration, lang: UiLang) -> String {
    let secs = elapsed.as_secs();
    if is_en(lang) {
        if secs < 5 {
            "just now".to_string()
        } else if secs < 60 {
            format!("{secs}s ago")
        } else {
            format!("{}m ago", secs / 60)
        }
    } else if secs < 5 {
        "刚刚".to_string()
    } else if secs < 60 {
        format!("{secs}秒前")
    } else {
        format!("{}分钟前", secs / 60)
    }
}

/// 返回采集来源对应的简短标注。
pub fn format_source_tag(source: UsageSource) -> &'static str {
    match source {
        UsageSource::CodexAcp => "Codex ACP · quota/status",
        UsageSource::JsonSubcommand => "agy usage --json",
        UsageSource::PrintJson => "agy -p /usage (json)",
        UsageSource::PrintText => "agy -p /usage",
    }
}

/// 将完整额度快照整理为适合复制到剪贴板的整洁纯文本摘要。
///
/// 参数:
/// - `snapshot`: 账号额度快照
/// - `now_utc`: 当前 UTC 时间
/// - `lang`: 当前界面语言风格
///
/// 返回:
/// - 可直接粘贴分享的多行纯文本
pub fn format_clipboard_summary(
    snapshot: &UsageSnapshot,
    now_utc: DateTime<Utc>,
    lang: UiLang,
) -> String {
    let mut lines = Vec::new();
    let header = if snapshot.source == UsageSource::CodexAcp {
        let heading = UsageProvider::Codex.heading(lang);
        format!(
            "{heading} ({} {})",
            t(lang, "更新于", "updated"),
            snapshot.fetched_wall.format("%H:%M:%S")
        )
    } else if is_en(lang) {
        format!(
            "AGY Quota (updated {})",
            snapshot.fetched_wall.format("%H:%M:%S")
        )
    } else {
        format!(
            "AGY 账号额度（更新于 {}）",
            snapshot.fetched_wall.format("%H:%M:%S")
        )
    };
    lines.push(header);
    for group in &snapshot.groups {
        lines.push(format!("\n{}", group_title(&group.name, lang)));
        for bucket in &group.buckets {
            let win = format_window_label(bucket, lang);
            let pct = format_percent(bucket.remaining_fraction);
            let (reset, _) = format_reset_summary(bucket, now_utc, lang);
            lines.push(format!("  {win}: {pct}  ({reset})"));
        }
        for detail in &group.details {
            lines.push(format!("  {}", format_detail(detail, lang)));
        }
    }
    lines.join("\n")
}
