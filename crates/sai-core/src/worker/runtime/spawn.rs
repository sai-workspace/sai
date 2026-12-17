//! 【子代理】【启动】解析角色、工作区与权限后，创建并登记子代理后端。

use super::actor::WorkerActorState;
use super::state::{ManagedWorker, PendingWaiter};
use crate::acp::{AcpEvent, resolve_acp_spec};
use crate::kernel::personal::worker_quota::WorkerSlot;
use crate::kernel::personal::{
    BotPermissionMode, ENV_SAI_BOT_ID, ENV_SAI_WORKER_ID, ENV_SAI_WORKER_NAME,
    build_worker_protocol_instruction, extract_bot_id_from_session_key,
};
use crate::worker::artifacts::{WorkerTimelineEvent, append_timeline_event};
use crate::worker::bridge::SessionPermissions;
use crate::worker::roles::{apply_role_prompt, resolve_role_preset};
use crate::worker::worktree::{create_worktree_in_root, remove_worktree};
use crate::worker::{
    ENV_CALLER_SESSION, ENV_WORKER_DEPTH, WorkerPermissionPolicy, WorkerRpcResponse,
};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, oneshot};
impl WorkerActorState {
    /// 【Worker 编排】【派生新 Worker】校验配额、合并角色模板、可选创建 Worktree 并启动底层后端。
    pub(super) fn handle_spawn(
        &mut self,
        mut args: SpawnArgs,
        reply: oneshot::Sender<WorkerRpcResponse>,
    ) {
        // 1. 校验嵌套派生深度与并发存活上限
        let next_depth = args.caller_depth.saturating_add(1);
        if next_depth > self.max_depth {
            let _ = reply.send(WorkerRpcResponse::Err {
                message: format!(
                    "超过 Worker 最大嵌套派生深度限制（max_depth={}）",
                    self.max_depth
                ),
            });
            return;
        }
        if self.count_alive() >= self.max_workers {
            let _ = reply.send(WorkerRpcResponse::Err {
                message: format!(
                    "存活 Worker 数量已达上限（max_workers={}），请先 close 已完成的 Worker",
                    self.max_workers
                ),
            });
            return;
        }

        // 2. 解析角色模板并与显式参数合并（显式参数优先）
        let role_preset = match args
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
        let eff_acp = args
            .acp
            .clone()
            .or_else(|| role_preset.as_ref().and_then(|r| r.acp.clone()));
        let eff_model = args
            .model
            .or_else(|| role_preset.as_ref().and_then(|r| r.model.clone()));
        let eff_effort = args
            .effort
            .or_else(|| role_preset.as_ref().and_then(|r| r.effort.clone()));
        let mut eff_mode = args
            .mode
            .or_else(|| role_preset.as_ref().and_then(|r| r.mode.clone()));
        let eff_timeout = args
            .timeout_secs
            .or_else(|| role_preset.as_ref().and_then(|r| r.timeout_secs));
        let eff_oneshot = args.oneshot || role_preset.as_ref().is_some_and(|r| r.oneshot);
        let eff_worktree = args.worktree || role_preset.as_ref().is_some_and(|r| r.worktree);
        let role_policy = role_preset.as_ref().and_then(|r| r.permission);
        let requested = args.permission.or_else(|| {
            role_policy.filter(|policy| {
                args.guard.is_none()
                    || matches!(
                        policy,
                        WorkerPermissionPolicy::Readonly | WorkerPermissionPolicy::Deny
                    )
            })
        });
        let mut eff_permission = if args.readonly {
            WorkerPermissionPolicy::Readonly
        } else {
            requested.unwrap_or(WorkerPermissionPolicy::Ask)
        };
        let eff_prompt = apply_role_prompt(
            role_preset
                .as_ref()
                .and_then(|r| r.system_prompt.as_deref()),
            args.prompt,
        );

        // 3. 分配 ID、解析后端规格并按需创建隔离 Git Worktree
        self.next_worker_seq += 1;
        let worker_id = format!("w-{}", self.next_worker_seq);
        let worker_name = args
            .name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .or_else(|| {
                role_preset
                    .as_ref()
                    .map(|r| format!("{}-{}", r.name, self.next_worker_seq))
            })
            .unwrap_or_else(|| worker_id.clone());

        let spec = resolve_acp_spec(eff_acp.as_deref(), &self.default_acp_cmd);
        // 1. 【子代理】【继承权限】角色只能收紧主会话授权，模型参数不能开启自动批准
        if let Some(parent) = &args.permissions {
            use crate::kernel::agent::hooks::ExecutionMode;
            use WorkerPermissionPolicy::*;
            let readonly = args.readonly
                || parent.mode == ExecutionMode::Plan
                || matches!(role_policy, Some(Readonly | Deny))
                || role_preset
                    .as_ref()
                    .and_then(|r| r.mode.as_deref())
                    .and_then(ExecutionMode::parse)
                    == Some(ExecutionMode::Plan);
            if readonly && eff_worktree {
                let _ = reply.send(WorkerRpcResponse::Err {
                    message: "只读子代理不能新建工作树".into(),
                });
                return;
            }
            eff_mode = Some(
                if readonly {
                    "plan"
                } else {
                    parent.mode.as_str()
                }
                .into(),
            );
            eff_permission = if role_policy == Some(Deny) || (readonly && !spec.is_builtin) {
                Deny
            } else if readonly {
                Readonly
            } else {
                Ask
            };
        }
        if let Some(parent) = args.guard.as_ref() {
            let alive = self
                .workers
                .values()
                .filter(|w| {
                    w.is_alive() && Some(&w.parent_session_id) == args.parent_session_id.as_ref()
                })
                .count();
            if alive >= parent.max_concurrent_workers {
                let _ = reply.send(WorkerRpcResponse::Err {
                    message: "已达到当前 Bot 的并发上限".into(),
                });
                return;
            }
            // 【个人助手】【角色上限】先合并角色预设，再收紧权限，避免角色默认值覆盖父级限制
            if !spec.is_builtin
                && (parent.policy.mode != BotPermissionMode::FullAccess
                    || args.acp.as_deref() != Some(spec.raw_cmd.as_str()))
            {
                let _ = reply.send(WorkerRpcResponse::Err {
                    message: "该外部后端无法继承当前权限范围".into(),
                });
                return;
            }
            // 1. 【子会话】【权限边界】内核先执行继承的策略，剩余审批不能被通用 Auto 再次放行
            if eff_permission == WorkerPermissionPolicy::Auto {
                eff_permission = WorkerPermissionPolicy::Ask;
            }
            let readonly = parent.policy.mode == BotPermissionMode::ReadOnly
                || eff_permission == WorkerPermissionPolicy::Readonly
                || eff_mode.as_deref() == Some("plan");
            if readonly && eff_worktree {
                let _ = reply.send(WorkerRpcResponse::Err {
                    message: "只读子代理不能新建工作树".into(),
                });
                return;
            }
            if spec.is_builtin {
                let mode =
                    inherited_mode(parent.policy.mode, readonly, requested, eff_mode.as_deref());
                eff_mode = Some(
                    crate::kernel::personal::map_bot_permission_to_execution_mode(mode)
                        .as_str()
                        .into(),
                );
                if mode == BotPermissionMode::ReadOnly
                    && eff_permission != WorkerPermissionPolicy::Deny
                {
                    eff_permission = WorkerPermissionPolicy::Readonly;
                }
            } else {
                eff_mode = Some(if readonly { "plan" } else { "default" }.into());
            }
        }
        // 【个人助手】【预留配额】只有后端启动成功才计入当天派发次数
        let slot = match args.guard.as_deref().map(WorkerSlot::reserve).transpose() {
            Ok(slot) => slot,
            Err(error) => {
                let _ = reply.send(WorkerRpcResponse::Err {
                    message: format!("无法预留子代理名额：{error}"),
                });
                return;
            }
        };
        let worktree = if eff_worktree {
            match create_worktree_in_root(
                Path::new(&args.cwd),
                &self.worktrees_root,
                &worker_id,
                &worker_name,
            ) {
                Ok(wt) => Some(wt),
                Err(err) => {
                    let _ = reply.send(WorkerRpcResponse::Err {
                        message: format!("创建隔离 Worktree 失败: {err}"),
                    });
                    return;
                }
            }
        } else {
            None
        };
        let mut run_cwd = worktree
            .as_ref()
            .map(|wt| wt.worktree_path.to_string_lossy().into_owned())
            .unwrap_or_else(|| args.cwd.clone());

        // 4. 组装子后端启动配置与异步事件转发通道
        let mut child_launch = self.base_launch.clone();
        child_launch.ephemeral = true;
        child_launch.worker_allowed_kinds = args
            .permissions
            .filter(|_| spec.is_builtin && eff_mode.as_deref() != Some("plan"))
            .map(|parent| parent.allowed_kinds)
            .unwrap_or_default();
        child_launch.worker_bridge = Some(Arc::clone(&self.self_bridge));
        child_launch.worker_depth = next_depth;
        if let Some(parent) = args.guard.take() {
            let mut inherited = (*parent).clone();
            inherited.policy.mode = inherited_mode(
                parent.policy.mode,
                eff_mode.as_deref() == Some("plan"),
                requested,
                eff_mode.as_deref(),
            );
            // 【个人助手】【子代理范围】工作树属于当前子代理，禁止继承宿主的外发渠道和继续派生权限
            let mut root = PathBuf::from(&run_cwd);
            if let Some(scope) = &args.scope {
                let Ok(relative) = Path::new(scope).strip_prefix(&args.cwd) else {
                    if let Some(wt) = worktree {
                        remove_worktree(&wt);
                    }
                    let _ = reply.send(WorkerRpcResponse::Err {
                        message: "子代理范围无效".into(),
                    });
                    return;
                };
                root.push(relative);
            }
            // 1. 【子会话】【范围校验】用同一规范路径比较根目录与子目录，避免系统路径别名影响判断
            let base = crate::paths::canonicalize_clean(Path::new(&run_cwd));
            let target = crate::paths::canonicalize_clean(&root);
            let Some(root) = base.ok().zip(target.ok()).and_then(|(base, target)| {
                (target.is_dir() && target.starts_with(base)).then_some(target)
            }) else {
                if let Some(wt) = worktree {
                    remove_worktree(&wt);
                }
                let _ = reply.send(WorkerRpcResponse::Err {
                    message: "子代理工作目录无效".into(),
                });
                return;
            };
            run_cwd = root.to_string_lossy().into_owned();
            args.scope = Some(run_cwd.clone());
            inherited.workspaces = vec![root];
            inherited.policy.grants.clear();
            inherited.task_key.clear();
            // 2. 【子会话】【所有者委托】只继承本次交办来源，不继承档案管理权和临时审批
            inherited.bot_store = None;
            child_launch.worker_guard = Some(Arc::new(inherited));
            child_launch.default_bot_id = None;
            child_launch.worker_bridge = None;
            child_launch.im_runtime = None;
        }
        if let Some(m) = &eff_model {
            child_launch.model = Some(m.clone());
        }
        if let Some(mode_str) = &eff_mode
            && let Some(parsed) = crate::kernel::agent::hooks::ExecutionMode::parse(mode_str)
        {
            child_launch.default_mode = Some(parsed);
        }
        let parent_sid = args.parent_session_id.clone().unwrap_or_default();
        let parent_bot_id = extract_bot_id_from_session_key(&parent_sid);
        child_launch.parent_session_id =
            (!parent_sid.trim().is_empty()).then(|| parent_sid.clone());
        let mut extra_env = vec![
            (ENV_WORKER_DEPTH.to_string(), next_depth.to_string()),
            (ENV_CALLER_SESSION.to_string(), parent_sid.clone()),
            (ENV_SAI_WORKER_ID.to_string(), worker_id.clone()),
            (ENV_SAI_WORKER_NAME.to_string(), worker_name.clone()),
        ];
        if let Some(bid) = &parent_bot_id {
            extra_env.push((ENV_SAI_BOT_ID.to_string(), bid.clone()));
        }

        // 外部 ACP（如 agy / codex / claude）作为 Bot Worker 启动时一次性注入 sai CLI 通信规范
        let eff_prompt = if !spec.is_builtin
            && let Some(bid) = &parent_bot_id
        {
            match eff_prompt {
                Some(p) => {
                    let proto = build_worker_protocol_instruction(
                        bid,
                        &worker_id,
                        &worker_name,
                        &spec.label,
                        args.role.as_deref(),
                        false,
                    );
                    Some(format!("{proto}\n\n{p}"))
                }
                None => Some(build_worker_protocol_instruction(
                    bid,
                    &worker_id,
                    &worker_name,
                    &spec.label,
                    args.role.as_deref(),
                    true,
                )),
            }
        } else {
            eff_prompt
        };

        let (raw_ev_tx, mut raw_ev_rx) = mpsc::unbounded_channel::<AcpEvent>();
        let handle = match (self.backend_factory)(
            &spec,
            run_cwd.clone(),
            extra_env,
            child_launch,
            raw_ev_tx,
        ) {
            Ok(h) => h,
            Err(err) => {
                if let Some(wt) = worktree {
                    remove_worktree(&wt);
                }
                let _ = reply.send(WorkerRpcResponse::Err {
                    message: format!("启动 Worker 后端 `{}` 失败: {err}", spec.raw_cmd),
                });
                return;
            }
        };

        if let Some(slot) = slot {
            slot.commit();
        }
        let fwd_tx = self.backend_ev_tx.clone();
        let fwd_wid = worker_id.clone();
        tokio::spawn(async move {
            while let Some(ev) = raw_ev_rx.recv().await {
                if fwd_tx.send((fwd_wid.clone(), ev)).is_err() {
                    break;
                }
            }
        });

        let wait_enabled = args.wait && eff_prompt.is_some();
        let managed = ManagedWorker::new_starting(
            worker_id.clone(),
            worker_name.clone(),
            spec.label.clone(),
            spec.raw_cmd.clone(),
            run_cwd,
            parent_sid.clone(),
            eff_permission,
            eff_oneshot,
            next_depth,
            args.role.clone(),
            args.group.clone(),
            args.scope,
            worktree,
            eff_timeout,
            eff_prompt,
            eff_model,
            eff_effort,
            eff_mode,
            handle,
        );
        let summary = managed.to_summary(false);
        self.workers.insert(worker_id.clone(), managed);
        self.order.push(worker_id.clone());

        append_timeline_event(
            &self.runs_root,
            &WorkerTimelineEvent {
                ts: chrono::Utc::now().to_rfc3339(),
                run_id: self.run_id.clone(),
                event: "spawned".into(),
                worker_id: worker_id.clone(),
                name: worker_name.clone(),
                parent_session_id: parent_sid,
                group: args.group,
                role: args.role,
                duration_ms: None,
                exit_reason: None,
                detail: Some(spec.raw_cmd),
            },
        );
        self.publish_snapshots();

        if wait_enabled {
            let secs = eff_timeout.unwrap_or(600).max(1);
            self.waiters.push(PendingWaiter {
                targets: vec![worker_id.clone()],
                single_target: Some(worker_id),
                deadline: Instant::now() + Duration::from_secs(secs),
                reply,
            });
        } else {
            let _ = reply.send(WorkerRpcResponse::Ok {
                message: format!(
                    "已启动 Worker `{}` ({}) [{}]",
                    summary.name, summary.worker_id, summary.acp
                ),
                worker: Some(Box::new(summary)),
                workers: Vec::new(),
                reply: None,
                capabilities: None,
            });
        }
    }
}

