//! 【终端界面】【配置重载】将宿主偏好应用到当前界面。

use super::App;

impl App {
    /// 【配置热重载】【刷新前端宿主状态】响应内核 `reload_config` 事件，原地重新加载
    /// `prefs.json`、自定义主题、微信桥接凭证与补全索引缓存。
    pub(super) fn reload_host_config_from_disk(&mut self) {
        if !cfg!(test) {
            let prefs = super::UserPrefs::load();
            self.apply_reloaded_user_prefs(prefs);
        } else {
            self.completion_cache.invalidate();
        }
        self.toast(
            crate::i18n::t(
                self.tool_labels,
                "已重载配置（models / prefs / themes）",
                "Reloaded config (models / prefs / themes)",
            ),
            false,
        );
    }

    /// 将重新加载的 `UserPrefs` 应用到当前 TUI 宿主状态（不写回磁盘，便于单测独立验证）。
    ///
    /// 参数:
    /// - `prefs`: 刚从 `prefs.json` 读取并解析完成的偏好快照
    pub(crate) fn apply_reloaded_user_prefs(&mut self, prefs: super::UserPrefs) {
        // 1. 热重载自定义主题目录并切换至目标主题与铺底色开关
        crate::theme::init_by_id(&prefs.theme, prefs.paint_bg);

        // 2. 同步侧边栏、排队模式、工具标签风格、思考/Todo 折叠与默认思考等级偏好
        self.show_sidebar = prefs.show_sidebar;
        self.sidebar_ratio = prefs.sidebar_ratio.filter(|r| r.is_finite());
        self.show_message_overview = prefs.show_message_overview;
        self.display_width = prefs.display_width;
        self.queued_mode = prefs.queued_mode;
        self.tool_labels = prefs.tool_labels;
        self.apply_display_prefs(prefs.thought_compact, prefs.todos_compact);
        let selected = super::backend_prefs::BackendPrefs::load(&self.backend_key, &prefs);
        self.preferred_model = selected.model;
        self.preferred_thought_level = selected.thought_level;
        self.preferred_mode = selected.execution_mode;
        self.instruction_file = prefs.instruction_file;
        self.editor.set_history(prefs.input_history);

        // 3. 同步微信接入状态（已运行桥接时同步热刷登录凭证，开关变化时按需启停）
        self.wechat.persisted_enabled = prefs.wechat_enabled;
        if prefs.wechat_enabled {
            if self.wechat.enabled {
                if let Some(bridge) = &self.wechat.bridge {
                    let _ = bridge.reload_account();
                }
            } else if self.wechat.event_tx.is_some() {
                self.wechat.enabled = true;
                self.start_wechat_bridge();
            }
        } else if self.wechat.enabled {
            self.stop_wechat_bridge();
            self.wechat.enabled = false;
            self.wechat.state = crate::wechat::WechatBridgeState::Disabled;
        }

        // 4. 失效补全缓存以即时反映新增/修改的 SKILL.md 与工作区文件
        self.completion_cache.invalidate();
        self.sync_wechat_state();
    }
}
