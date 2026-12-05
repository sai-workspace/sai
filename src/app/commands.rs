//! 用户消息提交、本地斜杠命令、会话新建/恢复与模型模式配置指令。

use crate::acp::AcpCommand;
use crate::clipboard;
use crate::theme;

use crate::ui::overlay::PickerKind;
use crate::ui::rows::ToolLabelStyle;

use super::{App, PendingImage, QueuedMessage, QueuedMode};

impl App {
    pub(crate) fn submit_text(&mut self, text: String) {
        self.submit_message(text, false);
    }

    /// 提交用户输入：本地命令即时生效；普通消息按空闲/生成态与 `queued_mode` 决定直发、排队或并发插话。
    ///
    /// 参数:
    /// - `text`: 输入框展开后的文本
    /// - `force_immediate`: 为 `true` 时无视 `Queue` 模式直接并发发送（如 `Ctrl+S`）
    pub(super) fn submit_message(&mut self, text: String, force_immediate: bool) {
        let trimmed = text.trim();
        let pending = std::mem::take(&mut self.pending_images);
        let attached: Vec<PendingImage> = pending
            .into_iter()
            .filter(|p| text.contains(&p.label) || trimmed.is_empty())
            .collect();

        if trimmed.is_empty() && attached.is_empty() {
            return;
        }
        if let Some(rest) = trimmed.strip_prefix('/') {
            let mut parts = rest.splitn(2, char::is_whitespace);
            let cmd = parts.next().unwrap_or("").to_ascii_lowercase();
            let arg = parts.next().unwrap_or("").trim();
            // `/goal` 允许随目标附带剪贴板截图/图片附件，自动物化落盘引用（对齐 Codex goal_files）
            if cmd == "goal" {
                if self.handle_goal_command(arg, attached.clone()) {
                    return;
                }
            } else if attached.is_empty() && self.try_local_command(&cmd, arg) {
                return;
            }
        }

        if self.connecting || self.transcript.session_id.is_none() {
            self.pending_images = attached;
            self.toast("ACP 会话尚未就绪，请稍候", true);
            return;
        }

        let msg = QueuedMessage {
            text,
            images: attached,
            already_displayed: false,
        };
        if self.is_generating() {
            if force_immediate || self.queued_mode == QueuedMode::SendImmediately {
                self.dispatch_prompt(msg);
            } else {
                self.enqueue_message(msg);
            }
            return;
        }
        self.dispatch_prompt(msg);
    }

