//! 时间戳解析、相对/紧凑时间格式化与跨平台路径缩写工具。

use chrono::{DateTime, Datelike, Local, NaiveDateTime, TimeZone};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::linebreak;

/// 解析会话时间戳（支持 RFC3339 / ISO8601 / Unix 秒或毫秒 / `YYYY-MM-DD HH:MM:SS`），返回 Unix 秒。
pub fn parse_timestamp_secs(raw: &str) -> Option<i64> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
        return Some(dt.timestamp());
    }
    if let Ok(n) = s.parse::<i64>() {
        // 13 位及以上按毫秒处理，10 位按秒处理
        return Some(if n.abs() >= 100_000_000_000 {
            n / 1000
        } else {
            n
        });
    }
    for fmt in ["%Y-%m-%d %H:%M:%S", "%Y-%m-%dT%H:%M:%S"] {
        if let Ok(naive) = NaiveDateTime::parse_from_str(s, fmt)
            && let Some(dt) = Local.from_local_datetime(&naive).earliest()
        {
            return Some(dt.timestamp());
        }
    }
    None
}

/// 将会话更新时间格式化为人类友好的相对/短时间（默认中文风格）。
pub fn format_relative_time(raw: &str) -> String {
    format_relative_time_styled(raw, crate::ui::rows::ToolLabelStyle::Zh)
}

/// 按当前界面语言将会话更新时间格式化为人类友好的相对/短时间。
///
/// 参数:
/// - `raw`: 原始时间戳字符串
/// - `style`: 当前界面语言风格
///
/// 返回:
/// - 对应语言的相对时间字符串（如中文 `刚刚`/`5分钟前`/`今天 14:20`，英文 `just now`/`5m ago`/`Today 14:20`）
pub fn format_relative_time_styled(raw: &str, style: crate::ui::rows::ToolLabelStyle) -> String {
    let is_en = style == crate::ui::rows::ToolLabelStyle::Semantic;
    let Some(ts) = parse_timestamp_secs(raw) else {
        let trimmed = raw.trim();
        return if trimmed.is_empty() {
            if is_en { "Unknown" } else { "未知时间" }.to_string()
        } else {
            linebreak::clip(trimmed, 16)
        };
    };
    let now = Local::now();
    let Some(dt) = Local.timestamp_opt(ts, 0).single() else {
        return if is_en { "Unknown" } else { "未知时间" }.to_string();
    };
    let diff = now.timestamp().saturating_sub(ts);
    if diff < 60 {
        if is_en { "just now" } else { "刚刚" }.to_string()
    } else if diff < 3600 {
        let m = diff / 60;
        if is_en {
            format!("{m}m ago")
        } else {
            format!("{m}分钟前")
        }
    } else if diff < 6 * 3600 {
        let h = diff / 3600;
        if is_en {
            format!("{h}h ago")
        } else {
            format!("{h}小时前")
        }
    } else if dt.date_naive() == now.date_naive() {
        dt.format(if is_en { "Today %H:%M" } else { "今天 %H:%M" })
            .to_string()
    } else if now
        .date_naive()
        .signed_duration_since(dt.date_naive())
        .num_days()
        == 1
    {
        dt.format(if is_en {
            "Yesterday %H:%M"
        } else {
            "昨天 %H:%M"
        })
        .to_string()
    } else if dt.year() == now.year() {
        dt.format("%m-%d %H:%M").to_string()
    } else {
        dt.format("%Y-%m-%d").to_string()
    }
}

/// 紧凑版相对时间（专供右侧边栏窄列展示，默认中文风格）。
#[allow(dead_code)]
pub fn format_compact_time(raw: &str) -> String {
    format_compact_time_styled(raw, crate::ui::rows::ToolLabelStyle::Zh)
}

/// 按当前语义语言风格格式化极简相对时间（英文 `now`/`21m`/`2h`/`1d`/`11-20`，中文 `刚刚`/`21分`/`2时`/`昨天`/`5天`/`11-20`）。
///
/// 参数:
/// - `raw`: 原始时间戳字符串
/// - `style`: 工具与侧栏语言风格
///
/// 返回:
/// - 占用 2~5 列的紧凑时间字符串，无法解析时返回空串
pub fn format_compact_time_styled(raw: &str, style: crate::ui::rows::ToolLabelStyle) -> String {
    let Some(ts) = parse_timestamp_secs(raw) else {
        return String::new();
    };
    let now = Local::now();
    let Some(dt) = Local.timestamp_opt(ts, 0).single() else {
        return String::new();
    };
    let diff = now.timestamp().saturating_sub(ts);
    let is_en = style == crate::ui::rows::ToolLabelStyle::Semantic;
    if diff < 60 {
        if is_en { "now" } else { "刚刚" }.to_string()
    } else if diff < 3600 {
        let mins = diff / 60;
        if is_en {
            format!("{mins}m")
        } else {
            format!("{mins}分")
        }
    } else if diff < 24 * 3600 && dt.date_naive() == now.date_naive() {
        let hrs = diff / 3600;
        if is_en {
            format!("{hrs}h")
        } else {
            format!("{hrs}时")
        }
    } else {
        let days = now
            .date_naive()
            .signed_duration_since(dt.date_naive())
            .num_days();
        if days <= 0 {
            let hrs = (diff / 3600).max(1);
            if is_en {
                format!("{hrs}h")
            } else {
                format!("{hrs}时")
            }
        } else if days == 1 {
            if is_en { "1d" } else { "昨天" }.to_string()
        } else if days < 30 {
            if is_en {
                format!("{days}d")
            } else {
                format!("{days}天")
            }
        } else if dt.year() == now.year() {
            dt.format("%m-%d").to_string()
        } else {
            dt.format("%y-%m").to_string()
        }
    }
}

