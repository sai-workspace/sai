//! 【Worker 编排】【多 ACP 后端池】维护按 `backend_id` 索引的独立 Worker ACP 客户端集合、
//! 控制通道环境参数、`--wait` / Fan-in 屏障等待通道、合批回调缓冲与后端优雅回收。

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Instant;

use anyhow::Result;
use tokio::sync::{mpsc, oneshot};

use crate::acp::{AcpCommand, AcpEvent, merge_acp_env};
use crate::backend::BackendHandle;
use crate::kernel::BuiltinLaunchConfig;
use crate::worker::artifacts::new_run_id;
use crate::worker::{
    DEFAULT_MAX_DEPTH, DEFAULT_MAX_WORKERS, ENV_CALLER_SESSION, ENV_CTL_ADDR, ENV_CTL_TOKEN,
    ENV_WORKER_DEPTH, WorkerRpcResponse,
};

/// 挂起的 Fan-in 屏障等待者（来自 `agy-tui worker wait <targets...> [--group]`）。
pub struct BarrierWaiter {
    /// 目标 `worker_id` 列表（已规范化去重）
    pub target_ids: Vec<String>,
    /// 可选批次分组名（用于汇总标题展示）
    pub group: Option<String>,
    /// 可选屏障超时截止时间
    pub deadline: Option<Instant>,
    /// 完成后返回聚合结果的回复通道
    pub reply: oneshot::Sender<WorkerRpcResponse>,
}

/// 异步合批回调分组键（按父会话 + 分组名隔离，未分组共享同一去抖桶）。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CallbackBatchKey {
    pub parent_session_id: String,
    pub group: Option<String>,
}

/// 单条等待合批投递给父会话的 Worker 完成回执。
#[derive(Debug, Clone)]
pub struct PendingCallbackEntry {
    pub worker_id: String,
    pub turn: usize,
    pub name: String,
    pub acp_label: String,
    pub model_label: String,
    pub status_word: String,
    pub duration_ms: Option<u64>,
    pub changed_files: Vec<String>,
    pub artifact_path: Option<String>,
    pub body: String,
    /// 用户直接接管该 Worker 标签页发言时的近期人工消息（已脱敏与裁剪）
    pub recent_user_messages: Vec<String>,
}

/// 正在蓄积合批推送的回调批次。
#[derive(Debug, Clone)]
pub struct PendingCallbackBatch {
    pub entries: Vec<PendingCallbackEntry>,
    pub flush_at: Instant,
}

/// 挂载在 `App` 上的多 ACP Worker 运行时管理器。
pub struct WorkerManager {
    /// 宿主 `agy-tui` 默认 ACP 命令（`worker spawn` 未指定 `--acp` 时沿用）
    pub default_acp_cmd: String,
    /// 本实例控制服务监听地址（注入给子 Worker 以支持受控递归派生）
    pub ctl_addr: Option<String>,
    /// 本实例控制服务鉴权令牌
    pub ctl_token: Option<String>,
    /// 汇集所有 Worker 后端事件的带标签通道 `(backend_id, AcpEvent)`
    pub event_tx: Option<mpsc::UnboundedSender<(u64, AcpEvent)>>,
    /// 存活的 Worker 后端句柄映射（`backend_id >= 1`，兼容外置 ACP 与进程内内置内核）
    pub clients: HashMap<u64, BackendHandle>,
    /// 宿主继承的内置内核启动默认参数（供 `--acp builtin` Worker 沿用）
    pub builtin_launch: BuiltinLaunchConfig,
    /// 后端 ID 到并行槽位键的反向索引（支持 Worker 脱离为普通会话后原地更新）
    pub backend_to_slot: HashMap<u64, String>,
    /// 独立后端的协议标签与启动命令记录 `(acp_label, acp_cmd)`，便于 detach 后再 attach 无损还原
    pub backend_info: HashMap<u64, (String, String)>,
    next_backend_id: u64,
    next_worker_seq: u64,
    /// 正在通过 `--wait` 阻塞等待对应 Worker 本轮结束的 CLI 请求回复通道
    pub wait_replies: HashMap<String, Vec<oneshot::Sender<WorkerRpcResponse>>>,
    /// 正在通过 `worker wait` 阻塞等待多个 Worker 或分组的 Fan-in 屏障集合
    pub barrier_waiters: Vec<BarrierWaiter>,
    /// 待合批推送给父会话的异步回调缓冲
    pub pending_batches: HashMap<CallbackBatchKey, PendingCallbackBatch>,
    /// 本次运行期唯一的协作树审计 ID
    pub run_id: String,
    /// Artifact 与协作树时间线根目录
    pub runs_root: PathBuf,
    pub max_workers: usize,
    pub max_depth: usize,
    /// 【共享服务】【Worker 快照】按父会话分组的共享后端 Worker 状态与远程操作回执
    pub shared: super::worker_shared::SharedWorkersState,
}

