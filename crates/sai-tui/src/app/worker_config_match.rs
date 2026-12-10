//! 【Worker 编排】【配置与模式模糊匹配】从 ACP 返回的 `config_options` 与 `modes` 中解析
//! `--model`、`--effort` 与 `--mode` 参数对应的规范配置值。

use crate::acp::{ConfigOption, ModeInfo};

/// 在 ACP `config_options` 中按精确或子串匹配目标配置值（如 `model` 或 `thought_level`）。
///
/// 参数:
/// - `opts`: ACP 返回的配置项列表
/// - `target_kind`: 目标配置类别/ID（`"model"` 或 `"thought_level"`）
/// - `query`: 用户输入的 ID 或名称关键词
///
/// 返回:
/// - `Ok((config_id, resolved_value, already_active))` 或带可选值列表的 `Err`
pub(super) fn resolve_config_value(
    opts: &[ConfigOption],
    target_kind: &str,
    query: &str,
) -> Result<(String, String, bool), String> {
    let q = query.trim();
    let q_lower = q.to_ascii_lowercase();
    let Some(opt) = opts.iter().find(|c| {
        c.id == target_kind
            || c.category == target_kind
            || (target_kind == "thought_level" && c.id == "reasoning_effort")
    }) else {
        return Ok((target_kind.to_string(), q.to_string(), false));
    };

    if opt.options.is_empty() {
        let same = opt.current_value.eq_ignore_ascii_case(q);
        return Ok((opt.id.clone(), q.to_string(), same));
    }
    // 1. 优先精确匹配 value 或 name
    if let Some(c) = opt
        .options
        .iter()
        .find(|o| o.value.eq_ignore_ascii_case(q) || o.name.eq_ignore_ascii_case(q))
    {
        return Ok((
            opt.id.clone(),
            c.value.clone(),
            opt.current_value == c.value,
        ));
    }
    // 2. 其次按子串模糊匹配 value 或 name
    if let Some(c) = opt.options.iter().find(|o| {
        o.value.to_ascii_lowercase().contains(&q_lower)
            || o.name.to_ascii_lowercase().contains(&q_lower)
    }) {
        return Ok((
            opt.id.clone(),
            c.value.clone(),
            opt.current_value == c.value,
        ));
    }
    let choices: Vec<String> = opt
        .options
        .iter()
        .map(|o| {
            if o.name.is_empty() || o.name == o.value {
                o.value.clone()
            } else {
                format!("{} ({})", o.value, o.name)
            }
        })
        .collect();
    Err(format!(
        "目标 ACP 后端未找到 {target_kind}='{q}'，可选项: {}",
        choices.join(", ")
    ))
}

/// 在 ACP `modes` 列表中按精确或子串匹配目标执行模式 ID。
pub(super) fn resolve_mode_id(modes: &[ModeInfo], query: &str) -> Option<String> {
    let q = query.trim();
    if q.is_empty() {
        return None;
    }
    let q_lower = q.to_ascii_lowercase();
    modes
        .iter()
        .find(|m| m.id.eq_ignore_ascii_case(q) || m.name.eq_ignore_ascii_case(q))
        .or_else(|| {
            modes.iter().find(|m| {
                m.id.to_ascii_lowercase().contains(&q_lower)
                    || m.name.to_ascii_lowercase().contains(&q_lower)
            })
        })
        .map(|m| m.id.clone())
        .or_else(|| Some(q.to_string()))
}
