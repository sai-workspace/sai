//! 【TUI】【偏好设置与展示类斜杠命令】处理 `/theme`、`/lang`、`/sidebar`、
//! `/thought`、`/todos` 与 `/wechat` 命令及其持久化同步，全部反馈按当前界面语言输出。

use crate::clipboard;
use crate::i18n::{is_en, t};
use crate::theme;
use crate::ui::rows::ToolLabelStyle;

use super::App;

impl App {
    /// 【终端】【显示宽度】按 arg 设置对话宽度，无参数时循环切换三档。
    pub(super) fn set_display_width(&mut self, arg: &str) {
        use sai_core::prefs::DisplayWidth::{self, Full, Narrow, Wide};
        let width = if arg.is_empty() {
            match self.display_width {
                Narrow => Wide,
                Wide => Full,
                Full => Narrow,
            }
        } else if let Some(width) = DisplayWidth::parse(arg) {
            width
        } else {
            self.toast(
                t(
                    self.tool_labels,
                    "用法 /width 较窄|稍宽|铺满",
                    "Usage /width narrow|wide|full",
                ),
                true,
            );
            return;
        };
        self.display_width = width;
        self.selection = None;
        self.save_display_pref(|prefs| prefs.display_width = width);
        let label = if is_en(self.tool_labels) {
            format!("Display width · {width:?}")
        } else {
            format!("显示宽度 · {}", width.label())
        };
        self.toast(label, false);
    }

    /// 处理 `/theme` 及其子命令（直接切换、热重载、导出自定义模板、查看配置目录或打开选择器）。
    ///
    /// 参数:
    /// - `arg`: `/theme` 后附带的参数字符串
    pub(super) fn handle_theme_command(&mut self, arg: &str) {
        let lang = self.tool_labels;
        let trimmed = arg.trim();
        if trimmed.is_empty() {
            self.open_theme_picker();
            return;
        }
        let mut parts = trimmed.splitn(2, char::is_whitespace);
        let sub = parts.next().unwrap_or("");
        let rest = parts.next().unwrap_or("").trim();

        // 1. `/theme reload`：重新扫描用户 themes 目录并实时刷新当前自定义配色
        if sub.eq_ignore_ascii_case("reload") {
            let count = theme::reload_custom_themes();
            let msg = if is_en(lang) {
                format!("Reloaded custom themes ({count} total)")
            } else {
                format!("已重载自定义主题（共 {count} 套）")
            };
            self.toast(msg, false);
            return;
        }
        // 2. `/theme export [name]` 或 `/theme init [name]`：将当前主题导出为 JSON 模板
        if sub.eq_ignore_ascii_case("export") || sub.eq_ignore_ascii_case("init") {
            match theme::export_current_theme(rest) {
                Ok(path) => {
                    let display = path.display().to_string();
                    clipboard::copy_text(&display);
                    let msg = if is_en(lang) {
                        format!("Exported theme template (path copied): {display}")
                    } else {
                        format!("已导出主题模板（路径已复制）：{display}")
                    };
                    self.toast(msg, false);
                }
                Err(err) => self.toast(err, true),
            }
            return;
        }
        // 3. `/theme dir` 或 `/theme path`：展示并复制自定义主题目录路径
        if sub.eq_ignore_ascii_case("dir") || sub.eq_ignore_ascii_case("path") {
            if let Some(dir) = crate::paths::themes_dir() {
                let _ = std::fs::create_dir_all(&dir);
                let display = dir.display().to_string();
                clipboard::copy_text(&display);
                let msg = if is_en(lang) {
                    format!("Custom themes folder (copied): {display}")
                } else {
                    format!("自定义主题目录（已复制）：{display}")
                };
                self.toast(msg, false);
            } else {
                self.toast(
                    t(
                        lang,
                        "无法解析自定义主题目录",
                        "Could not resolve custom themes folder",
                    ),
                    true,
                );
            }
            return;
        }

        // 4. 兼容旧透明主题别名：切换为独立透明背景开关并保持当前主题
        let _ = theme::reload_custom_themes();
        if theme::is_legacy_transparent_theme_id(trimmed) {
            let _ = theme::set_by_id(trimmed);
            self.save_display_pref(|prefs| prefs.paint_bg = false);
            self.save_prefs();
            let msg = t(
                lang,
                "已开启透明背景（继承终端）",
                "Transparent terminal background enabled",
            );
            self.toast(msg, false);
            return;
        }
        // 5. 按内置 ID/别名或自定义 ID 直接切换
        if let Some(label) = theme::set_by_id(trimmed) {
            self.save_prefs();
            let shown = theme::ThemePreset::parse(trimmed)
                .map(|p| p.label_styled(lang).to_string())
                .unwrap_or(label);
            let msg = if is_en(lang) {
                format!("Theme switched to: {shown}")
            } else {
                format!("已切换主题：{shown}")
            };
            self.toast(msg, false);
        } else {
            let msg = if is_en(lang) {
                format!("Theme \"{trimmed}\" not found; opened picker")
            } else {
                format!("未找到主题「{trimmed}」，已打开选择器")
            };
            self.toast(msg, true);
            self.open_theme_picker();
        }
    }