impl Default for WorkerManager {
    fn default() -> Self {
        Self {
            default_acp_cmd: "builtin".into(),
            ctl_addr: None,
            ctl_token: None,
            event_tx: None,
            clients: HashMap::new(),
            builtin_launch: BuiltinLaunchConfig::default(),
            backend_to_slot: HashMap::new(),
            backend_info: HashMap::new(),
            next_backend_id: 1,
            next_worker_seq: 1,
            wait_replies: HashMap::new(),
            barrier_waiters: Vec::new(),
            pending_batches: HashMap::new(),
            run_id: new_run_id(),
            runs_root: crate::paths::worker_runs_dir(),
            max_workers: DEFAULT_MAX_WORKERS,
            max_depth: DEFAULT_MAX_DEPTH,
            shared: Default::default(),
        }
    }
}

impl WorkerManager {
    /// 【Worker 编排】【绑定控制参数】记录默认 ACP 命令、本地控制通道信息与聚合事件发送端。
    ///
    /// 参数:
    /// - `default_acp_cmd`: 宿主默认 ACP 命令字符串
    /// - `ctl_addr`: 本地控制服务地址
    /// - `ctl_token`: 本地控制服务令牌
    /// - `event_tx`: 聚合 Worker ACP 事件发送端
    pub fn configure(
        &mut self,
        default_acp_cmd: String,
        ctl_addr: String,
        ctl_token: String,
        event_tx: mpsc::UnboundedSender<(u64, AcpEvent)>,
    ) {
        self.default_acp_cmd = default_acp_cmd;
        self.ctl_addr = Some(ctl_addr);
        self.ctl_token = Some(ctl_token);
        self.event_tx = Some(event_tx);
    }

    /// 为独立通道后端（如常驻 `sai daemon` Bot 附着会话）预分配唯一 `backend_id` 并登记槽位映射。
    ///
    /// 参数:
    /// - `slot_key`: 目标并行会话槽位键（如 `bot_<id>`）
    /// - `label`: 展示短标签（如 `"daemon"`）
    /// - `cmd`: 描述命令串
    ///
    /// 返回:
    /// - 新分配的 `backend_id`（`>= 1`）
    #[allow(dead_code)]
    pub fn alloc_backend_id_for_slot(
        &mut self,
        slot_key: String,
        label: String,
        cmd: String,
    ) -> u64 {
        let backend_id = self.next_backend_id;
        self.next_backend_id = self.next_backend_id.saturating_add(1);
        self.backend_to_slot.insert(backend_id, slot_key);
        self.backend_info.insert(backend_id, (label, cmd));
        backend_id
    }

    /// 挂接后台异步就绪的自定义后端句柄（例如 `sai daemon` WebSocket 附着后端）。
    ///
    /// 参数:
    /// - `backend_id`: 通过 [`Self::alloc_backend_id_for_slot`] 分配的后端编号
    /// - `handle`: 已启动的 [`BackendHandle`]
    #[allow(dead_code)]
    pub fn register_custom_backend(&mut self, backend_id: u64, handle: BackendHandle) {
        self.clients.insert(backend_id, handle);
    }

