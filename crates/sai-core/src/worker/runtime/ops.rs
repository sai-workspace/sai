//! 【Worker 编排】【运行时操作命令】承载 `send`/`wait`/`merge`/`cancel`/`close`、
//! 人工权限审批答复与全量优雅停机，保持 `actor.rs` 精简清晰。

use std::time::{Duration, Instant};

use tokio::sync::oneshot;

use crate::acp::AcpCommand;
use crate::worker::worktree::{merge_worktree, remove_worktree};
use crate::worker::{WorkerRpcResponse, WorkerSummary};

use super::actor::WorkerActorState;
use super::state::PendingWaiter;

impl WorkerActorState {
    /// 【Worker 编排】【追加指令】向 target 发送 prompt，按 wait 与 timeout_secs 选择等待方式，通过 reply 返回结果
    pub(super) fn handle_send(
        &mut self,
        target: &str,
        prompt: String,
        timeout_secs: Option<u64>,
        wait: bool,
        reply: oneshot::Sender<WorkerRpcResponse>,
    ) {
        // 1. 【Worker 编排】【固定目标】编号失效时禁止回退到其他 Worker 的同名别名
        let resolved = self.resolve_target_id(target).filter(|id| {
            !WorkerSummary::is_reserved_id(target) || id.eq_ignore_ascii_case(target.trim())
        });
        let Some(wid) = resolved else {
            let _ = reply.send(WorkerRpcResponse::Err {
                message: format!("WORKER_CLOSED: Worker {target} 已关闭或不存在"),
            });
            return;
        };
        let Some(w) = self.workers.get_mut(&wid) else {
            return;
        };
        if !w.is_alive() {
            let _ = reply.send(WorkerRpcResponse::Err {
                message: format!(
                    "WORKER_CLOSED: Worker {} ({wid}) 已关闭，无法继续发送指令",
                    w.name
                ),
            });
            return;
        }
        if prompt.trim().is_empty() {
            let _ = reply.send(WorkerRpcResponse::Err {
                message: "Worker 消息不能为空".into(),
            });
            return;
        }
        if w.is_in_flight() {
            let _ = reply.send(WorkerRpcResponse::Err {
                message: format!(
                    "Worker `{}` ({wid}) 当前仍在执行中，请先等待完成或 cancel",
                    w.name
                ),
            });
            return;
        }
        let (Some(handle), Some(sid)) = (&w.handle, w.session_id.clone()) else {
            let _ = reply.send(WorkerRpcResponse::Err {
                message: format!("Worker `{}` ({wid}) 尚未完成会话握手", w.name),
            });
            return;
        };
        // 2. 【Worker 编排】【重置回合】保留会话与工具权限，清除上一轮的结束状态
        if let Some(t) = timeout_secs {
            w.timeout_secs = Some(t);
        }
        self.next_prompt_id = self.next_prompt_id.wrapping_add(1).max(1);
        let prompt_id = self.next_prompt_id;
        w.active_prompt_id = Some(prompt_id);
        w.busy = true;
        w.status = "running".into();
        w.last_error = None;
        w.exit_reason = None;
        w.last_duration_ms = None;
        w.turn_started_at = Some(Instant::now());
        w.transcript.begin_turn();
        w.transcript.push_user(prompt.clone(), Vec::new());
        w.snapshot_dirty = true;
        handle.send(AcpCommand::Prompt {
            prompt_id,
            session_id: sid,
            text: prompt,
            images: Vec::new(),
        });
        let summary = w.to_summary(false);
        self.publish_snapshots();

        if wait {
            let secs = timeout_secs.or(summary.timeout_secs).unwrap_or(600).max(1);
            self.waiters.push(PendingWaiter {
                targets: vec![wid.clone()],
                single_target: Some(wid),
                deadline: Instant::now() + Duration::from_secs(secs),
                reply,
            });
        } else {
            let _ = reply.send(WorkerRpcResponse::Ok {
                message: format!(
                    "已向 Worker `{}` ({}) 发送任务",
                    summary.name, summary.worker_id
                ),
                worker: Some(Box::new(summary)),
                workers: Vec::new(),
                reply: None,
                capabilities: None,
            });
        }
    }

