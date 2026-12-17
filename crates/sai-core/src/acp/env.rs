//! 【ACP 配置】【环境变量解析与合并】提供跨 TUI 与 Winc GUI 共享的 ACP 环境变量解析、
//! 格式化、键名校验与运行时进程环境变量合并工具。

use std::collections::BTreeMap;

/// 【ACP 配置】【解析环境变量文本】将多行或分号分隔的 `KEY=VALUE` 文本解析为有序映射。
///
/// 解析规则：
/// 1. 支持按换行符（`\n` / `\r\n`）或分号（`;`）分隔多条键值，引号包裹内的分号不触发切分
/// 2. 忽略空条目与 `#` 开头的注释行，自动剥离可选 `export ` 前缀
/// 3. 值部分支持成对单引号或双引号包裹（双引号内支持 `\"` 与 `\\` 转义）
/// 4. 校验键名非空且不包含空白字符、`=` 或 NUL 字符
///
/// 参数:
/// - `raw`: 用户输入的环境变量文本
///
/// 返回:
/// - 解析成功返回 `Ok(BTreeMap<String, String>)`，语法或键名非法返回中文错误说明
pub fn parse_acp_env_text(raw: &str) -> Result<BTreeMap<String, String>, String> {
    let mut map = BTreeMap::new();
    for entry in split_env_entries(raw)? {
        let trimmed = entry.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let body = trimmed
            .strip_prefix("export")
            .filter(|rest| rest.starts_with(char::is_whitespace))
            .map(str::trim_start)
            .unwrap_or(trimmed);
        let Some((raw_key, raw_val)) = body.split_once('=') else {
            return Err(format!("环境变量格式无效（缺少 `=`）：`{trimmed}`"));
        };
        let key = raw_key.trim();
        validate_env_key(key)?;
        let val = parse_env_value(raw_val.trim())?;
        map.insert(key.to_string(), val);
    }
    Ok(map)
}

/// 校验整份环境变量映射中的所有键名是否合法。
///
/// 参数:
/// - `env`: 待校验的环境变量映射
///
/// 返回:
/// - 全部合法返回 `Ok(())`，否则返回中文错误说明
pub fn validate_acp_env_map(env: &BTreeMap<String, String>) -> Result<(), String> {
    for key in env.keys() {
        validate_env_key(key)?;
    }
    Ok(())
}

/// 规范化环境变量映射（修剪键名首尾空白并丢弃空键）。
///
/// 参数:
/// - `env`: 原始环境变量映射
///
/// 返回:
/// - 清理后的有序环境变量映射
pub fn normalize_acp_env_map(env: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    let mut cleaned = BTreeMap::new();
    for (k, v) in env {
        let key = k.trim();
        if key.is_empty() {
            continue;
        }
        cleaned.insert(key.to_string(), v.clone());
    }
    cleaned
}

/// 将环境变量映射格式化为多行 `KEY=VALUE` 文本（供 GUI 多行编辑框展示）。
///
/// 参数:
/// - `env`: 环境变量映射
///
/// 返回:
/// - 每行一条 `KEY=VALUE` 的字符串
pub fn format_acp_env_multiline(env: &BTreeMap<String, String>) -> String {
    env.iter()
        .map(|(k, v)| format!("{k}={}", format_env_value(v)))
        .collect::<Vec<_>>()
        .join("\n")
}

/// 将环境变量映射格式化为单行 `; ` 分隔文本（供 TUI 单行输入框展示）。
///
/// 参数:
/// - `env`: 环境变量映射
///
/// 返回:
/// - 单行 `KEY=VALUE; KEY2=VALUE2` 字符串
pub fn format_acp_env_inline(env: &BTreeMap<String, String>) -> String {
    env.iter()
        .map(|(k, v)| format!("{k}={}", format_env_value(v)))
        .collect::<Vec<_>>()
        .join("; ")
}

/// 【ACP 进程】【合并运行时环境变量】将宿主注入环境变量与后端配置环境变量按 key 合并去重。
///
/// 当存在同名键时，后传入的 `configured_env` 覆盖 `base_env`，确保用户为目标 ACP 后端
/// 显式配置的环境变量生效。
///
/// 参数:
/// - `base_env`: 宿主或 Worker 运行时注入的基础环境变量
/// - `configured_env`: `ResolvedAcpSpec.env` 中配置的后端环境变量
///
/// 返回:
/// - 合并去重后的环境变量列表
pub fn merge_acp_env(
    mut base_env: Vec<(String, String)>,
    configured_env: &[(String, String)],
) -> Vec<(String, String)> {
    for (key, val) in configured_env {
        if let Some(existing) = base_env.iter_mut().find(|(k, _)| k == key) {
            existing.1 = val.clone();
        } else {
            base_env.push((key.clone(), val.clone()));
        }
    }
    base_env
}

/// 校验单个环境变量名合法性。
fn validate_env_key(key: &str) -> Result<(), String> {
    if key.is_empty() {
        return Err("环境变量名不能为空".into());
    }
    if key
        .chars()
        .any(|c| c.is_whitespace() || c == '=' || c == '\0')
    {
        return Err(format!("环境变量名 `{key}` 不能包含空白字符或 `=`"));
    }
    Ok(())
}

/// 按换行或引号外分号切分环境变量条目。
fn split_env_entries(raw: &str) -> Result<Vec<String>, String> {
    let mut entries = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut escaped = false;

    for ch in raw.chars() {
        if let Some(q) = quote {
            cur.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' && q == '"' {
                escaped = true;
            } else if ch == q {
                quote = None;
            }
            continue;
        }
        match ch {
            '\n' | '\r' | ';' => {
                if !cur.trim().is_empty() {
                    entries.push(std::mem::take(&mut cur));
                } else {
                    cur.clear();
                }
            }
            '"' | '\'' => {
                quote = Some(ch);
                cur.push(ch);
            }
            _ => cur.push(ch),
        }
    }
    if quote.is_some() {
        return Err("环境变量值存在未闭合的引号".into());
    }
    if !cur.trim().is_empty() {
        entries.push(cur);
    }
    Ok(entries)
}

/// 解析单个环境变量值（支持单引号原样与双引号转义）。
fn parse_env_value(raw: &str) -> Result<String, String> {
    if raw.len() >= 2 && raw.starts_with('\'') && raw.ends_with('\'') {
        return Ok(raw[1..raw.len() - 1].to_string());
    }
    if raw.len() >= 2 && raw.starts_with('"') && raw.ends_with('"') {
        let inner = &raw[1..raw.len() - 1];
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(ch) = chars.next() {
            if ch == '\\' {
                match chars.next() {
                    Some('"') => out.push('"'),
                    Some('\\') => out.push('\\'),
                    Some('n') => out.push('\n'),
                    Some('r') => out.push('\r'),
                    Some('t') => out.push('\t'),
                    Some(other) => {
                        out.push('\\');
                        out.push(other);
                    }
                    None => out.push('\\'),
                }
            } else {
                out.push(ch);
            }
        }
        return Ok(out);
    }
    Ok(raw.to_string())
}

/// 决定是否对环境变量值加双引号（含 `;`、换行、引号或首尾空白时统一加引号保证无损往返）。
fn format_env_value(val: &str) -> String {
    let needs_quote = val.starts_with(char::is_whitespace)
        || val.ends_with(char::is_whitespace)
        || val.contains('\n')
        || val.contains('\r')
        || val.contains('"')
        || val.contains(';');
    if !needs_quote {
        return val.to_string();
    }
    let escaped = val
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
        .replace('\r', "\\r");
    format!("\"{escaped}\"")
}
