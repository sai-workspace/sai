//! 【Worker 编排】【会话与 Worker 双向桥接协议】定义供宿主（`sai-server` `SessionHub`、
//! `sai-tui` 或测试桩）实现的 `SessionRegistryBridge`，使无头 `WorkerRuntime` 能统一执行
//! `sessions`（活跃会话发现）、`attach`（将活跃会话纳管为 Worker）与 `detach`（将 Worker
//! 零拷贝释放为独立可交互会话并完整保留后端进程、上下文与 Worktree）。

use std::path::PathBuf;

use crate::acp::{AcpEvent, BackendHandle};
use crate::transcript::Transcript;
use crate::worker::{LiveSessionBrief, WorkerRpcRequest, WorkerRpcResponse};

/// 将托管 Worker 脱离编排转为独立会话时移交给宿主的完整现场。
pub struct DetachedWorkerTransfer {
    pub worker_id: String,
    pub name: String,
    pub session_id: Option<String>,
    pub parent_session_id: Option<String>,
    pub backend: String,
    pub cwd: String,
    pub worktree_path: Option<PathBuf>,
    pub worktree_branch: Option<String>,
    pub handle: Option<BackendHandle>,
    pub transcript: Transcript,
}

/// 宿主活跃会话池桥接抽象（挂载到 `WorkerRuntimeConfig::session_bridge`）。
pub trait SessionRegistryBridge: Send + Sync {
    /// 【子代理】【纳管计数】返回宿主正在执行任务的纳管会话数量。
    fn running_adopted(&self) -> usize {
        0
    }

    /// 【子代理】【纳管派发】在运行时许可后将 prompt 发往 target，非纳管目标返回空值。
    fn send_adopted(&self, _target: &str, _prompt: &str) -> Option<WorkerRpcResponse> {
        None
    }

    /// 列出宿主当前在线且可被发现或纳管的活跃会话摘要。
    fn list_live_sessions(&self) -> Vec<LiveSessionBrief>;

    /// 处理将宿主普通会话纳管为 Worker 的 `WorkerRpcRequest::Attach` 请求。
    ///
    /// 参数:
    /// - `request`: 原始 `WorkerRpcRequest::Attach` 请求
    ///
    /// 返回:
    /// - 结构化 `WorkerRpcResponse`
    fn attach_session(&self, request: WorkerRpcRequest) -> WorkerRpcResponse;

    /// 接收已脱离 Worker 编排的完整现场，并将其注册为宿主中可独立交互的普通会话。
    ///
    /// 参数:
    /// - `transfer`: 包含底层后端句柄、对话记录与 Worktree 元数据的移交现场
    ///
    /// 返回:
    /// - 成功时返回面向用户/模型的提示文案（含独立会话 ID）；失败时返回原因
    fn register_detached_session(&self, transfer: DetachedWorkerTransfer)
    -> Result<String, String>;

    /// 将已脱离 Worker 编排的底层后端后续 `AcpEvent` 持续转发至宿主独立会话镜像。
    ///
    /// 参数:
    /// - `session_id`: 脱离后分配的独立会话 ID
    /// - `event`: 底层后端持续产出的实时事件
    fn forward_detached_event(&self, _session_id: &str, _event: &AcpEvent) {}
}
