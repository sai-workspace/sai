//! 【共享服务】【接管与回放】处理 `TurnJoined`、`WorkerSnapshots` 与跨端已决请求清理，
//! 确保非订阅端只恢复界面状态，不重发工具、不重复提交输入、不重置共享模式或模型。

use std::time::Instant;

use serde_json::Value;

use sai_core::worker::runtime::WorkerDetailSnapshot;

use super::super::{App, ElicitationState, InFlightPrompt, QueuedMessage, SessionSlot};

/// 【共享服务】【回合路由】判断在途记录是否仅用于登记外部已加入回合，不对应本地发送的消息。
///
/// 参数:
/// - `prompt`: 在途 Prompt 记录
///
/// 返回:
/// - 属于服务端全局 `TurnJoined` 登记占位记录时返回 `true`
pub(in crate::app) fn is_joined_prompt(prompt: &InFlightPrompt) -> bool {
    prompt.user_entry_id.is_none()
        && prompt.message.already_displayed
        && prompt.message.text.is_empty()
        && prompt.message.images.is_empty()
        && !prompt.message.from_user
}

/// 【共享服务】【占位消息】构造外端已加入回合的占位在途记录，不对应新的用户气泡或待发载荷。
///
/// 参数:
/// - `prompt_id`: 服务端全局回合编号
///
/// 返回:
/// - 标记为已显示且内容为空的合成在途记录
fn joined_prompt(prompt_id: u64) -> InFlightPrompt {
    InFlightPrompt {
        id: prompt_id,
        message: QueuedMessage {
            text: String::new(),
            images: Vec::new(),
            already_displayed: true,
            from_user: false,
        },
        user_entry_id: None,
        was_concurrent: false,
    }
}

/// 【共享服务】【登记前台回合】把服务端 `TurnJoined` 的全局 prompt_id 登记到前台在途列表。
///
/// 参数:
/// - `slot`: 目标后台会话槽位
/// - `prompt_id`: 服务端全局回合编号
///
/// 返回:
/// - 新增在途记录时返回 `true`，编号重复或无效时返回 `false`
pub(in crate::app) fn register_joined_prompt_in_slot(
    slot: &mut SessionSlot,
    prompt_id: u64,
) -> bool {
    if prompt_id == 0 {
        return false;
    }
    if slot.in_flight_prompts.iter().any(|p| p.id == prompt_id) {
        slot.busy = true;
        return false;
    }
    let was_idle = !slot.busy && slot.in_flight_prompts.is_empty();
    if was_idle && slot.transcript.turn_started.is_none() {
        slot.transcript.begin_turn();
    }
    slot.in_flight_prompts.push(joined_prompt(prompt_id));
    slot.busy = true;
    slot.async_turn_last_event = None;
    slot.async_turn_saw_usage = false;
    slot.has_unread_done = false;
    slot.last_activity_at = Instant::now();
    slot.updated_at = chrono::Utc::now().to_rfc3339();
    if let Some(w) = &mut slot.worker {
        w.turn_started_at.get_or_insert_with(Instant::now);
    }
    true
}

impl App {
    /// 【共享服务】【登记前台回合】把服务端 `TurnJoined` 的全局 prompt_id 登记到当前前台会话。
    ///
    /// 参数:
    /// - `prompt_id`: 服务端全局回合编号
    ///
    /// 返回:
    /// - 新增在途记录时返回 `true`，编号重复或无效时返回 `false`
    pub(in crate::app) fn register_foreground_joined_prompt(&mut self, prompt_id: u64) -> bool {
        if prompt_id == 0 {
            return false;
        }
        if self.in_flight_prompts.iter().any(|p| p.id == prompt_id) {
            self.busy = true;
            return false;
        }
        let was_idle = !self.busy && self.in_flight_prompts.is_empty();
        if was_idle && self.transcript.turn_started.is_none() {
            self.transcript.begin_turn();
        }
        self.in_flight_prompts.push(joined_prompt(prompt_id));
        self.busy = true;
        self.async_turn_last_event = None;
        self.async_turn_saw_usage = false;
        self.auto_follow = true;
        if let Some(w) = &mut self.active_worker {
            w.turn_started_at.get_or_insert_with(Instant::now);
        }
        self.sync_wechat_state();
        true
    }

