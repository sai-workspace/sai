//! 【Personal Agent】【活跃普通/ACP 会话纳管适配器】实现 `SessionRegistryBridge`，
//! 负责将 `SessionHub` 中任意在线会话（`builtin` / `agy` / `codex` / `claude`，无论运行中、待输入或待审批）
//! 纳管为受控 Worker（`wa-*`），并监听其回合完成、错误与权限审批事件异步回推父 Bot。

use std::collections::{HashMap, HashSet, VecDeque};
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

/// 单个已纳管会话保留的 Bot 近期指令指纹上限（用于区分 Bot 下发与用户直接接管）。
const MAX_BOT_SENT_PROMPTS: usize = 16;
/// 回报父 Bot 时最多附带的近期用户直接接管消息条数。
const MAX_RECENT_HUMAN_MESSAGES: usize = 5;
/// 单条用户接管消息最大保留字符数。
const MAX_HUMAN_MESSAGE_CHARS: usize = 400;

/// 已由某父会话通过 `attach` 纳管为 Worker 的 `SessionHub` 活跃会话记录。
#[derive(Debug, Clone)]
pub(super) struct AdoptedSession {
    pub(super) worker_id: String,
    pub(super) session_id: String,
    pub(super) parent_session_id: String,
    pub(super) name: String,
    pub(super) backend: String,
    pub(super) cwd: String,
    pub(super) role: Option<String>,
    pub(super) group: Option<String>,
    pub(super) permission: WorkerPermissionPolicy,
    pub(super) turns_completed: usize,
    pub(super) last_reply: Option<String>,
    /// 若该已纳管会话当前处于待权限审批态，记录 `(request_id, rpc_id)` 供 `answer_permission` 转发
    pub(super) pending_permission: Option<(String, serde_json::Value)>,
    /// 若纳管时外部 ACP 正在运行中暂无法并发发消息，暂存待回合结束或下次 `Send` 时一次性注入的 `<worker-protocol>` 规范
    pub(super) pending_protocol: Option<String>,
    /// 由父 Bot 主动下发的提示词指纹队列，用于过滤 `ServerSessionEvent::UserMessage` 回显
    pub(super) bot_sent_prompts: VecDeque<String>,
    /// 从接受派发到回合结束都计入并行数，包括宿主尚未上报运行状态的间隙
    pub(super) dispatched: bool,
    /// 本轮最近一次匹配消化的 Bot 指令指纹（防止外部 ACP 二次回放 `UserMessageChunk` 误判为人工接管）
    pub(super) last_bot_prompt: Option<String>,
    /// 用户直接在该 Worker 会话发出的近期人工接管消息（已脱敏与裁剪）
    pub(super) recent_human_messages: VecDeque<String>,
}

impl AdoptedSession {
    /// 登记一条由父 Bot 主动下发给该纳管会话的指令，避免被误记为用户自行接管消息。
    ///
    /// 参数:
    /// - `raw`: 实际派发的原始指令文本（可含 `<worker-protocol>` 前缀）
    pub(super) fn record_bot_prompt(&mut self, raw: &str) {
        self.dispatched = true;
        let Some(norm) = normalize_human_message(raw, &[]) else {
            return;
        };
        if self.bot_sent_prompts.len() >= MAX_BOT_SENT_PROMPTS {
            self.bot_sent_prompts.pop_front();
        }
        self.bot_sent_prompts.push_back(norm);
    }

    /// 观测到一条 `ServerSessionEvent::UserMessage`：过滤 Bot 指令与回显，仅保留真实用户接管发言。
    ///
    /// 参数:
    /// - `raw`: 收到的用户消息正文
    /// - `image_labels`: 可选附带图片标签列表
    pub(super) fn observe_user_message(&mut self, raw: &str, image_labels: &[String]) {
        let Some(display) = normalize_human_message(raw, image_labels) else {
            return;
        };
        // 1. 若命中 Bot 下发队列或本轮刚消化的 Bot 指令回显，不记为人工接管
        if let Some(pos) = self.bot_sent_prompts.iter().position(|p| p == &display) {
            self.bot_sent_prompts.remove(pos);
            self.last_bot_prompt = Some(display);
            return;
        }
        if self.last_bot_prompt.as_deref() == Some(display.as_str()) {
            return;
        }
        // 2. 对真实人工接管消息执行凭据脱敏、长度裁剪及相邻重复去重
        let redacted = sai_core::kernel::personal::redact_secrets(&display);
        let mut clipped: String = redacted.chars().take(MAX_HUMAN_MESSAGE_CHARS).collect();
        if redacted.chars().count() > MAX_HUMAN_MESSAGE_CHARS {
            clipped.push_str("...");
        }
        if self.recent_human_messages.back().map(String::as_str) == Some(clipped.as_str()) {
            return;
        }
        if self.recent_human_messages.len() >= MAX_RECENT_HUMAN_MESSAGES {
            self.recent_human_messages.pop_front();
        }
        self.recent_human_messages.push_back(clipped);
    }

    /// 取出并清空当前累积的近期用户接管消息（用于中期汇报或异常中断上报）。
    pub(super) fn take_recent_human_messages(&mut self) -> Vec<String> {
        self.recent_human_messages.drain(..).collect()
    }

