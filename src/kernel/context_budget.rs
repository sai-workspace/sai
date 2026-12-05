//! 【内置内核】【上下文窗口甜点上限】提供 Token 单位解析（支持纯数字、`k`/`m` 与小数）、
//! 紧凑格式化、预设甜点档位（200k/300k/400k/500k）以及生效上下文夹紧计算。

use serde::{Deserialize, Deserializer};

/// 内置上下文窗口快捷预设档位（参考 `jswysnemc/sai`，突出 300k/400k 长上下文甜点窗口）。
pub const CONTEXT_PRESETS: [u64; 4] = [200_000, 300_000, 400_000, 500_000];

/// 解析上下文窗口 Token 数量（支持纯数字、`k`/`K`、`m`/`M`、小数及 `max`/`最大`/空串清零）。
///
/// 参数:
/// - `raw`: 用户输入或配置中的原始字符串
///
/// 返回:
/// - `Ok(Some(tokens))`: 合法的正数 Token 上限
/// - `Ok(None)`: 空串、`0`、`max`/`maximum`/`最大`/`default`/`auto`（表示清除覆盖，使用模型最大容量）
/// - `Err(msg)`: 非法输入时的可读中文错误提示
pub fn parse_context_tokens(raw: &str) -> Result<Option<u64>, String> {
    let cleaned = raw.trim().replace('_', "").to_ascii_lowercase();
    if cleaned.is_empty()
        || matches!(
            cleaned.as_str(),
            "max" | "maximum" | "最大" | "default" | "auto" | "unlimited" | "none"
        )
    {
        return Ok(None);
    }

    let (number, multiplier) = if let Some(num) = cleaned.strip_suffix('k') {
        (num.trim(), 1_000u64)
    } else if let Some(num) = cleaned.strip_suffix('m') {
        (num.trim(), 1_000_000u64)
    } else {
        (cleaned.as_str(), 1u64)
    };

    if number.is_empty() {
        return Err("请输入正数 token 数量，例如 300k、400k 或 350000".into());
    }

    let tokens = if number.contains('.') {
        let parsed = number
            .parse::<f64>()
            .map_err(|_| format!("无效的上下文窗口数值：{raw}"))?;
        if !parsed.is_finite() || parsed < 0.0 {
            return Err(format!("无效的上下文窗口数值：{raw}"));
        }
        let scaled = (parsed * multiplier as f64).round();
        if scaled > u64::MAX as f64 {
            return Err(format!("上下文窗口数值过大：{raw}"));
        }
        scaled as u64
    } else {
        let parsed = number
            .parse::<u64>()
            .map_err(|_| format!("无效的上下文窗口数值：{raw}"))?;
        parsed
            .checked_mul(multiplier)
            .ok_or_else(|| format!("上下文窗口数值过大：{raw}"))?
    };

    if tokens == 0 {
        Ok(None)
    } else {
        Ok(Some(tokens))
    }
}

/// 将上下文 Token 数格式化为紧凑且无损的字符串（整百万用 `m`，整千用 `k`，其余保留精确整数）。
///
/// 参数:
/// - `tokens`: Token 数量
///
/// 返回:
/// - 简短格式文本，可被 `parse_context_tokens` 无损还原
pub fn format_context_tokens(tokens: u64) -> String {
    if tokens >= 1_000_000 && tokens.is_multiple_of(1_000_000) {
        format!("{}m", tokens / 1_000_000)
    } else if tokens >= 1_000 && tokens.is_multiple_of(1_000) {
        format!("{}k", tokens / 1_000)
    } else {
        tokens.to_string()
    }
}

/// 计算实际生效的上下文窗口大小：将用户上限夹紧到模型已知容量之内。
///
/// 参数:
/// - `limit`: 用户配置的上下文上限（`None` 表示使用模型最大容量）
/// - `capacity`: 模型声明的最大上下文容量（`0` 表示容量未知）
///
/// 返回:
/// - 生效的上下文窗口 Token 数
pub fn effective_context_tokens(limit: Option<u64>, capacity: u64) -> u64 {
    match limit.filter(|&v| v > 0) {
        Some(lim) if capacity > 0 => lim.min(capacity),
        Some(lim) => lim,
        None => capacity,
    }
}

/// 从 `最大 (<容量>)` 选项名称中无损提取模型原始容量（供前端弹窗渲染与实时预览使用）。
///
/// 参数:
/// - `label`: 形如 `"最大 (1m)"` 或 `"Maximum (200k)"` 的展示文本
///
/// 返回:
/// - 成功提取时返回 `Some(capacity)`
pub fn parse_capacity_from_max_label(label: &str) -> Option<u64> {
    let start = label.find('(')?;
    let end = label.rfind(')')?;
    if end <= start + 1 {
        return None;
    }
    parse_context_tokens(&label[start + 1..end]).ok().flatten()
}

/// Serde 反序列化辅助：兼容 JSON 数字（`300000`）、带单位字符串（`"300k"`/`"400k"`/`"1m"`）及空/零值。
pub fn deserialize_optional_context_tokens<'de, D>(
    deserializer: D,
) -> Result<Option<u64>, D::Error>
where
    D: Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Repr {
        Num(u64),
        Text(String),
    }
    match Option::<Repr>::deserialize(deserializer)? {
        None => Ok(None),
        Some(Repr::Num(0)) => Ok(None),
        Some(Repr::Num(v)) => Ok(Some(v)),
        Some(Repr::Text(s)) => parse_context_tokens(&s).map_err(serde::de::Error::custom),
    }
}
