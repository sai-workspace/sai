//! 【并行会话】【会话池协调器】负责在 `App` 前台与后台并行会话池之间执行零延迟热切换、
//! 后台事件/权限/提问路由、队列派发以及右侧边栏会话状态聚合排序。

use std::time::{Duration, Instant};

use crate::acp::{AcpCommand, ElicitationRequest, PermissionRequest, SessionUpdate, TurnUsage};
use crate::background::BackgroundTracker;
use crate::input::InputEditor;
use crate::transcript::Transcript;
use crate::ui::rows::MdCache;

use super::session_slot::{SessionLiveStatus, SessionSlot, SlotTranscript};
use super::{App, ElicitationState, InFlightPrompt, QueuedMessage};

impl App {
    /// 计算当前前台会话的实时运行状态（待输入 > 运行中 > 已激活空闲）。
    ///
    /// 返回:
    /// - 当前前台会话的 `SessionLiveStatus`
    pub fn current_session_live_status(&self) -> SessionLiveStatus {
        if self.active_worker.as_ref().is_some_and(|w| w.closed) {
            return SessionLiveStatus::Inactive;
        }
        if self.permission.is_some() || self.elicitation.is_some() {
            SessionLiveStatus::WaitingInput
        } else if self.is_generating()
            || self.connecting
            || self
                .active_worker
                .as_ref()
                .is_some_and(|w| w.pending_config_acks > 0)
            || self.background.has_running()
            || (!self.connecting && self.subagents.watching())
        {
            SessionLiveStatus::Running
        } else {
            SessionLiveStatus::ActiveIdle { unread_done: false }
        }
    }

    /// 查询指定 `session_id` 的实时激活状态（覆盖前台会话、后台并行会话与历史冷会话）。
    ///
    /// 参数:
    /// - `session_id`: 待查询的 ACP 会话 ID
    ///
    /// 返回:
    /// - 对应的 `SessionLiveStatus`
    pub fn session_live_status_for(&self, session_id: &str) -> SessionLiveStatus {
        if self.transcript.session_id.as_deref() == Some(session_id) {
            return self.current_session_live_status();
        }
        if let Some(slot) = self.parallel_sessions.get(session_id) {
            return slot.live_status();
        }
        SessionLiveStatus::Inactive
    }

    /// 返回当前实例中处于激活态（前台 + 后台并行池）的会话总数。
    ///
    /// 返回:
    /// - 活跃并行会话数量
    pub fn parallel_session_count(&self) -> usize {
        self.parallel_sessions.len() + usize::from(self.active_slot_key().is_some())
    }

    /// 判断后台并行会话池中是否存在仍在运行的会话（用于驱动侧边栏旋转动效节拍）。
    ///
    /// 返回:
    /// - 存在运行中后台会话时返回 `true`
    pub fn has_running_parallel_session(&self) -> bool {
        self.parallel_sessions
            .values()
            .any(|slot| slot.live_status() == SessionLiveStatus::Running)
    }

    /// 【并行会话】【停泊判断】返回当前会话能否压缩正文，仅允许无待办任务的普通空闲会话。
    fn can_pack_transcript(&self) -> bool {
        self.active_worker.is_none()
            && self.active_bot.is_none()
            && self.active_worktree.is_none()
            && self.current_goal.is_none()
            && self.pending_resume.is_none()
            && self.shell.is_none()
            && self.queued_messages.is_empty()
            && self.in_flight_prompts.is_empty()
            && matches!(
                self.current_session_live_status(),
                SessionLiveStatus::ActiveIdle { .. }
            )
    }

