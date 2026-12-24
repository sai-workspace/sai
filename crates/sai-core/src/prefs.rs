//! Agent 用户持久化偏好、待发送队列策略、工具标签风格与 Worker 角色预设导出。

use serde::{Deserialize, Serialize};

pub use crate::transcript::ToolLabelStyle;
pub use crate::worker::WorkerPermissionPolicy;
pub use crate::worker::roles::{
    WorkerRolePreset, builtin_role_presets, load_role_presets as load_worker_roles,
};

/// 模型运行期间用户发送下一条消息时的排队/插话模式。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum QueuedMode {
    /// 排队等待当前回合完成后自动发出
    #[default]
    Queue,
    /// 即时发送 / 插话（live steer）
    #[serde(alias = "steer")]
    SendImmediately,
}

impl QueuedMode {
    /// 按当前界面语言返回用于选择器展示的完整标签。
    ///
    /// 参数:
    /// - `style`: 当前界面语言风格
    ///
    /// 返回:
    /// - 对应语言的完整模式标签
    pub const fn label_styled(self, style: ToolLabelStyle) -> &'static str {
        match (style, self) {
            (ToolLabelStyle::Zh, Self::Queue) => "排队等待 (queue)",
            (ToolLabelStyle::Zh, Self::SendImmediately) => "即时插话 (steer)",
            (ToolLabelStyle::Semantic, Self::Queue) => "Queue (wait for turn)",
            (ToolLabelStyle::Semantic, Self::SendImmediately) => "Steer (send immediately)",
        }
    }

    /// 返回用于选择器展示的完整中文标签。
    pub fn label(self) -> &'static str {
        self.label_styled(ToolLabelStyle::Zh)
    }

    /// 按当前界面语言返回用于底栏紧凑徽标的简短标签。
    ///
    /// 参数:
    /// - `style`: 当前界面语言风格
    ///
    /// 返回:
    /// - 对应语言的简短徽标文案
    pub const fn short_label_styled(self, style: ToolLabelStyle) -> &'static str {
        match (style, self) {
            (ToolLabelStyle::Zh, Self::Queue) => "排队",
            (ToolLabelStyle::Zh, Self::SendImmediately) => "即时插话",
            (ToolLabelStyle::Semantic, Self::Queue) => "Queue",
            (ToolLabelStyle::Semantic, Self::SendImmediately) => "Steer",
        }
    }

    /// 返回用于底栏紧凑徽标的简短中文标签。
    pub fn short_label(self) -> &'static str {
        self.short_label_styled(ToolLabelStyle::Zh)
    }

    /// 解析 `/queue` 命令参数。
    ///
    /// 参数:
    /// - `raw`: 用户传入的子参数
    ///
    /// 返回:
    /// - 匹配时返回目标 `QueuedMode`，无法识别返回 `None`
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "queue" | "q" | "wait" | "排队" => Some(Self::Queue),
            "steer" | "immediate" | "send-immediately" | "now" | "插话" | "即时" => {
                Some(Self::SendImmediately)
            }
            _ => None,
        }
    }
}

/// 【界面偏好】【显示宽度】桌面和终端使用相同档位，各自按可用空间换算。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DisplayWidth {
    Narrow,
    #[default]
    Wide,
    Full,
}

impl DisplayWidth {
    /// 【界面偏好】【显示宽度】将命令参数 raw 转为档位，未知值返回空。
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "narrow" | "较窄" => Some(Self::Narrow),
            "wide" | "稍宽" => Some(Self::Wide),
            "full" | "铺满" => Some(Self::Full),
            _ => None,
        }
    }

    /// 【界面偏好】【显示宽度】返回当前档位的中文名称。
    pub fn label(self) -> &'static str {
        match self {
            Self::Narrow => "较窄",
            Self::Wide => "稍宽",
            Self::Full => "铺满",
        }
    }
}

