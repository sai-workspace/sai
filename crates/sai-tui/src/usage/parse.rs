//! 【AGY 额度查询】【输出解析器】解析 `agy usage --json` 结构化响应与 `agy -p "/usage"`
//! 文本表格，自动过滤终端 ANSI/spinner 噪音与 1970 纪元零点占位时间。

use chrono::{DateTime, Utc};
use serde::Deserialize;

use super::{UsageBucket, UsageGroup, UsageWindow};

/// 解析后的中间额度结构（不含采集耗时等运行期字段）。
#[derive(Debug, Clone, PartialEq)]
pub struct ParsedUsage {
    pub groups: Vec<UsageGroup>,
}

#[derive(Debug, Deserialize)]
struct JsonRoot {
    #[serde(default)]
    response: Option<String>,
    #[serde(default)]
    command: Option<JsonCommand>,
}

#[derive(Debug, Deserialize)]
struct JsonCommand {
    #[serde(default)]
    data: Option<JsonUsageData>,
}

#[derive(Debug, Deserialize)]
struct JsonUsageData {
    #[serde(default)]
    groups: Vec<JsonUsageGroup>,
}

#[derive(Debug, Deserialize)]
struct JsonUsageGroup {
    name: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    buckets: Vec<JsonUsageBucket>,
}

#[derive(Debug, Deserialize)]
struct JsonUsageBucket {
    #[serde(default)]
    id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    window: String,
    #[serde(default)]
    remaining_fraction: f64,
    #[serde(default)]
    reset_time: Option<String>,
}

/// 解析 `agy usage --json` 或 `agy -p "/usage" --output-format json` 的标准输出。
///
/// 参数:
/// - `raw`: 子进程标准输出全文（允许前置包含终端控制符或 spinner 字符）
///
/// 返回:
/// - 解析成功返回 [`ParsedUsage`]，若不含有效额度数据返回错误说明
pub fn parse_usage_json(raw: &str) -> Result<ParsedUsage, String> {
    let cleaned = strip_ansi_and_cr(raw);
    let json_slice =
        extract_json_object(&cleaned).ok_or_else(|| "响应中未找到有效 JSON 对象".to_string())?;
    let root: JsonRoot =
        serde_json::from_str(json_slice).map_err(|e| format!("解析额度 JSON 失败：{e}"))?;

    // 1. 优先读取结构化 `command.data.groups`（包含精确浮点余量、模型列表与周期分类）
    if let Some(data) = root.command.and_then(|c| c.data)
        && !data.groups.is_empty()
    {
        let mut groups = Vec::with_capacity(data.groups.len());
        for g in data.groups {
            let models = extract_group_models(g.description.as_deref());
            let mut buckets = Vec::with_capacity(g.buckets.len());
            for b in g.buckets {
                let (reset_at, raw_reset) = parse_reset_time(b.reset_time.as_deref());
                let window = classify_window(&b.window, &b.name);
                buckets.push(UsageBucket {
                    id: b.id,
                    name: b.name,
                    window,
                    remaining_fraction: b.remaining_fraction.clamp(0.0, 1.0),
                    reset_at,
                    raw_reset,
                    description: b.description.filter(|s| !s.trim().is_empty()),
                });
            }
            if !buckets.is_empty() {
                groups.push(UsageGroup {
                    name: g.name.trim().to_string(),
                    models,
                    buckets,
                    details: Vec::new(),
                });
            }
        }
        if !groups.is_empty() {
            return Ok(ParsedUsage { groups });
        }
    }

    // 2. 若 `command.data.groups` 缺失，降级解析 `response` 字段中的 TSV/表格文本
    if let Some(resp) = root.response
        && !resp.trim().is_empty()
    {
        return parse_usage_text(&resp);
    }

    Err("JSON 响应中未包含额度分组数据".to_string())
}