    fn try_local_command(&mut self, cmd: &str, arg: &str) -> bool {
        match cmd {
            "quit" | "exit" | "q" => {
                self.should_quit = true;
                true
            }
            "connect" => {
                self.open_connect_modal(arg);
                true
            }
            "acp" => {
                if arg.trim().is_empty() {
                    self.open_acp_picker();
                } else {
                    let _ = self.switch_primary_backend(arg);
                }
                true
            }
            "worker" => {
                self.handle_worker_command(arg);
                true
            }
            "model" => {
                self.open_config_picker("model", "选择模型", PickerKind::Model);
                true
            }
            "effort" => {
                self.open_config_picker("thought_level", "选择思考等级", PickerKind::Effort);
                true
            }
            "context" | "ctx" => {
                self.handle_context_command(arg);
                true
            }
            "system-prompt" | "sysprompt" => {
                self.handle_system_prompt_command();
                true
            }
            "mode" => {
                self.handle_mode_command(arg);
                true
            }
            "yolo" => {
                self.handle_yolo_command(arg);
                true
            }
            "plan" => {
                self.handle_plan_command(arg);
                true
            }
            "queue" => {
                let sub = arg.trim();
                if sub.is_empty() {
                    self.open_queue_picker();
                } else if sub.eq_ignore_ascii_case("toggle") {
                    let next = match self.queued_mode {
                        QueuedMode::Queue => QueuedMode::SendImmediately,
                        QueuedMode::SendImmediately => QueuedMode::Queue,
                    };
                    self.set_queued_mode(next);
                } else if sub.eq_ignore_ascii_case("send") {
                    if !self.send_queued_head_immediately() {
                        self.toast("当前待发队列为空", false);
                    }
                } else if sub.eq_ignore_ascii_case("pop") {
                    if !self.recall_last_queued_to_editor() {
                        self.toast("当前待发队列为空", false);
                    }
                } else if sub.eq_ignore_ascii_case("clear") {
                    let cleared = self.clear_queued_messages();
                    self.toast(format!("已清空 {cleared} 条待发队列消息"), false);
                } else if let Some(mode) = QueuedMode::parse(sub) {
                    self.set_queued_mode(mode);
                } else {
                    self.toast(
                        "用法: /queue [queue|steer|toggle|send|pop|clear]",
                        true,
                    );
                }
                true
            }
            "resume" => {
                self.open_resume_picker();
                true
            }
            "new" | "clear" => {
                if arg.is_empty() {
                    self.start_new_session();
                } else {
                    let workspaces = self.collect_known_workspaces();
                    match crate::wechat::commands::resolve_workspace_input(arg, &self.cwd, &workspaces) {
                        crate::wechat::commands::WorkspaceResolution::Found(path) => {
                            self.start_new_session_in_cwd(path);
                        }
                        crate::wechat::commands::WorkspaceResolution::Ambiguous(_) => {
                            self.toast("匹配到多个工作区，请输入完整目录路径", true);
                        }
                        crate::wechat::commands::WorkspaceResolution::NotFound(p) => {
                            self.toast(format!("未找到工作区目录：{p}"), true);
                        }
                    }
                }
                true
            }
            "image" | "img" | "paste" => {
                if arg.is_empty() {
                    self.paste_from_clipboard(true);
                } else {
                    let cleaned = arg.trim_matches(|c| c == '"' || c == '\'');
                    match clipboard::load_image_file(std::path::Path::new(cleaned)) {
                        Ok(img) => self.attach_images(vec![img]),
                        Err(err) => self.toast(err, true),
                    }
                }
                true
            }
            "theme" => {
                self.handle_theme_command(arg);
                true
            }
            "tools" | "tool-labels" => {
                self.handle_tool_labels_command(arg);
                true
            }
            "thought" | "thinking" => {
                self.handle_thought_command(arg);
                true
            }
            "todos" | "tasks" => {
                self.handle_todos_command(arg);
                true
            }
            "wechat" | "wx" => {
                self.handle_wechat_command(arg);
                true
            }
            "bg" => {
                let on = theme::toggle_bg();
                self.save_prefs();
                self.toast(
                    if on {
                        "已开启主题铺底色"
                    } else {
                        "已切换为透明背景（继承终端）"
                    },
                    false,
                );
                true
            }
            "sidebar" => {
                self.toggle_sidebar();
                true
            }
            "todo" => {
                if arg.is_empty() {
                    self.toggle_todo_bar();
                } else {
                    self.handle_todos_command(arg);
                }
                true
            }
            "copy" => {
                if arg.eq_ignore_ascii_case("all") {
                    let md = self.transcript.full_conversation_markdown();
                    if md.is_empty() {
                        self.toast("当前会话暂无可复制内容", true);
                    } else {
                        let chars = md.chars().count();
                        clipboard::copy_text(&md);
                        self.toast(format!("已复制完整对话记录 ({chars} 字符)"), false);
                    }
                } else {
                    let n = arg.parse::<usize>().unwrap_or(1).max(1);
                    if let Some(text) = self.transcript.nth_assistant_text(n) {
                        let chars = text.chars().count();
                        clipboard::copy_text(text);
                        self.toast(format!("已复制第 {n} 条（倒数）Agent 回答 ({chars} 字符)"), false);
                    } else {
                        self.toast("暂无可复制的回答", true);
                    }
                }
                true
            }
            "mouse" => {
                self.mouse_capture = !self.mouse_capture;
                self.mouse_toggle_pending = Some(self.mouse_capture);
                self.toast(
                    if self.mouse_capture {
                        "已开启鼠标滚轮与点击交互（按住 Shift 可终端划词）"
                    } else {
                        "已关闭鼠标捕获（可直接终端划词，PgUp/PgDn 翻页）"
                    },
                    false,
                );
                true
            }
            "help" => {
                self.open_help_picker();
                true
            }
            _ => false,
        }
    }

