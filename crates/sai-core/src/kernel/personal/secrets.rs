//! 【Personal Agent】【密钥保险库与输出脱敏】借鉴 OrcaBot Secrets Broker 与 Claude Duet 外置凭据模型：
//! - 密钥与 Token 集中存于独立保险库文件（Unix `0600` 权限），严禁写入 `bot.json` 与会话 JSONL；
//! - 仅在工具或 Connector 调用边界按作用域取出注入；
//! - 返回给模型或外发渠道的全部工具输出均经 `redact_secrets` 扫描脱敏，防止密钥意外泄漏。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

/// 脱敏替换占位文本。
pub const REDACTED_MARKER: &str = "[REDACTED_SECRET]";

/// 独立密钥保险库的磁盘序列化结构（按作用域 `global` / `bot:<id>` 分区存放）。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct VaultFile {
    #[serde(default)]
    scopes: BTreeMap<String, BTreeMap<String, String>>,
}

/// 面向 Personal Agent 的本地密钥代理与输出脱敏器。
#[derive(Debug, Clone)]
pub struct SecretsBroker {
    vault_path: PathBuf,
}

impl SecretsBroker {
    /// 以指定保险库路径创建 [`SecretsBroker`]。
    ///
    /// 参数:
    /// - `vault_path`: 保险库 JSON 文件路径
    ///
    /// 返回:
    /// - `SecretsBroker` 实例
    pub fn new(vault_path: PathBuf) -> Self {
        Self { vault_path }
    }

    /// 使用默认用户配置路径创建 [`SecretsBroker`]。
    ///
    /// 返回:
    /// - 绑定至默认保险库路径的 `SecretsBroker`
    pub fn default_store() -> Self {
        Self::new(crate::paths::kernel_secrets_vault_path())
    }

    /// 返回保险库文件路径。
    pub fn path(&self) -> &Path {
        &self.vault_path
    }

    /// 写入或更新指定作用域下的一条密钥（原子落盘并强制收紧 Unix 文件权限为 `0600`）。
    ///
    /// 参数:
    /// - `scope`: 作用域标识（如 `"global"` 或 `"bot:scout"`）
    /// - `key`: 密钥逻辑名（如 `"GITHUB_TOKEN"`）
    /// - `value`: 密钥原文（禁止空串）
    ///
    /// 返回:
    /// - 写入成功返回 `Ok(())`
    pub fn set_secret(&self, scope: &str, key: &str, value: &str) -> Result<()> {
        let scope = normalize_scope(scope)?;
        let key = key.trim();
        anyhow::ensure!(!key.is_empty(), "密钥名称不能为空");
        anyhow::ensure!(!value.trim().is_empty(), "密钥内容不能为空");

        let mut vault = self.load_vault()?;
        vault
            .scopes
            .entry(scope)
            .or_default()
            .insert(key.to_owned(), value.to_owned());
        self.save_vault(&vault)
    }

    /// 删除指定作用域下的某条密钥。
    ///
    /// 参数:
    /// - `scope`: 作用域标识
    /// - `key`: 密钥逻辑名
    ///
    /// 返回:
    /// - 若该密钥原本存在并已移除返回 `Ok(true)`
    pub fn delete_secret(&self, scope: &str, key: &str) -> Result<bool> {
        let scope = normalize_scope(scope)?;
        let mut vault = self.load_vault()?;
        let removed = vault
            .scopes
            .get_mut(&scope)
            .and_then(|m| m.remove(key.trim()))
            .is_some();
        if removed {
            self.save_vault(&vault)?;
        }
        Ok(removed)
    }

    /// 列出指定作用域下已配置的全部密钥名称（绝不返回明文值）。
    ///
    /// 参数:
    /// - `scope`: 作用域标识
    ///
    /// 返回:
    /// - 排序后的密钥名列表
    pub fn list_keys(&self, scope: &str) -> Result<Vec<String>> {
        let scope = normalize_scope(scope)?;
        let vault = self.load_vault()?;
        Ok(vault
            .scopes
            .get(&scope)
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default())
    }

    /// 读取指定 Bot 可用的注入密钥表（`bot:<id>` 覆盖 `global` 同名键，仅限宿主执行边界调用）。
    ///
    /// 参数:
    /// - `bot_id`: 目标 Bot 标识
    ///
    /// 返回:
    /// - 合并后的 `(KEY -> VALUE)` 映射
    pub fn resolve_for_bot(&self, bot_id: &str) -> Result<BTreeMap<String, String>> {
        let vault = self.load_vault()?;
        let mut merged = vault.scopes.get("global").cloned().unwrap_or_default();
        let bot_scope = format!("bot:{}", bot_id.trim());
        if let Some(local) = vault.scopes.get(&bot_scope) {
            for (k, v) in local {
                merged.insert(k.clone(), v.clone());
            }
        }
        Ok(merged)
    }

