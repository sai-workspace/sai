//! 用户持久化偏好配置（主题、侧边栏、队列模式、思考/Todo 折叠与微信默认开关）。

use serde::{Deserialize, Serialize};

use crate::theme::ThemePreset;
use crate::ui::rows::ToolLabelStyle;

use super::QueuedMode;

/// 持久化写入 `prefs.json` 的 TUI 用户偏好设置。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserPrefs {
    #[serde(default = "default_theme_id")]
    pub theme: String,
    #[serde(default = "default_true")]
    pub paint_bg: bool,
    #[serde(default = "default_true")]
    pub show_sidebar: bool,
    #[serde(default)]
    pub queued_mode: QueuedMode,
    #[serde(default)]
    pub tool_labels: ToolLabelStyle,
    /// 是否将思考块默认收起为单行（默认 `false`，即展示末尾 3 行预览）
    #[serde(default)]
    pub thought_compact: bool,
    /// 是否将待办清单（Todos）默认收起为单行（默认 `true`）
    #[serde(default = "default_true")]
    pub todos_compact: bool,
    /// 持久化的模型思考等级偏好（如 `low` / `medium` / `high` / `xhigh`，新建/恢复会话及切换模型后自动恢复）
    #[serde(default)]
    pub thought_level: Option<String>,
    /// 持久化的执行模式偏好（`default` / `accept-edits` / `yolo` / `plan`，重启或新建会话时自动恢复）
    #[serde(
        default,
        alias = "defaultMode",
        alias = "default_mode",
        skip_serializing_if = "Option::is_none"
    )]
    pub execution_mode: Option<String>,
    #[serde(default)]
    pub wechat_enabled: bool,
    /// 可选显式指定的单个系统指令文件路径（不配置时默认不注入任何指令文件）
    #[serde(default, alias = "instructionFile", skip_serializing_if = "Option::is_none")]
    pub instruction_file: Option<String>,
}

fn default_theme_id() -> String {
    ThemePreset::MiyuLavender.id().to_string()
}

fn default_true() -> bool {
    true
}

impl Default for UserPrefs {
    fn default() -> Self {
        Self {
            theme: default_theme_id(),
            paint_bg: true,
            show_sidebar: true,
            queued_mode: QueuedMode::default(),
            tool_labels: ToolLabelStyle::default(),
            thought_compact: false,
            todos_compact: true,
            thought_level: None,
            execution_mode: None,
            wechat_enabled: false,
            instruction_file: None,
        }
    }
}

impl UserPrefs {
    /// 读取用户偏好配置，缺失时依次兼容迁移旧版配置路径。
    ///
    /// 返回:
    /// - 读取并解析成功返回对应 `UserPrefs`，否则返回默认偏好
    pub fn load() -> Self {
        // 1. 优先读取独立配置路径（$XDG_CONFIG_HOME/sai-agent/prefs.json 或 %APPDATA%\sai-agent\prefs.json）
        if let Some(p) = crate::paths::prefs_path()
            && let Ok(s) = std::fs::read_to_string(&p)
            && let Ok(prefs) = serde_json::from_str::<Self>(&s)
        {
            return prefs;
        }
        // 2. 依次兼容读取旧版配置路径，并自动落盘迁移到新配置路径
        for legacy in crate::paths::legacy_prefs_paths() {
            if let Ok(s) = std::fs::read_to_string(&legacy)
                && let Ok(prefs) = serde_json::from_str::<Self>(&s)
            {
                prefs.save();
                return prefs;
            }
        }
        Self::default()
    }

    /// 将当前用户偏好配置持久化写入 `prefs.json`（单测环境下跳过磁盘写入）。
    pub fn save(&self) {
        if cfg!(test) {
            return;
        }
        if let Some(p) = crate::paths::prefs_path() {
            if let Some(parent) = p.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            if let Ok(json) = serde_json::to_string_pretty(self) {
                let _ = std::fs::write(p, json);
            }
        }
    }
}