    /// 处理 `/theme` 及其子命令（直接切换、热重载、导出自定义模板、查看配置目录或打开选择器）。
    ///
    /// 参数:
    /// - `arg`: `/theme` 后附带的参数字符串
    fn handle_theme_command(&mut self, arg: &str) {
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
            self.toast(format!("已重载自定义主题（共 {count} 套）"), false);
            return;
        }
        // 2. `/theme export [name]` 或 `/theme init [name]`：将当前主题导出为 JSON 模板
        if sub.eq_ignore_ascii_case("export") || sub.eq_ignore_ascii_case("init") {
            match theme::export_current_theme(rest) {
                Ok(path) => {
                    let display = path.display().to_string();
                    clipboard::copy_text(&display);
                    self.toast(format!("已导出主题模板（路径已复制）：{display}"), false);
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
                self.toast(format!("自定义主题目录（已复制）：{display}"), false);
            } else {
                self.toast("无法解析自定义主题目录", true);
            }
            return;
        }

        // 4. 按内置 ID/别名或自定义 ID 直接切换（先热重载一次以识别新放入的文件）
        let _ = theme::reload_custom_themes();
        if let Some(label) = theme::set_by_id(trimmed) {
            self.save_prefs();
            self.toast(format!("已切换主题：{label}"), false);
        } else {
            self.toast(
                format!("未找到主题「{trimmed}」，已打开选择器"),
                true,
            );
            self.open_theme_picker();
        }
    }


    /// 处理 `/tools` 及其子参数，在中英文工具动词描述风格之间切换并持久化。
    ///
    /// 参数:
    /// - `arg`: `/tools` 后的可选子参数（空参数打开选择器，支持 `zh` / `en` / `semantic` / `toggle`）
    fn handle_tool_labels_command(&mut self, arg: &str) {
        let trimmed = arg.trim();
        // 1. 无参数时打开交互式选择器
        if trimmed.is_empty() {
            self.open_tool_labels_picker();
            return;
        }
        // 2. 支持 toggle 快捷翻转或显式指定风格
        if trimmed.eq_ignore_ascii_case("toggle") {
            let next = self.tool_labels.toggled();
            self.set_tool_labels_style(next);
            return;
        }
        if let Some(style) = ToolLabelStyle::parse(trimmed) {
            self.set_tool_labels_style(style);
        } else {
            self.toast("用法: /tools [zh|en|semantic|toggle]", true);
        }
    }

    /// 切换右侧边栏显隐并持久化到用户偏好（供 `/sidebar`、顶部开关按钮与快捷键共用）。
    pub(super) fn toggle_sidebar(&mut self) {
        self.show_sidebar = !self.show_sidebar;
        self.save_prefs();
        self.toast(
            if self.show_sidebar {
                "已开启右侧边栏"
            } else {
                "已隐藏右侧边栏"
            },
            false,
        );
    }