/// 解析 `agy -p "/usage"` 或 `agy usage` 的纯文本/TSV 表格输出。
///
/// 兼容以下两类常见行格式：
/// - 空格对齐：`Gemini Models          Weekly Limit Remaining     97%   2026-12-14 09:45 CST`
/// - 制表符分隔：`Gemini Models\tWeekly Limit Remaining\t87%\t2026-12-12T21:54:59Z`
///
/// 参数:
/// - `raw`: 子进程标准输出文本
///
/// 返回:
/// - 按组归并后的 [`ParsedUsage`]
pub fn parse_usage_text(raw: &str) -> Result<ParsedUsage, String> {
    let cleaned = strip_ansi_and_cr(raw);
    let mut groups: Vec<UsageGroup> = Vec::new();

    for line in cleaned.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("quota:") {
            continue;
        }
        let Some((group_name, bucket)) = parse_text_quota_row(trimmed) else {
            continue;
        };
        if let Some(existing) = groups
            .iter_mut()
            .find(|g| g.name.eq_ignore_ascii_case(&group_name))
        {
            existing.buckets.push(bucket);
        } else {
            groups.push(UsageGroup {
                name: group_name,
                models: Vec::new(),
                buckets: vec![bucket],
                details: Vec::new(),
            });
        }
    }

    if groups.is_empty() {
        return Err("未能从 agy 输出中识别到额度信息".to_string());
    }
    Ok(ParsedUsage { groups })
}

/// 剥离终端 ANSI CSI/OSC 控制序列，并按 `\r` 仅保留每行最后一段（消除 `⠋ Fetching usage...` 残余）。
///
/// 参数:
/// - `raw`: 原始命令行输出
///
/// 返回:
/// - 清洗后的纯文本
pub fn strip_ansi_and_cr(raw: &str) -> String {
    let no_ansi = strip_ansi(raw);
    let mut out = String::with_capacity(no_ansi.len());
    for (idx, line) in no_ansi.split('\n').enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        // `\r` 回车覆写行只取最后一个非空段，避免 spinner 覆盖前缀污染后续正文
        let effective = line
            .rsplit('\r')
            .find(|s| !s.trim().is_empty())
            .unwrap_or("");
        out.push_str(effective);
    }
    out
}

/// 移除文本中的 ANSI ESC 控制序列（支持 CSI `ESC [ ...` 与 OSC `ESC ] ... BEL/ST`）。
fn strip_ansi(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '\x1b' {
            out.push(ch);
            continue;
        }
        match chars.peek().copied() {
            Some('[') => {
                chars.next();
                for c in chars.by_ref() {
                    if ('@'..='~').contains(&c) {
                        break;
                    }
                }
            }
            Some(']') => {
                chars.next();
                while let Some(c) = chars.next() {
                    if c == '\x07' {
                        break;
                    }
                    if c == '\x1b' && chars.peek() == Some(&'\\') {
                        chars.next();
                        break;
                    }
                }
            }
            Some(_) => {
                chars.next();
            }
            None => break,
        }
    }
    out
}

/// 从可能包含杂讯的文本中定位完整的顶层 JSON 对象切片。
fn extract_json_object(s: &str) -> Option<&str> {
    let start = s.find('{')?;
    let end = s.rfind('}')?;
    (end >= start).then_some(&s[start..=end])
}

/// 从分组描述（如 `"Models within this group: A, B, C"`）中提取模型名称列表。
fn extract_group_models(desc: Option<&str>) -> Vec<String> {
    let Some(raw) = desc.map(str::trim).filter(|s| !s.is_empty()) else {
        return Vec::new();
    };
    let list_part = raw.split_once(':').map(|(_, rhs)| rhs).unwrap_or(raw);
    list_part
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

/// 将服务端 `window` 标记或桶名归一化为 [`UsageWindow`]。
fn classify_window(window: &str, name: &str) -> UsageWindow {
    let w = window.trim().to_ascii_lowercase();
    let n = name.trim().to_ascii_lowercase();
    if w == "weekly" || n.contains("weekly") {
        UsageWindow::Weekly
    } else if w == "5h"
        || w == "five_hour"
        || n.contains("five hour")
        || n.contains("5-hour")
        || n.contains("5h")
    {
        UsageWindow::FiveHour
    } else if !w.is_empty() {
        UsageWindow::Other(window.trim().to_string())
    } else {
        UsageWindow::Other(name.trim().to_string())
    }
}

/// 判断时间字符串是否属于 `1970-01-01` / `1970-01-02` Unix 纪元零点占位值。
fn is_epoch_sentinel_str(s: &str) -> bool {
    let trimmed = s.trim();
    trimmed.starts_with("1970-01-01") || trimmed.starts_with("1970-01-02")
}

/// 解析重置时间：RFC3339 转 UTC 并过滤 1970 纪元零点；非 RFC3339 清洗后留存 `raw_reset`。
fn parse_reset_time(raw: Option<&str>) -> (Option<DateTime<Utc>>, Option<String>) {
    let Some(s) = raw.map(str::trim).filter(|v| !v.is_empty()) else {
        return (None, None);
    };
    if is_epoch_sentinel_str(s) {
        return (None, None);
    }
    if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
        let utc = dt.with_timezone(&Utc);
        // 服务端在额度满额未触发周期时返回 1970-01-01T00:00:00Z（时间戳 <= 86400s），统一视为无重置倒计时
        if utc.timestamp() <= 86_400 {
            return (None, None);
        }
        return (Some(utc), None);
    }
    (None, Some(s.to_string()))
}

