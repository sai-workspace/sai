//! 【Worker 编排】【合并、中断与回收】负责隔离 Worktree 的代码归并（`merge`）、
//! 运行中 Worker 的中断（`cancel`）以及单个/全部 Worker 的优雅关闭、Worktree 清理与屏障唤醒（`close`）。

use crate::acp::AcpCommand;
use crate::worker::WorkerRpcResponse;
use crate::worker::worktree::{merge_worktree, remove_worktree};

use super::App;

impl App {
    /// 【Worker 编排】【归并隔离 Worktree】将隔离工作树的改动合并回源仓库，默认合并后清理关闭 Worker。
    ///
    /// 参数:
    /// - `target`: Worker ID 或名称
    /// - `squash`: 是否以 `--squash` 暂存方式合入
    /// - `keep`: 是否在合并后保留 Worker 与 worktree
    ///
    /// 返回:
    /// - 结构化 RPC 响应
    pub(super) fn handle_worker_merge(
        &mut self,
        target: &str,
        squash: bool,
        keep: bool,
    ) -> WorkerRpcResponse {
        let Some(slot_key) = self.find_worker_slot_key(target) else {
            return WorkerRpcResponse::Err {
                message: format!("未找到 Worker: {target}"),
            };
        };
        let (name, worktree) = if self.active_slot_key().as_deref() == Some(slot_key.as_str()) {
            match &self.active_worker {
                Some(w) => (w.name.clone(), self.active_worktree.clone()),
                None => {
                    return WorkerRpcResponse::Err {
                        message: format!("未找到 Worker: {target}"),
                    };
                }
            }
        } else if let Some(slot) = self.parallel_sessions.get(&slot_key)
            && let Some(w) = &slot.worker
        {
            (w.name.clone(), slot.worktree.clone())
        } else {
            return WorkerRpcResponse::Err {
                message: format!("未找到 Worker: {target}"),
            };
        };

        let Some(handle) = worktree else {
            return WorkerRpcResponse::Err {
                message: format!("Worker `{name}` 未启用 --worktree 隔离工作区，无需 merge"),
            };
        };

        match merge_worktree(&handle, &name, squash) {
            Ok(msg) => {
                if !keep {
                    self.close_single_worker(&slot_key, true);
                }
                self.toast(format!("已合并 Worker [{name}] 的 worktree 变更"), false);
                WorkerRpcResponse::Ok {
                    message: msg,
                    worker: keep
                        .then(|| self.worker_summary_for_key(&slot_key, false).map(Box::new))
                        .flatten(),
                    workers: Vec::new(),
                    reply: None,
                    capabilities: None,
                }
            }
            Err(err) => WorkerRpcResponse::Err {
                message: format!("{err:#}"),
            },
        }
    }

    /// 【Worker 编排】【中断任务】向指定 Worker 发送 `session/cancel` 并清理其待发队列。
    ///
    /// 参数:
    /// - `target`: Worker ID 或名称
    ///
    /// 返回:
    /// - 结构化 RPC 响应
    pub(super) fn cancel_worker(&mut self, target: &str) -> WorkerRpcResponse {
        let Some(slot_key) = self.find_worker_slot_key(target) else {
            return WorkerRpcResponse::Err {
                message: format!("未找到 Worker: {target}"),
            };
        };
        if self.active_slot_key().as_deref() == Some(slot_key.as_str()) {
            self.cancel_turn();
            if let Some(w) = &mut self.active_worker {
                w.exit_reason = Some("cancelled".into());
                w.turn_started_at = None;
                w.waiting_approval_since = None;
            }
            return WorkerRpcResponse::Ok {
                message: format!("已发送中断信号给 Worker {target}"),
                worker: self.worker_summary_for_key(&slot_key, false).map(Box::new),
                workers: Vec::new(),
                reply: None,
                capabilities: None,
            };
        }
        if let Some(slot) = self.parallel_sessions.get_mut(&slot_key) {
            slot.queued_messages.clear();
            let backend_id = slot.backend_id;
            let sid = slot.session_id.clone();
            if let Some(w) = &mut slot.worker {
                w.exit_reason = Some("cancelled".into());
                w.turn_started_at = None;
                w.waiting_approval_since = None;
            }
            if !sid.is_empty()
                && let Some(client) = self.client_for_backend(backend_id)
            {
                client.send(AcpCommand::Cancel { session_id: sid });
            }
            return WorkerRpcResponse::Ok {
                message: format!("已发送中断信号给 Worker {target}"),
                worker: self.worker_summary_for_key(&slot_key, false).map(Box::new),
                workers: Vec::new(),
                reply: None,
                capabilities: None,
            };
        }
        WorkerRpcResponse::Err {
            message: format!("未找到 Worker: {target}"),
        }
    }

