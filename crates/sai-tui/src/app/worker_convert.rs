//! 【Worker 编排】【会话与 Worker 双向转换】实现普通会话纳管为 Worker（`attach`）
//! 与运行中 Worker 脱离编排转为独立普通会话（`detach`）。

use std::time::Instant;

use tokio::sync::oneshot;

use crate::transcript::short_id;
use crate::worker::artifacts::{WorkerTimelineEvent, append_timeline_event};
use crate::worker::roles::{apply_role_prompt, resolve_role_preset};
use crate::worker::{WorkerPermissionPolicy, WorkerRpcResponse, parse_worker_slot_key};

use super::session_slot::WorkerMeta;
use super::{App, QueuedMessage};

/// 将已有普通会话纳管为 Worker 的结构化参数（统一服务于 CLI RPC 与 TUI `/worker attach`）。
pub(super) struct AttachSessionParams {
    pub target_session: String,
    pub parent_session_id: Option<String>,
    pub name: Option<String>,
    pub role: Option<String>,
    pub group: Option<String>,
    pub prompt: Option<String>,
    pub permission: Option<WorkerPermissionPolicy>,
    pub readonly: bool,
    pub scope: Option<String>,
    pub timeout_secs: Option<u64>,
    pub oneshot: bool,
    pub wait: bool,
    pub caller_depth: usize,
    /// `true` 表示来自 Agent CLI 控制端口（拦截静默 `--permission auto`），`false` 表示 TUI 用户显式触发
    pub from_cli: bool,
}

impl App {
    /// 【Worker 编排】【纳管普通会话为 Worker】校验目标、环路、深度配额与权限护栏后原地升级为 Worker。
    ///
    /// 参数:
    /// - `params`: 纳管参数（含目标会话、父会话、角色、权限、可选指令与来源标记）
    /// - `reply`: 可选 CLI RPC 回复通道（开启 `--wait` 时挂起等待本轮结束）
    ///
    /// 返回:
    /// - 同步完成时的结构化 `WorkerRpcResponse`（若已挂起 `--wait` 则返回中间状态供调用方忽略）
    pub(super) fn handle_worker_attach(
        &mut self,
        params: AttachSessionParams,
        reply: Option<oneshot::Sender<WorkerRpcResponse>>,
    ) -> WorkerRpcResponse {
        let send_err = |msg: String, tx: Option<oneshot::Sender<WorkerRpcResponse>>| {
            let resp = WorkerRpcResponse::Err { message: msg };
            if let Some(ch) = tx {
                let _ = ch.send(resp.clone());
            }
            resp
        };

        // 1. 解析并校验目标普通会话（必须已加载、已就绪且尚未成为 Worker）
        let target_key = match self.resolve_live_slot_key(&params.target_session) {
            Ok(k) => k,
            Err(err) => return send_err(err, reply),
        };
        let target_is_fg = self.active_slot_key().as_deref() == Some(target_key.as_str());
        let (target_session_id, target_backend_id, target_busy, target_connecting, target_title) =
            if target_is_fg {
                if let Some(w) = &self.active_worker {
                    return send_err(
                        format!(
                            "会话 #{} 已是 Worker {} ({})，无需重复纳管",
                            short_id(&target_key),
                            w.worker_id,
                            w.name
                        ),
                        reply,
                    );
                }
                (
                    self.transcript.session_id.clone().unwrap_or_default(),
                    self.active_backend_id,
                    self.is_generating(),
                    self.connecting,
                    self.transcript.title.clone(),
                )
            } else if let Some(slot) = self.parallel_sessions.get(&target_key) {
                if let Some(w) = &slot.worker {
                    return send_err(
                        format!(
                            "会话 #{} 已是 Worker {} ({})，无需重复纳管",
                            short_id(&target_key),
                            w.worker_id,
                            w.name
                        ),
                        reply,
                    );
                }
                (
                    slot.session_id.clone(),
                    slot.backend_id,
                    slot.is_generating(),
                    slot.connecting,
                    slot.transcript.title().map(str::to_owned),
                )
            } else {
                return send_err(format!("未找到目标会话: {}", params.target_session), reply);
            };

        if target_connecting || target_session_id.is_empty() {
            return send_err(
                "目标会话尚在初始化连接中，请待会话就绪后再纳管为 Worker".into(),
                reply,
            );
        }

        // 2. 解析并校验归属父会话，执行自环与祖先环检测
        let parent_key = match params
            .parent_session_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(explicit) => match self.resolve_live_slot_key(explicit) {
                Ok(k) => k,
                Err(err) => return send_err(format!("无法解析父会话 `{explicit}`: {err}"), reply),
            },
            None => self.resolve_parent_session_key(None),
        };
        if parent_key.is_empty() || !self.is_slot_key_in_use(&parent_key, None) {
            return send_err(
                "无法确定归属父会话，请通过 --parent <父会话ID> 显式指定".into(),
                reply,
            );
        }
        if target_key == parent_key {
            return send_err(
                "不能将会话纳管为自身的 Worker（会形成自环回调）；请指定另一个父会话".into(),
                reply,
            );
        }
        if self.is_ancestor_or_self(&target_key, &parent_key) {
            return send_err(
                "检测到循环依赖：目标会话已是指定父会话的祖先，禁止形成环状 Worker 拓扑".into(),
                reply,
            );
        }

