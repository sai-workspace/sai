//! 【Worker 编排】【统一无头运行时入口】提供跨端（Winc 桌面端、无头宿主与测试）复用的
//! `WorkerRuntime`，底层统一托管进程内内置内核与外部 ACP 子进程（`codex`/`claude`/`agy`），
//! 并实现 [`WorkerHostBridge`] 供内置内核原生 `worker` 工具直接调用。

mod actor;
mod events;
mod ops;
mod session_convert;
mod spawn;
mod state;
#[cfg(test)]
pub(crate) mod tests;

use crate::worker::bridge::SessionPermissions;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use anyhow::Result;
use serde_json::Value;
use tokio::sync::{mpsc, oneshot};

use crate::acp::{AcpEvent, BackendHandle, PermissionRequest, ResolvedAcpSpec, merge_acp_env};
use crate::kernel::BuiltinLaunchConfig;
use crate::worker::bridge::{WorkerBridgeFuture, WorkerHostBridge};
use crate::worker::{DEFAULT_MAX_DEPTH, DEFAULT_MAX_WORKERS, WorkerRpcRequest, WorkerRpcResponse};

pub use session_convert::{DetachedWorkerTransfer, SessionRegistryBridge};
pub use state::{WorkerDetailSnapshot, WorkerTranscriptLine, build_worker_recent_lines};

/// 供 `WorkerRuntime` 启动底层后端的可插拔工厂（生产默认同时支持内置内核与外部 ACP）。
pub type WorkerBackendFactory = Arc<
    dyn Fn(
            &ResolvedAcpSpec,
            String,
            Vec<(String, String)>,
            BuiltinLaunchConfig,
            mpsc::UnboundedSender<AcpEvent>,
        ) -> Result<BackendHandle>
        + Send
        + Sync,
>;

/// `WorkerRuntime` 对宿主发出的异步状态变更通知。
#[derive(Debug, Clone)]
#[allow(clippy::large_enum_variant)]
pub enum WorkerRuntimeEvent {
    /// 托管 Worker 列表或任意条目状态/对话/改动摘要发生变化
    SnapshotsChanged(Vec<WorkerDetailSnapshot>),
    /// 指定 Worker 触发需人工审批的权限请求
    PermissionRequested {
        worker_id: String,
        request: Box<PermissionRequest>,
    },
    /// 指定 Worker 完成一轮执行（成功、失败、取消或断开），供常驻 Bot/协调器异步唤醒汇报
    TurnFinished {
        worker_id: String,
        parent_session_id: String,
        name: String,
        status: String,
        summary: String,
        error: Option<String>,
        changed_files: Vec<String>,
        diff_stat: Option<String>,
        artifact_path: Option<String>,
        /// 用户直接接管该 Worker 时发出的近期人工消息（已脱敏与裁剪），供父 Bot 理解方向变化
        recent_user_messages: Vec<String>,
    },
}

/// `WorkerRuntime` 启动配置。
#[derive(Clone)]
pub struct WorkerRuntimeConfig {
    /// 未指定 `--acp` 时的默认后端命令串（默认 `"builtin"`）
    pub default_acp_cmd: String,
    /// 允许同时存活的最大 Worker 数
    pub max_workers: usize,
    /// 允许的最大嵌套派生深度
    pub max_depth: usize,
    /// 派生内置内核 Worker 时继承的基础启动配置
    pub launch: BuiltinLaunchConfig,
    /// 可选 Artifact 与协作时间线落盘根目录（缺省使用 `paths::worker_runs_dir()`）
    pub runs_root: Option<PathBuf>,
    /// 可选隔离 Worktree 根目录（缺省使用 `paths::worker_worktrees_dir()`）
    pub worktrees_root: Option<PathBuf>,
    /// 可选自定义后端启动工厂（生产缺省走真实内置内核 + 外部 ACP 子进程）
    pub backend_factory: Option<WorkerBackendFactory>,
    /// 可选状态变更回调（供 GUI 宿主与常驻 BotSupervisor 推送事件与异步唤醒）
    pub on_event: Option<Arc<dyn Fn(WorkerRuntimeEvent) + Send + Sync>>,
    /// 可选宿主活跃会话池桥接（支撑 `sessions` 发现与 `Session <--> Worker` 双向切换）
    pub session_bridge: Option<Arc<dyn SessionRegistryBridge>>,
}

impl Default for WorkerRuntimeConfig {
    fn default() -> Self {
        Self {
            default_acp_cmd: "builtin".into(),
            max_workers: DEFAULT_MAX_WORKERS,
            max_depth: DEFAULT_MAX_DEPTH,
            launch: BuiltinLaunchConfig::default(),
            runs_root: None,
            worktrees_root: None,
            backend_factory: None,
            on_event: None,
            session_bridge: None,
        }
    }
}