    /// 回合收尾时重置本轮 Bot 回显记忆并取出近期用户接管消息。
    pub(super) fn finish_turn_and_take_human_messages(&mut self) -> Vec<String> {
        self.dispatched = false;
        self.pending_permission = None;
        self.last_bot_prompt = None;
        self.take_recent_human_messages()
    }
}

/// 剥离内部控制信封并规整用户消息文本，纯控制报文返回 `None`。
fn normalize_human_message(raw: &str, image_labels: &[String]) -> Option<String> {
    let mut rest = raw.trim();
    loop {
        if rest.starts_with("<worker-protocol")
            && let Some(end) = rest.find("</worker-protocol>")
        {
            rest = rest[end + "</worker-protocol>".len()..].trim();
            continue;
        }
        if rest.starts_with("<runtime-context")
            && let Some(end) = rest.find("</runtime-context>")
        {
            rest = rest[end + "</runtime-context>".len()..].trim();
            continue;
        }
        break;
    }
    let single = rest.split_whitespace().collect::<Vec<_>>().join(" ");
    if single.is_empty() {
        if image_labels.is_empty() {
            None
        } else {
            Some(format!("[附带图片: {}]", image_labels.join(", ")))
        }
    } else if image_labels.is_empty() {
        Some(single)
    } else {
        Some(format!("{single} [附带 {} 张图片]", image_labels.len()))
    }
}

/// `SessionHub` 与无头 `WorkerRuntime` 之间的会话注册与双向互转桥接适配器。
pub(super) struct HubSessionBridgeAdapter {
    pub(super) hub: Arc<SessionHub>,
    pub(super) adopted: Arc<Mutex<HashMap<String, AdoptedSession>>>,
    pub(super) protocol_injected_keys: Arc<Mutex<HashSet<(String, String)>>>,
    pub(super) next_adopted_seq: Arc<AtomicU64>,
    pub(super) events_tx: broadcast::Sender<WorkerRuntimeEvent>,
    pub(super) snapshot_version: Arc<AtomicU64>,
}

impl SessionRegistryBridge for HubSessionBridgeAdapter {
    /// 【子代理】【纳管计数】返回已接受派发、运行或等待审批的纳管会话数。
    fn running_adopted(&self) -> usize {
        let sessions: Vec<_> = self
            .adopted
            .lock()
            .expect("adopted 锁中毒")
            .values()
            .map(|a| {
                (
                    a.session_id.clone(),
                    a.dispatched || a.pending_permission.is_some(),
                )
            })
            .collect();
        sessions
            .into_iter()
            .filter(|(id, busy)| *busy || self.hub.inspect_live_session(id).is_some_and(|s| s.3))
            .count()
    }

