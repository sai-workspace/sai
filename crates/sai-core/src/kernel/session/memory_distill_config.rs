//! 【内置内核】【压缩后记忆提炼配置】管理 `models.json -> memory` 节点的持久化结构：
//! 控制是否在常规 L2 压缩完成后自动启动异步旁路提炼，以及可选独立轻量模型键。

use serde::{Deserialize, Serialize};

/// 持久化于 `models.json -> memory` 的跨会话记忆提炼配置。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct MemoryDistillConfig {
    /// 是否在常规 L2 上下文压缩（自动压缩 / 手动 `/compact`）落盘后异步提炼项目与全局记忆（默认开启）
    #[serde(
        default = "default_auto_distill_on_compaction",
        alias = "auto_distill_on_compaction"
    )]
    pub auto_distill_on_compaction: bool,
    /// 可选用于记忆提炼的独立轻量模型键（如 `deepseek/deepseek-chat`）；留空时优先复用 `title.model`，再回退当前会话模型
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

const fn default_auto_distill_on_compaction() -> bool {
    true
}

impl Default for MemoryDistillConfig {
    fn default() -> Self {
        Self {
            auto_distill_on_compaction: default_auto_distill_on_compaction(),
            model: None,
        }
    }
}

impl MemoryDistillConfig {
    /// 构造禁用压缩后自动提炼的配置快照（供离线确定性单测隔离额外旁路提炼请求使用）。
    ///
    /// 返回:
    /// - `auto_distill_on_compaction = false` 且 `model = None` 的配置
    pub const fn disabled() -> Self {
        Self {
            auto_distill_on_compaction: false,
            model: None,
        }
    }

    /// 规范化字段值（去首尾空白，空模型字符串归一为 `None`）。
    ///
    /// 返回:
    /// - 规范化后的 [`MemoryDistillConfig`]
    pub fn normalized(&self) -> Self {
        let model = self
            .model
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        Self {
            auto_distill_on_compaction: self.auto_distill_on_compaction,
            model,
        }
    }

    /// 判断当前配置是否与默认值完全一致（用于在 `models.json` 中省略冗余节点）。
    pub fn is_default(&self) -> bool {
        let n = self.normalized();
        n == Self::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_and_roundtrips_memory_distill_config() {
        let raw = r#"{"autoDistillOnCompaction": false, "model": "  openai/gpt-4o-mini  "}"#;
        let parsed: MemoryDistillConfig = serde_json::from_str(raw).unwrap();
        let norm = parsed.normalized();
        assert!(!norm.auto_distill_on_compaction);
        assert_eq!(norm.model.as_deref(), Some("openai/gpt-4o-mini"));
        assert!(!norm.is_default());

        let def = MemoryDistillConfig {
            auto_distill_on_compaction: true,
            model: Some("   ".into()),
        };
        assert!(def.is_default());
    }
}