    /// 【并行会话】【停泊前台会话】将当前前台会话完整保存进 `parallel_sessions` 并清空前台槽位。
    ///
    /// 参数:
    /// - `keep_empty`: 为 `true` 时即使空会话也保留在池中；为 `false` 时仅保留有内容/运行中/待输入/有草稿的会话
    pub(crate) fn park_foreground_session(&mut self, keep_empty: bool) {
        let Some(slot_key) = self.active_slot_key() else {
            return;
        };
        let is_worker = self.active_worker.is_some();
        let has_state = keep_empty
            || is_worker
            || self.active_bot.is_some()
            || self.active_worktree.is_some()
            || !self.transcript.entries.is_empty()
            || self.is_generating()
            || self.permission.is_some()
            || self.elicitation.is_some()
            || self.current_goal.is_some()
            || self.background.has_running()
            || !self.queued_messages.is_empty()
            || !self.pending_images.is_empty()
            || self.shell.is_some()
            || !self.editor.text().trim().is_empty();
        if !has_state {
            return;
        }
        let sid = self.transcript.session_id.clone().unwrap_or_default();
        let mut fresh_transcript = Transcript::new();
        fresh_transcript.default_thought_display = if self.thought_compact {
            crate::transcript::ThoughtDisplay::Collapsed
        } else {
            crate::transcript::ThoughtDisplay::Preview
        };
        fresh_transcript.default_plan_expanded = !self.todos_compact;
        let can_pack = self.can_pack_transcript();
        let previous = std::mem::replace(&mut self.transcript, fresh_transcript);
        let transcript = if can_pack {
            SlotTranscript::idle(previous)
        } else {
            previous.into()
        };
        let backend_id = std::mem::take(&mut self.active_backend_id);
        let worker = self.active_worker.take();
        let worktree = self.active_worktree.take();
        let active_bot = self.active_bot.take();
        let fresh_subagents = self.subagents.fresh_with_same_root();
        let slot = SessionSlot {
            session_id: sid,
            backend_id,
            worker,
            worktree,
            active_bot,
            cwd: self.cwd.clone(),
            transcript,
            editor: std::mem::replace(&mut self.editor, InputEditor::new()),
            shell: self.shell.take(),
            pending_images: std::mem::take(&mut self.pending_images),
            image_seq: std::mem::take(&mut self.image_seq),
            config_options: self.config_options.clone(),
            modes: self.modes.clone(),
            current_mode: self.current_mode.clone(),
            fallback_model_name: self.fallback_model_name.clone(),
            background: std::mem::take(&mut self.background),
            subagents: std::mem::replace(&mut self.subagents, fresh_subagents),
            todo_call_ids: std::mem::take(&mut self.todo_call_ids),
            todo_bar_expanded: self.todo_bar_expanded,
            busy: std::mem::take(&mut self.busy),
            queued_messages: std::mem::take(&mut self.queued_messages),
            in_flight_prompts: std::mem::take(&mut self.in_flight_prompts),
            async_turn_last_event: self.async_turn_last_event.take(),
            async_turn_saw_usage: std::mem::take(&mut self.async_turn_saw_usage),
            connecting: std::mem::take(&mut self.connecting),
            pending_resume: self.pending_resume.take(),
            scroll: std::mem::take(&mut self.scroll),
            auto_follow: self.auto_follow,
            permission: self.permission.take(),
            elicitation: self.elicitation.take(),
            current_goal: self.current_goal.take(),
            has_unread_done: false,
            last_activity_at: Instant::now(),
            updated_at: chrono::Utc::now().to_rfc3339(),
        };
        self.parallel_sessions.insert(slot_key, slot);
    }