/// 持久化写入 `prefs.json` 的统一用户偏好配置（TUI 与 Winc 共享读写格式）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentPrefs {
    #[serde(default = "default_theme_id")]
    pub theme: String,
    #[serde(default = "default_true")]
    pub paint_bg: bool,
    #[serde(default = "default_true")]
    pub show_sidebar: bool,
    /// 【终端】【侧栏宽度】用户拖拽右侧边栏分割线后持久化的宽度占比（0~1，缺省使用内置自适应宽度）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sidebar_ratio: Option<f32>,
    /// 【终端】【消息速览】独立控制正文右侧的轮次刻度
    #[serde(default)]
    pub show_message_overview: bool,
    #[serde(default)]
    pub display_width: DisplayWidth,
    #[serde(default)]
    pub queued_mode: QueuedMode,
    /// 界面语言与工具标签统一开关（序列化为 `"lang": "zh" | "en"`，兼容读取旧 `"tool_labels"` / `"language"`）
    #[serde(default, rename = "lang", alias = "language", alias = "tool_labels")]
    pub tool_labels: ToolLabelStyle,
    /// 是否将思考块默认收起为单行（默认 `false`，即展示末尾 3 行预览）
    #[serde(default)]
    pub thought_compact: bool,
    /// 是否将待办清单（Todos）默认收起为单行（默认 `true`）
    #[serde(default = "default_true")]
    pub todos_compact: bool,
    /// 持久化的模型思考等级偏好（如 `low` / `medium` / `high` / `xhigh`）
    #[serde(default)]
    pub thought_level: Option<String>,
    /// 持久化的执行模式偏好（`default` / `accept-edits` / `yolo` / `plan`）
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
    #[serde(
        default,
        alias = "instructionFile",
        skip_serializing_if = "Option::is_none"
    )]
    pub instruction_file: Option<String>,
    /// 最近提交的用户输入历史，供 TUI 与 GUI 的输入框跨重启恢复。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub input_history: Vec<String>,
}

fn default_theme_id() -> String {
    "miyu-lavender".into()
}

fn default_true() -> bool {
    true
}

impl Default for AgentPrefs {
    fn default() -> Self {
        Self {
            theme: default_theme_id(),
            paint_bg: true,
            show_sidebar: true,
            sidebar_ratio: None,
            show_message_overview: false,
            display_width: DisplayWidth::default(),
            queued_mode: QueuedMode::default(),
            tool_labels: ToolLabelStyle::default(),
            thought_compact: false,
            todos_compact: true,
            thought_level: None,
            execution_mode: None,
            wechat_enabled: false,
            instruction_file: None,
            input_history: Vec::new(),
        }
    }
}

impl AgentPrefs {
    /// 读取用户偏好配置，缺失时依次兼容迁移旧版配置路径。
    ///
    /// 返回:
    /// - 读取并解析成功返回对应 `AgentPrefs`，否则返回默认偏好
    pub fn load() -> Self {
        // 1. 优先读取独立配置路径（$XDG_CONFIG_HOME/sai-agent/prefs.json 或 %APPDATA%\sai-agent\prefs.json）
        if let Some(p) = crate::paths::prefs_path()
            && let Ok(s) = std::fs::read_to_string(&p)
            && let Ok(prefs) = serde_json::from_str::<Self>(&s)
        {
            return prefs;
        }
        // 2. 依次兼容读取旧版配置路径，并在非测试模式下自动迁移落盘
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

    /// 将当前用户偏好配置持久化写入 `prefs.json`（测试模式下跳过磁盘写入）。
    pub fn save(&self) {
        if cfg!(test) {
            return;
        }
        let Some(p) = crate::paths::prefs_path() else {
            return;
        };
        if let Some(parent) = p.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(json) = serde_json::to_string_pretty(self) {
            let _ = std::fs::write(p, json);
        }
    }
}

/// 兼容 `sai-tui` 与内核历史引用导出的 `UserPrefs` 别名。
pub type UserPrefs = AgentPrefs;

#[cfg(test)]
mod tests {
    use super::AgentPrefs;

    /// 【用户偏好】【侧栏比例】无参数，验证旧配置缺失 sidebar_ratio 时回退 None 且新比例可往返序列化，无返回值。
    #[test]
    fn sidebar_ratio_is_optional_for_legacy_prefs_and_roundtrips() {
        // 1. 旧版 prefs.json 不含 sidebar_ratio 字段时按 None 兼容解析
        let legacy = r#"{"theme":"miyu-lavender","paint_bg":true,"show_sidebar":true}"#;
        let parsed: AgentPrefs = serde_json::from_str(legacy).unwrap();
        assert!(parsed.sidebar_ratio.is_none());

        // 2. 拖拽后写入的比例值可完整往返序列化
        let mut prefs = parsed;
        prefs.sidebar_ratio = Some(0.31);
        let raw = serde_json::to_string(&prefs).unwrap();
        let back: AgentPrefs = serde_json::from_str(&raw).unwrap();
        assert_eq!(back.sidebar_ratio, Some(0.31));
    }
}