/// `handle_spawn` 的聚合入参结构体，避免超长函数参数列表。
pub(super) struct SpawnArgs {
    pub(super) permissions: Option<SessionPermissions>,
    pub(super) guard: Option<Arc<crate::kernel::personal::BotExecutionGuard>>,
    pub(super) cwd: String,
    pub(super) acp: Option<String>,
    pub(super) model: Option<String>,
    pub(super) effort: Option<String>,
    pub(super) mode: Option<String>,
    pub(super) name: Option<String>,
    pub(super) role: Option<String>,
    pub(super) group: Option<String>,
    pub(super) prompt: Option<String>,
    pub(super) permission: Option<WorkerPermissionPolicy>,
    pub(super) readonly: bool,
    pub(super) scope: Option<String>,
    pub(super) timeout_secs: Option<u64>,
    pub(super) worktree: bool,
    pub(super) oneshot: bool,
    pub(super) wait: bool,
    pub(super) parent_session_id: Option<String>,
    pub(super) caller_depth: usize,
}

/// 【子会话】【权限继承】按父级 parent、只读约束 readonly、显式策略 requested 和模式 mode 返回有效权限
fn inherited_mode(
    parent: BotPermissionMode,
    readonly: bool,
    requested: Option<WorkerPermissionPolicy>,
    mode: Option<&str>,
) -> BotPermissionMode {
    use crate::kernel::agent::hooks::ExecutionMode;
    use BotPermissionMode::*;
    let mode = mode.and_then(ExecutionMode::parse);
    if readonly
        || parent == ReadOnly
        || mode == Some(ExecutionMode::Plan)
        || matches!(
            requested,
            Some(WorkerPermissionPolicy::Readonly | WorkerPermissionPolicy::Deny)
        )
    {
        return ReadOnly;
    }
    if parent == Ask
        || requested == Some(WorkerPermissionPolicy::Ask)
        || mode == Some(ExecutionMode::Default)
    {
        return Ask;
    }
    if parent == AcceptEdits || mode == Some(ExecutionMode::AcceptEdits) {
        return AcceptEdits;
    }
    FullAccess
}

#[cfg(test)]
mod inheritance_tests {
    use super::*;
    /// 【子会话】【权限回归】验证默认继承、手动收紧及禁止向上越权
    #[test]
    fn child_never_exceeds_parent() {
        use BotPermissionMode::*;
        for parent in [ReadOnly, Ask, AcceptEdits, FullAccess] {
            assert_eq!(inherited_mode(parent, false, None, None), parent);
            assert_eq!(
                inherited_mode(
                    parent,
                    false,
                    Some(WorkerPermissionPolicy::Auto),
                    Some("yolo")
                ),
                parent
            );
            assert_eq!(inherited_mode(parent, true, None, None), ReadOnly);
        }
        assert_eq!(
            inherited_mode(FullAccess, false, Some(WorkerPermissionPolicy::Ask), None),
            Ask
        );
        assert_eq!(
            inherited_mode(FullAccess, false, None, Some("accept-edits")),
            AcceptEdits
        );
    }
}