    /// 【并行会话】【恢复前台会话】将后台 `SessionSlot` 还原到前台，并清理帧缓存与选区。
    pub(super) fn restore_session_slot(&mut self, slot: SessionSlot) {
        let title = slot.display_title();
        let is_worker = slot.worker.is_some();
        self.active_backend_id = slot.backend_id;
        self.active_worker = slot.worker;
        self.active_worktree = slot.worktree;
        self.active_bot = slot.active_bot;
        self.cwd = slot.cwd;
        self.transcript = slot.transcript.into_transcript();
        self.editor = slot.editor;
        self.shell = slot.shell;
        self.pending_images = slot.pending_images;
        self.image_seq = slot.image_seq;
        self.config_options = slot.config_options;
        self.modes = slot.modes;
        self.restore_model = false;
        self.preserve_session_config = true;
        self.last_auto_applied_mode = self.transcript.session_id.clone();
        self.current_mode = slot.current_mode;
        self.fallback_model_name = slot.fallback_model_name;
        self.last_auto_applied_thought = self.current_session_model_key();
        self.background = slot.background;
        self.subagents = slot.subagents;
        self.todo_call_ids = slot.todo_call_ids;
        self.todo_bar_expanded = slot.todo_bar_expanded;
        self.busy = slot.busy;
        self.queued_messages = slot.queued_messages;
        self.in_flight_prompts = slot.in_flight_prompts;
        self.async_turn_last_event = slot.async_turn_last_event;
        self.async_turn_saw_usage = slot.async_turn_saw_usage;
        self.connecting = slot.connecting;
        self.pending_resume = slot.pending_resume;
        self.scroll = slot.scroll;
        self.auto_follow = slot.auto_follow;
        self.permission = slot.permission;
        self.elicitation = slot.elicitation;
        self.current_goal = slot.current_goal;
        self.reset_transient_view_state();
        let en = crate::i18n::is_en(self.tool_labels);
        let msg = match (is_worker, en) {
            (true, true) => format!("Switched to Worker: {title}"),
            (true, false) => format!("已切换至Worker：{title}"),
            (false, true) => format!("Switched to session: {title}"),
            (false, false) => format!("已切换至会话：{title}"),
        };
        self.toast(msg, false);
    }

    /// 重置前台视图临时交互状态（Markdown 缓存按 entry_id 索引，切换会话必须清空防冲突）。
    pub(super) fn reset_transient_view_state(&mut self) {
        self.dismiss_input_history();
        self.md_cache = MdCache::new();
        self.git_branch_cache = None;
        self.completion_cache.invalidate();
        self.prewarm_workspace_files();
        self.completion_dismissed_text = None;
        self.reset_completion_selection();
        self.selection = None;
        self.dragging = false;
        self.permission_detail_scroll = 0;
        self.dragging_scrollbar = false;
        self.reset_input_scrollbar();
        self.model_config_modal = None;
        self.pending_model_config_followup = None;
        self.goal_modal = None;
        self.prompt_viewer = None;
    }

    /// 【并行会话】【无缝切换或按需恢复】已激活会话直接零延迟切换，冷会话保留当前后台会话并按需加载。
    ///
    /// 参数:
    /// - `session_id`: 目标 ACP 会话 ID
    pub(crate) fn switch_or_load_session(&mut self, session_id: String) {
        if self.open_bot_history_child(&session_id) {
            return;
        }
        self.select_child_tab(None);
        if self.resume_detached(&session_id) {
            return;
        }
        if self.primary_host.offline && !self.parallel_sessions.contains_key(&session_id) {
            self.toast("请先用 /acp 重新连接共享服务", true);
            return;
        }
        // 2. 已位于目标会话或 Worker 时直接返回
        if self.active_slot_key().as_deref() == Some(session_id.as_str()) {
            return;
        }
        // 3. 命中后台并行池（涵盖普通并行会话与独立 Worker）：暂存当前会话后 O(1) 瞬间切换
        if let Some(target_slot) = self.parallel_sessions.remove(&session_id) {
            self.park_foreground_session(true);
            self.restore_session_slot(target_slot);
            return;
        }
        if crate::worker::parse_worker_slot_key(&session_id).is_some() {
            return;
        }
        // 4. 冷会话：暂存当前活跃/运行中会话后发起 `session/load`
        let target_cwd = self
            .recent_sessions
            .iter()
            .find(|s| s.session_id == session_id && !s.cwd.is_empty())
            .map(|s| s.cwd.clone())
            .unwrap_or_else(|| self.cwd.clone());
        self.park_foreground_session(false);
        self.clear_foreground_for_new_load(Some(session_id.clone()), target_cwd.clone());
        if let Some(client) = &self.client {
            client.send(AcpCommand::LoadSession {
                session_id,
                cwd: target_cwd,
            });
        }
    }