    /// 处理 `/lang` 及其子参数，在中英文界面与工具标签之间统一切换并持久化。
    ///
    /// 参数:
    /// - `arg`: 可选子参数（空参数打开选择器，支持 `zh` / `en` / `toggle`）
    pub(super) fn handle_tool_labels_command(&mut self, arg: &str) {
        let trimmed = arg.trim();
        if trimmed.is_empty() {
            self.open_tool_labels_picker();
            return;
        }
        if trimmed.eq_ignore_ascii_case("toggle") {
            let next = self.tool_labels.toggled();
            self.set_tool_labels_style(next);
            return;
        }
        if let Some(style) = ToolLabelStyle::parse(trimmed) {
            self.set_tool_labels_style(style);
        } else {
            self.toast(
                t(
                    self.tool_labels,
                    "用法: /lang [zh|en|toggle]",
                    "Usage: /lang [zh|en|toggle]",
                ),
                true,
            );
        }
    }

    /// 切换右侧边栏显隐并持久化到用户偏好（供 `/sidebar`、顶部开关按钮与快捷键共用）。
    pub(super) fn toggle_sidebar(&mut self) {
        self.show_sidebar = !self.show_sidebar;
        self.save_prefs();
        let lang = self.tool_labels;
        self.toast(
            if self.show_sidebar {
                t(lang, "已开启右侧边栏", "Sidebar shown")
            } else {
                t(lang, "已隐藏右侧边栏", "Sidebar hidden")
            },
            false,
        );
    }

    /// 切换界面语言与工具描述风格、持久化用户偏好并提示生效。
    ///
    /// 参数:
    /// - `style`: 目标语言与工具描述风格
    pub(super) fn set_tool_labels_style(&mut self, style: ToolLabelStyle) {
        self.tool_labels = style;
        self.lang_override = false;
        self.save_display_pref(|prefs| prefs.tool_labels = style);
        let msg = if is_en(style) {
            format!("Language switched to: {}", style.label_styled(style))
        } else {
            format!("语言已切换为：{}", style.label_styled(style))
        };
        self.toast(msg, false);
    }

    /// 应用持久化的思考与待办展示紧凑度偏好（启动加载及切换会话后同步调用）。
    ///
    /// 参数:
    /// - `thought_compact`: 是否将思考块默认收起为单行
    /// - `todos_compact`: 是否将待办 Todos 默认收起为单行
    pub fn apply_display_prefs(&mut self, thought_compact: bool, todos_compact: bool) {
        self.thought_compact = thought_compact;
        self.todos_compact = todos_compact;
        self.todo_bar_expanded = !todos_compact;
        let thought_mode = if thought_compact {
            crate::transcript::ThoughtDisplay::Collapsed
        } else {
            crate::transcript::ThoughtDisplay::Preview
        };
        self.transcript.default_thought_display = thought_mode;
        self.transcript.default_plan_expanded = !todos_compact;
    }

    /// 处理 `/thought` 命令：切换思考块单行收起、3 行预览或展开全部，并持久化偏好。
    pub(super) fn handle_thought_command(&mut self, arg: &str) {
        let sub = arg.trim().to_ascii_lowercase();
        if sub.is_empty() {
            self.open_thought_picker();
            return;
        }
        match sub.as_str() {
            "compact" | "single" | "one" | "1" | "collapse" | "collapsed" | "on" => {
                self.set_thought_compact(true);
            }
            "preview" | "3" | "default" | "off" => {
                self.set_thought_compact(false);
            }
            "expanded" | "expand" | "full" | "all" => {
                self.thought_compact = false;
                self.transcript
                    .apply_thought_display_all(crate::transcript::ThoughtDisplay::Expanded);
                self.save_prefs();
                self.toast(
                    t(
                        self.tool_labels,
                        "已将思考块切换为展开全部",
                        "Thinking set to expanded",
                    ),
                    false,
                );
            }
            "toggle" => self.set_thought_compact(!self.thought_compact),
            _ => self.toast(
                t(
                    self.tool_labels,
                    "用法: /thought [compact|preview|expanded|toggle]",
                    "Usage: /thought [compact|preview|expanded|toggle]",
                ),
                true,
            ),
        }
    }