    /// 对工具返回文本执行保险库原文脱敏与通用密钥模式脱敏。
    ///
    /// 参数:
    /// - `text`: 待返回的原始输出文本
    ///
    /// 返回:
    /// - 完成脱敏后的安全文本
    pub fn redact_output(&self, text: &str) -> String {
        let known: Vec<String> = self
            .load_vault()
            .map(|v| {
                v.scopes
                    .values()
                    .flat_map(|m| m.values().cloned())
                    .collect()
            })
            .unwrap_or_default();
        redact_with_extra_values(text, &known)
    }

    fn load_vault(&self) -> Result<VaultFile> {
        if !self.vault_path.exists() {
            return Ok(VaultFile::default());
        }
        let raw = std::fs::read_to_string(&self.vault_path)
            .with_context(|| format!("读取密钥保险库失败：{}", self.vault_path.display()))?;
        let parsed: VaultFile = serde_json::from_str(&raw)
            .with_context(|| format!("解析密钥保险库 JSON 失败：{}", self.vault_path.display()))?;
        Ok(parsed)
    }

    fn save_vault(&self, vault: &VaultFile) -> Result<()> {
        if let Some(parent) = self.vault_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let payload = serde_json::to_string_pretty(vault)?;
        let tmp = self.vault_path.with_extension("json.tmp");
        std::fs::write(&tmp, payload)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
        }
        std::fs::rename(&tmp, &self.vault_path)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(
                &self.vault_path,
                std::fs::Permissions::from_mode(0o600),
            );
        }
        Ok(())
    }
}

/// 使用内置高危密钥前缀特征对文本执行脱敏。
///
/// 参数:
/// - `text`: 待脱敏文本
///
/// 返回:
/// - 脱敏后的文本
pub fn redact_secrets(text: &str) -> String {
    redact_with_extra_values(text, &[])
}

/// 先替换已知精确密钥值，再扫描常见 Token/API Key 前缀模式执行脱敏。
///
/// 参数:
/// - `text`: 待脱敏原始文本
/// - `known_values`: 保险库中已登记的精确密钥明文列表
///
/// 返回:
/// - 脱敏后的安全文本
pub fn redact_with_extra_values(text: &str, known_values: &[String]) -> String {
    // 1. 按长度降序优先替换已知精确密钥，防止子串残留
    let mut sorted: Vec<&str> = known_values
        .iter()
        .map(String::as_str)
        .filter(|s| s.len() >= 6)
        .collect();
    sorted.sort_by_key(|s| std::cmp::Reverse(s.len()));

    let mut out = text.to_owned();
    for secret in sorted {
        if out.contains(secret) {
            out = out.replace(secret, REDACTED_MARKER);
        }
    }

    // 2. 扫描常见第三方 API Key / OAuth Token 前缀并脱敏
    const PREFIXES: &[&str] = &[
        "sk-ant-",
        "sk-proj-",
        "sk-",
        "ghp_",
        "gho_",
        "ghu_",
        "github_pat_",
        "xoxb-",
        "xoxp-",
        "xapp-",
        "AIza",
        "tvly-",
        "fc-",
        "ctx7",
    ];
    for prefix in PREFIXES {
        out = redact_prefixed_tokens(&out, prefix, 16);
    }
    out
}

/// 将文本中匹配指定前缀且长度达到阈值的 Token 替换为 [`REDACTED_MARKER`]。
fn redact_prefixed_tokens(input: &str, prefix: &str, min_total_len: usize) -> String {
    let mut result = String::with_capacity(input.len());
    let mut cursor = 0usize;
    let bytes = input.as_bytes();
    while let Some(rel) = input[cursor..].find(prefix) {
        let start = cursor + rel;
        // 避免误伤单词中间出现的普通片段
        let boundary_ok = start == 0 || {
            let prev = bytes[start - 1];
            !prev.is_ascii_alphanumeric() && prev != b'_'
        };
        if !boundary_ok {
            result.push_str(&input[cursor..start + prefix.len()]);
            cursor = start + prefix.len();
            continue;
        }
        let mut end = start + prefix.len();
        while end < bytes.len()
            && (bytes[end].is_ascii_alphanumeric() || matches!(bytes[end], b'_' | b'-' | b'.'))
        {
            end += 1;
        }
        if end - start >= min_total_len {
            result.push_str(&input[cursor..start]);
            result.push_str(REDACTED_MARKER);
            cursor = end;
        } else {
            result.push_str(&input[cursor..end]);
            cursor = end;
        }
    }
    result.push_str(&input[cursor..]);
    result
}

fn normalize_scope(scope: &str) -> Result<String> {
    let trimmed = scope.trim();
    anyhow::ensure!(!trimmed.is_empty(), "密钥作用域不能为空");
    Ok(trimmed.to_owned())
}