    /// 切换工具描述风格、持久化用户偏好并提示生效。
    ///
    /// 参数:
    /// - `style`: 目标工具描述风格
    pub(super) fn set_tool_labels_style(&mut self, style: ToolLabelStyle) {
        self.tool_labels = style;
        self.save_prefs();
        self.toast(format!("工具描述风格已切换为：{}", style.label()), false);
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
    ///
    /// 参数:
    /// - `arg`: 可选子参数（空参数打开选择器，支持 `compact|on|single|1`、`preview|3|off`、`expanded|all`、`toggle`）
    fn handle_thought_command(&mut self, arg: &str) {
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
                self.toast("已将思考块切换为展开全部", false);
            }
            "toggle" => self.set_thought_compact(!self.thought_compact),
            _ => self.toast("用法: /thought [compact|preview|expanded|toggle]", true),
        }
    }

    /// 设置思考块是否默认收起为单行，并立即更新当前会话思考条目与持久化偏好。
    ///
    /// 参数:
    /// - `compact`: `true` 为单行收起，`false` 为末尾 3 行预览
    pub(super) fn set_thought_compact(&mut self, compact: bool) {
        self.thought_compact = compact;
        let mode = if compact {
            crate::transcript::ThoughtDisplay::Collapsed
        } else {
            crate::transcript::ThoughtDisplay::Preview
        };
        self.transcript.apply_thought_display_all(mode);
        self.save_prefs();
        self.toast(
            if compact {
                "思考展示已切换为单行收起"
            } else {
                "思考展示已切换为末尾 3 行预览"
            },
            false,
        );
    }

    /// 处理 `/todos`（含 `/tasks` 兼容别名）命令：配置待办清单默认单行收起或展开。
    ///
    /// 参数:
    /// - `arg`: 可选子参数（空参数打开选择器，支持 `compact|single|1|hide`、`expand|expanded|show`、`toggle`）
    fn handle_todos_command(&mut self, arg: &str) {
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
            _ => self.toast("用法: /todos [compact|expand|toggle]", true),
        }
    }

    /// 设置待办 Todos 默认单行收起或展开，同步更新底部停靠条、侧边栏与时间线待办卡片并持久化。
    ///
    /// 参数:
    /// - `compact`: `true` 为单行收起（默认），`false` 为展开清单
    pub(super) fn set_todos_compact(&mut self, compact: bool) {
        self.todos_compact = compact;
        self.todo_bar_expanded = !compact;
        self.transcript.apply_plan_expanded_all(!compact);
        self.save_prefs();
        self.toast(
            if compact {
                "待办 (Todos) 已切换为单行收起"
            } else {
                "待办 (Todos) 已切换为展开清单"
            },
            false,
        );
    }

    /// 【微信接入】【命令分发】处理 `/wechat [on|off|toggle|auto on|auto off|login|status|logout]` 命令。
    ///
    /// 参数:
    /// - `arg`: 命令参数字符串
    fn handle_wechat_command(&mut self, arg: &str) {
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
                _ => self.toast("用法: /wechat auto [on|off|toggle]", true),
            },
            "login" | "qr" | "qrcode" => self.open_wechat_login_overlay(),
            "logout" | "disconnect" => self.logout_wechat(),
            "status" => {
                let status = self.wechat.state.label();
                let auto_label = if self.wechat.persisted_enabled {
                    "开"
                } else {
                    "关"
                };
                self.toast(
                    format!("微信接入：{status} · 启动默认自动接入：{auto_label}"),
                    false,
                );
            }
            _ => {
                self.toast(
                    "用法: /wechat [on|off|toggle|auto on|auto off|login|status|logout]",
                    true,
                );
            }
        }
    }

    /// 下发 ACP 配置项变更；当在主后端修改思考等级（`thought_level` / `reasoning_effort`）时同步持久化到本地偏好。
    ///
    /// 参数:
    /// - `config_id`: 目标配置 ID 或类别（如 `"model"`、`"thought_level"`、`"mode"`）
    /// - `value`: 目标配置值
    pub(super) fn set_config_option(&mut self, config_id: &str, value: &str) {
        let is_thought = config_id == "thought_level"
            || config_id == "reasoning_effort"
            || self.config_options.iter().any(|c| {
                (c.id == config_id || c.category == config_id)
                    && (c.id == "thought_level"
                        || c.category == "thought_level"
                        || c.id == "reasoning_effort")
            });
        // 1. 解析后端实际配置 ID（兼容 `thought_level` 与 Codex 的 `reasoning_effort`）
        let resolved_id = self
            .config_options
            .iter()
            .find(|c| {
                c.id == config_id
                    || c.category == config_id
                    || (config_id == "thought_level" && c.id == "reasoning_effort")
            })
            .map(|c| c.id.clone())
            .unwrap_or_else(|| config_id.to_string());
        // 2. 主后端修改思考等级时写入本地持久化偏好，避免重启/新会话重复选择
        if is_thought && self.active_backend_id == 0 && !value.trim().is_empty() {
            self.preferred_thought_level = Some(value.to_string());
            self.last_auto_applied_thought = self.current_session_model_key();
            self.save_prefs();
        }
        let Some(sid) = self.transcript.session_id.clone() else {
            return;
        };
        if let Some(client) = self.active_client() {
            client.send(AcpCommand::SetConfigOption {
                session_id: sid,
                config_id: resolved_id,
                value: value.to_string(),
            });
        }
    }

    /// 返回当前主会话与当前模型的组合标识，用于去重自动恢复思考等级的请求。
    pub(super) fn current_session_model_key(&self) -> Option<(String, String)> {
        let sid = self.transcript.session_id.clone()?;
        let model = self
            .config_options
            .iter()
            .find(|c| c.id == "model" || c.category == "model")
            .map(|c| c.current_value.clone())
            .unwrap_or_else(|| self.fallback_model_name.clone());
        Some((sid, model))
    }

    /// 在主后端会话就绪或模型切换回推配置后，自动应用用户持久化的思考等级偏好（同一会话+模型仅尝试一次）。
    pub(super) fn apply_preferred_thought_level_if_needed(&mut self) {
        if self.active_backend_id != 0 {
            return;
        }
        let Some(pref) = self
            .preferred_thought_level
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return;
        };
        let Some(key) = self.current_session_model_key() else {
            return;
        };
        if self.last_auto_applied_thought.as_ref() == Some(&key) {
            return;
        }
        let Some(opt) = self.config_options.iter().find(|c| {
            c.id == "thought_level"
                || c.category == "thought_level"
                || c.id == "reasoning_effort"
        }) else {
            return;
        };
        // 1. 优先精确匹配 value / name，未命中时按思考强度就近收敛，避免跨模型档位差异导致回退为 Off
        let matched = opt
            .options
            .iter()
            .find(|o| o.value == pref)
            .or_else(|| {
                opt.options
                    .iter()
                    .find(|o| o.value.eq_ignore_ascii_case(pref) || o.name.eq_ignore_ascii_case(pref))
            })
            .or_else(|| match_nearest_thought_choice(pref, &opt.options))
            .map(|o| o.value.clone());
        let Some(target_value) = matched else {
            self.last_auto_applied_thought = Some(key);
            return;
        };
        let config_id = opt.id.clone();
        let already_set = opt.current_value == target_value;
        self.last_auto_applied_thought = Some(key.clone());
        if already_set {
            return;
        }
        if let Some(client) = &self.client {
            client.send(AcpCommand::SetConfigOption {
                session_id: key.0,
                config_id,
                value: target_value,
            });
        }
    }

    pub(super) fn set_mode(&mut self, mode_id: &str) {
        self.current_mode = mode_id.to_string();
        if self
            .config_options
            .iter()
            .any(|c| c.id == "mode" || c.category == "mode")
        {
            self.set_config_option("mode", mode_id);
        } else if let (Some(client), Some(sid)) = (self.active_client(), self.transcript.session_id.clone())
        {
            client.send(AcpCommand::SetMode {
                session_id: sid,
                mode_id: mode_id.to_string(),
            });
        }
    }

    pub(super) fn cycle_mode(&mut self) {
        let list: Vec<String> = self
            .config_options
            .iter()
            .find(|c| c.id == "mode" || c.category == "mode")
            .map(|c| c.options.iter().map(|o| o.value.clone()).collect())
            .filter(|v: &Vec<String>| !v.is_empty())
            .unwrap_or_else(|| self.modes.iter().map(|m| m.id.clone()).collect());
        if list.len() < 2 {
            return;
        }
        let pos = list
            .iter()
            .position(|m| m == &self.current_mode)
            .unwrap_or(0);
        let next = list[(pos + 1) % list.len()].clone();
        self.set_mode(&next);
        self.toast(format!("模式切换为：{next}"), false);
    }

    pub(super) fn start_new_session(&mut self) {
        let cwd = self.cwd.clone();
        self.start_new_session_in_cwd(cwd);
    }

    /// 在指定工作区目录创建全新并行 ACP 会话，当前活跃会话将保留在后台继续运行。
    ///
    /// 参数:
    /// - `target_cwd`: 目标工作区目录路径
    pub(super) fn start_new_session_in_cwd(&mut self, target_cwd: String) {
        self.open_new_parallel_session(target_cwd);
        self.sync_wechat_state();
    }

    /// 切换至目标会话（若已在并行池中则秒级热切换，否则从历史重新加载）。
    ///
    /// 参数:
    /// - `session_id`: 目标 ACP 会话 ID
    pub(super) fn load_session(&mut self, session_id: String) {
        self.switch_or_load_session(session_id);
        self.sync_wechat_state();
    }

    /// 切换底部待办停靠条的展开/收起状态（无待办时弹出轻量提示）。
    pub(super) fn toggle_todo_bar(&mut self) {
        if self.transcript.latest_plan.is_empty() {
            self.toast("当前会话暂无待办 (Todos)", false);
            return;
        }
        self.todo_bar_expanded = !self.todo_bar_expanded;
        let counts = crate::todo::count_items(&self.transcript.latest_plan);
        let msg = if self.todo_bar_expanded {
            format!("已展开待办 ({}/{})", counts.finished(), counts.total)
        } else {
            "已收起待办为单行".to_string()
        };
        self.toast(msg, false);
    }

    pub(super) fn cancel_turn(&mut self) {
        if let Some(state) = self.elicitation.take()
            && let Some(client) = self.active_client()
        {
            client.send(AcpCommand::AnswerElicitation {
                rpc_id: state.req.rpc_id,
                action: "cancel".to_string(),
                content: None,
            });
        }
        if let (Some(client), Some(sid)) = (self.active_client(), self.transcript.session_id.clone()) {
            client.send(AcpCommand::Cancel { session_id: sid });
            self.toast("已发送中断请求…", false);
        }
        // 若处于无 PromptFinished 响应的异步续答期，中断后立即收尾写入已中断标记
        if !self.busy && self.async_turn_last_event.take().is_some() {
            self.async_turn_saw_usage = false;
            let label = self.turn_done_model_label();
            self.transcript.finish_turn(&label, "cancelled", None);
        }
        self.sync_wechat_state();
    }

}

/// 当持久化思考偏好在当前模型选项中无精确匹配时，按思考强度序号选取距离最近的可用项。
pub(super) fn match_nearest_thought_choice<'a>(
    pref: &str,
    choices: &'a [crate::acp::ConfigChoice],
) -> Option<&'a crate::acp::ConfigChoice> {
    use crate::kernel::ai::ThinkingLevel;

    let requested = ThinkingLevel::parse(pref)?;
    let req_rank = requested.rank();
    choices
        .iter()
        .filter_map(|choice| {
            let level = ThinkingLevel::parse(&choice.value)
                .or_else(|| ThinkingLevel::parse(&choice.name))?;
            // 非 Off 偏好优先收敛至最近的非 Off 档位，避免切换模型时静默关闭思考
            let penalize_off = requested != ThinkingLevel::Off && level == ThinkingLevel::Off;
            Some((penalize_off, level.rank().abs_diff(req_rank), choice))
        })
        .min_by_key(|(penalize_off, dist, _)| (*penalize_off, *dist))
        .map(|(_, _, choice)| choice)
}