/// 发往后台 Actor 的内部控制指令。
pub(super) enum RuntimeCmd {
    BindParent {
        session_id: String,
        tx: mpsc::UnboundedSender<(String, String)>,
    },
    Rpc {
        request: Box<WorkerRpcRequest>,
        permissions: Option<SessionPermissions>,
        guard: Option<Arc<crate::kernel::personal::BotExecutionGuard>>,
        reply: oneshot::Sender<WorkerRpcResponse>,
    },
    SetOption {
        worker: String,
        session: String,
        key: String,
        value: String,
        reply: oneshot::Sender<bool>,
    },
    AnswerPermission {
        worker_id: String,
        rpc_id: Value,
        option_id: Option<String>,
        reply: Option<oneshot::Sender<bool>>,
    },
    UpdateLaunch(Box<BuiltinLaunchConfig>),
    Shutdown,
}

/// 统一无头 `WorkerRuntime` 共享操作句柄（可跨线程廉价克隆并作为 [`WorkerHostBridge`] 注入内核）。
#[derive(Clone)]
pub struct WorkerRuntimeHandle {
    cmd_tx: mpsc::UnboundedSender<RuntimeCmd>,
    snapshots: Arc<RwLock<Vec<WorkerDetailSnapshot>>>,
}

impl WorkerRuntimeHandle {
    /// 【子会话】【配置投递】按 worker 和 session 定位子进程，返回 key 与 value 是否可用且已投递
    pub async fn set_worker_option(
        &self,
        worker: String,
        session: String,
        key: String,
        value: String,
    ) -> bool {
        let (reply, rx) = oneshot::channel();
        let cmd = RuntimeCmd::SetOption {
            worker,
            session,
            key,
            value,
            reply,
        };
        self.cmd_tx.send(cmd).is_ok() && rx.await.unwrap_or(false)
    }

    /// 【Worker 编排】【启动统一无头运行时】在当前 Tokio 运行时中拉起后台 Actor 并返回共享句柄。
    ///
    /// 参数:
    /// - `config`: 运行时并发上限、默认后端、基础启动配置与事件回调
    ///
    /// 返回:
    /// - 线程安全的 `WorkerRuntimeHandle`
    pub fn spawn(config: WorkerRuntimeConfig) -> Self {
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let snapshots = Arc::new(RwLock::new(Vec::new()));
        let handle = Self {
            cmd_tx,
            snapshots: Arc::clone(&snapshots),
        };
        let self_bridge: Arc<dyn WorkerHostBridge> = Arc::new(handle.clone());
        tokio::spawn(actor::run_worker_actor(
            config,
            cmd_rx,
            snapshots,
            self_bridge,
        ));
        handle
    }

    /// 异步派发一条标准化 `WorkerRpcRequest` 并等待结果。
    ///
    /// 参数:
    /// - `request`: 控制请求载荷
    ///
    /// 返回:
    /// - 结构化 `WorkerRpcResponse`
    pub async fn dispatch_rpc(&self, request: WorkerRpcRequest) -> WorkerRpcResponse {
        self.dispatch_guarded(request, None, None).await
    }

    /// 【子代理】【受限派发】接收请求和可选父级权限，通过内部信箱返回操作结果。
    async fn dispatch_guarded(
        &self,
        request: WorkerRpcRequest,
        guard: Option<Arc<crate::kernel::personal::BotExecutionGuard>>,
        permissions: Option<SessionPermissions>,
    ) -> WorkerRpcResponse {
        let (tx, rx) = oneshot::channel();
        if self
            .cmd_tx
            .send(RuntimeCmd::Rpc {
                request: Box::new(request),
                guard,
                permissions,
                reply: tx,
            })
            .is_err()
        {
            return WorkerRpcResponse::Err {
                message: "Worker 运行时已停止".into(),
            };
        }
        rx.await.unwrap_or_else(|_| WorkerRpcResponse::Err {
            message: "Worker 运行时未返回响应".into(),
        })
    }

    /// 非阻塞发起一条异步 RPC 请求并通过回调接收响应（供同步 GUI 线程调用）。
    ///
    /// 参数:
    /// - `request`: 控制请求载荷
    /// - `on_done`: 可选完成回调
    pub fn dispatch_detached(
        &self,
        request: WorkerRpcRequest,
        on_done: Option<Box<dyn FnOnce(WorkerRpcResponse) + Send>>,
    ) {
        let (tx, rx) = oneshot::channel();
        if self
            .cmd_tx
            .send(RuntimeCmd::Rpc {
                request: Box::new(request),
                guard: None,
                permissions: None,
                reply: tx,
            })
            .is_err()
        {
            if let Some(cb) = on_done {
                cb(WorkerRpcResponse::Err {
                    message: "Worker 运行时已停止".into(),
                });
            }
            return;
        }
        if let Some(cb) = on_done {
            tokio::spawn(async move {
                let resp = rx.await.unwrap_or_else(|_| WorkerRpcResponse::Err {
                    message: "Worker 运行时未返回响应".into(),
                });
                cb(resp);
            });
        }
    }