/// 紧凑 Token 数值格式：10k 以上取整省略小数位（如 `210k`、`1M`），用于底栏与侧边栏用量降噪。
///
/// 参数:
/// - `n`: Token 数量
///
/// 返回:
/// - 精简后的数值字符串
pub fn format_compact_tokens(n: u64) -> String {
    if n >= 1_000_000 {
        let m = n as f64 / 1_000_000.0;
        let s = format!("{m:.1}");
        format!("{}M", s.strip_suffix(".0").unwrap_or(&s))
    } else if n >= 10_000 {
        format!("{}k", (n + 500) / 1_000)
    } else if n >= 1_000 {
        let k = n as f64 / 1_000.0;
        let s = format!("{k:.1}");
        format!("{}k", s.strip_suffix(".0").unwrap_or(&s))
    } else {
        n.to_string()
    }
}

/// 跨平台规范化目录路径比较（Windows 忽略盘符/目录大小写与正反斜杠差异）。
pub fn same_directory(a: &str, b: &str) -> bool {
    let norm = |p: &str| {
        let replaced = p.trim().replace('\\', "/");
        let trimmed = replaced.trim_end_matches('/');
        #[cfg(windows)]
        {
            trimmed.to_ascii_lowercase()
        }
        #[cfg(not(windows))]
        {
            trimmed.to_string()
        }
    };
    let na = norm(a);
    let nb = norm(b);
    !na.is_empty() && na == nb
}

/// 精简路径：用户主目录折叠为 `~`，超宽时保留末尾项目目录名、左侧省略 `…`。
pub fn shorten_path_left(path: &str, max_width: u16) -> String {
    let room = usize::from(max_width);
    if room == 0 {
        return String::new();
    }
    let home = std::env::var("USERPROFILE")
        .or_else(|_| std::env::var("HOME"))
        .unwrap_or_default();
    let compact = if !home.is_empty() {
        let home_trim = home.trim_end_matches(['\\', '/']);
        if let Some(prefix) = path.get(..home_trim.len()) {
            let rest = &path[home_trim.len()..];
            let at_sep = rest.is_empty() || rest.starts_with(['\\', '/']);
            let matches_home = if cfg!(windows) {
                prefix.eq_ignore_ascii_case(home_trim)
            } else {
                prefix == home_trim
            };
            if matches_home && at_sep {
                format!("~{rest}")
            } else {
                path.to_string()
            }
        } else {
            path.to_string()
        }
    } else {
        path.to_string()
    };

    if compact.width() <= room {
        return compact;
    }
    if room <= 1 {
        return "…".to_string();
    }
    let target = room - 1;
    let graphemes: Vec<&str> = compact.graphemes(true).collect();
    let mut used = 0usize;
    let mut start = graphemes.len();
    while start > 0 {
        let w = graphemes[start - 1].width();
        if used + w > target {
            break;
        }
        used += w;
        start -= 1;
    }
    format!("…{}", graphemes[start..].concat())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_rfc3339_and_epoch_timestamps_and_matches_dirs() {
        assert!(parse_timestamp_secs("2026-11-24T08:30:00Z").is_some());
        assert_eq!(parse_timestamp_secs("1700000000"), Some(1700000000));
        assert_eq!(parse_timestamp_secs("1700000000123"), Some(1700000000));
        assert!(same_directory(r"D:\Code\agy-tui\", "D:/Code/agy-tui"));
        let short = shorten_path_left(r"D:\very\long\workspace\path\my-project", 18);
        assert!(short.ends_with("my-project"), "should keep tail: {short}");
        assert!(short.starts_with('…'));
        // 中文目录在 byte 11 恰好落在多字节 UTF-8 字符内部，绝不能 panic
        let cjk = shorten_path_left(r"D:\work\11月\11.23-DEPLOYC-18352-无限", 20);
        assert!(
            cjk.ends_with("无限"),
            "should handle CJK path safely: {cjk}"
        );
    }
}