    /// 分配下一个单调递增的 Worker ID 与默认可读名称（如 `("w-1", "worker-1")`）。
    ///
    /// 返回:
    /// - `(worker_id, default_name)`
    pub fn alloc_worker_id(&mut self) -> (String, String) {
        let seq = self.next_worker_seq;
        self.next_worker_seq = self.next_worker_seq.saturating_add(1);
        (format!("w-{seq}"), format!("worker-{seq}"))
    }

    /// 构造应注入给新 Worker ACP 子进程的环境变量列表。
    ///
    /// 参数:
    /// - `slot_key`: 该 Worker 自身的槽位键（用作其派生子 Worker 时的父会话 ID）
    /// - `depth`: 该 Worker 所处的嵌套深度
    ///
    /// 返回:
    /// - 环境变量键值对列表
    fn build_worker_env(&self, slot_key: &str, depth: usize) -> Vec<(String, String)> {
        let mut env = vec![
            (ENV_CALLER_SESSION.to_string(), slot_key.to_string()),
            (ENV_WORKER_DEPTH.to_string(), depth.to_string()),
        ];
        if let (Some(addr), Some(token)) = (&self.ctl_addr, &self.ctl_token) {
            env.push((ENV_CTL_ADDR.to_string(), addr.clone()));
            env.push((ENV_CTL_TOKEN.to_string(), token.clone()));
        }
        env
    }

    /// 【Worker 编排】【启动独立 ACP 后端】为指定 Worker 拉起隔离的 ACP 子进程并建立带标签事件转发。
    ///
    /// 参数:
    /// - `program`: ACP 可执行程序
    /// - `args`: 启动参数
    /// - `cwd`: Worker 工作目录
    /// - `slot_key`: 对应的并行槽位键（`worker:<id>`）
    /// - `depth`: 当前嵌套深度
    ///
    /// 返回:
    /// - 成功时返回新分配的 `backend_id`
    #[allow(clippy::too_many_arguments)]
    pub fn spawn_backend(
        &mut self,
        program: String,
        args: Vec<String>,
        configured_env: Vec<(String, String)>,
        allow_control: bool,
        acp_label: String,
        acp_cmd: String,
        cwd: String,
        slot_key: String,
        depth: usize,
    ) -> Result<u64> {
        let backend_id = self.next_backend_id;
        self.next_backend_id = self.next_backend_id.saturating_add(1);

        let (raw_tx, mut raw_rx) = mpsc::unbounded_channel::<AcpEvent>();
        let env = if allow_control {
            merge_acp_env(self.build_worker_env(&slot_key, depth), &configured_env)
        } else {
            configured_env
        };
        let client = BackendHandle::spawn_external_with_env(program, args, cwd, env, raw_tx)?;

        if let Some(agg_tx) = self.event_tx.clone() {
            tokio::spawn(async move {
                while let Some(ev) = raw_rx.recv().await {
                    if agg_tx.send((backend_id, ev)).is_err() {
                        break;
                    }
                }
            });
        }

        self.clients.insert(backend_id, client);
        self.backend_to_slot.insert(backend_id, slot_key);
        self.backend_info.insert(backend_id, (acp_label, acp_cmd));
        Ok(backend_id)
    }

