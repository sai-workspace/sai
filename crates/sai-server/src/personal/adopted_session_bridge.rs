//! 【Personal Agent】【活跃普通/ACP 会话纳管适配器】实现 `SessionRegistryBridge`，
//! 负责将 `SessionHub` 中任意在线会话（`builtin` / `agy` / `codex` / `claude`，无论运行中、待输入或待审批）
//! 纳管为受控 Worker（`wa-*`），并监听其回合完成、错误与权限审批事件异步回推父 Bot。

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use sai_core::acp::{AcpEvent, PermissionOption, PermissionRequest};
use sai_core::kernel::personal::{
    build_worker_protocol_instruction, extract_bot_id_from_session_key,
};
use sai_core::worker::runtime::{
    DetachedWorkerTransfer, SessionRegistryBridge, WorkerRuntimeEvent,
};
use sai_core::worker::{
    LiveSessionBrief, WorkerPermissionPolicy, WorkerRpcRequest, WorkerRpcResponse, WorkerSummary,
};
use tokio::sync::broadcast;

use crate::hub::SessionHub;
use crate::protocol::stream::{ClientSessionCommand, ServerSessionEvent};

use super::worker_bridge::AdoptedSession;

/// `SessionHub` 与无头 `WorkerRuntime` 之间的会话注册与双向互转桥接适配器。
pub(super) struct HubSessionBridgeAdapter {
    pub(super) hub: Arc<SessionHub>,
    pub(super) adopted: Arc<Mutex<HashMap<String, AdoptedSession>>>,
    pub(super) protocol_injected_keys: Arc<Mutex<HashSet<(String, String)>>>,
    pub(super) next_adopted_seq: Arc<AtomicU64>,
    pub(super) events_tx: broadcast::Sender<WorkerRuntimeEvent>,
}

impl SessionRegistryBridge for HubSessionBridgeAdapter {
    fn list_live_sessions(&self) -> Vec<LiveSessionBrief> {
        let adopted_map: HashMap<String, String> = self
            .adopted
            .lock()
            .expect("adopted 锁中毒")
            .values()
            .map(|a| (a.session_id.clone(), a.worker_id.clone()))
            .collect();
        self.hub.list_live_session_briefs(&adopted_map)
    }

