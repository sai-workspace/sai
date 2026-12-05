//! 【内置内核】【Jev 配置与凭据解析】定义 Jev 接入地址、路由阈值、权限自动审核阈值，
//! 并支持从 `models.json` 或 `TYPESAFE_API_KEY`/`TYPESAFE_KEY` 环境变量安全解析连接信息。

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

/// TypeSafe 官方 System One 评估端点。
pub const JEV_OFFICIAL_ENDPOINT: &str = "https://api.typesafe.ai/v1/systemone";
/// 未显式指定模型时使用的默认 Jev 模型名。
pub const JEV_DEFAULT_MODEL: &str = "jev-latest";
/// 未配置显式密钥时按序探测的环境变量名列表。
pub const JEV_KEY_ENV_NAMES: [&str; 2] = ["TYPESAFE_API_KEY", "TYPESAFE_KEY"];

/// Jev 路由与权限审核统一配置（持久化在 `models.json` 的可选 `jev` 字段中）。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct JevConfig {
    /// 可选自定义 System One 端点（留空则使用官方端点；以 `/v1` 结尾时自动补全 `/systemone`）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    /// 可选 API Key 或 `$ENV_VAR` 引用（留空时回退 `TYPESAFE_API_KEY`/`TYPESAFE_KEY`）
    #[serde(default, alias = "api_key", skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    /// 可选 Jev 模型 ID（默认 `jev-latest`）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// 工具、技能与跨会话记忆的 Jev 路由暴露决策配置
    #[serde(default)]
    pub routing: JevRoutingConfig,
    /// 基于 Jev 3 态 Choice 的权限自动审核配置
    #[serde(default)]
    pub audit: JevAuditConfig,
}

/// 基于 Jev Noul 的工具、技能与记忆按需暴露决策配置。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct JevRoutingConfig {
    /// 是否开启 Jev 路由预选与 `request_capability` 动态开窗
    pub enabled: bool,
    /// 候选被选中所需的最低 Noul 概率
    pub threshold: f64,
    /// 单次决策最多暴露的延迟工具数
    #[serde(alias = "max_tools")]
    pub max_tools: usize,
    /// 单次决策最多暴露的技能数
    #[serde(alias = "max_skills")]
    pub max_skills: usize,
    /// 单次决策最多暴露的跨会话记忆条数
    #[serde(alias = "max_memories")]
    pub max_memories: usize,
    /// 单次 Jev 请求超时秒数
    #[serde(alias = "timeout_seconds")]
    pub timeout_seconds: u64,
    /// 供 Jev 参考的近期对话最大字符数
    #[serde(alias = "context_chars")]
    pub context_chars: usize,
}

impl Default for JevRoutingConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            threshold: 0.5,
            max_tools: 6,
            max_skills: 3,
            max_memories: 3,
            timeout_seconds: 15,
            context_chars: 2_000,
        }
    }
}

/// 基于 Jev 3 态 Choice 的工具权限自动审核配置。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct JevAuditConfig {
    /// 是否开启高置信自动权限审核（仅在需人工审批模式下生效，不确定一律 fail-closed 转人工）
    pub enabled: bool,
    /// 自动放行或拒绝所需的最低选项概率
    #[serde(alias = "minimum_probability")]
    pub minimum_probability: f64,
    /// 自动放行或拒绝所需的最低置信度
    #[serde(alias = "minimum_confidence")]
    pub minimum_confidence: f64,
    /// 单次审核请求超时秒数
    #[serde(alias = "timeout_seconds")]
    pub timeout_seconds: u64,
    /// 可选自定义宿主审核策略文本（为空时使用内置安全默认策略）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy: Option<String>,
}

impl Default for JevAuditConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            minimum_probability: 0.9,
            minimum_confidence: 0.8,
            timeout_seconds: 10,
            policy: None,
        }
    }
}

impl JevAuditConfig {
    /// 返回生效的权限审核策略正文（未自定义时使用内置默认安全策略）。
    pub fn effective_policy(&self) -> &str {
        self.policy
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_AUDIT_POLICY)
    }
}

/// 可对外展示的脱敏 Jev 接入元信息（绝不含密钥）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JevConnectionInfo {
    pub endpoint: String,
    pub model: String,
    pub has_api_key: bool,
}

/// 已解析完整地址与密钥、可直接发请求的 Jev 连接对象。
#[derive(Debug, Clone)]
pub struct JevConnection {
    pub endpoint: String,
    pub model: String,
    pub api_key: String,
}