    /// 【Worker 编排】【启动进程内内置内核后端】为指定 Worker 在当前 Tokio 运行时拉起内置内核实例。
    ///
    /// 参数:
    /// - `cwd`: Worker 工作目录
    /// - `slot_key`: 对应的并行槽位键（`worker:<id>`）
    /// - `parent_session_id`: 派发该 Worker 的父会话或 Bot 会话键
    /// - `depth`: 当前嵌套深度
    ///
    /// 返回:
    /// - 成功时返回新分配的 `backend_id`
    pub fn spawn_builtin_backend(
        &mut self,
        cwd: String,
        slot_key: String,
        parent_session_id: Option<String>,
        mut launch: BuiltinLaunchConfig,
        depth: usize,
    ) -> Result<u64> {
        let backend_id = self.next_backend_id;
        self.next_backend_id = self.next_backend_id.saturating_add(1);

        let (raw_tx, mut raw_rx) = mpsc::unbounded_channel::<AcpEvent>();
        let env = if launch.worker_guard.is_some() {
            Vec::new()
        } else {
            self.build_worker_env(&slot_key, depth)
        };
        launch.ephemeral = true;
        launch.input_predictions = false;
        launch.worker_depth = depth;
        launch.parent_session_id = parent_session_id;
        let client = BackendHandle::spawn_builtin(cwd, env, launch, raw_tx)?;

        if let Some(agg_tx) = self.event_tx.clone() {
            tokio::spawn(async move {
                while let Some(ev) = raw_rx.recv().await {
                    if agg_tx.send((backend_id, ev)).is_err() {
                        break;
                    }
                }
            });
        }

        self.clients.insert(backend_id, client);
        self.backend_to_slot.insert(backend_id, slot_key);
        self.backend_info
            .insert(backend_id, ("builtin".into(), "builtin".into()));
        Ok(backend_id)
    }

    /// 注册测试用模拟后端（仅单元测试使用）。
    #[cfg(test)]
    pub fn register_test_backend(&mut self, client: BackendHandle, slot_key: String) -> u64 {
        let backend_id = self.next_backend_id;
        self.next_backend_id = self.next_backend_id.saturating_add(1);
        self.clients.insert(backend_id, client);
        self.backend_to_slot.insert(backend_id, slot_key);
        self.backend_info
            .insert(backend_id, ("test-acp".into(), "test-acp".into()));
        backend_id
    }

    /// 停止并移除指定 `backend_id` 对应的 ACP 子进程（忽略主后端 `0`）。
    ///
    /// 参数:
    /// - `backend_id`: 要释放的后端编号
    pub fn close_backend(&mut self, backend_id: u64) {
        if backend_id == 0 {
            return;
        }
        self.backend_to_slot.remove(&backend_id);
        self.backend_info.remove(&backend_id);
        if let Some(client) = self.clients.remove(&backend_id) {
            client.send(AcpCommand::Shutdown);
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                handle.spawn(async move {
                    client.shutdown().await;
                });
            }
        }
    }

    /// 优雅关闭全部存活的 Worker ACP 后端进程（TUI 退出时调用）。
    pub async fn shutdown_all(&mut self) {
        self.backend_to_slot.clear();
        self.backend_info.clear();
        self.barrier_waiters.clear();
        self.pending_batches.clear();
        let clients: Vec<BackendHandle> = self.clients.drain().map(|(_, c)| c).collect();
        for client in clients {
            client.shutdown().await;
        }
    }

    /// 排空并回复指定 Worker 上所有 `--wait` 挂起请求。
    ///
    /// 参数:
    /// - `worker_id`: 目标 Worker ID
    /// - `response`: 要送达给等待者的响应
    ///
    /// 返回:
    /// - 若至少唤醒了一个等待者则返回 `true`
    pub fn resolve_waiters(&mut self, worker_id: &str, response: WorkerRpcResponse) -> bool {
        let Some(waiters) = self.wait_replies.remove(worker_id) else {
            return false;
        };
        let mut delivered = false;
        for tx in waiters {
            if tx.send(response.clone()).is_ok() {
                delivered = true;
            }
        }
        delivered
    }

    /// 判断当前是否存在挂起的屏障等待或待冲刷合批回调（供主循环调度定时唤醒）。
    ///
    /// 返回:
    /// - 有待处理批处理或屏障时返回 `true`
    pub fn has_pending_orchestration(&self) -> bool {
        !self.pending_batches.is_empty() || !self.barrier_waiters.is_empty()
    }
}

impl Drop for WorkerManager {
    fn drop(&mut self) {
        // 兜底释放全部残留 Worker 客户端（AcpClient::drop 会发送 SIGTERM 到独立进程组）
        self.backend_to_slot.clear();
        self.clients.clear();
    }
}
