//! 用户持久化偏好配置（由 `sai-core::prefs` 统一提供）与 `App` 偏好落盘辅助。

pub use sai_core::prefs::UserPrefs;

use crate::theme;

use super::App;

impl App {
    /// 【界面偏好】【同步显示】根据 global 刷新跨终端共享的语言和背景，保留命令行临时覆盖。
    pub(super) fn sync_global_display(&mut self, global: &UserPrefs) {
        if !self.lang_override {
            self.tool_labels = global.tool_labels;
        }
        if !self.bg_override && theme::paint_bg() != global.paint_bg {
            theme::restore_state(&theme::current_theme_id(), global.paint_bg);
        }
    }

    /// 【界面偏好】【保存显示】只应用 edit 指定的变更，避免其他终端的语言或背景设置被覆盖。
    pub(super) fn save_display_pref(&self, edit: impl FnOnce(&mut UserPrefs)) {
        if cfg!(test) {
            return;
        }
        let mut prefs = UserPrefs::load();
        edit(&mut prefs);
        prefs.save();
    }

    /// 将当前界面与会话偏好持久化写入共享 `prefs.json`。
    pub(super) fn save_prefs(&self) {
        if cfg!(test) {
            return;
        }
        // 【界面偏好】【兼容旧配置】保留共享文件原有字段，避免把当前 ACP 的选项传给其他后端
        let stored = UserPrefs::load();
        let prefs = UserPrefs {
            theme: theme::current_theme_id(),
            paint_bg: stored.paint_bg,
            show_sidebar: self.show_sidebar,
            sidebar_ratio: self.sidebar_ratio,
            show_message_overview: stored.show_message_overview,
            display_width: stored.display_width,
            queued_mode: self.queued_mode,
            tool_labels: stored.tool_labels,
            thought_compact: self.thought_compact,
            todos_compact: self.todos_compact,
            thought_level: stored.thought_level,
            execution_mode: stored.execution_mode,
            wechat_enabled: self.wechat.persisted_enabled,
            instruction_file: self.instruction_file.clone(),
            input_history: self.editor.history_texts(),
        };
        prefs.save();
    }

    /// 【输入历史】【持久化】将当前主输入框历史同步到共享偏好文件，供重启后的 TUI 与 GUI 恢复。
    pub(super) fn save_input_history(&self) {
        if cfg!(test) {
            return;
        }
        let mut prefs = UserPrefs::load();
        prefs.input_history = self.editor.history_texts();
        prefs.save();
    }
}
