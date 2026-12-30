//! 【终端界面】【渲染】构造主会话与子标签的单帧视图并更新滚动范围。

use super::model_identity::ModelIdentity;
use super::{App, PendingImage, QueuedMessage, codemode_config_ui};
use crate::ui::ViewState;
use std::time::Duration;

impl App {
    /// 【上下文压缩】【动画调度】无参数，返回当前对话是否有正在生成的摘要，不改变对话的生成状态。
    pub(crate) fn compaction_animating(&self) -> bool {
        self.usage_page.is_none()
            && self.context_inspector.is_none()
            && self
                .child_tabs
                .current()
                .map_or(&self.transcript, |tab| tab.transcript.as_ref())
                .compaction_preview()
                .is_some()
    }

    /// 【上下文压缩】【完成显示】无参数，终端成功输出整帧后收起该帧已显示完的摘要，返回是否需要下一帧。
    pub(crate) fn frame_presented(&mut self) -> bool {
        if self.last_hits.rendered_compactions.is_empty() {
            return false;
        }
        let transcript = if let Some(tab) = self.child_tabs.current_mut() {
            std::sync::Arc::make_mut(&mut tab.transcript)
        } else {
            &mut self.transcript
        };
        let mut changed = false;
        for id in self.last_hits.rendered_compactions.drain(..) {
            changed |= transcript.finish_compaction_display(id);
        }
        changed
    }