        // 3. 校验并发配额与含子孙子树在内的最大嵌套深度
        let alive_count = self.count_alive_workers();
        if alive_count >= self.workers.max_workers {
            return send_err(
                format!(
                    "存活 Worker 数量已达上限（max_workers={}），请先 close 或 detach 现有 Worker",
                    self.workers.max_workers
                ),
                reply,
            );
        }
        let parent_depth = self.slot_depth(&parent_key);
        let effective_parent_depth = if params.from_cli {
            parent_depth.max(params.caller_depth)
        } else {
            parent_depth
        };
        let next_depth = effective_parent_depth.saturating_add(1);
        let subtree_offset = self.max_descendant_depth_offset(&target_key);
        if next_depth.saturating_add(subtree_offset) > self.workers.max_depth {
            return send_err(
                format!(
                    "超过 Worker 最大嵌套派生深度限制（max_depth={}，纳管后子树深度将达 {}）",
                    self.workers.max_depth,
                    next_depth.saturating_add(subtree_offset)
                ),
                reply,
            );
        }

        // 4. 合并角色预设并执行 CLI 权限安全护栏（禁止 Agent 静默开启 auto 接管已有普通会话）
        let role_preset = match params
            .role
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(role_name) => match resolve_role_preset(role_name, None) {
                Ok(preset) => Some(preset),
                Err(err) => return send_err(err, reply),
            },
            None => None,
        };
        let eff_permission = if params.readonly {
            WorkerPermissionPolicy::Readonly
        } else {
            params
                .permission
                .or_else(|| role_preset.as_ref().and_then(|r| r.permission))
                .unwrap_or(WorkerPermissionPolicy::Ask)
        };
        if params.from_cli && eff_permission == WorkerPermissionPolicy::Auto {
            return send_err(
                "安全护栏：Agent 通过 CLI 纳管已有普通会话时禁止静默启用 --permission auto；请改用 ask / readonly，或在 TUI 中使用 /worker attach 显式授权".into(),
                reply,
            );
        }
        let eff_timeout = params
            .timeout_secs
            .or_else(|| role_preset.as_ref().and_then(|r| r.timeout_secs));
        let eff_oneshot = params.oneshot || role_preset.as_ref().is_some_and(|r| r.oneshot);
        let eff_prompt = apply_role_prompt(
            role_preset
                .as_ref()
                .and_then(|r| r.system_prompt.as_deref()),
            params.prompt,
        );
        let has_prompt = eff_prompt.as_deref().is_some_and(|p| !p.trim().is_empty());
        let eff_role = role_preset.as_ref().map(|r| r.name.clone());
        let eff_group = params
            .group
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        let eff_scope = params
            .scope
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);

        // 5. 校验热纳管与 --wait 组合边界，避免旧在途回合错误满足新任务等待
        if params.wait {
            if !has_prompt && !target_busy {
                return send_err(
                    "目标会话当前空闲且未提供 --prompt，无法使用 --wait 阻塞等待".into(),
                    reply,
                );
            }
            if has_prompt && target_busy {
                return send_err(
                    "目标会话正在执行未完成回合，暂不支持同时传入 --prompt 与 --wait；请先不带 --wait 纳管，或待当前回合结束后再发送指令".into(),
                    reply,
                );
            }
        }

        // 6. 分配 Worker ID 并原地写入 WorkerMeta（保留原 slot_key、transcript、backend_id 与 worktree）
        let (worker_id, default_name) = self.workers.alloc_worker_id();
        let worker_name = params
            .name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .or_else(|| {
                target_title
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned)
            })
            .or_else(|| eff_role.as_ref().map(|r| format!("{r}-{worker_id}")))
            .unwrap_or(default_name);
        let (acp_label, acp_cmd) = self.infer_slot_acp_info(target_backend_id);
        let meta = WorkerMeta {
            worker_id: worker_id.clone(),
            slot_key: target_key.clone(),
            name: worker_name.clone(),
            parent_session_id: parent_key.clone(),
            acp_label,
            acp_cmd,
            role: eff_role.clone(),
            group: eff_group.clone(),
            scope: eff_scope,
            requested_model: None,
            requested_effort: None,
            requested_mode: None,
            permission_policy: eff_permission,
            timeout_secs: eff_timeout,
            oneshot: eff_oneshot,
            depth: next_depth,
            pending_config_acks: 0,
            closed: false,
            turns_completed: 0,
            consumed_turn: 0,
            turn_started_at: (target_busy || has_prompt).then(Instant::now),
            last_duration_ms: None,
            tool_calls_count: 0,
            exit_reason: None,
            last_artifact_path: None,
            changed_files: Vec::new(),
            diff_stat: None,
            waiting_approval_since: None,
            approval_alerted: false,
            current_action: None,
            last_reply: None,
            last_error: None,
            recent_human_messages: Vec::new(),
        };
        if target_is_fg {
            self.active_worker = Some(meta);
        } else if let Some(slot) = self.parallel_sessions.get_mut(&target_key) {
            slot.worker = Some(meta);
        }
        self.recompute_subtree_depths(&target_key, next_depth);

        // 7. 若携带初始指令，按前台或后台队列链路立即派发或排队
        if let Some(text) = eff_prompt.filter(|p| !p.trim().is_empty()) {
            let msg = QueuedMessage {
                text,
                images: Vec::new(),
                already_displayed: false,
                from_user: false,
            };
            if target_is_fg {
                if self.is_generating() {
                    self.queued_messages.push_back(msg);
                } else {
                    self.dispatch_prompt(msg);
                }
            } else if let Some(slot) = self.parallel_sessions.get_mut(&target_key) {
                slot.queued_messages.push_back(msg);
                self.dispatch_background_queued_prompts();
            }
        }

        // 8. 记录协作树时间线事件、弹出提示并返回结果或挂起 --wait
        append_timeline_event(
            &self.workers.runs_root,
            &WorkerTimelineEvent {
                ts: chrono::Utc::now().to_rfc3339(),
                run_id: self.workers.run_id.clone(),
                event: "attach".into(),
                worker_id: worker_id.clone(),
                name: worker_name.clone(),
                parent_session_id: parent_key.clone(),
                group: eff_group,
                role: eff_role,
                duration_ms: None,
                exit_reason: None,
                detail: Some(format!("session_id={target_session_id}")),
            },
        );
        let parent_hint = self
            .slot_worker_id(&parent_key)
            .or_else(|| parse_worker_slot_key(&parent_key).map(ToOwned::to_owned))
            .unwrap_or_else(|| format!("#{}", short_id(&parent_key)));
        let msg = format!(
            "已将会话 #{} 纳管为 Worker {worker_id} ({worker_name})，归属父会话 {parent_hint}",
            short_id(&target_session_id)
        );
        self.toast(msg.clone(), false);

        if params.wait
            && let Some(ch) = reply
        {
            self.workers
                .wait_replies
                .entry(worker_id)
                .or_default()
                .push(ch);
            return WorkerRpcResponse::Ok {
                message: msg,
                worker: None,
                workers: Vec::new(),
                reply: None,
                capabilities: None,
            };
        }

        let summary = self
            .worker_summary_for_key(&target_key, false)
            .map(Box::new);
        let resp = WorkerRpcResponse::Ok {
            message: msg,
            worker: summary,
            workers: Vec::new(),
            reply: None,
            capabilities: None,
        };
        if let Some(ch) = reply {
            let _ = ch.send(resp.clone());
        }
        resp
    }

    /// 【Worker 编排】【脱离 Worker 转为普通会话】解除父子回调与护栏约束，保留完整对话、后端连接与隔离 Worktree。
    ///
    /// 参数:
    /// - `target`: 可选 Worker ID、名称或 `"current"`（为空时操作当前前台 Worker）
    ///
    /// 返回:
    /// - 结构化 `WorkerRpcResponse`
    pub(super) fn detach_worker_to_session(&mut self, target: Option<&str>) -> WorkerRpcResponse {
        // 1. 解析目标 Worker 槽位键
        let clean_target = target.map(str::trim).filter(|s| !s.is_empty());
        let old_key = match clean_target {
            None | Some("current" | ".") => {
                if self.active_worker.is_none() {
                    return WorkerRpcResponse::Err {
                        message: "当前前台会话不是 Worker，无法转为普通会话（可传入目标，如 /worker detach w-1）".into(),
                    };
                }
                match self.active_slot_key() {
                    Some(k) => k,
                    None => {
                        return WorkerRpcResponse::Err {
                            message: "当前前台 Worker 缺少有效槽位标识".into(),
                        };
                    }
                }
            }
            Some(t) => match self.find_worker_slot_key(t) {
                Some(k) => k,
                None => {
                    return WorkerRpcResponse::Err {
                        message: format!("未找到 Worker: {t}"),
                    };
                }
            },
        };

        let is_fg = self.active_slot_key().as_deref() == Some(old_key.as_str());
        let (
            wid,
            name,
            parent_key,
            group,
            role,
            backend_id,
            session_id,
            connecting,
            closed,
            worktree_branch,
        ) = if is_fg {
            let Some(w) = &self.active_worker else {
                return WorkerRpcResponse::Err {
                    message: "当前前台会话不是 Worker".into(),
                };
            };
            (
                w.worker_id.clone(),
                w.name.clone(),
                w.parent_session_id.clone(),
                w.group.clone(),
                w.role.clone(),
                self.active_backend_id,
                self.transcript.session_id.clone().unwrap_or_default(),
                self.connecting,
                w.closed,
                self.active_worktree.as_ref().map(|h| h.branch.clone()),
            )
        } else if let Some(slot) = self.parallel_sessions.get(&old_key)
            && let Some(w) = &slot.worker
        {
            (
                w.worker_id.clone(),
                w.name.clone(),
                w.parent_session_id.clone(),
                w.group.clone(),
                w.role.clone(),
                slot.backend_id,
                slot.session_id.clone(),
                slot.connecting,
                w.closed,
                slot.worktree.as_ref().map(|h| h.branch.clone()),
            )
        } else {
            return WorkerRpcResponse::Err {
                message: format!("未找到 Worker: {old_key}"),
            };
        };

        // 2. 拒绝已关闭只读记录或尚未握手完成的 Worker
        if closed {
            return WorkerRpcResponse::Err {
                message: format!("Worker {wid} ({name}) 已关闭（只读归档记录），无法转为普通会话"),
            };
        }
        if connecting || session_id.is_empty() {
            return WorkerRpcResponse::Err {
                message: format!(
                    "Worker {wid} ({name}) 尚在初始化连接中，请待会话就绪后再转为普通会话"
                ),
            };
        }

        // 3. 结算挂起的 --wait 等待者并清理尚未冲刷的合批回调条目
        self.workers.resolve_waiters(
            &wid,
            WorkerRpcResponse::Err {
                message: format!(
                    "Worker {wid} ({name}) 已转为普通会话（session_id={session_id}），不再作为 Worker 回传结果"
                ),
            },
        );
        self.workers.pending_batches.retain(|_, batch| {
            batch.entries.retain(|e| e.worker_id != wid);
            !batch.entries.is_empty()
        });

        // 4. 剥离 WorkerMeta，保留 transcript、backend_id、worktree、current_goal 及所有下级子 Worker
        if is_fg {
            if self
                .transcript
                .title
                .as_deref()
                .is_none_or(|t| t.trim().is_empty())
            {
                self.transcript.title = Some(name.clone());
            }
            self.active_worker = None;
        } else if let Some(slot) = self.parallel_sessions.get_mut(&old_key) {
            if slot
                .transcript
                .title
                .as_deref()
                .is_none_or(|t| t.trim().is_empty())
            {
                slot.transcript.title = Some(name.clone());
            }
            slot.worker = None;
        }

        // 5. 若原槽位键为 `worker:<id>`，原子迁移为稳定 `session_id` 并同步子 Worker 父引用
        let new_key = if old_key == session_id {
            old_key.clone()
        } else if !self.is_slot_key_in_use(&session_id, Some(&old_key)) {
            session_id.clone()
        } else {
            format!("session:{session_id}")
        };
        if new_key != old_key {
            self.rekey_slot(&old_key, &new_key, backend_id, is_fg);
        }

        // 6. 重算下级子树深度并唤醒受影响的 Fan-in 屏障等待者
        self.recompute_subtree_depths(&new_key, 0);
        let _ = self.check_barrier_waiters();

        // 7. 写入审计时间线并弹出反馈提示
        append_timeline_event(
            &self.workers.runs_root,
            &WorkerTimelineEvent {
                ts: chrono::Utc::now().to_rfc3339(),
                run_id: self.workers.run_id.clone(),
                event: "detach".into(),
                worker_id: wid.clone(),
                name: name.clone(),
                parent_session_id: parent_key,
                group,
                role,
                duration_ms: None,
                exit_reason: Some("detached".into()),
                detail: Some(format!("session_id={session_id}")),
            },
        );
        let wt_note = worktree_branch
            .as_deref()
            .map(|b| format!("（已保留隔离分支 {b}）"))
            .unwrap_or_default();
        let msg = format!(
            "Worker {wid} ({name}) 已转为独立普通会话 #{}{wt_note}",
            short_id(&session_id)
        );
        self.toast(msg.clone(), false);

        WorkerRpcResponse::Ok {
            message: msg,
            worker: None,
            workers: Vec::new(),
            reply: None,
            capabilities: None,
        }
    }
}