    /// 【并行会话】【新建并行会话】保留当前活跃/运行中会话在后台继续执行，并在指定目录开启新会话。
    ///
    /// 参数:
    /// - `target_cwd`: 新会话工作目录
    pub(super) fn open_new_parallel_session(&mut self, target_cwd: String) {
        if self.primary_host.offline {
            self.toast("请先用 /acp 重新连接共享服务", true);
            return;
        }
        self.park_foreground_session(false);
        self.clear_foreground_for_new_load(None, target_cwd.clone());
        if let Some(client) = &self.client {
            client.send(AcpCommand::NewSession { cwd: target_cwd });
        }
    }

    pub(crate) fn clear_foreground_for_new_load(
        &mut self,
        pending_resume: Option<String>,
        target_cwd: String,
    ) {
        let fresh_subagents = self.subagents.fresh_with_same_root();
        self.active_backend_id = 0;
        self.active_worker = None;
        self.active_worktree = None;
        self.active_bot = None;
        self.pending_resume = pending_resume;
        self.last_auto_applied_thought = None;
        self.last_auto_applied_mode = None;
        self.restore_model = false;
        self.config_options.clear();
        self.modes.clear();
        self.current_mode = "default".into();
        self.fallback_model_name = "—".into();
        self.tier = None;
        self.transcript = Transcript::new();
        self.transcript.default_thought_display = if self.thought_compact {
            crate::transcript::ThoughtDisplay::Collapsed
        } else {
            crate::transcript::ThoughtDisplay::Preview
        };
        self.transcript.default_plan_expanded = !self.todos_compact;
        self.editor = InputEditor::new();
        self.shell = None;
        self.subagents = fresh_subagents;
        self.background = BackgroundTracker::default();
        self.todo_call_ids.clear();
        self.todo_bar_expanded = !self.todos_compact;
        self.permission = None;
        self.elicitation = None;
        self.async_turn_last_event = None;
        self.async_turn_saw_usage = false;
        self.pending_images.clear();
        self.image_seq = 0;
        self.queued_messages.clear();
        self.in_flight_prompts.clear();
        self.busy = false;
        self.cwd = target_cwd;
        self.connecting = true;
        self.auto_follow = true;
        self.scroll = 0;
        self.reset_transient_view_state();
    }

    /// 【上下文压缩】【校验会话】按 backend_id 和 slot_key 定位已就绪的槽位，返回是否接受 session_id 的实时预览。
    pub(super) fn accepts_compaction_progress(
        &self,
        backend_id: u64,
        slot_key: &str,
        session_id: &str,
    ) -> bool {
        if session_id.is_empty() {
            return false;
        }
        if self.active_backend_id == backend_id
            && self.transcript.session_id.as_deref() == Some(session_id)
        {
            return !self.connecting && self.active_worker.as_ref().is_none_or(|w| !w.closed);
        }
        self.parallel_sessions.get(slot_key).is_some_and(|slot| {
            slot.backend_id == backend_id
                && slot.session_id == session_id
                && !slot.connecting
                && slot.worker.as_ref().is_none_or(|w| !w.closed)
        })
    }

    /// 【并行会话】【路由后台流式更新】若 `session_id` 属于后台会话池则直接更新对应槽位。
    ///
    /// 返回:
    /// - 已由后台槽位消费返回 `true`
    pub(super) fn route_background_update(
        &mut self,
        session_id: &str,
        update: SessionUpdate,
    ) -> bool {
        if !self.parallel_sessions.contains_key(session_id) {
            return false;
        }
        if self
            .parallel_sessions
            .get(session_id)
            .is_some_and(|s| s.worker.is_some())
        {
            self.record_worker_update_telemetry(session_id, false, &update);
        }
        let maybe_title = match &update {
            SessionUpdate::SessionTitle(t) => Some(t.clone()),
            _ => None,
        };
        if let Some(slot) = self.parallel_sessions.get_mut(session_id) {
            slot.apply_update(update);
            if let Some(title) = maybe_title {
                self.sync_session_title_in_recent(session_id, &title);
            }
            return true;
        }
        false
    }

