//! 【Codex 额度】【协议适配】将 ACP 额度池转换为终端共用的剩余额度及重置时间。

use std::time::Instant;

use chrono::{DateTime, Utc};

use crate::acp::quota::{QuotaClient, QuotaError, QuotaMeter, QuotaPool, QuotaStatus};
use crate::i18n::{UiLang, t};

use super::parse::ParsedUsage;
use super::{UsageBucket, UsageDetail, UsageGroup, UsageSnapshot, UsageSource, UsageWindow};

/// 【Codex 额度】【识别启动方式】按 label 和 command 匹配已知别名、可执行文件或 npm 包名。
pub fn matches_backend(label: &str, command: &str) -> bool {
    if crate::acp::normalize_backend_key(label) == "codex" {
        return true;
    }
    let tokens = crate::acp::split_command_tokens(command);
    tokens.iter().enumerate().any(|(index, token)| {
        let name = token
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(token)
            .to_ascii_lowercase();
        let stem = name.trim_end_matches(".exe").trim_end_matches(".cmd");
        (index == 0 && matches!(stem, "codex-acp" | "codex"))
            || token == "@agentclientprotocol/codex-acp"
            || token.starts_with("@agentclientprotocol/codex-acp@")
    })
}

/// 【Codex 额度】【查询账号】通过当前连接 client 获取额度，返回展示快照或分类错误。
pub async fn fetch(client: QuotaClient) -> Result<UsageSnapshot, QuotaError> {
    let start = Instant::now();
    let status = client.read(super::USAGE_QUERY_TIMEOUT).await?;
    snapshot(&status, start)
}

/// 【Codex 额度】【转换快照】将请求或推送的 status 转为额度分组，按 start 计算查询耗时。
pub fn snapshot(status: &QuotaStatus, start: Instant) -> Result<UsageSnapshot, QuotaError> {
    let groups: Vec<_> = status.pools.iter().filter_map(group).collect();
    if groups.is_empty() {
        return Err(QuotaError::Unavailable);
    }
    Ok(super::build_snapshot(
        ParsedUsage { groups },
        UsageSource::CodexAcp,
        start,
    ))
}

/// 【Codex 额度】【清洗标签】返回删除终端控制字符和多余空白后的 text。
fn clean(text: &str) -> String {
    text.trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(128)
        .collect()
}

/// 【Codex 额度】【解析额度池】将 pool 的周期和余额分开表示，不为无数据的池虚构余量。
fn group(pool: &QuotaPool) -> Option<UsageGroup> {
    let mut buckets = Vec::new();
    let mut details = Vec::new();
    for meter in &pool.meters {
        if let Some(bucket) = bucket(meter) {
            buckets.push(bucket);
        }
        let unit = clean(meter.unit.as_deref().unwrap_or(""));
        match meter.meter_id.as_str() {
            "balance" if let Some(left) = meter.remaining => {
                details.push(UsageDetail::Balance(left, unit));
            }
            "spend_cap" if let Some(used) = meter.used => {
                details.push(UsageDetail::Spend(used, meter.limit, unit));
            }
            _ => {}
        }
    }
    let empty = buckets.is_empty() && details.is_empty();
    match pool.state.as_deref() {
        Some("exhausted") => details.push(UsageDetail::Exhausted),
        Some("unavailable") => details.push(UsageDetail::Unavailable),
        Some("available") if empty => details.push(UsageDetail::Available),
        _ if empty => return None,
        _ => {}
    }
    let name = pool
        .label
        .as_deref()
        .map(clean)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| match pool.pool_id.as_str() {
            "codex" => "Codex".into(),
            "credits" => "Credits".into(),
            other => clean(other),
        });
    Some(UsageGroup {
        name,
        models: vec![],
        buckets,
        details,
    })
}

/// 【Codex 额度】【换算剩余比例】从 meter 的已用百分比或明确的上限计算余量，缺少数据时跳过进度条。
fn bucket(meter: &QuotaMeter) -> Option<UsageBucket> {
    let remaining = if let Some(used) = meter.used_percent {
        (100.0 - used) / 100.0
    } else {
        let limit = meter.limit?;
        if limit < 0.0 {
            return None;
        }
        if limit == 0.0 {
            0.0
        } else if let Some(left) = meter.remaining {
            left / limit
        } else {
            (limit - meter.used?) / limit
        }
    };
    let name = clean(meter.label.as_deref().unwrap_or(&meter.meter_id));
    let window = match meter.window.as_deref() {
        Some("PT5H" | "PT300M") => UsageWindow::FiveHour,
        Some("P7D" | "P1W" | "PT168H" | "PT10080M") => UsageWindow::Weekly,
        Some("P1M") => UsageWindow::Monthly,
        Some(value) if !value.trim().is_empty() => UsageWindow::Other(clean(value)),
        _ if meter.label.is_none() && meter.meter_id == "primary" => UsageWindow::Primary,
        _ if meter.label.is_none() && meter.meter_id == "secondary" => UsageWindow::Secondary,
        _ => UsageWindow::Other(name.clone()),
    };
    let reset_at = meter
        .resets_at
        .as_deref()
        .and_then(|value| DateTime::parse_from_rfc3339(value).ok())
        .filter(|value| value.timestamp() > 0)
        .map(|value| value.with_timezone(&Utc));
    Some(UsageBucket {
        id: meter.meter_id.clone(),
        name,
        window,
        remaining_fraction: remaining.clamp(0.0, 1.0),
        reset_at,
        raw_reset: None,
        description: None,
    })
}

/// 【Codex 额度】【错误提示】按 lang 返回 error 对应的双语说明，不拼接服务端原始错误。
pub fn error_message(error: QuotaError, lang: UiLang) -> &'static str {
    match error {
        QuotaError::Unsupported => t(
            lang,
            "当前 Codex ACP 不支持额度查询，请更新 codex-acp。",
            "Update codex-acp to a version that supports quota/status.",
        ),
        QuotaError::AuthRequired => t(
            lang,
            "请先在 Codex 中登录，再查询额度。",
            "Sign in to Codex before checking quota.",
        ),
        QuotaError::Unavailable => t(
            lang,
            "当前 Codex 账号或供应商没有提供额度数据。",
            "The current Codex account or provider has no quota data.",
        ),
        QuotaError::InvalidResponse => t(
            lang,
            "无法解析 Codex ACP 返回的额度数据。",
            "Invalid quota data from Codex ACP.",
        ),
        QuotaError::Failed => t(
            lang,
            "Codex ACP 查询额度失败，请检查服务状态。",
            "Codex ACP could not retrieve quota. Check service availability.",
        ),
        QuotaError::Disconnected => t(
            lang,
            "Codex ACP 连接已断开，请重新连接。",
            "Codex ACP disconnected. Reconnect to check quota.",
        ),
        QuotaError::Timeout => t(
            lang,
            "Codex ACP 查询额度超时。",
            "Codex ACP quota request timed out.",
        ),
    }
}