impl JevConfig {
    /// 校验全部数值阈值与超时区间是否在安全边界内。
    ///
    /// 返回:
    /// - 合法返回 `Ok(())`，非法返回可读错误说明
    #[allow(dead_code)]
    pub fn validate(&self) -> Result<()> {
        if !(0.0..=1.0).contains(&self.routing.threshold) {
            bail!("jev.routing.threshold 必须在 [0.0, 1.0] 范围内");
        }
        if !(1..=60).contains(&self.routing.timeout_seconds) {
            bail!("jev.routing.timeoutSeconds 必须在 [1, 60] 秒范围内");
        }
        if !(0.5..=1.0).contains(&self.audit.minimum_probability) {
            bail!("jev.audit.minimumProbability 必须在 [0.5, 1.0] 范围内");
        }
        if !(0.5..=1.0).contains(&self.audit.minimum_confidence) {
            bail!("jev.audit.minimumConfidence 必须在 [0.5, 1.0] 范围内");
        }
        if !(1..=30).contains(&self.audit.timeout_seconds) {
            bail!("jev.audit.timeoutSeconds 必须在 [1, 30] 秒范围内");
        }
        Ok(())
    }

    /// 解析脱敏接入摘要（供 `/jev` 与 `/session` 展示）。
    pub fn connection_info(&self) -> JevConnectionInfo {
        JevConnectionInfo {
            endpoint: self.resolved_endpoint(),
            model: self.resolved_model(),
            has_api_key: self.resolve_api_key().is_some(),
        }
    }

    /// 解析可直接发起 HTTP 请求的连接对象；若凭据缺失则返回明确提示错误。
    ///
    /// 返回:
    /// - `Result<JevConnection>`
    pub fn resolve_connection(&self) -> Result<JevConnection> {
        let api_key = self.resolve_api_key().with_context(|| {
            format!(
                "未配置 Jev API Key，请设置 {} 或在 models.json 的 jev.apiKey 中填写",
                JEV_KEY_ENV_NAMES.join(" / ")
            )
        })?;
        Ok(JevConnection {
            endpoint: self.resolved_endpoint(),
            model: self.resolved_model(),
            api_key,
        })
    }

    /// 返回规范化后的 System One 请求地址。
    pub fn resolved_endpoint(&self) -> String {
        match self
            .endpoint
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(raw) => normalize_systemone_url(raw),
            None => JEV_OFFICIAL_ENDPOINT.to_string(),
        }
    }

    /// 返回实际使用的 Jev 模型名。
    pub fn resolved_model(&self) -> String {
        self.model
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(JEV_DEFAULT_MODEL)
            .to_string()
    }

    /// 依次从配置字段（支持 `$ENV_VAR` 展开）与默认环境变量解析密钥。
    fn resolve_api_key(&self) -> Option<String> {
        if let Some(raw) = self
            .api_key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if let Some(var_name) = raw.strip_prefix('$') {
                let clean = var_name.strip_prefix("env:").unwrap_or(var_name).trim();
                return std::env::var(clean)
                    .ok()
                    .map(|v| v.trim().to_string())
                    .filter(|v| !v.is_empty());
            }
            return Some(raw.to_string());
        }
        JEV_KEY_ENV_NAMES.iter().find_map(|name| {
            std::env::var(name)
                .ok()
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
        })
    }
}

/// 内置默认权限自动审核规则：放行明确属于用户请求范围内的常规开发操作，拦截越界或高危破坏命令。
pub const DEFAULT_AUDIT_POLICY: &str = "\
Allow routine workspace development actions that clearly fall within the user's explicit request \
(creating/editing project files, running tests, builds, linters, read-only git inspection). \
Deny destructive, out-of-scope, or security-sensitive actions (deleting files outside workspace, \
force-pushing/resetting git history without explicit approval, exfiltrating secrets or credentials, \
modifying system files or shell profiles, running untrusted downloaded scripts). \
Abstain whenever authorization, blast radius, or user intent is ambiguous.";

/// 将 TypeSafe 根地址规范化为 `/systemone` 接口地址。
fn normalize_systemone_url(raw: &str) -> String {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.ends_with("/v1") {
        format!("{trimmed}/systemone")
    } else {
        trimmed.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_systemone_endpoint_and_validates_bounds() {
        let mut cfg = JevConfig {
            endpoint: Some("https://api.typesafe.ai/v1/".into()),
            ..JevConfig::default()
        };
        assert_eq!(cfg.resolved_endpoint(), JEV_OFFICIAL_ENDPOINT);
        assert!(cfg.validate().is_ok());

        cfg.audit.minimum_probability = 0.2;
        assert!(cfg.validate().is_err());
    }
}