    /// 【并行会话】【路由后台权限请求】非当前会话的权限审批存入对应槽位并弹出醒目提示。
    ///
    /// 返回:
    /// - 已被后台槽位接管返回 `None`；应由前台接管返回 `Some(req)`
    pub(super) fn route_background_permission(
        &mut self,
        req: PermissionRequest,
    ) -> Option<PermissionRequest> {
        let is_fg = req.session_id.is_empty()
            || (self.active_backend_id == 0
                && self.transcript.session_id.as_deref() == Some(req.session_id.as_str()));
        if is_fg {
            return Some(req);
        }
        if let Some(slot) = self.parallel_sessions.get_mut(&req.session_id) {
            let slot_key = req.session_id.clone();
            let title = slot.display_title();
            let req_for_wechat = req.clone();
            slot.permission = Some((req, 0));
            slot.last_activity_at = Instant::now();
            let msg = if crate::i18n::is_en(self.tool_labels) {
                format!("Background session \"{title}\" needs permission (click sidebar)")
            } else {
                format!("后台会话「{title}」等待权限确认（点击右侧切换）")
            };
            self.toast(msg, false);
            self.notify_wechat_permission_for_slot(
                Some(&slot_key),
                Some(&format!("后台会话「{title}」")),
                &req_for_wechat,
            );
            return None;
        }
        Some(req)
    }

    /// 【并行会话】【路由后台提问请求】非当前会话的提问表单存入对应槽位并弹出醒目提示。
    ///
    /// 返回:
    /// - 已被后台槽位接管返回 `None`；应由前台接管返回 `Some(req)`
    pub(super) fn route_background_elicitation(
        &mut self,
        req: ElicitationRequest,
    ) -> Option<ElicitationRequest> {
        let is_fg = req.session_id.is_empty()
            || (self.active_backend_id == 0
                && self.transcript.session_id.as_deref() == Some(req.session_id.as_str()));
        if is_fg {
            return Some(req);
        }
        if let Some(slot) = self.parallel_sessions.get_mut(&req.session_id) {
            let title = slot.display_title();
            let pending_record = crate::transcript::QuestionRecord::pending_from_request(&req);
            slot.transcript.attach_pending_question(pending_record);
            slot.elicitation = Some(ElicitationState::new(req));
            slot.last_activity_at = Instant::now();
            let en = crate::i18n::is_en(self.tool_labels);
            if let Some(w) = &mut slot.worker {
                w.waiting_approval_since = Some(Instant::now());
                w.approval_alerted = false;
                w.current_action = Some(if en {
                    "Waiting for answer".into()
                } else {
                    "等待提问回复".into()
                });
                let msg = if en {
                    format!("Worker [{title}] is waiting for input (click sidebar)")
                } else {
                    format!("Worker [{title}] 等待提问回复，点击右侧栏处理")
                };
                self.toast(msg, false);
            } else {
                let msg = if en {
                    format!("Background session \"{title}\" is waiting for input (click sidebar)")
                } else {
                    format!("后台会话「{title}」等待提问回复（点击右侧切换）")
                };
                self.toast(msg, false);
            }
            return None;
        }
        Some(req)
    }

