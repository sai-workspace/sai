//! 用户消息提交、本地斜杠命令、会话新建/恢复与模型模式配置指令。

use crate::acp::AcpCommand;
use crate::clipboard;
use crate::theme;

use crate::ui::overlay::PickerKind;

use super::{App, PendingImage, QueuedMessage, QueuedMode};

impl App {
    /// 【终端】【记录输入】取出主输入框正文并同步保存输入历史，返回原始正文与展开后的正文。
    pub(super) fn take_and_record_input(&mut self) -> (String, String) {
        let result = self.editor.take_and_record();
        self.save_input_history();
        result
    }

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
        if trimmed.starts_with('/') && self.handle_background_command(trimmed) {
            return;
        }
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
            // 【终端】【请求导出】禁止把带附件的导出指令当成模型提示词发送
            if cmd == "export-request" && !attached.is_empty() {
                self.pending_images = attached;
                self.editor.set_text(text);
                self.toast(
                    crate::i18n::t(
                        self.tool_labels,
                        "导出命令不接受图片，请只填写文件路径",
                        "Export only accepts a file path, not images",
                    ),
                    true,
                );
                return;
            }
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
            if self.using_shared_worker_service() && self.editor.text().is_empty() {
                let labels = attached
                    .iter()
                    .map(|img| img.label.clone())
                    .collect::<Vec<_>>();
                self.editor.replace_from_external(text, &labels);
            }
            self.pending_images = attached;
            self.toast(
                crate::i18n::t(
                    self.tool_labels,
                    "会话尚未就绪，请稍候",
                    "Session not ready yet. Please wait.",
                ),
                true,
            );
            return;
        }

        let msg = QueuedMessage {
            text,
            images: attached,
            already_displayed: false,
            from_user: true,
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
            "persistent" => self.handle_persistent(arg),
            "quit" | "exit" | "q" => {
                self.request_quit();
                true
            }
            "connect" => {
                self.open_connect_modal(arg);
                true
            }
            "acp" => {
                let trimmed_arg = arg.trim();
                if trimmed_arg.is_empty() {
                    self.open_acp_picker();
                } else {
                    let mut sub_parts = trimmed_arg.splitn(2, char::is_whitespace);
                    let first = sub_parts.next().unwrap_or("").to_ascii_lowercase();
                    let tail = sub_parts.next().unwrap_or("").trim();
                    if matches!(first.as_str(), "config" | "cfg" | "setup") {
                        self.handle_acp_config_subcommand(tail);
                    } else {
                        let _ = self.switch_primary_backend(trimmed_arg);
                    }
                }
                true
            }
            "acp-config" => {
                self.handle_acp_config_subcommand(arg);
                true
            }
            "worker" => {
                self.handle_worker_command(arg);
                true
            }
            "bots" | "bot" => {
                self.handle_bot_slash_command(arg);
                true
            }
            "inbox" | "needs" | "needs-you" => {
                self.show_personal_tab(crate::personal::PersonalTab::Inbox);
                true
            }
            "schedule" | "up-next" => {
                self.show_personal_tab(crate::personal::PersonalTab::Schedule);
                true
            }
            "btw" => self.handle_btw_command(arg),
            "model" => {
                let title = crate::i18n::t(self.tool_labels, "选择模型", "Select Model");
                self.open_config_picker("model", title, PickerKind::Model);
                true
            }
            "effort" => {
                let title = crate::i18n::t(self.tool_labels, "选择思考等级", "Reasoning Effort");
                self.open_config_picker("thought_level", title, PickerKind::Effort);
                true
            }
            "context" | "ctx" => {
                if arg.trim().eq_ignore_ascii_case("info") {
                    self.open_context_inspector();
                } else {
                    self.handle_context_command(arg);
                }
                true
            }
            "predict" => {
                self.handle_prediction_command(arg);
                true
            }
            "title" | "title-config" | "auto-title" => {
                self.handle_title_command(arg);
                true
            }
            "rename" => self.handle_rename_command(arg),
            "export-request" => {
                self.export_request(arg);
                true
            }
            "system-prompt" | "sysprompt" => {
                self.handle_system_prompt_command();
                true
            }
            "prompt-config" | "prompt" => {
                self.handle_prompt_config_command(arg);
                true
            }
            "tree" => self.handle_tree_command(arg),
            "skills" => self.handle_skills_command(arg),
            "memory" | "memories" => self.handle_memory_command(arg),
            "jev" => self.handle_jev_command(arg),
            "codemode" | "code-mode" => self.handle_codemode_command(arg),
            "shell" => {
                self.handle_shell_command(arg);
                true
            }
            "web" | "websearch" | "web-search" => self.handle_web_command(arg),
            "perm" | "mode" => {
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
                        self.toast(
                            crate::i18n::t(self.tool_labels, "当前待发队列为空", "Queue is empty"),
                            false,
                        );
                    }
                } else if sub.eq_ignore_ascii_case("pop") {
                    if !self.recall_last_queued_to_editor() {
                        self.toast(
                            crate::i18n::t(self.tool_labels, "当前待发队列为空", "Queue is empty"),
                            false,
                        );
                    }
                } else if sub.eq_ignore_ascii_case("clear") {
                    let cleared = self.clear_queued_messages();
                    let msg = if crate::i18n::is_en(self.tool_labels) {
                        format!("Cleared {cleared} queued message(s)")
                    } else {
                        format!("已清空 {cleared} 条待发队列消息")
                    };
                    self.toast(msg, false);
                } else if let Some(mode) = QueuedMode::parse(sub) {
                    self.set_queued_mode(mode);
                } else {
                    self.toast(
                        crate::i18n::t(
                            self.tool_labels,
                            "用法: /queue [queue|steer|toggle|send|pop|clear]",
                            "Usage: /queue [queue|steer|toggle|send|pop|clear]",
                        ),
                        true,
                    );
                }
                true
            }
            "resume" => {
                self.open_resume_picker();
                true
            }
            "sessions" => {
                self.open_sessions_picker();
                true
            }
            "new" | "clear" => {
                if arg.is_empty() {
                    self.start_new_session();
                } else {
                    let workspaces = self.collect_known_workspaces();
                    match crate::wechat::commands::resolve_workspace_input(
                        arg,
                        &self.cwd,
                        &workspaces,
                    ) {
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
            "lang" | "language" => {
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
                self.bg_override = false;
                self.save_display_pref(|prefs| prefs.paint_bg = on);
                let lang = self.tool_labels;
                self.toast(
                    if on {
                        crate::i18n::t(lang, "已开启主题铺底色", "Opaque theme background enabled")
                    } else {
                        crate::i18n::t(
                            lang,
                            "已切换为透明背景（继承终端）",
                            "Transparent terminal background enabled",
                        )
                    },
                    false,
                );
                true
            }
            "width" => {
                self.set_display_width(arg);
                true
            }
            "overview" => {
                self.set_message_overview(arg);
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
                let en = crate::i18n::is_en(self.tool_labels);
                if arg.eq_ignore_ascii_case("all") {
                    let md = self.transcript.full_conversation_markdown();
                    if md.is_empty() {
                        self.toast(
                            if en {
                                "Nothing to copy yet"
                            } else {
                                "当前会话暂无可复制内容"
                            },
                            true,
                        );
                    } else {
                        let chars = md.chars().count();
                        clipboard::copy_text(&md);
                        self.toast(
                            if en {
                                format!("Copied full conversation ({chars} chars)")
                            } else {
                                format!("已复制完整对话记录 ({chars} 字符)")
                            },
                            false,
                        );
                    }
                } else {
                    let n = arg.parse::<usize>().unwrap_or(1).max(1);
                    if let Some(text) = self.transcript.nth_assistant_text(n) {
                        let chars = text.chars().count();
                        clipboard::copy_text(text);
                        self.toast(
                            if en {
                                format!("Copied assistant reply #{n} ({chars} chars)")
                            } else {
                                format!("已复制第 {n} 条（倒数）Agent 回答 ({chars} 字符)")
                            },
                            false,
                        );
                    } else {
                        self.toast(
                            if en {
                                "No assistant reply to copy"
                            } else {
                                "暂无可复制的回答"
                            },
                            true,
                        );
                    }
                }
                true
            }
            "mouse" => {
                self.mouse_capture = !self.mouse_capture;
                self.mouse_toggle_pending = Some(self.mouse_capture);
                let lang = self.tool_labels;
                self.toast(
                    if self.mouse_capture {
                        crate::i18n::t(
                            lang,
                            "已开启鼠标滚轮与点击交互（按住 Shift 可终端划词）",
                            "Mouse capture enabled (hold Shift for native selection)",
                        )
                    } else {
                        crate::i18n::t(
                            lang,
                            "已关闭鼠标捕获（可直接终端划词，PgUp/PgDn 翻页）",
                            "Mouse capture disabled (native terminal select; PgUp/PgDn to scroll)",
                        )
                    },
                    false,
                );
                true
            }
            "stats" => {
                self.open_usage_stats();
                true
            }
            "usage" | "quota" => {
                self.handle_usage_command(arg);
                true
            }
            "status" => {
                self.open_status_picker();
                true
            }
            "help" => {
                self.open_help_picker();
                true
            }
            _ => false,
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
            self.remember_backend_choice(|prefs| prefs.thought_level = Some(value.into()));
        }
        // 3. 主后端为内置内核且显式切换模型时，清空旧的启动覆盖项，避免重新切回内置内核时覆盖持久化模型
        let is_model = config_id == "model"
            || self.config_options.iter().any(|c| {
                (c.id == config_id || c.category == config_id)
                    && (c.id == "model" || c.category == "model")
            });
        if is_model
            && self.active_backend_id == 0
            && !self.primary_host.is_builtin
            && !value.trim().is_empty()
        {
            self.restore_model = false;
            self.preferred_model = Some(value.to_owned());
            self.remember_backend_choice(|prefs| prefs.model = Some(value.into()));
        }
        if is_model && self.active_backend_id == 0 && self.primary_host.is_builtin {
            self.primary_host.builtin_launch.provider = None;
            self.primary_host.builtin_launch.model = None;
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
            c.id == "thought_level" || c.category == "thought_level" || c.id == "reasoning_effort"
        }) else {
            return;
        };
        // 1. 优先精确匹配 value / name，未命中时按思考强度就近收敛，避免跨模型档位差异导致回退为 Off
        let matched = opt
            .options
            .iter()
            .find(|o| o.value == pref)
            .or_else(|| {
                opt.options.iter().find(|o| {
                    o.value.eq_ignore_ascii_case(pref) || o.name.eq_ignore_ascii_case(pref)
                })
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
        let lang = self.tool_labels;
        if self.transcript.latest_plan.is_empty() {
            self.toast(
                crate::i18n::t(
                    lang,
                    "当前会话暂无待办 (Todos)",
                    "No Todos in current session",
                ),
                false,
            );
            return;
        }
        self.todo_bar_expanded = !self.todo_bar_expanded;
        let counts = crate::todo::count_items(&self.transcript.latest_plan);
        let msg = if self.todo_bar_expanded {
            if crate::i18n::is_en(lang) {
                format!("Expanded Todos ({}/{})", counts.finished(), counts.total)
            } else {
                format!("已展开待办 ({}/{})", counts.finished(), counts.total)
            }
        } else {
            crate::i18n::t(lang, "已收起待办为单行", "Collapsed Todos bar").to_string()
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
        if let (Some(client), Some(sid)) =
            (self.active_client(), self.transcript.session_id.clone())
        {
            client.send(AcpCommand::Cancel { session_id: sid });
            self.toast(
                crate::i18n::t(
                    self.tool_labels,
                    "已发送中断请求…",
                    "Cancellation requested…",
                ),
                false,
            );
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