    /// 回复指定 Worker 当前挂起的人工权限审批请求（非阻塞）。
    ///
    /// 参数:
    /// - `worker_id`: 目标 Worker ID（如 `w-1`）
    /// - `rpc_id`: 对应权限请求的 JSON-RPC ID
    /// - `option_id`: 选中的放行项 ID，`None` 表示拒绝
    pub fn answer_permission(&self, worker_id: String, rpc_id: Value, option_id: Option<String>) {
        let _ = self.cmd_tx.send(RuntimeCmd::AnswerPermission {
            worker_id,
            rpc_id,
            option_id,
            reply: None,
        });
    }

    /// 【子会话】【原子审批】核对 worker_id、原始请求 rpc_id 和 option_id，返回执行器是否首次受理，不代表工具执行成功。
    pub async fn try_answer_permission(
        &self,
        worker_id: String,
        rpc_id: Value,
        option_id: Option<String>,
    ) -> bool {
        let (reply, rx) = oneshot::channel();
        self.cmd_tx
            .send(RuntimeCmd::AnswerPermission {
                worker_id,
                rpc_id,
                option_id,
                reply: Some(reply),
            })
            .is_ok()
            && rx.await.unwrap_or(false)
    }

    /// 【子会话】【等待关闭】发出停机指令并等待运行时释放子进程及工作树，无返回值。
    pub async fn shutdown_and_wait(&self) {
        self.shutdown_all();
        self.cmd_tx.closed().await;
    }

    /// 运行期更新内置内核 Worker 继承的 `BuiltinLaunchConfig`（例如 Winc AI 配置变更后同步）。
    ///
    /// 参数:
    /// - `launch`: 最新的内置内核启动配置
    pub fn update_launch(&self, launch: BuiltinLaunchConfig) {
        let _ = self.cmd_tx.send(RuntimeCmd::UpdateLaunch(Box::new(launch)));
    }

    /// 读取当前全部托管 Worker 的轻量只读快照（O(n) 内存克隆，绝不阻塞 GUI 渲染线程）。
    ///
    /// 返回:
    /// - 按创建顺序排列的 `WorkerDetailSnapshot` 列表
    pub fn snapshots(&self) -> Vec<WorkerDetailSnapshot> {
        self.snapshots.read().map(|g| g.clone()).unwrap_or_default()
    }

    /// 优雅通知运行时关闭全部存活 Worker 并清理关联隔离 Worktree。
    pub fn shutdown_all(&self) {
        let _ = self.cmd_tx.send(RuntimeCmd::Shutdown);
    }
}

impl WorkerHostBridge for WorkerRuntimeHandle {
    /// 【子任务】【注册回报】将父会话 session_id 和回报通道 tx 交给编排循环维护。
    fn bind_parent(&self, session_id: &str, tx: mpsc::UnboundedSender<(String, String)>) {
        let _ = self.cmd_tx.send(RuntimeCmd::BindParent {
            session_id: session_id.into(),
            tx,
        });
    }

    /// 【子代理】【绑定权限】接收派发请求和父会话权限，返回运行时处理结果
    fn spawn_for_session(
        &self,
        request: WorkerRpcRequest,
        permissions: SessionPermissions,
    ) -> WorkerBridgeFuture<'_, WorkerRpcResponse> {
        Box::pin(self.dispatch_guarded(request, None, Some(permissions)))
    }

    /// 【子代理】【继承授权】接收派发请求和权限上限，返回附带权限的运行时结果。
    fn spawn_for_bot<'a>(
        &'a self,
        request: WorkerRpcRequest,
        guard: Arc<crate::kernel::personal::BotExecutionGuard>,
    ) -> WorkerBridgeFuture<'a, WorkerRpcResponse> {
        Box::pin(self.dispatch_guarded(request, Some(guard), None))
    }

    fn dispatch<'a>(
        &'a self,
        request: WorkerRpcRequest,
    ) -> WorkerBridgeFuture<'a, WorkerRpcResponse> {
        Box::pin(async move { self.dispatch_rpc(request).await })
    }
}

/// 生产默认后端工厂：同时支持进程内内置内核（递归注入 `worker_bridge`）与外部 ACP 子进程。
pub(super) fn default_backend_factory(
    spec: &ResolvedAcpSpec,
    cwd: String,
    extra_env: Vec<(String, String)>,
    launch: BuiltinLaunchConfig,
    event_tx: mpsc::UnboundedSender<AcpEvent>,
) -> Result<BackendHandle> {
    if spec.is_builtin {
        BackendHandle::spawn_builtin(cwd, extra_env, launch, event_tx)
    } else {
        let merged_env = merge_acp_env(extra_env, &spec.env);
        BackendHandle::spawn_external_with_env(
            spec.program.clone(),
            spec.args.clone(),
            cwd,
            merged_env,
            event_tx,
        )
    }
}

/// 【子会话】【校验选项】核对会话声明 options 中的 key 和 value，只允许模型和思考等级
pub fn supports_option(options: &[crate::acp::ConfigOption], key: &str, value: &str) -> bool {
    options.iter().any(|opt| {
        opt.id == key
            && [key, opt.category.as_str()]
                .iter()
                .any(|s| matches!(*s, "model" | "thought_level" | "reasoning_effort"))
            && opt.options.iter().any(|choice| choice.value == value)
    })
}
