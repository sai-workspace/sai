//! 【Worker 编排】【共享事件】处理 Worker 后端的 `TurnJoined`、`WorkerSnapshots`
//! 以及 `PermissionResolved` 对审批与提问表单的精确清理。

use serde_json::Value;

use sai_core::worker::runtime::WorkerDetailSnapshot;

use super::super::App;
use super::super::events::shared::{clear_resolved_elicitation, register_joined_prompt_in_slot};

impl App {
    /// 【Worker 编排】【清理已决请求】按后端归属精确关闭 Worker 前台或后台槽位中已由其他端裁决的审批与表单。
    ///
    /// 参数:
    /// - `slot_key`: Worker 槽位键
    /// - `is_fg`: 是否属于当前前台 Worker 会话
    /// - `session_id`: 已决请求所属会话编号
    /// - `rpc_id`: 已决请求的外部唯一编号
    pub(in crate::app) fn on_worker_permission_resolved(
        &mut self,
        slot_key: &str,
        is_fg: bool,
        session_id: &str,
        rpc_id: &Value,
    ) {
        self.refresh_review_count();
        if is_fg {
            let mut changed = false;
            if self
                .permission
                .as_ref()
                .is_some_and(|(req, _)| req.session_id == session_id && &req.rpc_id == rpc_id)
            {
                self.permission = None;
                self.permission_detail_scroll = 0;
                changed = true;
            }
            if clear_resolved_elicitation(&mut self.elicitation, session_id, rpc_id) {
                changed = true;
            }
            if changed {
                self.sync_wechat_state();
            }
        } else if let Some(slot) = self.parallel_sessions.get_mut(slot_key) {
            if slot
                .permission
                .as_ref()
                .is_some_and(|(req, _)| req.session_id == session_id && &req.rpc_id == rpc_id)
            {
                slot.permission = None;
            }
            let _ = clear_resolved_elicitation(&mut slot.elicitation, session_id, rpc_id);
        }
    }

    /// 【Worker 编排】【登记加入回合】将 Worker 后端收到的 `TurnJoined` 登记为在途占位记录，不重复提交输入或重置配置。
    ///
    /// 参数:
    /// - `slot_key`: Worker 槽位键
    /// - `is_fg`: 是否属于当前前台 Worker 会话
    /// - `session_id`: 回合所属 ACP 会话编号
    /// - `prompt_id`: 服务端全局回合编号
    pub(in crate::app) fn on_worker_turn_joined(
        &mut self,
        slot_key: &str,
        is_fg: bool,
        session_id: &str,
        prompt_id: u64,
    ) {
        if is_fg {
            let matches = self
                .transcript
                .session_id
                .as_deref()
                .is_none_or(|sid| session_id.is_empty() || sid == session_id);
            if matches {
                self.register_foreground_joined_prompt(prompt_id);
            }
        } else if let Some(slot) = self.parallel_sessions.get_mut(slot_key) {
            let matches = slot.session_id.is_empty()
                || session_id.is_empty()
                || slot.session_id == session_id;
            if matches {
                register_joined_prompt_in_slot(slot, prompt_id);
            }
        }
    }

    /// 【Worker 编排】【同步共享快照】将 Worker 后端收到的 `WorkerSnapshots` 写入共享状态，不触发额外回报或重放。
    ///
    /// 参数:
    /// - `session_id`: 快照所属父会话编号
    /// - `workers`: 该父会话下的 Worker 详情快照列表
    pub(in crate::app) fn on_worker_worker_snapshots(
        &mut self,
        session_id: String,
        workers: Vec<WorkerDetailSnapshot>,
    ) {
        self.sync_shared_workers(session_id, workers);
    }
}