    /// 【终端界面】【渲染】把当前会话绘制到 frame，更新下一次交互所需的区域
    pub fn render(&mut self, frame: &mut ratatui::Frame) {
        // 【用量统计】【独立页面】不构建对话视图，保留原滚动位置并清空对话和图片热区
        if let Some(page) = &mut self.usage_page {
            crate::ui::usage_stats::draw(frame, page, self.tool_labels);
            self.last_hits = Default::default();
            return;
        }
        if self.inspecting_context()
            && let Some(view) = &mut self.context_inspector
        {
            crate::ui::context_inspector::draw(frame, view);
            self.last_hits = Default::default();
            return;
        }
        if let Some(viewer) = &mut self.prompt_viewer {
            let text_w = crate::ui::prompt_viewer::compute_text_width(frame.area());
            viewer.ensure_rendered_styled(text_w, self.tool_labels);
        }
        if let Some(mgr) = &mut self.knowledge_manager {
            let text_w = crate::ui::knowledge_manager::compute_preview_text_width(frame.area());
            if matches!(
                mgr.tab,
                super::knowledge_manager::KnowledgeTab::Jev
                    | super::knowledge_manager::KnowledgeTab::Web
            ) {
                if frame.area().width >= crate::ui::knowledge_manager::WIDE_SPLIT_MIN_COLS {
                    mgr.narrow_preview_open = false;
                }
                let visible = usize::from(frame.area().height.saturating_sub(4)).max(1);
                if mgr.list_visible_rows != visible {
                    mgr.list_visible_rows = visible;
                    mgr.ensure_selected_visible();
                }
            }
            mgr.ensure_preview_rendered_styled(text_w, self.tool_labels);
        }
        if let Some(tree) = &mut self.tree_viewer {
            let text_w = crate::ui::tree_viewer::compute_preview_text_width(frame.area());
            tree.ensure_preview_rendered(text_w);
        }
        self.sync_child_owner();
        let completion_menu = self.active_completion_menu();
        let git_branch = self.current_git_branch();
        let need_sidebar = self.show_sidebar && frame.area().width >= 115;
        let sidebar_changes_items = if need_sidebar {
            self.resolve_sidebar_changes()
        } else {
            Vec::new()
        };
        let model = self.model_label();
        let effort = self.effort_label();
        let mode = self.mode_label();
        let code_mode_badge = codemode_config_ui::sidebar_badge_for_mode(self.current_code_mode());
        let toast = self.toast.as_ref().and_then(|(m, err, at)| {
            (at.elapsed() < Duration::from_secs(3)).then_some((m.as_str(), *err))
        });
        let child = self.child_tabs.current();
        let options = child.map_or(&self.config_options, |tab| &tab.controls.options);
        let fallback_model = child.map_or(model.as_str(), |tab| tab.controls.model.as_str());
        let has_model_option = options
            .iter()
            .any(|c| c.id == "model" || c.category == "model");
        let model_identity = has_model_option
            .then(|| ModelIdentity::from_options(options, fallback_model))
            .filter(|identity| !identity.full.trim().is_empty());
        let provider_id = model_identity.as_ref().and_then(|m| m.provider.as_deref());
        // 【终端侧栏】【供应商】内置内核把启动时的供应商写入 tier，模型切换后只采用当前选项
        let tier = self.tier.as_deref().filter(|tier| {
            child.is_none()
                && (!self.primary_host.is_builtin || options.is_empty())
                && !provider_id.is_some_and(|id| id.eq_ignore_ascii_case(tier.trim()))
        });
        let permission = child
            .map_or(&self.permission, |tab| &tab.controls.permission)
            .as_ref()
            .map(|(r, s)| (r, *s));
        let active_pending_images: Vec<&PendingImage> = self
            .pending_images
            .iter()
            .filter(|img| self.editor.text().contains(&img.label))
            .collect();
        let background_tasks = self.background.running_tasks();
        let sidebar_bots = if need_sidebar || self.personal_hub.is_some() {
            self.build_sidebar_bots()
        } else {
            Vec::new()
        };
        let sidebar_workers = if need_sidebar {
            self.build_sidebar_workers()
        } else {
            Vec::new()
        };
        let sidebar_sessions = if need_sidebar {
            self.build_sidebar_sessions()
        } else {
            Vec::new()
        };
        let active_worker_header = self.active_worker_header_info();
        let parallel_count = self.parallel_session_count();
        let queued_head_preview = self.queued_messages.front().map(QueuedMessage::preview);
        let scroll_target_entry = if child.is_none() {
            self.pending_scroll_to_entry.take()
        } else {
            None
        };
        let shell_visible = self.visible_shell().is_some();
        // 【终端启动】【回放中间帧】回放未完成时保持启动界面可输入，不对每批不完整的历史重复排版
        let pending = self
            .replaying_history()
            .then(crate::transcript::Transcript::new);
        let view = ViewState {
            child_tabs: &self.child_tabs,
            transcript: child.map_or_else(
                || pending.as_ref().unwrap_or(&self.transcript),
                |tab| tab.transcript.as_ref(),
            ),
            editor: child.map_or(&self.editor, |tab| &tab.editor),
            prediction: self
                .transcript
                .input_prediction()
                .filter(|_| self.can_preview_prediction()),
            shell: self.shell.as_ref().filter(|_| shell_visible),
            cwd: child.map_or(&self.cwd, |tab| &tab.controls.cwd),
            git_branch: git_branch.as_deref().filter(|_| child.is_none()),
            agent_banner: &self.agent_banner,
            model_label: &model,
            provider_id,
            model_identity: model_identity.as_ref(),
            effort_label: &effort,
            mode_label: &mode,
            code_mode_badge,
            tier,
            busy: child.map_or_else(|| self.is_generating(), |tab| tab.busy),
            connection_label: (child.is_none() && self.connecting).then(|| {
                crate::i18n::ui_copy::connection_label(
                    self.tool_labels,
                    self.active_backend_is_builtin(),
                    self.active_bot.is_some() && self.active_backend_id != 0,
                    self.pending_resume.is_some(),
                )
            }),
            scroll: child.map_or(self.scroll, |tab| tab.scroll),
            scroll_target_entry,
            sidebar_scroll: self.sidebar_scroll,
            sidebar_changes: self.sidebar_changes,
            sidebar_changes_items: &sidebar_changes_items,
            auto_follow: child.map_or(self.auto_follow, |tab| tab.follow),
            show_sidebar: self.show_sidebar,
            sidebar_ratio: self.sidebar_ratio,
            sidebar_resizing: self.dragging_sidebar,
            show_message_overview: self.show_message_overview,
            display_width: self.display_width,
            todo_bar_expanded: child.map_or(self.todo_bar_expanded, |t| t.controls.todo_expanded),
            dragging_scrollbar: self.dragging_scrollbar,
            tool_labels: self.tool_labels,
            started_at: self.started_at,
            toast,
            show_background_shortcut: !shell_visible
                && self.background_shortcut_available()
                && permission.is_none()
                && self.elicitation.is_none(),
            background_tasks: if child.is_some() {
                &[]
            } else {
                &background_tasks
            },
            subagents: &self.subagents.agents,
            recent_sessions: &self.recent_sessions,
            sidebar_bots: &sidebar_bots,
            sidebar_workers: &sidebar_workers,
            sidebar_sessions: &sidebar_sessions,
            active_worker_header: active_worker_header.as_ref(),
            parallel_count,
            completion_menu: completion_menu.as_ref().filter(|_| child.is_none()),
            completion_selected: self.completion_selected,
            completion_enter_hint: self.completion_enter_hint(completion_menu.as_ref()),
            pending_images: if child.is_some() {
                &[]
            } else {
                &active_pending_images
            },
            queued_mode: self.queued_mode,
            queued_count: if child.is_some() {
                0
            } else {
                self.queued_messages.len()
            },
            queued_head_preview: queued_head_preview.as_deref().filter(|_| child.is_none()),
            selection: self.selection,
            hover: &self.hover,
            terminal_focused: self.terminal_focused,
            picker: self.picker.as_ref(),
            model_config_modal: self.model_config_modal.as_ref(),
            acp_config_modal: self.acp_config_modal.as_ref(),
            prompt_config_modal: self.prompt_config_modal.as_ref(),
            usage_modal: self.usage_modal.as_ref().map(|m| (m, &self.usage_cache)),
            btw_modal: self.btw_modal.as_ref(),
            persistent: child.is_none() && crate::kernel::goal::persistent::enabled(options),
            current_goal: self.current_goal.as_ref().filter(|_| child.is_none()),
            goal_modal: self.goal_modal.as_ref(),
            connect_modal: self.connect_modal.as_ref(),
            prompt_viewer: self.prompt_viewer.as_ref(),
            knowledge_manager: self.knowledge_manager.as_ref(),
            tree_viewer: self.tree_viewer.as_ref(),
            personal_hub: self.personal_hub.as_ref(),
            active_bot_label: self.active_bot.as_ref().map(|(_, name)| name.as_str()),
            personal_inbox_pending: self.personal_live.pending_inbox_count,
            permission,
            permission_detail_scroll: child
                .map_or(self.permission_detail_scroll, |t| t.controls.scroll),
            elicitation: self.elicitation.as_ref().filter(|_| child.is_none()),
            wechat_login: self.wechat.login_overlay.as_ref(),
        };
        let hits = crate::ui::draw(frame, &view, &mut self.md_cache);
        if let Some(hub) = &mut self.personal_hub {
            hub.detail_scroll = hub.detail_scroll.min(hits.personal_hub.max_scroll);
            self.last_hits = hits;
            return;
        }
        let max_s = hits.total_body_rows.saturating_sub(hits.visible_body_rows);
        if let Some(tab) = self.child_tabs.current_mut() {
            tab.scroll = if tab.follow {
                max_s
            } else {
                tab.scroll.min(max_s)
            };
        } else if let Some(target_row) =
            scroll_target_entry.and_then(|eid| hits.entry_starts.get(&eid).copied())
        {
            self.scroll = target_row.min(max_s);
            self.auto_follow = false;
        } else if self.auto_follow {
            self.scroll = max_s;
        } else {
            self.scroll = self.scroll.min(max_s);
        }
        self.sidebar_scroll = self.sidebar_scroll.min(hits.sidebar.max_scroll);
        let detail = self
            .child_tabs
            .current_mut()
            .map_or(&mut self.permission_detail_scroll, |t| {
                &mut t.controls.scroll
            });
        *detail = (*detail).min(hits.overlay.permission.detail_max_scroll);
        self.sync_overlay_scroll_bounds(&hits);
        self.last_hits = hits;
    }
}