    /// 【Worker 编排】【批量关闭】关闭指定或全部 Worker 并回收其独立后端与隔离 Worktree。
    ///
    /// 参数:
    /// - `target`: 可选目标 Worker ID 或名称
    /// - `all`: 是否关闭全部 Worker
    ///
    /// 返回:
    /// - 结构化 RPC 响应
    pub(super) fn close_workers(&mut self, target: Option<&str>, all: bool) -> WorkerRpcResponse {
        let keys: Vec<String> = if all {
            self.all_worker_slot_keys()
        } else if let Some(t) = target {
            match self.find_worker_slot_key(t) {
                Some(k) => vec![k],
                None => {
                    return WorkerRpcResponse::Err {
                        message: format!("未找到 Worker: {t}"),
                    };
                }
            }
        } else {
            return WorkerRpcResponse::Err {
                message: "请指定 Worker ID/名称或 --all".into(),
            };
        };

        let mut closed_ids = Vec::new();
        for key in keys {
            if let Some(wid) = self.close_single_worker(&key, true) {
                closed_ids.push(wid);
            }
        }
        if closed_ids.is_empty() {
            return WorkerRpcResponse::Ok {
                message: "当前没有可关闭的 Worker".into(),
                worker: None,
                workers: Vec::new(),
                reply: None,
                capabilities: None,
            };
        }
        let msg = format!("已关闭 Worker: {}", closed_ids.join(", "));
        self.toast(msg.clone(), false);
        WorkerRpcResponse::Ok {
            message: msg,
            worker: None,
            workers: Vec::new(),
            reply: None,
            capabilities: None,
        }
    }

    /// 关闭指定 Worker：独立后端（`backend_id > 0`）释放进程，共享主后端（`backend_id == 0`）仅中断该会话回合严禁关闭主连接；
    /// 按 `remove_slot` 决定移除槽位或保留只读记录，彻底移除时自动清理关联隔离 Git Worktree 并唤醒相关屏障等待者。
    ///
    /// 参数:
    /// - `slot_key`: Worker 槽位键（兼容 `worker:<id>` 与纳管后的原 `session_id`）
    /// - `remove_slot`: `true` 表示彻底移除；`false` 表示保留为只读已关闭记录（用于 `--oneshot`）
    ///
    /// 返回:
    /// - 成功处理的 `worker_id`
    pub(super) fn close_single_worker(
        &mut self,
        slot_key: &str,
        remove_slot: bool,
    ) -> Option<String> {
        let wid = self.slot_worker_id(slot_key)?;
        self.workers.resolve_waiters(
            &wid,
            WorkerRpcResponse::Err {
                message: format!("Worker {wid} 已在完成前关闭"),
            },
        );
        if self.active_slot_key().as_deref() == Some(slot_key) {
            let backend_id = self.active_backend_id;
            if backend_id != 0 {
                self.workers.close_backend(backend_id);
            } else if self.is_generating()
                && let Some(sid) = self.transcript.session_id.clone()
                && let Some(client) = self.client.as_ref()
            {
                client.send(AcpCommand::Cancel { session_id: sid });
            }
            let worktree_to_clean = if remove_slot {
                self.active_worktree.take()
            } else {
                None
            };
            if let Some(w) = &mut self.active_worker {
                w.closed = true;
                w.turn_started_at = None;
                w.waiting_approval_since = None;
            }
            if let Some(wt) = worktree_to_clean {
                remove_worktree(&wt);
            }
            self.busy = false;
            self.connecting = false;
            self.transcript.clear_compaction_preview();
            self.in_flight_prompts.clear();
            self.queued_messages.clear();
            self.permission = None;
            self.elicitation = None;
            if remove_slot {
                let fallback = self
                    .active_worker
                    .as_ref()
                    .map(|w| w.parent_session_id.clone())
                    .filter(|p| !p.is_empty() && self.parallel_sessions.contains_key(p))
                    .or_else(|| {
                        self.parallel_sessions
                            .iter()
                            .find(|(_, s)| s.worker.is_none())
                            .map(|(k, _)| k.clone())
                    });
                self.active_worker = None;
                self.active_backend_id = 0;
                self.active_worktree = None;
                if let Some(target_key) = fallback
                    && let Some(slot) = self.parallel_sessions.remove(&target_key)
                {
                    self.restore_session_slot(slot);
                }
            }
            self.check_barrier_waiters();
            return Some(wid);
        }

        if remove_slot {
            if let Some(mut slot) = self.parallel_sessions.remove(slot_key) {
                if slot.backend_id != 0 {
                    self.workers.close_backend(slot.backend_id);
                } else if slot.is_generating()
                    && !slot.session_id.is_empty()
                    && let Some(client) = self.client.as_ref()
                {
                    client.send(AcpCommand::Cancel {
                        session_id: slot.session_id.clone(),
                    });
                }
                if let Some(wt) = slot.worktree.take() {
                    remove_worktree(&wt);
                }
                self.check_barrier_waiters();
                return Some(wid);
            }
        } else if let Some(slot) = self.parallel_sessions.get_mut(slot_key) {
            let backend_id = slot.backend_id;
            let cancel_sid =
                (backend_id == 0 && slot.is_generating() && !slot.session_id.is_empty())
                    .then(|| slot.session_id.clone());
            if let Some(w) = &mut slot.worker {
                w.closed = true;
                w.turn_started_at = None;
                w.waiting_approval_since = None;
            }
            slot.busy = false;
            slot.connecting = false;
            slot.transcript.clear_compaction_preview();
            slot.in_flight_prompts.clear();
            slot.queued_messages.clear();
            slot.permission = None;
            slot.elicitation = None;
            if backend_id != 0 {
                self.workers.close_backend(backend_id);
            } else if let Some(sid) = cancel_sid
                && let Some(client) = self.client.as_ref()
            {
                client.send(AcpCommand::Cancel { session_id: sid });
            }
            self.check_barrier_waiters();
            return Some(wid);
        }
        None
    }
}
