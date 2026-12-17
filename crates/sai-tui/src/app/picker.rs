//! 权限审批抽屉与模态选择器（模型/思考等级/模式/历史会话/主题/状态/帮助）交互。

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::acp::{AcpCommand, SessionSummary};
use crate::clipboard;
use crate::i18n::{is_en, localize_builtin_choice_desc, t};
use crate::theme;
use crate::transcript::short_id;
use crate::ui::overlay::{
    PickerItem, PickerKind, PickerState, ResumeScope, format_relative_time_styled,
    parse_timestamp_secs, same_directory,
};
use crate::ui::rows::ToolLabelStyle;

use super::{App, QueuedMode};

impl App {
    pub(super) fn handle_permission_key(&mut self, key: KeyEvent) {
        let Some((req, sel)) = &mut self.permission else {
            return;
        };
        let len = req.options.len();
        match key.code {
            KeyCode::Up => {
                if len > 0 {
                    *sel = if *sel == 0 { len - 1 } else { *sel - 1 };
                }
            }
            KeyCode::Down => {
                if len > 0 {
                    *sel = (*sel + 1) % len;
                }
            }
            KeyCode::Enter => {
                let opt_id = req.options.get(*sel).map(|o| o.option_id.clone());
                self.answer_permission(opt_id);
            }
            KeyCode::Char('y') | KeyCode::Char('Y') => {
                let opt_id = req
                    .options
                    .iter()
                    .find(|o| o.kind.contains("allow"))
                    .or_else(|| req.options.first())
                    .map(|o| o.option_id.clone());
                self.answer_permission(opt_id);
            }
            KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                let opt_id = req
                    .options
                    .iter()
                    .find(|o| o.kind.contains("reject"))
                    .map(|o| o.option_id.clone());
                self.answer_permission(opt_id);
            }
            KeyCode::PageUp => {
                let step = usize::from(self.last_hits.overlay.permission.detail_area.height)
                    .saturating_sub(1)
                    .max(3);
                self.permission_detail_scroll = self.permission_detail_scroll.saturating_sub(step);
            }
            KeyCode::PageDown => {
                let max_s = self.last_hits.overlay.permission.detail_max_scroll;
                if max_s > 0 {
                    let step = usize::from(self.last_hits.overlay.permission.detail_area.height)
                        .saturating_sub(1)
                        .max(3);
                    self.permission_detail_scroll = self
                        .permission_detail_scroll
                        .saturating_add(step)
                        .min(max_s);
                }
            }
            KeyCode::Char(c) if ('1'..='9').contains(&c) => {
                let idx = (c as usize) - ('1' as usize);
                if let Some(opt) = req.options.get(idx) {
                    let id = opt.option_id.clone();
                    self.answer_permission(Some(id));
                }
            }
            _ => {}
        }
    }

    pub(super) fn answer_permission(&mut self, option_id: Option<String>) {
        if self.child_tabs.active.is_some() {
            self.submit_child_permission(option_id);
            return;
        }
        self.permission_detail_scroll = 0;
        if let Some((req, _)) = self.permission.take()
            && let Some(client) = self.active_client()
        {
            client.send(AcpCommand::AnswerPermission {
                rpc_id: req.rpc_id,
                option_id,
            });
        }
        self.sync_wechat_state();
    }

    pub(super) fn handle_picker_key(&mut self, key: KeyEvent) {
        let Some(picker) = &mut self.picker else {
            return;
        };
        let mut selection_moved = false;
        match key.code {
            KeyCode::Esc => {
                self.dismiss_picker();
                return;
            }
            KeyCode::Tab | KeyCode::Right if picker.kind == PickerKind::AcpBackend => {
                if let Some(id) = picker.selected_item().map(|item| item.id.clone()) {
                    self.open_acp_config_modal_for_backend(&id);
                }
                return;
            }
            KeyCode::Tab | KeyCode::BackTab if picker.kind == PickerKind::Resume => {
                picker.toggle_scope();
            }
            KeyCode::Tab | KeyCode::BackTab if picker.kind == PickerKind::Model => {
                let forward =
                    key.code == KeyCode::Tab && !key.modifiers.contains(KeyModifiers::SHIFT);
                picker.jump_model_group(false, forward);
            }
            KeyCode::Up | KeyCode::Down
                if picker.kind == PickerKind::Model
                    && key.modifiers.contains(KeyModifiers::SHIFT) =>
            {
                picker.jump_model_group(true, key.code == KeyCode::Down);
            }
            KeyCode::Up => {
                picker.move_up();
                selection_moved = true;
            }
            KeyCode::Down => {
                picker.move_down();
                selection_moved = true;
            }
            KeyCode::PageUp => {
                picker.page_up(5);
                selection_moved = true;
            }
            KeyCode::PageDown => {
                picker.page_down(5);
                selection_moved = true;
            }
            KeyCode::Char('y' | 'Y') if picker.kind == PickerKind::YoloConfirm => {
                let confirm = picker
                    .items
                    .iter()
                    .find(|item| item.id != "cancel")
                    .cloned();
                self.picker = None;
                if let Some(item) = confirm {
                    self.apply_picker_choice(PickerKind::YoloConfirm, item);
                }
                return;
            }
            KeyCode::Char('n' | 'N') if picker.kind == PickerKind::YoloConfirm => {
                self.dismiss_picker();
                self.toast(
                    t(
                        self.tool_labels,
                        "已取消切换 YOLO 模式",
                        "Cancelled YOLO mode switch",
                    ),
                    false,
                );
                return;
            }
            KeyCode::Backspace if picker.kind.searchable() => {
                picker.query.pop();
                picker.selected = 0;
                selection_moved = true;
            }
            KeyCode::Char(c)
                if picker.kind.searchable()
                    && !key.modifiers.contains(KeyModifiers::CONTROL)
                    && !key.modifiers.contains(KeyModifiers::ALT) =>
            {
                picker.query.push(c);
                picker.selected = 0;
                selection_moved = true;
            }
            KeyCode::Enter => {
                self.confirm_picker_selection();
                return;
            }
            _ => {}
        }
        if selection_moved {
            self.preview_selected_theme();
        }
    }

    /// 取消并关闭当前模态选择器；若处于主题实时预览状态则还原原主题与背景设置。
    pub(super) fn dismiss_picker(&mut self) {
        self.picker = None;
        if let Some((orig_id, orig_paint_bg)) = self.theme_preview_origin.take() {
            theme::restore_state(&orig_id, orig_paint_bg);
        }
    }

    /// 在主题选择器中实时预览当前高亮条目，不写入用户偏好文件。
    pub(super) fn preview_selected_theme(&mut self) {
        let Some(picker) = &self.picker else {
            return;
        };
        if picker.kind != PickerKind::Theme {
            return;
        }
        let Some((_, orig_paint_bg)) = &self.theme_preview_origin else {
            return;
        };
        if let Some(item) = picker.selected_item() {
            let _ = theme::preview_by_id(&item.id, *orig_paint_bg);
        }
    }

    /// 确认并执行当前模态选择器中的高亮条目，随后关闭弹窗。
    pub(super) fn confirm_picker_selection(&mut self) {
        let Some(picker) = self.picker.take() else {
            return;
        };
        let kind = picker.kind;
        if let Some(item) = picker.selected_item().cloned() {
            self.theme_preview_origin = None;
            self.apply_picker_choice(kind, item);
        } else if matches!(kind, PickerKind::InputHistory | PickerKind::Model) {
            self.picker = Some(picker);
        } else if let Some((orig_id, orig_paint_bg)) = self.theme_preview_origin.take() {
            theme::restore_state(&orig_id, orig_paint_bg);
        }
    }

    pub(super) fn apply_picker_choice(&mut self, kind: PickerKind, item: PickerItem) {
        if self.child_tabs.active.is_some()
            && matches!(kind, PickerKind::Model | PickerKind::Effort)
        {
            self.submit_child_option(
                if kind == PickerKind::Model {
                    "model"
                } else {
                    "thought_level"
                },
                item.id,
            );
            return;
        }
        match kind {
            PickerKind::Quit => self.confirm_quit(&item.id),
            PickerKind::Model => {
                if !self.choose_model(&item.id) {
                    return;
                }
                let has_local_followup_opts = self.config_options.iter().any(|c| {
                    c.id == "thought_level"
                        || c.category == "thought_level"
                        || c.id == "reasoning_effort"
                        || c.id == "context_limit"
                        || c.category == "context_limit"
                });
                if item.active && has_local_followup_opts {
                    // 重新选中当前激活模型时直接弹出后续配置（避免部分外部后端对同模型跳过 ConfigUpdated）
                    self.pending_model_config_followup = None;
                    let msg = if is_en(self.tool_labels) {
                        format!("Current model: {}", item.label)
                    } else {
                        format!("当前模型：{}", item.label)
                    };
                    self.toast(msg, false);
                    self.open_post_model_config(&item.label);
                } else {
                    self.pending_model_config_followup = Some(super::PendingModelFollowup {
                        target_model: item.id.clone(),
                        model_label: item.label.clone(),
                    });
                    let msg = if is_en(self.tool_labels) {
                        format!("Model switched to: {}", item.label)
                    } else {
                        format!("已切换模型：{}", item.label)
                    };
                    self.toast(msg, false);
                }
            }
            PickerKind::Effort => {
                self.set_config_option("thought_level", &item.id);
                let msg = if is_en(self.tool_labels) {
                    format!("Reasoning effort set to: {}", item.label)
                } else {
                    format!("已切换思考等级：{}", item.label)
                };
                self.toast(msg, false);
            }
            PickerKind::Mode => {
                self.request_mode_switch(&item.id);
            }
            PickerKind::YoloConfirm => {
                if item.id != "cancel" {
                    self.commit_mode_switch(&item.id);
                } else {
                    self.toast(
                        t(
                            self.tool_labels,
                            "已取消切换 YOLO 模式",
                            "Cancelled YOLO mode switch",
                        ),
                        false,
                    );
                }
            }
            PickerKind::Resume => {
                self.load_session(item.id);
            }
            PickerKind::InputHistory => self.apply_input_history(item),
            PickerKind::UserMessages => {
                if let Ok(eid) = item.id.parse::<u64>() {
                    self.jump_to_message(eid);
                }
            }
            PickerKind::Theme => {
                if let Some(label) = theme::set_by_id(&item.id) {
                    self.save_prefs();
                    let lang = self.tool_labels;
                    let shown = theme::ThemePreset::parse(&item.id)
                        .map(|p| p.label_styled(lang).to_string())
                        .unwrap_or(label);
                    let msg = if is_en(lang) {
                        format!("Theme switched to: {shown}")
                    } else {
                        format!("已切换主题：{shown}")
                    };
                    self.toast(msg, false);
                }
            }
            PickerKind::Status => match item.id.as_str() {
                "compact" => self.submit_text("/compact".into()),
                "copy_id" => {
                    if let Some(sid) = self.transcript.session_id.clone() {
                        clipboard::copy_text(&sid);
                        let msg = if is_en(self.tool_labels) {
                            format!("Copied session ID: {sid}")
                        } else {
                            format!("已复制会话 ID：{sid}")
                        };
                        self.toast(msg, false);
                    }
                }
                "model" => {
                    let title = t(self.tool_labels, "选择模型", "Select Model");
                    self.open_config_picker("model", title, PickerKind::Model);
                }
                "context_info" => self.open_context_inspector(),
                "context" => self.open_context_modal(),
                "title" => self.open_title_config_picker(),
                "usage" => self.open_usage_modal(false),
                _ => {}
            },
            PickerKind::Queue => match item.id.as_str() {
                "mode:queue" => self.set_queued_mode(QueuedMode::Queue),
                "mode:steer" => self.set_queued_mode(QueuedMode::SendImmediately),
                "send_next" => {
                    if !self.send_queued_head_immediately() {
                        self.toast(
                            t(self.tool_labels, "当前待发队列为空", "Queue is empty"),
                            false,
                        );
                    }
                }
                "recall_last" => {
                    if !self.recall_last_queued_to_editor() {
                        self.toast(
                            t(self.tool_labels, "当前待发队列为空", "Queue is empty"),
                            false,
                        );
                    }
                }
                "clear" => {
                    let cleared = self.clear_queued_messages();
                    let msg = if is_en(self.tool_labels) {
                        format!("Cleared {cleared} queued message(s)")
                    } else {
                        format!("已清空 {cleared} 条待发队列消息")
                    };
                    self.toast(msg, false);
                }
                _ => {}
            },
            PickerKind::ToolLabels => {
                if let Some(style) = ToolLabelStyle::parse(&item.id) {
                    self.set_tool_labels_style(style);
                }
            }
            PickerKind::ThoughtDisplay => match item.id.as_str() {
                "compact" => self.set_thought_compact(true),
                "preview" => self.set_thought_compact(false),
                "expanded" => {
                    self.thought_compact = false;
                    self.transcript
                        .apply_thought_display_all(crate::transcript::ThoughtDisplay::Expanded);
                    self.save_prefs();
                    self.toast(
                        t(
                            self.tool_labels,
                            "思考展示已切换为展开全部",
                            "Thinking set to expanded",
                        ),
                        false,
                    );
                }
                _ => {}
            },
            PickerKind::TodosDisplay => match item.id.as_str() {
                "compact" => self.set_todos_compact(true),
                "expand" => self.set_todos_compact(false),
                _ => {}
            },
            PickerKind::TitleConfig => self.apply_title_config_choice(&item.id),
            PickerKind::TitleModel => self.apply_title_model_choice(item),
            PickerKind::Wechat => match item.id.as_str() {
                "session_toggle" => self.set_wechat_session_enabled(!self.wechat.enabled),
                "default_toggle" => self.set_wechat_default_enabled(!self.wechat.persisted_enabled),
                "login" => self.open_wechat_login_overlay(),
                "logout" => self.logout_wechat(),
                _ => {}
            },
            PickerKind::AcpBackend => {
                if item.id == super::acp_config_modal::ACP_PICKER_OPEN_CONFIG_ID {
                    self.open_acp_config_modal();
                } else {
                    let _ = self.switch_primary_backend(&item.id);
                }
            }
            PickerKind::Help => {}
        }
    }

    pub(super) fn open_config_picker(&mut self, config_id: &str, title: &str, kind: PickerKind) {
        let lang = self.tool_labels;
        let options = self
            .child_tabs
            .current()
            .map_or(&self.config_options, |tab| &tab.controls.options);
        let Some(opt) = options.iter().find(|c| {
            c.id == config_id
                || c.category == config_id
                || (config_id == "thought_level" && c.id == "reasoning_effort")
        }) else {
            let msg = if is_en(lang) {
                format!("Current backend does not provide {title} options")
            } else {
                format!("当前后端未提供 {title} 选项")
            };
            self.toast(msg, true);
            return;
        };
        if kind == PickerKind::Model {
            return self.open_model_picker(title, opt.clone());
        }
        let items: Vec<PickerItem> = opt
            .options
            .iter()
            .map(|o| {
                let desc = if o.description.is_empty() {
                    o.value.clone()
                } else {
                    localize_builtin_choice_desc(&o.description, lang)
                };
                PickerItem::simple(
                    o.value.clone(),
                    o.name.clone(),
                    desc,
                    o.value == opt.current_value,
                )
            })
            .collect();
        let selected = items.iter().position(|i| i.active).unwrap_or(0);
        self.picker = Some(PickerState::new(kind, title, items, selected));
    }

    pub(super) fn open_mode_picker(&mut self) {
        let lang = self.tool_labels;
        let title = t(lang, "切换执行模式", "Switch Execution Mode");
        if self
            .config_options
            .iter()
            .any(|c| c.id == "mode" || c.category == "mode")
        {
            self.open_config_picker("mode", title, PickerKind::Mode);
            return;
        }
        let items: Vec<PickerItem> = self
            .modes
            .iter()
            .map(|m| {
                PickerItem::simple(
                    m.id.clone(),
                    m.name.clone(),
                    localize_builtin_choice_desc(&m.description, lang),
                    m.id == self.current_mode,
                )
            })
            .collect();
        if items.is_empty() {
            self.toast(
                t(
                    lang,
                    "当前后端未提供模式列表",
                    "Current backend provides no modes",
                ),
                true,
            );
            return;
        }
        let selected = items.iter().position(|i| i.active).unwrap_or(0);
        self.picker = Some(PickerState::new(PickerKind::Mode, title, items, selected));
    }

    /// 打开切入 YOLO 全自动模式的二次确认弹窗（默认光标落于取消项，防止连按回车误触）。
    /// 参数 mode_id 为确认后下发的后端原始标识，结果展示在当前选择器中。
    pub(super) fn open_yolo_confirm_picker(&mut self, mode_id: &str) {
        let lang = self.tool_labels;
        let items = vec![
            PickerItem::simple(
                "cancel",
                t(lang, "取消，保持当前模式", "Cancel, keep current mode"),
                t(
                    lang,
                    "继续在修改文件与执行命令前进行安全审批 (Esc / N)",
                    "Continue asking approval before edits and commands (Esc / N)",
                ),
                false,
            ),
            PickerItem::simple(
                mode_id,
                t(
                    lang,
                    "确认进入 YOLO 全自动模式",
                    "Confirm YOLO auto-approve mode",
                ),
                t(
                    lang,
                    "免审批自动执行全部文件修改与 Shell 命令，并持久化该模式 (Y)",
                    "Auto-approve all file edits and shell commands; persisted (Y)",
                ),
                false,
            ),
        ];
        self.picker = Some(PickerState::new(
            PickerKind::YoloConfirm,
            t(
                lang,
                "二次确认 · 切换为 YOLO 模式",
                "Confirm · Switch to YOLO Mode",
            ),
            items,
            0,
        ));
    }

    fn build_resume_items(&self) -> Vec<PickerItem> {
        let lang = self.tool_labels;
        let cur = self.transcript.session_id.as_deref();
        let mut seen = std::collections::HashSet::new();
        let mut out = Vec::new();

        // 1. 优先置顶展示并行池中活跃的会话（含新建后尚未被 ListSessions 返回的会话）
        for slot in self.parallel_sessions.values() {
            seen.insert(slot.session_id.clone());
            let st = slot.live_status();
            let rel = format_relative_time_styled(&slot.updated_at, lang);
            let badge = st.badge_label_styled(lang);
            let meta = if rel.is_empty() {
                format!("[{badge}]")
            } else {
                format!("[{badge}] {rel}")
            };
            out.push(PickerItem {
                id: slot.session_id.clone(),
                label: slot.display_title(),
                detail: slot.cwd.clone(),
                meta,
                same_cwd: same_directory(&slot.cwd, &self.cwd),
                active: false,
            });
        }

        // 2. 合入历史会话列表，并为每条标注实时状态
        let mut sessions: Vec<&SessionSummary> = self.recent_sessions.iter().collect();
        sessions.sort_by(|a, b| {
            let ta = parse_timestamp_secs(&a.updated_at).unwrap_or(0);
            let tb = parse_timestamp_secs(&b.updated_at).unwrap_or(0);
            tb.cmp(&ta)
        });
        for s in sessions {
            if !seen.insert(s.session_id.clone()) {
                continue;
            }
            let title = if s.title.trim().is_empty() {
                crate::i18n::ui_copy::untitled_session_with_id(lang, &short_id(&s.session_id))
            } else {
                s.title.clone()
            };
            let st = self.session_live_status_for(&s.session_id);
            let rel = format_relative_time_styled(&s.updated_at, lang);
            let badge = st.badge_label_styled(lang);
            let meta = if rel.is_empty() {
                format!("[{badge}]")
            } else {
                format!("[{badge}] {rel}")
            };
            out.push(PickerItem {
                id: s.session_id.clone(),
                label: title,
                detail: s.cwd.clone(),
                meta,
                same_cwd: same_directory(&s.cwd, &self.cwd),
                active: cur == Some(s.session_id.as_str()),
            });
        }
        out
    }

    pub(super) fn refresh_resume_picker_items(&mut self) {
        let is_resume_open = self
            .picker
            .as_ref()
            .is_some_and(|p| p.kind == PickerKind::Resume);
        if !is_resume_open {
            return;
        }
        let items = self.build_resume_items();
        if let Some(picker) = &mut self.picker {
            let prev_empty_cur = picker.current_dir_count() == 0;
            picker.items = items;
            if prev_empty_cur && picker.current_dir_count() > 0 && picker.query.is_empty() {
                picker.scope = ResumeScope::CurrentDir;
            }
            let len = picker.filtered().len();
            if len == 0 {
                picker.selected = 0;
            } else {
                picker.selected = picker.selected.min(len - 1);
            }
        }
    }

    pub(super) fn open_resume_picker(&mut self) {
        if let Some(client) = &self.client {
            client.send(AcpCommand::ListSessions { cwd: None });
        }
        let items = self.build_resume_items();
        let has_current_dir = items.iter().any(|i| i.same_cwd);
        let scope = if has_current_dir {
            ResumeScope::CurrentDir
        } else {
            ResumeScope::All
        };
        let mut picker = PickerState::new(
            PickerKind::Resume,
            t(self.tool_labels, "恢复历史会话", "Resume Session"),
            items,
            0,
        );
        picker.scope = scope;
        picker.current_cwd = self.cwd.clone();
        if let Some(pos) = picker.filtered().iter().position(|(_, item)| item.active) {
            picker.selected = pos;
        }
        self.picker = Some(picker);
    }

    pub(super) fn open_theme_picker(&mut self) {
        let lang = self.tool_labels;
        // 1. 每次打开时自动扫描自定义主题目录，保证新增/编辑的 JSON 即刻可见
        let custom_count = theme::reload_custom_themes();
        let cur_id = theme::current_theme_id();
        self.theme_preview_origin = Some((cur_id.clone(), theme::paint_bg()));
        let list = theme::list_themes_styled(lang);
        let items: Vec<PickerItem> = list
            .into_iter()
            .map(|t| {
                let active = t.id.eq_ignore_ascii_case(&cur_id);
                PickerItem::simple(t.id, t.label, t.detail, active)
            })
            .collect();
        let selected = items.iter().position(|i| i.active).unwrap_or(0);
        let title = if custom_count > 0 {
            if is_en(lang) {
                format!("Select Color Theme ({custom_count} custom · Live Preview)")
            } else {
                format!("选择配色主题（含 {custom_count} 套自定义 · 上下实时预览）")
            }
        } else {
            t(
                lang,
                "选择配色主题（上下实时预览 · /theme export 导出自定义模板）",
                "Select Color Theme (Live Preview · /theme export for template)",
            )
            .to_string()
        };
        self.picker = Some(PickerState::new(PickerKind::Theme, title, items, selected));
    }

    /// 打开用户消息跳转弹窗（列出当前会话全部用户消息并支持搜索定位）。
    pub(super) fn open_user_messages_picker(&mut self) {
        let prompts: Vec<(u64, String)> = self
            .transcript
            .user_prompts(usize::MAX)
            .into_iter()
            .filter(|(_, text)| !text.is_empty())
            .collect();
        if prompts.is_empty() {
            self.toast(
                t(
                    self.tool_labels,
                    "当前会话暂无用户消息",
                    "No user messages in current session",
                ),
                false,
            );
            return;
        }
        // 标记当前视口顶部附近对应的用户消息为活跃项
        let active_eid = if self.auto_follow {
            prompts.last().map(|(id, _)| *id)
        } else {
            prompts
                .iter()
                .rev()
                .find(|(id, _)| {
                    self.last_hits
                        .entry_starts
                        .get(id)
                        .is_some_and(|&start| start <= self.scroll)
                })
                .map(|(id, _)| *id)
                .or_else(|| prompts.first().map(|(id, _)| *id))
        };
        let total = prompts.len();
        let items: Vec<PickerItem> = prompts
            .into_iter()
            .enumerate()
            .rev()
            .map(|(idx, (eid, text))| {
                let mut item = PickerItem::simple(
                    eid.to_string(),
                    text,
                    format!("#{} / {}", idx + 1, total),
                    active_eid == Some(eid),
                );
                item.meta = format!("#{}", idx + 1);
                item
            })
            .collect();
        let selected = items.iter().position(|i| i.active).unwrap_or(0);
        let title = match self.tool_labels {
            ToolLabelStyle::Zh => "跳转用户消息",
            ToolLabelStyle::Semantic => "Jump to User Message",
        };
        self.picker = Some(PickerState::new(
            PickerKind::UserMessages,
            title,
            items,
            selected,
        ));
    }
}