/// 解析单行 TSV 或空格对齐的文本额度行。
fn parse_text_quota_row(line: &str) -> Option<(String, UsageBucket)> {
    // 1. 优先识别制表符分隔的 4 列输出（来自 `json.response`）
    if line.contains('\t') {
        let cols: Vec<&str> = line.split('\t').map(str::trim).collect();
        if cols.len() >= 3 {
            let pct = parse_percent_token(cols[2])?;
            let (reset_at, raw_reset) = parse_reset_time(cols.get(3).copied());
            let bucket_name = cols[1].to_string();
            let window = classify_window("", &bucket_name);
            return Some((
                cols[0].to_string(),
                UsageBucket {
                    id: String::new(),
                    name: bucket_name,
                    window,
                    remaining_fraction: (pct / 100.0).clamp(0.0, 1.0),
                    reset_at,
                    raw_reset,
                    description: None,
                },
            ));
        }
    }

    // 2. 空格对齐表格：以 `%` 为锚点拆出左侧「分组 + 桶名」、中间百分比与右侧重置时间
    let pct_pos = line.find('%')?;
    let before_pct = &line[..pct_pos];
    let after_pct = line[pct_pos + 1..].trim();

    let num_start = before_pct
        .rfind(|c: char| !(c.is_ascii_digit() || c == '.'))
        .map(|i| i + 1)
        .unwrap_or(0);
    let pct: f64 = before_pct[num_start..].trim().parse().ok()?;
    let left_part = before_pct[..num_start].trim_end();
    if left_part.is_empty() {
        return None;
    }

    let (group_name, bucket_name) = split_group_and_bucket(left_part)?;
    let (reset_at, raw_reset) = parse_reset_time((!after_pct.is_empty()).then_some(after_pct));
    let window = classify_window("", &bucket_name);

    Some((
        group_name,
        UsageBucket {
            id: String::new(),
            name: bucket_name,
            window,
            remaining_fraction: (pct / 100.0).clamp(0.0, 1.0),
            reset_at,
            raw_reset,
            description: None,
        },
    ))
}

/// 解析百分比词元（如 `"97%"` 或 `"98.5%"`）。
fn parse_percent_token(tok: &str) -> Option<f64> {
    tok.trim().strip_suffix('%')?.trim().parse::<f64>().ok()
}

/// 从空格对齐的左侧文本中拆分 `(分组名, 桶名)`。
fn split_group_and_bucket(left: &str) -> Option<(String, String)> {
    // 1. 按连续两个及以上空格切分多列，取第一列为分组名，剩余合并为桶名
    let cols: Vec<&str> = left
        .split("  ")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if cols.len() >= 2 {
        let group = cols[0].to_string();
        let bucket = cols[1..].join(" ");
        return Some((group, bucket));
    }

    // 2. 单空格退化兜底：识别常见英文额度桶后缀
    for marker in [
        "Weekly Limit",
        "Five Hour Limit",
        "Daily Limit",
        "Hourly Limit",
    ] {
        if let Some(idx) = left.find(marker) {
            let group = left[..idx].trim();
            let bucket = left[idx..].trim();
            if !group.is_empty() && !bucket.is_empty() {
                return Some((group.to_string(), bucket.to_string()));
            }
        }
    }
    None
}