    /// 【并行会话】【路由后台回合结束】按 `prompt_id` 定位后台会话完成收尾并自动派发其队列消息。
    pub(super) fn route_background_prompt_finished(
        &mut self,
        prompt_id: u64,
        stop_reason: &str,
        usage: Option<&TurnUsage>,
    ) -> bool {
        let owner_sid = self
            .parallel_sessions
            .iter()
            .find(|(_, slot)| slot.in_flight_prompts.iter().any(|p| p.id == prompt_id))
            .map(|(sid, _)| sid.clone());
        let Some(sid) = owner_sid else {
            return false;
        };
        let (title, is_worker, still_busy, next_msg) = {
            let Some(slot) = self.parallel_sessions.get_mut(&sid) else {
                return false;
            };
            let is_worker = slot.worker.is_some();
            let next = slot.finish_prompt(prompt_id, stop_reason, usage);
            (slot.display_title(), is_worker, slot.busy, next)
        };
        if is_worker && !still_busy {
            self.on_worker_turn_finished(&sid, stop_reason, None);
        }
        if let Some(msg) = next_msg {
            let can_dispatch = self
                .parallel_sessions
                .get(&sid)
                .is_some_and(|s| s.worker.as_ref().is_none_or(|w| !w.closed));
            if can_dispatch {
                self.dispatch_background_prompt(&sid, msg);
            }
        } else if !is_worker && !still_busy && stop_reason != "cancelled" {
            let msg = if crate::i18n::is_en(self.tool_labels) {
                format!("Background session \"{title}\" finished replying")
            } else {
                format!("后台会话「{title}」已完成回复")
            };
            self.toast(msg, false);
        }
        self.dispatch_background_queued_prompts();
        true
    }

    /// 【并行会话】【路由后台请求失败】按 `prompt_id` 将拒绝/报错归属到对应后台会话。
    pub(super) fn route_background_prompt_rejected(
        &mut self,
        prompt_id: u64,
        message: &str,
    ) -> bool {
        let owner_sid = self
            .parallel_sessions
            .iter()
            .find(|(_, slot)| slot.in_flight_prompts.iter().any(|p| p.id == prompt_id))
            .map(|(sid, _)| sid.clone());
        let Some(sid) = owner_sid else {
            return false;
        };
        // 1. 共享服务加入的外部回合仅移除占位在途记录，不把空占位消息回退到待发队列
        let joined_pos = self.parallel_sessions.get(&sid).and_then(|slot| {
            slot.in_flight_prompts
                .iter()
                .position(|p| p.id == prompt_id && super::events::shared::is_joined_prompt(p))
        });
        if let Some(pos) = joined_pos {
            let still_busy = {
                let Some(slot) = self.parallel_sessions.get_mut(&sid) else {
                    return false;
                };
                slot.in_flight_prompts.remove(pos);
                slot.busy = !slot.in_flight_prompts.is_empty();
                slot.busy
            };
            if !still_busy {
                let is_worker = {
                    let Some(slot) = self.parallel_sessions.get_mut(&sid) else {
                        return true;
                    };
                    let is_worker = slot.worker.is_some();
                    slot.reject_prompt(prompt_id, message.to_string());
                    is_worker
                };
                if is_worker {
                    self.on_worker_turn_finished(&sid, "rejected", Some(message));
                }
            }
            self.dispatch_background_queued_prompts();
            return true;
        }
        let (is_worker, still_busy) = {
            let Some(slot) = self.parallel_sessions.get_mut(&sid) else {
                return false;
            };
            let is_worker = slot.worker.is_some();
            slot.reject_prompt(prompt_id, message.to_string());
            (is_worker, slot.busy)
        };
        if is_worker && !still_busy {
            self.on_worker_turn_finished(&sid, "rejected", Some(message));
        }
        self.dispatch_background_queued_prompts();
        true
    }

    /// 扫描所有后台槽位，为空闲且已就绪的会话/Worker 派发其队列中的下一条待发消息。
    pub(super) fn dispatch_background_queued_prompts(&mut self) {
        let ready_keys: Vec<String> = self
            .parallel_sessions
            .iter()
            .filter(|(_, slot)| {
                !slot.queued_messages.is_empty()
                    && !slot.is_generating()
                    && !slot.connecting
                    && !slot.session_id.is_empty()
                    && (slot.backend_id != 0 || !self.queue_held(&slot.session_id))
                    && slot
                        .worker
                        .as_ref()
                        .is_none_or(|w| w.pending_config_acks == 0 && !w.closed)
            })
            .map(|(k, _)| k.clone())
            .collect();
        for key in ready_keys {
            let msg = self
                .parallel_sessions
                .get_mut(&key)
                .and_then(|s| s.queued_messages.pop_front());
            if let Some(msg) = msg {
                self.dispatch_background_prompt(&key, msg);
            }
        }
    }

