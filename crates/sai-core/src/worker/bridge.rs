//! 【Worker 编排】【宿主桥接接口】定义内核原生 Worker 工具与宿主运行时（Winc `WorkerRuntime`
//! 或 `sai-tui` 本地控制循环）之间的统一异步调用边界，解耦内核工具与具体宿主实现。

use std::future::Future;
use std::pin::Pin;

use super::{WorkerRpcRequest, WorkerRpcResponse};

/// 异步桥接方法返回的堆分配 Future 类型别名。
pub type WorkerBridgeFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// 【Worker 编排】【宿主桥接抽象】供内置内核原生 `worker` 工具直连宿主 Worker 编排引擎。
///
/// 实现方包括：
/// - `WorkerRuntimeHandle`（`sai-core` 统一无头运行时，供 Winc 桌面端与无头宿主直接使用）
/// - `sai-tui` 宿主控制通道适配器（复用于终端 TUI 现有 Worker 管理器与右侧栏状态）
pub trait WorkerHostBridge: Send + Sync {
    /// 异步派发一条 Worker 控制请求并等待结构化结果返回。
    ///
    /// 参数:
    /// - `request`: 标准化 `WorkerRpcRequest`（覆盖 `spawn`/`send`/`wait`/`list`/`status`/`backends`/`merge`/`cancel`/`close`）
    ///
    /// 返回:
    /// - 结构化 `WorkerRpcResponse`
    fn dispatch<'a>(&'a self, request: WorkerRpcRequest) -> WorkerBridgeFuture<'a, WorkerRpcResponse>;
}
