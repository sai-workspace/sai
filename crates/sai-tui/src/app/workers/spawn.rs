//! 【子代理】【终端派发】合并角色、建立隔离工作树并注册后端及其槽位。
use std::collections::{HashSet, VecDeque};
use std::path::Path;
use std::time::Instant;

use crate::background::BackgroundTracker;
use crate::input::InputEditor;
use crate::transcript::Transcript;
use crate::worker::artifacts::{WorkerTimelineEvent, append_timeline_event};
use crate::worker::bot_spawn::BotSpawn;
use crate::worker::roles::{apply_role_prompt, resolve_role_preset};
use crate::worker::worktree::{create_worktree, remove_worktree};
use crate::worker::{WorkerPermissionPolicy, WorkerRpcResponse, resolve_acp_spec, worker_slot_key};

use super::super::session_slot::{SessionSlot, WorkerMeta};
use super::{App, QueuedMessage, SpawnWorkerParams};

impl App {
    /// 【子代理】【创建会话】按 params 分配新后端，将启动结果经 reply 返回给派发方。
    pub(super) fn handle_worker_spawn(
        &mut self,
        params: SpawnWorkerParams,
        reply: tokio::sync::oneshot::Sender<WorkerRpcResponse>,
    ) {
        // 1. 解析创建者会话并校验真实嵌套深度与并发存活 Worker 上限
        let parent_key = self.resolve_parent_session_key(params.parent_session_id.as_deref());
        let effective_caller_depth = params.caller_depth.max(self.slot_depth(&parent_key));
        let next_depth = effective_caller_depth.saturating_add(1);
        if next_depth > self.workers.max_depth {
            let _ = reply.send(WorkerRpcResponse::Err {
                message: format!(
                    "超过 Worker 最大嵌套派生深度限制（max_depth={}）",
                    self.workers.max_depth
                ),
            });
            return;
        }
        let alive_count = self.count_alive_workers();
        if alive_count >= self.workers.max_workers {
            let _ = reply.send(WorkerRpcResponse::Err {
                message: format!(
                    "存活 Worker 数量已达上限（max_workers={}），请先 close 已完成的 Worker",
                    self.workers.max_workers
                ),
            });
            return;
        }

        // 2. 若指定了 `--role`，解析角色模板并与显式 CLI 参数合并（显式参数优先）
        let role_preset = match params
            .role
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(role_name) => match resolve_role_preset(role_name, None) {
                Ok(preset) => Some(preset),
                Err(err) => {
                    let _ = reply.send(WorkerRpcResponse::Err { message: err });
                    return;
                }
            },
            None => None,
        };
        let eff_acp = params
            .acp
            .clone()
            .or_else(|| role_preset.as_ref().and_then(|r| r.acp.clone()));
        let eff_model = params
            .model
            .or_else(|| role_preset.as_ref().and_then(|r| r.model.clone()));
        let eff_effort = params
            .effort
            .or_else(|| role_preset.as_ref().and_then(|r| r.effort.clone()));
        let mut eff_mode = params
            .mode
            .or_else(|| role_preset.as_ref().and_then(|r| r.mode.clone()));
        let mut eff_permission = if params.readonly {
            WorkerPermissionPolicy::Readonly
        } else {
            params
                .permission
                .or_else(|| role_preset.as_ref().and_then(|r| r.permission))
                .unwrap_or(WorkerPermissionPolicy::Ask)
        };
        let eff_timeout = params
            .timeout_secs
            .or_else(|| role_preset.as_ref().and_then(|r| r.timeout_secs));
        let eff_oneshot = params.oneshot || role_preset.as_ref().is_some_and(|r| r.oneshot);
        let eff_worktree = params.worktree || role_preset.as_ref().is_some_and(|r| r.worktree);
        let eff_prompt = apply_role_prompt(
            role_preset
                .as_ref()
                .and_then(|r| r.system_prompt.as_deref()),
            params.prompt,
        );
        let eff_role = role_preset.as_ref().map(|r| r.name.clone());
        let eff_group = params
            .group
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        let mut eff_scope = params
            .scope
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);

        // 3. 解析 ACP 协议预设并分配唯一 Worker 标识
        let resolved_acp = resolve_acp_spec(eff_acp.as_deref(), &self.workers.default_acp_cmd);
        // 【个人助手】【受限派发】合并角色之后、创建工作树之前核对权限和配额
        let reservation = if let Some(guard) = params.guard {
            let alive = self
                .collect_worker_summaries(false)
                .iter()
                .filter(|w| {
                    w.parent_session_id == parent_key
                        && !matches!(w.status.as_str(), "closed" | "disconnected")
                })
                .count();
            match BotSpawn::reserve(
                guard,
                alive,
                &resolved_acp,
                params.acp.as_deref(),
                params.permission,
                role_preset.as_ref().and_then(|r| r.permission),
                params.readonly,
                eff_mode.as_deref(),
                eff_worktree,
            ) {
                Ok(reservation) => {
                    eff_permission = reservation.permission;
                    eff_mode = Some(reservation.mode(resolved_acp.is_builtin).into());
                    Some(reservation)
                }
                Err(err) => {
                    let _ = reply.send(WorkerRpcResponse::Err {
                        message: err.to_string(),
                    });
                    return;
                }
            }
        } else {
            None
        };
        let (worker_id, default_name) = self.workers.alloc_worker_id();
        let worker_name = params
            .name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .or_else(|| eff_role.as_ref().map(|r| format!("{r}-{worker_id}")))
            .unwrap_or(default_name);
        let slot_key = worker_slot_key(&worker_id);

        // 4. 若启用 `--worktree`，创建独立 Git Worktree 分支并切换 Worker 工作目录
        let (worktree_handle, mut effective_cwd) = if eff_worktree {
            match create_worktree(Path::new(&params.cwd), &worker_id, &worker_name) {
                Ok(handle) => {
                    let wt_cwd = handle.worktree_path.to_string_lossy().into_owned();
                    (Some(handle), wt_cwd)
                }
                Err(err) => {
                    let _ = reply.send(WorkerRpcResponse::Err {
                        message: format!("初始化隔离 Worktree 失败: {err:#}"),
                    });
                    return;
                }
            }
        } else {
            (None, params.cwd.clone())
        };

        let mut launch = self.workers.builtin_launch.clone();
        launch.default_bot_id = None;
        if let Some(grant) = &reservation {
            match grant.apply(
                &mut launch,
                &params.cwd,
                eff_scope.as_deref(),
                worktree_handle.as_ref(),
            ) {
                Ok(root) => {
                    eff_scope = Some(root.clone());
                    effective_cwd = root;
                }
                Err(err) => {
                    if let Some(tree) = worktree_handle {
                        remove_worktree(&tree);
                    }
                    let _ = reply.send(WorkerRpcResponse::Err {
                        message: err.to_string(),
                    });
                    return;
                }
            }
        }
        // 5. 拉起独立后端（内置内核进程内启动，外部 ACP 子进程隔离拉起；失败时回滚 worktree）
        let spawn_result = if resolved_acp.is_builtin {
            let parent_for_launch = (!parent_key.trim().is_empty()).then(|| parent_key.clone());
            self.workers.spawn_builtin_backend(
                effective_cwd.clone(),
                slot_key.clone(),
                parent_for_launch,
                launch,
                next_depth,
            )
        } else {
            self.workers.spawn_backend(
                resolved_acp.program,
                resolved_acp.args,
                resolved_acp.env,
                reservation.is_none(),
                resolved_acp.label.clone(),
                resolved_acp.raw_cmd.clone(),
                effective_cwd.clone(),
                slot_key.clone(),
                next_depth,
            )
        };
        let backend_id = match spawn_result {
            Ok(id) => id,
            Err(err) => {
                if let Some(handle) = worktree_handle {
                    remove_worktree(&handle);
                }
                let _ = reply.send(WorkerRpcResponse::Err {
                    message: format!("启动 Worker 后端失败: {err}"),
                });
                return;
            }
        };

        if let Some(slot) = reservation {
            slot.commit();
        }
        // 6. 在并行会话池中建立独立 Worker 槽位（首条任务排队等待 SessionReady 与模型配置生效）
        let mut queued_messages = VecDeque::new();
        let has_initial_prompt = eff_prompt.as_deref().is_some_and(|p| !p.trim().is_empty());
        if let Some(text) = eff_prompt.filter(|p| !p.trim().is_empty()) {
            queued_messages.push_back(QueuedMessage {
                text,
                images: Vec::new(),
                already_displayed: false,
                from_user: false,
            });
        }
        let fallback_model = eff_model
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| "—".into());
        let meta = WorkerMeta {
            worker_id: worker_id.clone(),
            slot_key: slot_key.clone(),
            name: worker_name.clone(),
            parent_session_id: parent_key.clone(),
            acp_label: resolved_acp.label,
            acp_cmd: resolved_acp.raw_cmd,
            role: eff_role.clone(),
            group: eff_group.clone(),
            scope: eff_scope,
            requested_model: eff_model.filter(|s| !s.trim().is_empty()),
            requested_effort: eff_effort.filter(|s| !s.trim().is_empty()),
            requested_mode: eff_mode.filter(|s| !s.trim().is_empty()),
            permission_policy: eff_permission,
            timeout_secs: eff_timeout,
            oneshot: eff_oneshot,
            depth: next_depth,
            pending_config_acks: 0,
            closed: false,
            turns_completed: 0,
            consumed_turn: 0,
            turn_started_at: has_initial_prompt.then(Instant::now),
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
        let mut transcript = Transcript::new();
        transcript.title = Some(worker_name.clone());
        let slot = SessionSlot {
            session_id: String::new(),
            backend_id,
            worker: Some(meta),
            worktree: worktree_handle,
            active_bot: None,
            cwd: effective_cwd,
            transcript: transcript.into(),
            editor: InputEditor::new(),
            shell: None,
            pending_images: Vec::new(),
            image_seq: 0,
            config_options: Vec::new(),
            modes: Vec::new(),
            current_mode: "default".into(),
            fallback_model_name: fallback_model,
            background: BackgroundTracker::default(),
            subagents: self.subagents.fresh_with_same_root(),
            todo_call_ids: HashSet::new(),
            todo_bar_expanded: !self.todos_compact,
            busy: false,
            queued_messages,
            in_flight_prompts: Vec::new(),
            async_turn_last_event: None,
            async_turn_saw_usage: false,
            connecting: true,
            pending_resume: None,
            scroll: 0,
            auto_follow: true,
            permission: None,
            elicitation: None,
            current_goal: None,
            has_unread_done: false,
            last_activity_at: Instant::now(),
            updated_at: chrono::Utc::now().to_rfc3339(),
        };
        self.parallel_sessions.insert(slot_key.clone(), slot);
        append_timeline_event(
            &self.workers.runs_root,
            &WorkerTimelineEvent {
                ts: chrono::Utc::now().to_rfc3339(),
                run_id: self.workers.run_id.clone(),
                event: "spawn".into(),
                worker_id: worker_id.clone(),
                name: worker_name.clone(),
                parent_session_id: parent_key,
                group: eff_group,
                role: eff_role,
                duration_ms: None,
                exit_reason: None,
                detail: None,
            },
        );
        self.toast(format!("已创建 Worker：{worker_name} ({worker_id})"), false);

        if params.wait {
            self.workers
                .wait_replies
                .entry(worker_id)
                .or_default()
                .push(reply);
        } else {
            let summary = self.worker_summary_for_key(&slot_key, false).map(Box::new);
            let _ = reply.send(WorkerRpcResponse::Ok {
                message: format!("已创建 Worker {worker_id} ({worker_name})"),
                worker: summary,
                workers: Vec::new(),
                reply: None,
                capabilities: None,
            });
        }
    }
}
