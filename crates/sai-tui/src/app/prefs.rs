//! 用户持久化偏好配置（由 `sai-core::prefs` 统一提供）与 `App` 偏好落盘辅助。

pub use sai_core::prefs::UserPrefs;

use crate::theme;

use super::App;

impl App {
    /// 将当前界面与会话偏好持久化写入共享 `prefs.json`。
    pub(super) fn save_prefs(&self) {
        let prefs = UserPrefs {
            theme: theme::current_theme_id(),
            paint_bg: theme::paint_bg(),
            show_sidebar: self.show_sidebar,
            queued_mode: self.queued_mode,
            tool_labels: self.tool_labels,
            thought_compact: self.thought_compact,
            todos_compact: self.todos_compact,
            thought_level: self.preferred_thought_level.clone(),
            execution_mode: self.preferred_mode.clone(),
            wechat_enabled: self.wechat.persisted_enabled,
            instruction_file: self.instruction_file.clone(),
        };
        prefs.save();
    }
}
