//! 【上下文自管理】【FreeHand 持久化配置】定义 `agent.json -> freehand` 实验性开关结构，
//! 支持默认关闭、按需开启模型自管理压缩以及可选保留阈值自动压缩兜底。

use serde::{Deserialize, Serialize};

/// 实验性 FreeHand 上下文自管理配置（持久化于共享 `agent.json` 的 `freehand` 段）。
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ContextFreehandConfig {
    /// 是否启用 FreeHand 实验性模式（开启后暴露 `context_freehand` 工具并替换内置自动压缩/闲置微压缩）
    pub enabled: bool,
    /// 开启 FreeHand 时是否保留内置阈值自动压缩（默认 `false` 由模型自主管理；上下文超限急救压缩始终保留）
    #[serde(alias = "auto_compact")]
    pub auto_compact: bool,
}

impl ContextFreehandConfig {
    /// 判断配置是否处于完全默认状态（关闭且未开启自动压缩叠加），便于落盘时清理冗余配置键。
    ///
    /// 返回:
    /// - 与 [`Default::default`] 完全一致时返回 `true`
    pub const fn is_default(self) -> bool {
        !self.enabled && !self.auto_compact
    }

    /// 规范化配置结构（当前字段均为布尔值，直接返回副本以保持与其余配置模块一致的接口约定）。
    ///
    /// 返回:
    /// - 规范化后的 [`ContextFreehandConfig`]
    pub const fn normalized(self) -> Self {
        self
    }

    /// 判断当前配置是否应抑制内核常规自动压缩与闲置微压缩（仅 FreeHand 开启且未显式开启 `auto_compact` 时接管）。
    ///
    /// 返回:
    /// - 由模型自主管理并旁路内置自动压缩时返回 `true`
    pub const fn suppresses_auto_compaction(self) -> bool {
        self.enabled && !self.auto_compact
    }
}

/// 【上下文自管理】【解析开关参数】将常见开关词归一化为布尔值。
///
/// 参数:
/// - `raw`: 用户输入的原始开关参数（如 `on`/`off`/`true`/`false`/`1`/`0`/`enable`/`disable`）
///
/// 返回:
/// - 合法开关词返回 `Some(bool)`，无法识别返回 `None`
pub fn parse_bool_toggle(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "on" | "true" | "1" | "enable" | "enabled" | "yes" => Some(true),
        "off" | "false" | "0" | "disable" | "disabled" | "no" => Some(false),
        _ => None,
    }
}