    /// 挂起等待指定 Worker 列表或分组全部完成。
    pub(super) fn handle_wait(
        &mut self,
        targets: Vec<String>,
        group: Option<String>,
        timeout_secs: Option<u64>,
        reply: oneshot::Sender<WorkerRpcResponse>,
    ) {
        let mut resolved_ids = Vec::new();
        if let Some(grp) = group.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            for id in &self.order {
                if let Some(w) = self.workers.get(id)
                    && w.group
                        .as_deref()
                        .is_some_and(|g| g.eq_ignore_ascii_case(grp))
                {
                    resolved_ids.push(id.clone());
                }
            }
        }
        for t in targets {
            if let Some(id) = self.resolve_target_id(&t)
                && !resolved_ids.contains(&id)
            {
                resolved_ids.push(id);
            }
        }
        if resolved_ids.is_empty() {
            let _ = reply.send(WorkerRpcResponse::Err {
                message: "未匹配到需要等待的目标 Worker 或分组".into(),
            });
            return;
        }
        let secs = timeout_secs.unwrap_or(600).max(1);
        let single_target = (resolved_ids.len() == 1).then(|| resolved_ids[0].clone());
        self.waiters.push(PendingWaiter {
            targets: resolved_ids,
            single_target,
            deadline: Instant::now() + Duration::from_secs(secs),
            reply,
        });
        self.flush_waiters();
    }

    /// 将隔离 Worktree Worker 的代码变更安全合并回源仓库。
    pub(super) fn handle_merge(
        &mut self,
        target: &str,
        squash: bool,
        keep: bool,
    ) -> WorkerRpcResponse {
        let Some(wid) = self.resolve_target_id(target) else {
            return WorkerRpcResponse::Err {
                message: format!("未找到 Worker: {target}"),
            };
        };
        let Some(w) = self.workers.get_mut(&wid) else {
            return WorkerRpcResponse::Err {
                message: format!("未找到 Worker: {target}"),
            };
        };
        if w.is_in_flight() {
            return WorkerRpcResponse::Err {
                message: format!(
                    "Worker `{}` ({wid}) 仍在运行中，请等待其完成后再合并",
                    w.name
                ),
            };
        }
        let Some(wt) = w.worktree.clone() else {
            return WorkerRpcResponse::Err {
                message: format!("Worker `{}` ({wid}) 未启用隔离 Worktree，无需合并", w.name),
            };
        };
        match merge_worktree(&wt, &w.name, squash) {
            Ok(msg) => {
                w.transcript.push_notice(msg.clone(), false);
                if !keep {
                    w.worktree = None;
                    remove_worktree(&wt);
                    w.changed_files.clear();
                    w.diff_stat = None;
                } else {
                    w.refresh_worktree_diff();
                }
                w.snapshot_dirty = true;
                let summary = w.to_summary(false);
                WorkerRpcResponse::Ok {
                    message: msg,
                    worker: Some(Box::new(summary)),
                    workers: Vec::new(),
                    reply: None,
                    capabilities: None,
                }
            }
            Err(err) => WorkerRpcResponse::Err {
                message: err.to_string(),
            },
        }
    }

    /// 取消指定运行中 Worker 的当前回合。
    pub(super) fn handle_cancel(&mut self, target: &str) -> WorkerRpcResponse {
        let Some(wid) = self.resolve_target_id(target) else {
            return WorkerRpcResponse::Err {
                message: format!("未找到 Worker: {target}"),
            };
        };
        if let Some(w) = self.workers.get_mut(&wid) {
            if let (Some(handle), Some(sid)) = (&w.handle, &w.session_id) {
                handle.send(AcpCommand::Cancel {
                    session_id: sid.clone(),
                });
            }
            w.busy = false;
            w.connecting = false;
            w.pending_prompt = None;
            w.active_prompt_id = None;
            w.pending_permission = None;
            w.permission_source = None;
            w.status = "cancelled".into();
            w.exit_reason = Some("cancelled".into());
            w.transcript.push_notice("已取消当前回合", false);
            w.snapshot_dirty = true;
            let summary = w.to_summary(false);
            WorkerRpcResponse::Ok {
                message: format!("已取消 Worker `{}` ({wid})", summary.name),
                worker: Some(Box::new(summary)),
                workers: Vec::new(),
                reply: None,
                capabilities: None,
            }
        } else {
            WorkerRpcResponse::Err {
                message: format!("未找到 Worker: {target}"),
            }
        }
    }

    /// 关闭单个或全部 Worker，停止底层后端并清理隔离 Worktree。
    pub(super) fn handle_close(&mut self, target: Option<&str>, all: bool) -> WorkerRpcResponse {
        let ids: Vec<String> = if all {
            self.order.clone()
        } else if let Some(t) = target {
            match self.resolve_target_id(t) {
                Some(id) => vec![id],
                None => {
                    return WorkerRpcResponse::Err {
                        message: format!("未找到 Worker: {t}"),
                    };
                }
            }
        } else {
            return WorkerRpcResponse::Err {
                message: "请指定目标 Worker 或传入 all=true".into(),
            };
        };

        let mut closed = 0usize;
        for id in ids {
            if let Some(mut w) = self.workers.remove(&id) {
                closed += 1;
                if let Some(handle) = w.handle.take() {
                    tokio::spawn(async move {
                        handle.shutdown().await;
                    });
                }
                if let Some(wt) = w.worktree.take() {
                    remove_worktree(&wt);
                }
            }
            self.order.retain(|x| x != &id);
        }
        WorkerRpcResponse::Ok {
            message: format!("已关闭 {closed} 个 Worker"),
            worker: None,
            workers: Vec::new(),
            reply: None,
            capabilities: None,
        }
    }

    /// 【子会话】【认领审批】按 worker_id、rpc_id 和选项 option_id 认领待决申请，返回是否已投递。
    pub(super) fn handle_answer_permission(
        &mut self,
        worker_id: &str,
        rpc_id: serde_json::Value,
        option_id: Option<String>,
    ) -> bool {
        if let Some(w) = self.workers.get_mut(worker_id)
            && let Some(handle) = &w.handle
        {
            // 【子会话】【审批绑定】迟到的点击不得清除下一项审批
            let Some(req) = w
                .pending_permission
                .as_ref()
                .filter(|req| req.rpc_id == rpc_id)
            else {
                return false;
            };
            let choice = req
                .options
                .iter()
                .find(|opt| Some(&opt.option_id) == option_id.as_ref());
            if option_id.is_some() && choice.is_none() {
                return false;
            }
            let Some(rpc_id) = w.permission_source.take() else {
                return false;
            };
            let approved = choice.is_some_and(|opt| opt.kind.starts_with("allow"));
            let label = if approved {
                "人工已批准权限请求"
            } else {
                "人工已拒绝权限请求"
            };
            w.pending_permission = None;
            if w.busy {
                w.status = "running".into();
            }
            w.transcript.push_notice(label, !approved);
            w.snapshot_dirty = true;
            handle.send(AcpCommand::AnswerPermission { rpc_id, option_id });
        } else {
            return false;
        }
        self.publish_snapshots();
        true
    }

    /// 退出前优雅关闭全部托管 Worker 与清理隔离 Worktree。
    pub(super) async fn shutdown_all(&mut self) {
        for (_, mut w) in self.workers.drain() {
            if let Some(handle) = w.handle.take() {
                handle.shutdown().await;
            }
            if let Some(wt) = w.worktree.take() {
                remove_worktree(&wt);
            }
        }
        self.order.clear();
        for waiter in self.waiters.drain(..) {
            let _ = waiter.reply.send(WorkerRpcResponse::Err {
                message: "Worker 运行时已关闭".into(),
            });
        }
    }
}
