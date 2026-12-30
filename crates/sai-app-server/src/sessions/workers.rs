//! 【共享服务】【子任务管理】短编号只在父会话内解析；内核与客户端共用同一个运行时。
use super::*;
use sai_core::{
    kernel::agent::hooks::ExecutionMode,
    worker::{
        WorkerPermissionPolicy, WorkerRpcRequest as Rpc,
        bridge::{SessionPermissions, WorkerHostBridge},
    },
};
use sai_protocol::{Reply, WorkerAction};

impl Live {
    /// 【共享服务】【监听子任务】订阅当前会话的变化，积压时直接读取最新完整状态，不通过界面触发父会话回报。
    pub(super) fn watch_workers(self: &Arc<Self>, mut rx: watch::Receiver<()>) {
        let weak = Arc::downgrade(self);
        tokio::spawn(async move {
            while rx.changed().await.is_ok() {
                let Some(live) = weak.upgrade() else { break };
                let workers = live.workers.snapshots();
                live.event(AcpEvent::WorkerSnapshots {
                    session_id: live.id.clone(),
                    workers,
                });
            }
        });
    }

    /// 【共享服务】【子任务操作】按 action 查询或控制本会话的子任务，返回运行时确认而非客户端推测。
    pub(crate) async fn worker(&self, action: WorkerAction) -> Result<Reply> {
        let runtime = &self.workers;
        match action {
            WorkerAction::Configure {
                worker_id,
                session,
                key,
                value,
            } => {
                ensure!(
                    !locked(&self.state).bot_bound,
                    "不能覆盖受限 Bot 的模型配置"
                );
                Ok(Reply::Bool(
                    runtime
                        .set_worker_option(worker_id, session, key, value)
                        .await,
                ))
            }
            WorkerAction::Answer {
                worker_id,
                rpc_id,
                option_id,
            } => {
                ensure!(
                    runtime
                        .try_answer_permission(worker_id, rpc_id, option_id)
                        .await,
                    "子任务审批已失效或选项不匹配"
                );
                Ok(Reply::Ready)
            }
            WorkerAction::Rpc(mut request) => {
                // 1. 【共享服务】【继承权限】启动参数只能收紧权限，不能重新指定父会话或目录之外的路径
                let response = if let Rpc::Spawn {
                    parent_session_id,
                    depth,
                    cwd,
                    scope,
                    readonly,
                    permission,
                    mode,
                    ..
                } = &mut *request
                {
                    let permissions = self.manual_permissions()?;
                    let root = sai_core::paths::canonicalize_clean(Path::new(&self.cwd))?;
                    let dir = sai_core::paths::canonicalize_clean(&root.join(&*cwd))?;
                    ensure!(
                        dir.is_dir() && dir.starts_with(&root),
                        "子任务工作目录超出父会话范围"
                    );
                    let limit = sai_core::paths::canonicalize_clean(
                        &dir.join(scope.as_deref().unwrap_or(".")),
                    )?;
                    ensure!(
                        limit.is_dir() && limit.starts_with(&dir),
                        "子任务范围超出工作目录"
                    );
                    *scope = Some(limit.to_string_lossy().into_owned());
                    *cwd = dir.to_string_lossy().into_owned();
                    *parent_session_id = Some(self.id.clone());
                    *depth = 0;
                    *readonly |= matches!(
                        permission,
                        Some(WorkerPermissionPolicy::Readonly | WorkerPermissionPolicy::Deny)
                    ) || mode.as_deref().and_then(ExecutionMode::parse)
                        == Some(ExecutionMode::Plan);
                    self.workers.spawn_for_session(*request, permissions).await
                } else {
                    // 2. 【共享服务】【隔离权限】不把既有会话转换为不受原有守卫约束的执行器
                    ensure!(
                        !matches!(*request, Rpc::Attach { .. } | Rpc::Detach { .. }),
                        "请直接恢复目标会话，不能跨权限域转移子任务"
                    );
                    if matches!(*request, Rpc::Merge { .. }) {
                        ensure!(
                            self.manual_permissions()?.mode != ExecutionMode::Plan,
                            "规划模式禁止合并改动"
                        );
                    }
                    self.workers.dispatch(*request).await
                };
                Ok(Reply::Worker(Box::new(response)))
            }
        }
    }

    /// 【共享服务】【手工派发】仅从当前内核已确认的执行模式构造权限，不继承临时放行；Bot 派发必须通过内核守卫。
    fn manual_permissions(&self) -> Result<SessionPermissions> {
        let state = locked(&self.state);
        ensure!(
            !state.closed && !state.bot_bound,
            "当前会话禁止直接派发，请通过受限内核操作"
        );
        let AcpEvent::SessionReady { current_mode, .. } = &state.ready else {
            anyhow::bail!("会话尚未就绪")
        };
        let mode = current_mode
            .as_deref()
            .and_then(ExecutionMode::parse)
            .unwrap_or(ExecutionMode::Plan);
        Ok(SessionPermissions {
            mode,
            allowed_kinds: Default::default(),
        })
    }
}
