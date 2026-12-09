//! 【会话标题】【持久化配置】封装 `models.json -> title` 中的自动命名开关与独立标题模型配置，
//! 提供规范化校验与不破坏其他配置段的增量读写能力。

use std::path::Path;

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::kernel::config_store::{load_models_file_for_update, read_models_file, write_models_file};

/// 返回自动命名默认开关值（生产默认开启）。
const fn default_auto_title_enabled() -> bool {
    true
}

/// 【会话标题】【自动命名配置】控制内置内核是否异步调用模型为会话起标题，以及是否指定独立轻量标题模型。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionTitleConfig {
    /// 是否启用首轮后自动调用模型命名会话（关闭后仅使用首条消息确定性截取与手动 `/rename`）
    #[serde(default = "default_auto_title_enabled", alias = "auto_enabled")]
    pub auto_enabled: bool,
    /// 可选独立标题模型键（格式 `provider/model`；留空时沿用当前会话激活模型）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

impl Default for SessionTitleConfig {
    fn default() -> Self {
        Self {
            auto_enabled: default_auto_title_enabled(),
            model: None,
        }
    }
}

impl SessionTitleConfig {
    /// 构造禁用自动命名的配置快照（供离线确定性单测隔离额外标题请求使用）。
    ///
    /// 返回:
    /// - `auto_enabled = false` 且 `model = None` 的配置
    pub const fn disabled() -> Self {
        Self {
            auto_enabled: false,
            model: None,
        }
    }

    /// 裁剪并规范化配置字段（空白或 `auto` / `default` / `none` / `clear` 视为未覆盖模型）。
    ///
    /// 返回:
    /// - 规范化后的 [`SessionTitleConfig`]
    pub fn normalized(&self) -> Self {
        let model = self
            .model
            .as_deref()
            .map(str::trim)
            .filter(|raw| !raw.is_empty() && !is_follow_current_keyword(raw))
            .map(ToOwned::to_owned);
        Self {
            auto_enabled: self.auto_enabled,
            model,
        }
    }

    /// 判断当前配置是否与全默认值完全一致（落盘时一致则自动省略 `title` 键）。
    ///
    /// 返回:
    /// - 等于默认配置返回 `true`
    pub fn is_default(&self) -> bool {
        self.normalized() == Self::default()
    }
}

/// 判断用户输入的模型覆盖文本是否代表“清除覆盖、跟随当前会话模型”。
///
/// 参数:
/// - `raw`: 原始输入文本
///
/// 返回:
/// - 命中保留关键字返回 `true`
pub fn is_follow_current_keyword(raw: &str) -> bool {
    matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "" | "auto" | "default" | "current" | "same" | "none" | "clear" | "follow"
    )
}

/// 解析布尔开关文本（支持 `on`/`off`/`true`/`false`/`1`/`0`/`enable`/`disable`）。
///
/// 参数:
/// - `raw`: 原始开关字符串
///
/// 返回:
/// - 解析成功返回 `Some(bool)`，无法识别返回 `None`
pub fn parse_auto_title_toggle(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "on" | "true" | "1" | "yes" | "enable" | "enabled" => Some(true),
        "off" | "false" | "0" | "no" | "disable" | "disabled" => Some(false),
        _ => None,
    }
}

/// 【会话标题】【加载共享标题配置】从指定或默认 `models.json` 读取 `title` 配置段。
///
/// 参数:
/// - `path`: 可选显式 `models.json` 路径；为空时自动定位 `sai-agent/models.json`
///
/// 返回:
/// - 规范化后的 [`SessionTitleConfig`]；文件缺失或未配置时返回默认值
pub fn load_session_title_config(path: Option<&Path>) -> SessionTitleConfig {
    let resolved = path
        .map(Path::to_path_buf)
        .or_else(crate::paths::kernel_models_path);
    let Some(file_path) = resolved else {
        return SessionTitleConfig::default();
    };
    read_models_file(&file_path)
        .and_then(|doc| doc.title)
        .unwrap_or_default()
        .normalized()
}

/// 【会话标题】【持久化共享标题配置】将 `SessionTitleConfig` 增量写回 `models.json`，
/// 完整保留既有供应商、模型、上下文上限、提示词、技能、Jev、ACP 与工具配置；全默认时自动清理 `title` 键。
///
/// 参数:
/// - `path`: `models.json` 目标路径
/// - `cfg`: 待持久化的 [`SessionTitleConfig`]
///
/// 返回:
/// - 写盘成功返回规范化后的 [`SessionTitleConfig`]
pub fn save_session_title_config(
    path: &Path,
    cfg: &SessionTitleConfig,
) -> Result<SessionTitleConfig> {
    let normalized = cfg.normalized();
    let mut doc = load_models_file_for_update(path);
    doc.title = (!normalized.is_default()).then(|| normalized.clone());
    write_models_file(path, &doc)?;
    Ok(normalized)
}