    fn attach_session(&self, request: WorkerRpcRequest) -> WorkerRpcResponse {
        let WorkerRpcRequest::Attach {
            session_id,
            parent_session_id,
            name,
            role,
            group,
            prompt,
            permission,
            readonly,
            ..
        } = request
        else {
            return WorkerRpcResponse::Err {
                message: "仅支持处理 Attach 请求".into(),
            };
        };

        let target_sid = session_id.trim().to_owned();
        let parent = parent_session_id.unwrap_or_default();
        // 1. 校验自环与静默提权护栏
        if !parent.is_empty() && parent.eq_ignore_ascii_case(&target_sid) {
            return WorkerRpcResponse::Err {
                message: "不能将自身会话纳管为自己的 Worker（防止自环回调）".into(),
            };
        }
        let eff_perm = if readonly {
            WorkerPermissionPolicy::Readonly
        } else {
            permission.unwrap_or(WorkerPermissionPolicy::Ask)
        };
        if eff_perm == WorkerPermissionPolicy::Auto {
            return WorkerRpcResponse::Err {
                message: "安全护栏：纳管已有普通会话时禁止静默启用 permission=auto，请使用 ask 或 readonly".into(),
            };
        }
        let Some((backend, cwd, title, _running, _is_bot)) =
            self.hub.inspect_live_session(&target_sid)
        else {
            return WorkerRpcResponse::Err {
                message: format!("未找到在线活跃会话 `{target_sid}`"),
            };
        };
        let detail = self.hub.inspect_live_session_detail(&target_sid);
        let (initial_status, initial_model, initial_reply, initial_perm) = match detail {
            Some(d) => {
                let status = match d.activity.as_str() {
                    "waiting_decision" => "waiting_permission",
                    "running" => "running",
                    "error" => "error",
                    _ => "idle",
                };
                (
                    status.to_owned(),
                    d.model.unwrap_or_default(),
                    d.latest_reply,
                    d.pending_permission_id,
                )
            }
            None => ("idle".to_owned(), String::new(), None, None),
        };

        // 2. 防止重复纳管并分配独立 Worker ID
        let mut guard = self.adopted.lock().expect("adopted 锁中毒");
        if let Some(existing) = guard
            .values()
            .find(|a| a.session_id.eq_ignore_ascii_case(&target_sid))
        {
            return WorkerRpcResponse::Err {
                message: format!(
                    "会话 `{target_sid}` 已被纳管为 Worker {} ({})",
                    existing.worker_id, existing.name
                ),
            };
        }
        let seq = self.next_adopted_seq.fetch_add(1, Ordering::Relaxed);
        let worker_id = format!("wa-{seq}");
        let worker_name = name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .or_else(|| (!title.trim().is_empty()).then_some(title))
            .unwrap_or_else(|| format!("session-{seq}"));
        let initial_prompt_trimmed = prompt.as_deref().map(str::trim).filter(|s| !s.is_empty());
        let parent_bot_id = extract_bot_id_from_session_key(&parent);
        let should_inject_protocol = parent_bot_id.as_ref().is_some_and(|bid| {
            self.protocol_injected_keys
                .lock()
                .expect("protocol_injected_keys 锁中毒")
                .insert((target_sid.clone(), bid.clone()))
        });
        let is_running_external = initial_status == "running" && backend != "builtin";

        // 2.5 普通会话转为 Worker 时准备一次性 <worker-protocol> 规范：
        //     - 若空闲/内置内核或附带初始指令，在 attach 瞬间立刻一次性注入；
        //     - 若为正在运行中的外部 ACP（如 agy/codex）且无新指令，暂挂待当前回合结束或下次 Send 时自动补发，避免并发拒收。
        let (immediate_prompt, deferred_protocol) =
            if should_inject_protocol && let Some(bid) = parent_bot_id.as_deref() {
                match initial_prompt_trimmed {
                    Some(p) => {
                        let proto = build_worker_protocol_instruction(
                            bid,
                            &worker_id,
                            &worker_name,
                            &backend,
                            role.as_deref(),
                            false,
                        );
                        (Some(format!("{proto}\n\n{p}")), None)
                    }
                    None if is_running_external => {
                        let proto = build_worker_protocol_instruction(
                            bid,
                            &worker_id,
                            &worker_name,
                            &backend,
                            role.as_deref(),
                            true,
                        );
                        (None, Some(proto))
                    }
                    None => {
                        let proto = build_worker_protocol_instruction(
                            bid,
                            &worker_id,
                            &worker_name,
                            &backend,
                            role.as_deref(),
                            true,
                        );
                        (Some(proto), None)
                    }
                }
            } else {
                (initial_prompt_trimmed.map(ToOwned::to_owned), None)
            };

        let entry = AdoptedSession {
            worker_id: worker_id.clone(),
            session_id: target_sid.clone(),
            parent_session_id: parent.clone(),
            name: worker_name.clone(),
            backend: backend.clone(),
            cwd: cwd.clone(),
            role: role.clone(),
            group: group.clone(),
            permission: eff_perm,
            turns_completed: 0,
            last_reply: initial_reply.clone(),
            pending_permission: initial_perm.map(|id| (id, serde_json::Value::Null)),
            pending_protocol: deferred_protocol,
        };
        guard.insert(worker_id.clone(), entry);
        drop(guard);

        // 3. 订阅该活跃会话的事件广播，将后续回合完成与待权限审批异步回调给父 Bot
        if let Some(mut rx) = self.hub.subscribe_session_events(&target_sid) {
            let adopted_ref = Arc::clone(&self.adopted);
            let hub_ref = Arc::clone(&self.hub);
            let ev_tx = self.events_tx.clone();
            let wid_c = worker_id.clone();
            let sid_c = target_sid.clone();
            let parent_c = parent.clone();
            let name_c = worker_name.clone();
            tokio::spawn(async move {
                let mut acc = String::new();
                while let Ok(ev) = rx.recv().await {
                    let still_adopted = adopted_ref
                        .lock()
                        .map(|g| g.contains_key(&wid_c))
                        .unwrap_or(false);
                    if !still_adopted {
                        break;
                    }
                    match ev {
                        ServerSessionEvent::AgentMessageChunk { text } => acc.push_str(&text),
                        ServerSessionEvent::PermissionRequested { request } => {
                            if let Ok(mut g) = adopted_ref.lock()
                                && let Some(a) = g.get_mut(&wid_c)
                            {
                                a.pending_permission =
                                    Some((request.request_id.clone(), request.rpc_id.clone()));
                            }
                            let core_req = PermissionRequest {
                                rpc_id: request.rpc_id,
                                session_id: request.session_id,
                                tool_call_id: request.tool_call_id,
                                title: request.title,
                                kind: request.kind,
                                raw_input: request.raw_input,
                                options: request
                                    .options
                                    .into_iter()
                                    .map(|o| PermissionOption {
                                        option_id: o.option_id,
                                        name: o.name,
                                        kind: o.kind,
                                    })
                                    .collect(),
                                audit_escalation: None,
                            };
                            let _ = ev_tx.send(WorkerRuntimeEvent::PermissionRequested {
                                worker_id: wid_c.clone(),
                                request: Box::new(core_req),
                            });
                        }
                        ServerSessionEvent::PermissionResolved { .. } => {
                            if let Ok(mut g) = adopted_ref.lock()
                                && let Some(a) = g.get_mut(&wid_c)
                            {
                                a.pending_permission = None;
                            }
                        }
                        ServerSessionEvent::PromptFinished { stop_reason, .. } => {
                            let summary = std::mem::take(&mut acc);
                            let deferred_proto = if let Ok(mut g) = adopted_ref.lock()
                                && let Some(a) = g.get_mut(&wid_c)
                            {
                                a.turns_completed += 1;
                                a.pending_permission = None;
                                a.last_reply = Some(summary.clone());
                                a.pending_protocol.take()
                            } else {
                                None
                            };
                            if let Some(proto) = deferred_proto {
                                let _ = hub_ref.dispatch_command(
                                    &sid_c,
                                    ClientSessionCommand::Prompt {
                                        text: proto,
                                        images: Vec::new(),
                                        steer: false,
                                    },
                                );
                            }
                            let _ = ev_tx.send(WorkerRuntimeEvent::TurnFinished {
                                worker_id: wid_c.clone(),
                                parent_session_id: parent_c.clone(),
                                name: name_c.clone(),
                                status: stop_reason,
                                summary,
                                error: None,
                                changed_files: Vec::new(),
                                diff_stat: None,
                                artifact_path: None,
                            });
                        }
                        ServerSessionEvent::Error { message } => {
                            let _ = ev_tx.send(WorkerRuntimeEvent::TurnFinished {
                                worker_id: wid_c.clone(),
                                parent_session_id: parent_c.clone(),
                                name: name_c.clone(),
                                status: "error".into(),
                                summary: String::new(),
                                error: Some(message),
                                changed_files: Vec::new(),
                                diff_stat: None,
                                artifact_path: None,
                            });
                        }
                        _ => {}
                    }
                }
            });
        }

        // 4. 在普通会话转为 Worker 的瞬间，立即派发合并后的初始任务或独立 <worker-protocol> 规范
        let mut final_status = initial_status;
        if let Some(text) = immediate_prompt {
            let _ = self.hub.dispatch_command(
                &target_sid,
                ClientSessionCommand::Prompt {
                    text,
                    images: Vec::new(),
                    steer: true,
                },
            );
            final_status = "running".into();
        }

        WorkerRpcResponse::Ok {
            message: format!(
                "已将活跃会话 `{target_sid}` ({backend}) 纳管为 Worker `{worker_name}` ({worker_id})"
            ),
            worker: Some(Box::new(WorkerSummary {
                worker_id,
                name: worker_name,
                status: final_status,
                acp: backend.clone(),
                acp_cmd: backend,
                model: initial_model,
                cwd,
                parent_session_id: parent,
                session_id: Some(target_sid),
                permission: eff_perm,
                oneshot: false,
                depth: 1,
                turns_completed: 0,
                role,
                group,
                scope: None,
                worktree_branch: None,
                worktree_path: None,
                timeout_secs: None,
                duration_ms: None,
                tool_calls_count: 0,
                changed_files: Vec::new(),
                diff_stat: None,
                exit_reason: None,
                artifact_path: None,
                last_reply: initial_reply,
                last_error: None,
            })),
            workers: Vec::new(),
            reply: None,
            capabilities: None,
        }
    }

    fn register_detached_session(
        &self,
        transfer: DetachedWorkerTransfer,
    ) -> Result<String, String> {
        let wid = transfer.worker_id.clone();
        let name = transfer.name.clone();
        let wt_note = transfer
            .worktree_branch
            .as_deref()
            .map(|b| format!("（保留 Worktree 分支 {b}）"))
            .unwrap_or_default();
        let sid = self.hub.register_detached_worker_session(transfer);
        Ok(format!(
            "Worker `{name}` ({wid}) 已脱离编排并转为独立交互会话 `{sid}`{wt_note}"
        ))
    }

    fn forward_detached_event(&self, session_id: &str, event: &AcpEvent) {
        self.hub.ingest_detached_worker_event(session_id, event);
    }
}
