//! 【共享服务】【订阅中断】隔离失效连接的发送队列，保留各会话尚未提交的输入，不重发已有请求。
use super::App;
use crate::acp::AcpCommand;
use crate::app::child_tabs::ChildKind;

impl App {
    /// 【共享服务】【暂停订阅】按当前后端记录所有失去订阅的槽位，保留草稿与未发送消息，不转移在途请求。
    pub(in crate::app) fn suspend_primary_slots(&mut self) {
        let host = &mut self.primary_host;
        for slot in self
            .parallel_sessions
            .values_mut()
            .filter(|s| s.backend_id == 0)
        {
            host.detached
                .entry(slot.session_id.clone())
                .or_insert_with(|| host.current_spec.clone());
            if !slot.queued_messages.is_empty() {
                host.held.insert(slot.session_id.clone());
            }
            slot.busy = false;
            slot.connecting = false;
            slot.async_turn_last_event = None;
            slot.async_turn_saw_usage = false;
            slot.pending_resume = None;
            slot.in_flight_prompts.clear();
            slot.elicitation = None;
            slot.permission = None;
            slot.background.clear();
            slot.subagents.clear();
            slot.transcript.invalidate_prediction();
        }
        if self.active_backend_id == 0
            && let Some(id) = &self.transcript.session_id
        {
            host.detached.insert(id.clone(), host.current_spec.clone());
            if !self.queued_messages.is_empty() {
                host.held.insert(id.clone());
            }
        }
        // 【共享服务】【子任务失联】丢弃旧连接的审批和操作回执，不把短编号交给新实例
        self.workers.shared = Default::default();
        for tab in self
            .child_tabs
            .tabs
            .iter_mut()
            .filter(|t| t.shared_parent.is_some())
        {
            tab.kind = ChildKind::ReadOnly;
            tab.controls = Default::default();
            tab.pending_send = None;
            tab.busy = false;
            tab.status = "连接已断开".into();
        }
    }

    /// 【共享服务】【显式重连】用目标 id 找到原后端，成功接管前保留原槽位；返回是否已处理本次选择。
    pub(in crate::app) fn resume_detached(&mut self, id: &str) -> bool {
        let Some(spec) = self.primary_host.detached.get(id).cloned() else {
            return false;
        };
        let cwd = self
            .parallel_sessions
            .get(id)
            .map(|s| s.cwd.clone())
            .unwrap_or_else(|| self.cwd.clone());
        if self.primary_host.offline || self.primary_host.current_spec != spec {
            // 1. 只在用户选择恢复时建立新订阅，由 Initialized 发送一次加载命令
            if self.switch_primary_backend(&spec) {
                self.pending_resume = Some(id.to_owned());
                self.cwd = cwd;
            }
        } else if !self.connecting {
            // 2. 当前订阅已连通，单独加载目标会话；不把缓存历史当作运行状态
            self.park_foreground_session(true);
            self.clear_foreground_for_new_load(Some(id.to_owned()), cwd.clone());
            if let Some(client) = &self.client {
                client.send(AcpCommand::LoadSession {
                    session_id: id.to_owned(),
                    cwd,
                });
            }
        }
        true
    }

    /// 【共享服务】【接管草稿】传入待接管会话 id 和连接状态 ready，保留重连期间的编辑，不自动发送两份草稿。
    pub(in crate::app) fn restore_pending_input(&mut self, id: &str, ready: bool) {
        if self.pending_resume.as_deref() != Some(id)
            || !self.primary_host.detached.contains_key(id)
        {
            return;
        }
        let Some(mut slot) = self.parallel_sessions.remove(id) else {
            return;
        };
        // 1. 只有明确收到目标会话的就绪事件才放开订阅；恢复失败仍允许用户查看和修改原草稿
        if ready {
            self.primary_host.detached.remove(id);
        } else {
            self.transcript = slot.transcript.into_transcript();
            self.transcript.session_id = Some(id.to_owned());
        }
        // 2. 若用户在握手期间继续编辑，保留新输入在编辑器，旧草稿连同附件转入手动队列
        if self.editor.text().is_empty() && self.pending_images.is_empty() {
            self.editor = slot.editor;
            self.pending_images = slot.pending_images;
        } else if !slot.editor.text().is_empty() || !slot.pending_images.is_empty() {
            slot.queued_messages.push_back(crate::app::QueuedMessage {
                text: slot.editor.expanded_text(),
                images: slot.pending_images,
                already_displayed: false,
                from_user: true,
            });
        }
        self.image_seq = self.image_seq.max(slot.image_seq);
        slot.queued_messages.append(&mut self.queued_messages);
        self.queued_messages = slot.queued_messages;
        if !self.queued_messages.is_empty() {
            self.primary_host.held.insert(id.to_owned());
        }
        self.shell = slot.shell;
        self.active_worktree = slot.worktree;
        self.active_bot = slot.active_bot;
    }

    /// 【共享服务】【恢复中断】无参数，恢复尚未接管的本地输入，返回是否存在失败的恢复请求。
    pub(in crate::app) fn fail_pending_resume(&mut self) -> bool {
        if !self.connecting {
            return false;
        }
        let Some(id) = self.pending_resume.clone() else {
            return false;
        };
        self.restore_pending_input(&id, false);
        self.pending_resume = None;
        true
    }

    /// 【共享服务】【发送限制】返回当前前台主会话是否断开或没有完成重新订阅。
    pub(in crate::app) fn foreground_detached(&self) -> bool {
        self.active_backend_id == 0
            && (self.primary_host.offline
                || self
                    .transcript
                    .session_id
                    .as_ref()
                    .is_some_and(|id| self.primary_host.detached.contains_key(id)))
    }

    /// 【共享服务】【未发消息】按会话 id 判断后台是否应暂停自动出队，未连接的会话一律暂停。
    pub(in crate::app) fn queue_held(&self, id: &str) -> bool {
        self.primary_host.offline
            || self.primary_host.held.contains(id)
            || self.primary_host.detached.contains_key(id)
    }

    /// 【共享服务】【清空暂停标志】无参数，用户逐条处理完旧队列后恢复该会话的正常排队行为。
    pub(in crate::app) fn release_empty_queue(&mut self) {
        if self.active_backend_id == 0
            && self.queued_messages.is_empty()
            && let Some(id) = &self.transcript.session_id
        {
            self.primary_host.held.remove(id);
        }
    }
}