    /// 【子代理】【纳管派发】按规范编号 target 向已纳管会话发送 prompt，返回同步投递结果。
    fn send_adopted(&self, target: &str, prompt: &str) -> Option<WorkerRpcResponse> {
        let mut guard = self.adopted.lock().expect("adopted 锁中毒");
        let session = guard.get_mut(target)?;
        let text = match &session.pending_protocol {
            Some(proto) => format!("{proto}\n\n{prompt}"),
            None => prompt.to_owned(),
        };
        // 1. 在释放锁前登记派发，后续请求和回显均可观察到同一状态
        if let Err(err) = self.hub.dispatch_command(
            &session.session_id,
            ClientSessionCommand::Prompt {
                text: text.clone(),
                images: Vec::new(),
                steer: true,
            },
        ) {
            return Some(WorkerRpcResponse::Err {
                message: format!("投递至纳管会话失败: {err}"),
            });
        }
        session.pending_protocol = None;
        session.record_bot_prompt(&text);
        Some(WorkerRpcResponse::Ok {
            message: format!("已向纳管会话 Worker `{}` ({target}) 投递指令", session.name),
            worker: None,
            workers: Vec::new(),
            reply: None,
            capabilities: None,
        })
    }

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
        // 【共享服务】【隔离会话】普通会话已有独立工具授权，不能经 Bot 纳管继承另一会话的模式或工作区
        if target_sid.starts_with("bot_")
            || self
                .hub
                .session_overview(&target_sid)
                .is_some_and(|s| s.host_kind.as_deref() == Some("app-server"))
        {
            return WorkerRpcResponse::Err {
                message: "共享会话和助手会话不能转为其他助手的子任务".into(),
            };
        }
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
        let progress = detail.as_ref().and_then(|d| d.progress.clone());
        let (initial_status, initial_model, initial_reply, initial_user_prompt, initial_perm) =
            match detail {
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
                        d.latest_user_prompt,
                        d.pending_permission_id,
                    )
                }
                None => ("idle".to_owned(), String::new(), None, None, None),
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

        let mut entry = AdoptedSession {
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
            bot_sent_prompts: VecDeque::new(),
            dispatched: false,
            last_bot_prompt: None,
            recent_human_messages: VecDeque::new(),
        };
        // 若纳管瞬间原会话正在执行一轮人工指令，先补采当前最新用户消息供本轮完工回报附带
        if initial_status == "running"
            && immediate_prompt.is_none()
            && let Some(up) = initial_user_prompt.as_deref()
        {
            entry.observe_user_message(up, &[]);
        }
        if let Some(text) = immediate_prompt.as_deref() {
            entry.record_bot_prompt(text);
        }
        guard.insert(worker_id.clone(), entry);
        drop(guard);
        self.snapshot_version.fetch_add(1, Ordering::AcqRel);

        // 3. 订阅该活跃会话的事件广播，将后续回合完成与待权限审批异步回调给父 Bot
        if let Some(mut rx) = self.hub.subscribe_session_events(&target_sid) {
            let adopted_ref = Arc::clone(&self.adopted);
            let hub_ref = Arc::clone(&self.hub);
            let ev_tx = self.events_tx.clone();
            let ver_ref = Arc::clone(&self.snapshot_version);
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
                    ver_ref.fetch_add(1, Ordering::AcqRel);
                    match ev {
                        ServerSessionEvent::UserMessage { text, image_labels } => {
                            if let Ok(mut g) = adopted_ref.lock()
                                && let Some(a) = g.get_mut(&wid_c)
                            {
                                a.observe_user_message(&text, &image_labels);
                            }
                        }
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
                            let (deferred_proto, recent_user_messages) = if let Ok(mut g) =
                                adopted_ref.lock()
                                && let Some(a) = g.get_mut(&wid_c)
                            {
                                a.turns_completed += 1;
                                a.last_reply = Some(summary.clone());
                                let msgs = a.finish_turn_and_take_human_messages();
                                let proto = a.pending_protocol.take();
                                if let Some(p) = proto.as_deref() {
                                    a.record_bot_prompt(p);
                                }
                                (proto, msgs)
                            } else {
                                (None, Vec::new())
                            };
                            if let Some(proto) = deferred_proto
                                && hub_ref
                                    .dispatch_command(
                                        &sid_c,
                                        ClientSessionCommand::Prompt {
                                            text: proto.clone(),
                                            images: Vec::new(),
                                            steer: false,
                                        },
                                    )
                                    .is_err()
                                && let Ok(mut g) = adopted_ref.lock()
                                && let Some(a) = g.get_mut(&wid_c)
                            {
                                a.dispatched = false;
                                a.pending_protocol = Some(proto);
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
                                recent_user_messages,
                            });
                        }
                        ServerSessionEvent::Error { message } => {
                            let recent_user_messages = adopted_ref
                                .lock()
                                .ok()
                                .and_then(|mut g| {
                                    g.get_mut(&wid_c)
                                        .map(AdoptedSession::finish_turn_and_take_human_messages)
                                })
                                .unwrap_or_default();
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
                                recent_user_messages,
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
            if let Err(err) = self.hub.dispatch_command(
                &target_sid,
                ClientSessionCommand::Prompt {
                    text: text.clone(),
                    images: Vec::new(),
                    steer: true,
                },
            ) {
                // 【子代理】【纳管重试】只发送协议时保留纳管关系，实际任务失败则回滚纳管
                let mut guard = self.adopted.lock().expect("adopted 锁中毒");
                if initial_prompt_trimmed.is_some() {
                    guard.remove(&worker_id);
                    if should_inject_protocol && let Some(bid) = parent_bot_id {
                        self.protocol_injected_keys
                            .lock()
                            .expect("protocol_injected_keys 锁中毒")
                            .remove(&(target_sid.clone(), bid));
                    }
                    return WorkerRpcResponse::Err {
                        message: format!("投递至纳管会话失败: {err}"),
                    };
                }
                if let Some(entry) = guard.get_mut(&worker_id) {
                    entry.dispatched = false;
                    entry.pending_protocol = Some(text);
                }
            } else {
                final_status = "running".into();
            }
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
                progress,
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

/// 合并已纳管普通/ACP 会话与 `WorkerRuntime` 派生 Worker 的并发 `Wait` 响应。
pub(super) fn merge_wait_responses(
    a: WorkerRpcResponse,
    r: WorkerRpcResponse,
) -> WorkerRpcResponse {
    match (a, r) {
        (
            WorkerRpcResponse::Ok {
                message: m1,
                worker: w1,
                mut workers,
                reply: r1,
                ..
            },
            WorkerRpcResponse::Ok {
                message: m2,
                worker: w2,
                workers: more,
                reply: r2,
                ..
            },
        ) => {
            if workers.is_empty()
                && let Some(single) = w1
            {
                workers.push(*single);
            }
            if more.is_empty() {
                if let Some(single) = w2 {
                    workers.push(*single);
                }
            } else {
                workers.extend(more);
            }
            let single = (workers.len() == 1).then(|| Box::new(workers[0].clone()));
            WorkerRpcResponse::Ok {
                message: format!("{m1}；{m2}"),
                worker: single,
                workers,
                reply: r1.or(r2),
                capabilities: None,
            }
        }
        (WorkerRpcResponse::Err { message }, _) | (_, WorkerRpcResponse::Err { message }) => {
            WorkerRpcResponse::Err { message }
        }
        (other, _) => other,
    }
}