    /// 设置思考块是否默认收起为单行，并立即更新当前会话思考条目与持久化偏好。
    pub(super) fn set_thought_compact(&mut self, compact: bool) {
        self.thought_compact = compact;
        let mode = if compact {
            crate::transcript::ThoughtDisplay::Collapsed
        } else {
            crate::transcript::ThoughtDisplay::Preview
        };
        self.transcript.apply_thought_display_all(mode);
        self.save_prefs();
        let lang = self.tool_labels;
        self.toast(
            if compact {
                t(
                    lang,
                    "思考展示已切换为单行收起",
                    "Thinking set to compact single line",
                )
            } else {
                t(
                    lang,
                    "思考展示已切换为末尾 3 行预览",
                    "Thinking set to 3-line preview",
                )
            },
            false,
        );
    }

    /// 处理 `/todos`（含 `/tasks` 兼容别名）命令：配置待办清单默认单行收起或展开。
    pub(super) fn handle_todos_command(&mut self, arg: &str) {
        let sub = arg.trim().to_ascii_lowercase();
        if sub.is_empty() {
            self.open_todos_picker();
            return;
        }
        match sub.as_str() {
            "compact" | "single" | "one" | "1" | "collapse" | "hide" => {
                self.set_todos_compact(true);
            }
            "expand" | "expanded" | "full" | "show" => {
                self.set_todos_compact(false);
            }
            "toggle" => self.set_todos_compact(!self.todos_compact),
            _ => self.toast(
                t(
                    self.tool_labels,
                    "用法: /todos [compact|expand|toggle]",
                    "Usage: /todos [compact|expand|toggle]",
                ),
                true,
            ),
        }
    }

    /// 设置待办 Todos 默认单行收起或展开，同步更新底部停靠条、侧边栏与时间线待办卡片并持久化。
    pub(super) fn set_todos_compact(&mut self, compact: bool) {
        self.todos_compact = compact;
        self.todo_bar_expanded = !compact;
        self.transcript.apply_plan_expanded_all(!compact);
        self.save_prefs();
        let lang = self.tool_labels;
        self.toast(
            if compact {
                t(
                    lang,
                    "待办 (Todos) 已切换为单行收起",
                    "Todos set to compact",
                )
            } else {
                t(
                    lang,
                    "待办 (Todos) 已切换为展开清单",
                    "Todos set to expanded",
                )
            },
            false,
        );
    }

    /// 【微信接入】【命令分发】处理 `/wechat [on|off|toggle|auto on|auto off|login|status|logout]` 命令。
    pub(super) fn handle_wechat_command(&mut self, arg: &str) {
        let lang = self.tool_labels;
        let sub = arg.trim().to_ascii_lowercase();
        let mut tokens = sub.split_whitespace();
        let first = tokens.next().unwrap_or("");
        let second = tokens.next().unwrap_or("");
        match first {
            "" => self.open_wechat_picker(),
            "on" | "enable" | "start" => self.set_wechat_session_enabled(true),
            "off" | "disable" | "stop" => self.set_wechat_session_enabled(false),
            "toggle" => self.set_wechat_session_enabled(!self.wechat.enabled),
            "auto" | "default" => match second {
                "" | "toggle" => self.set_wechat_default_enabled(!self.wechat.persisted_enabled),
                "on" | "enable" | "true" => self.set_wechat_default_enabled(true),
                "off" | "disable" | "false" => self.set_wechat_default_enabled(false),
                _ => self.toast(
                    t(
                        lang,
                        "用法: /wechat auto [on|off|toggle]",
                        "Usage: /wechat auto [on|off|toggle]",
                    ),
                    true,
                ),
            },
            "login" | "qr" | "qrcode" => self.open_wechat_login_overlay(),
            "logout" | "disconnect" => self.logout_wechat(),
            "status" => {
                let status = self.wechat.state.label();
                let auto_label = if self.wechat.persisted_enabled {
                    t(lang, "开", "On")
                } else {
                    t(lang, "关", "Off")
                };
                let msg = if is_en(lang) {
                    format!("WeChat bridge: {status} · Auto-start: {auto_label}")
                } else {
                    format!("微信接入：{status} · 启动默认自动接入：{auto_label}")
                };
                self.toast(msg, false);
            }
            _ => {
                self.toast(
                    t(
                        lang,
                        "用法: /wechat [on|off|toggle|auto on|auto off|login|status|logout]",
                        "Usage: /wechat [on|off|toggle|auto on|auto off|login|status|logout]",
                    ),
                    true,
                );
            }
        }
    }
}