    /// 为后台并行会话（含独立后端 Worker 与已脱离的独立后端普通会话）派发队列中的下一条待发消息。
    pub(super) fn dispatch_background_prompt(&mut self, slot_key: &str, msg: QueuedMessage) {
        let Some((backend_id, acp_session_id, slot_cwd)) = self
            .parallel_sessions
            .get(slot_key)
            .map(|s| (s.backend_id, s.session_id.clone(), s.cwd.clone()))
        else {
            return;
        };
        if acp_session_id.is_empty()
            || self.client_for_backend(backend_id).is_none()
            || (backend_id == 0 && self.queue_held(&acp_session_id))
        {
            if let Some(slot) = self.parallel_sessions.get_mut(slot_key) {
                slot.queued_messages.push_front(msg);
            }
            return;
        }
        let prompt_id = self.next_prompt_id;
        self.next_prompt_id = self.next_prompt_id.wrapping_add(1).max(1);
        let (display_text, chips, payloads) = Self::build_prompt_payloads(&msg);
        let prompt_text = if msg.text.contains('#') {
            let is_builtin_backend = if backend_id == 0 {
                self.primary_host.is_builtin
            } else {
                self.workers
                    .clients
                    .get(&backend_id)
                    .is_some_and(crate::backend::BackendHandle::is_builtin)
            };
            let skills = self.completion_cache.skills_for(&slot_cwd);
            crate::completion::rewrite_skill_mentions_for_backend(
                &msg.text,
                skills,
                &self.available_commands,
                is_builtin_backend,
            )
        } else {
            msg.text.clone()
        };
        let Some(slot) = self.parallel_sessions.get_mut(slot_key) else {
            return;
        };
        let prompt_text = if slot.active_bot.is_some() || acp_session_id.starts_with("bot_") {
            msg.bot_prompt(prompt_text)
        } else {
            prompt_text
        };
        let was_concurrent = !slot.in_flight_prompts.is_empty();
        if !was_concurrent {
            slot.transcript.begin_turn();
        }
        let user_entry_id = if msg.already_displayed {
            None
        } else {
            slot.record_user_takeover_if_worker(&display_text, msg.from_user);
            slot.transcript.push_user(display_text, chips);
            slot.transcript.entries.last().map(|e| e.id)
        };
        slot.in_flight_prompts.push(InFlightPrompt {
            id: prompt_id,
            message: msg,
            user_entry_id,
            was_concurrent,
        });
        slot.busy = true;
        slot.has_unread_done = false;
        slot.last_activity_at = Instant::now();
        if let Some(client) = self.client_for_backend(backend_id) {
            client.send(AcpCommand::Prompt {
                prompt_id,
                session_id: acp_session_id,
                text: prompt_text,
                images: payloads,
            });
        }
    }

    /// 推进所有后台并行会话的定时状态（子代理日志轮询与异步续答收尾）。
    pub(super) fn tick_parallel_session_timers(&mut self) -> bool {
        let sids: Vec<String> = self.parallel_sessions.keys().cloned().collect();
        let mut changed = false;
        let mut to_dispatch: Vec<(String, QueuedMessage)> = Vec::new();
        for sid in sids {
            if let Some(slot) = self.parallel_sessions.get_mut(&sid) {
                let (c, next_msg) = slot.tick_timers();
                changed |= c;
                if let Some(msg) = next_msg {
                    to_dispatch.push((sid, msg));
                }
            }
        }
        for (sid, msg) in to_dispatch {
            self.dispatch_background_prompt(&sid, msg);
            changed = true;
        }
        changed
    }

    /// 计算所有后台并行会话中最紧迫的定时器等待时长。
    pub(super) fn next_parallel_timer_delay(&self) -> Option<Duration> {
        self.parallel_sessions
            .values()
            .filter_map(SessionSlot::next_timer_delay)
            .min()
    }
}