    /// 【共享服务】【加入回合】按会话归属将 `TurnJoined` 路由到前台或后台槽位，不重新提交输入。
    ///
    /// 参数:
    /// - `session_id`: 回合所属 ACP 会话编号
    /// - `prompt_id`: 服务端全局回合编号
    pub(in crate::app) fn handle_turn_joined(&mut self, session_id: String, prompt_id: u64) {
        let is_fg = self.active_backend_id == 0
            && (self.transcript.session_id.as_deref() == Some(session_id.as_str())
                || (self.connecting
                    && self.pending_resume.as_deref() == Some(session_id.as_str())));
        if is_fg {
            self.register_foreground_joined_prompt(prompt_id);
            return;
        }
        if let Some(slot) = self.parallel_sessions.get_mut(&session_id)
            && (slot.session_id.is_empty() || slot.session_id == session_id)
        {
            register_joined_prompt_in_slot(slot, prompt_id);
        }
    }

    /// 【共享服务】【拒绝加入回合】前台外部占位回合被拒绝时只移除该占位记录，避免把空消息回退到待发队列。
    ///
    /// 参数:
    /// - `prompt_id`: 被拒绝的外部全局回合编号
    ///
    /// 返回:
    /// - 移除后仍有其他在途回合时返回 `true`（调用方不再执行本地拒绝回滚）；否则返回 `false`
    pub(in crate::app) fn take_foreground_joined_rejected(&mut self, prompt_id: u64) -> bool {
        let Some(pos) = self
            .in_flight_prompts
            .iter()
            .position(|p| p.id == prompt_id && is_joined_prompt(p))
        else {
            return false;
        };
        self.in_flight_prompts.remove(pos);
        self.busy = !self.in_flight_prompts.is_empty();
        if self.busy {
            self.sync_wechat_state();
            return true;
        }
        false
    }

    /// 【共享服务】【同步子任务】将 `WorkerSnapshots` 写入共享状态并更新已打开子标签，不触发额外回报。
    ///
    /// 参数:
    /// - `session_id`: 快照所属父会话编号
    /// - `workers`: 该父会话下的 Worker 详情快照列表
    pub(in crate::app) fn handle_worker_snapshots(
        &mut self,
        session_id: String,
        workers: Vec<WorkerDetailSnapshot>,
    ) {
        self.sync_shared_workers(session_id, workers);
    }

    /// 【共享服务】【清理已决审批与表单】按 `session_id` 与 `rpc_id` 精确关闭前台及后台槽位中已由其他端裁决的卡片。
    ///
    /// 参数:
    /// - `session_id`: 已决请求所属会话编号
    /// - `rpc_id`: 已决请求的外部唯一编号
    pub(in crate::app) fn handle_primary_permission_resolved(
        &mut self,
        session_id: &str,
        rpc_id: &Value,
    ) {
        self.refresh_review_count();
        let mut foreground_changed = false;
        if self
            .permission
            .as_ref()
            .is_some_and(|(req, _)| req.session_id == session_id && &req.rpc_id == rpc_id)
        {
            self.permission = None;
            self.permission_detail_scroll = 0;
            foreground_changed = true;
        }
        if clear_resolved_elicitation(&mut self.elicitation, session_id, rpc_id) {
            foreground_changed = true;
        }
        for slot in self.parallel_sessions.values_mut() {
            let mut changed = false;
            if slot
                .permission
                .as_ref()
                .is_some_and(|(req, _)| req.session_id == session_id && &req.rpc_id == rpc_id)
            {
                slot.permission = None;
                changed = true;
            }
            if clear_resolved_elicitation(&mut slot.elicitation, session_id, rpc_id) {
                changed = true;
            }
            if changed {
                slot.last_activity_at = Instant::now();
                slot.updated_at = chrono::Utc::now().to_rfc3339();
            }
        }
        if foreground_changed {
            self.sync_wechat_state();
        }
    }
}

/// 【共享服务】【清理已决表单】按会话 session_id 和请求 rpc_id 关闭匹配的 elicitation，返回是否关闭。
/// 另一端已认领不等于取消或完成工具，时间线等内核返回真实结果再更新。
pub(in crate::app) fn clear_resolved_elicitation(
    elicitation: &mut Option<ElicitationState>,
    session_id: &str,
    rpc_id: &Value,
) -> bool {
    elicitation
        .take_if(|state| state.req.session_id == session_id && &state.req.rpc_id == rpc_id)
        .is_some()
}
