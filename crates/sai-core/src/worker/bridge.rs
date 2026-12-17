//! 【Worker 编排】【宿主桥接接口】定义内核原生 Worker 工具与宿主运行时（Winc `WorkerRuntime`
//! 或 `sai-tui` 本地控制循环）之间的统一异步调用边界，解耦内核工具与具体宿主实现。

use std::future::Future;
use std::pin::Pin;

use super::{WorkerRpcRequest, WorkerRpcResponse};

/// 【子代理】【派发桥接】将会话权限绑定到本次工具调用，其他控制请求保持原有路由
pub(crate) struct SessionWorkers {
    pub bridge: std::sync::Arc<dyn WorkerHostBridge>,
    pub permissions: SessionPermissions,
}

impl WorkerHostBridge for SessionWorkers {
    /// 【子代理】【分发】接收工具请求 request，返回附带可信权限的派发结果或原控制结果
    fn dispatch(&self, request: WorkerRpcRequest) -> WorkerBridgeFuture<'_, WorkerRpcResponse> {
        if matches!(request, WorkerRpcRequest::Spawn { .. }) {
            self.bridge
                .spawn_for_session(request, self.permissions.clone())
        } else {
            self.bridge.dispatch(request)
        }
    }
}

/// 异步桥接方法返回的堆分配 Future 类型别名。
pub type WorkerBridgeFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// 【子代理】【会话权限】仅由内核从派发会话读取，不参与工具参数反序列化
#[derive(Clone)]
pub struct SessionPermissions {
    pub mode: crate::kernel::agent::hooks::ExecutionMode,
    pub allowed_kinds: std::collections::HashSet<String>,
}

/// 【Worker 编排】【宿主桥接抽象】供内置内核原生 `worker` 工具直连宿主 Worker 编排引擎。
///
/// 实现方包括：
/// - `WorkerRuntimeHandle`（`sai-core` 统一无头运行时，供 Winc 桌面端与无头宿主直接使用）
/// - `sai-tui` 宿主控制通道适配器（复用于终端 TUI 现有 Worker 管理器与右侧栏状态）
pub trait WorkerHostBridge: Send + Sync {
    /// 【子任务】【注册回报】为内置父会话 session_id 注册内部消息通道 tx，自行处理回报的宿主无需注册。
    fn bind_parent(
        &self,
        _session_id: &str,
        _tx: tokio::sync::mpsc::UnboundedSender<(String, String)>,
    ) {
    }

    /// 【子代理】【继承权限】将父会话权限 permissions 应用于派发请求 request，返回宿主响应
    fn spawn_for_session(
        &self,
        mut request: WorkerRpcRequest,
        permissions: SessionPermissions,
    ) -> WorkerBridgeFuture<'_, WorkerRpcResponse> {
        if let WorkerRpcRequest::Spawn {
            mode,
            permission,
            readonly,
            ..
        } = &mut request
        {
            *mode = Some(
                if *readonly {
                    "plan"
                } else {
                    permissions.mode.as_str()
                }
                .into(),
            );
            *permission = Some(super::WorkerPermissionPolicy::Ask);
        }
        self.dispatch(request)
    }

    /// 【个人助手】【继承授权】接收派发请求与父级权限，返回启动结果。无法传递权限的宿主必须拒绝派发。
    fn spawn_for_bot<'a>(
        &'a self,
        _request: WorkerRpcRequest,
        _guard: std::sync::Arc<crate::kernel::personal::BotExecutionGuard>,
    ) -> WorkerBridgeFuture<'a, WorkerRpcResponse> {
        Box::pin(async {
            WorkerRpcResponse::Err {
                message: "当前宿主无法传递 Bot 权限，请使用支持权限继承的内置后端".into(),
            }
        })
    }

    /// 异步派发一条 Worker 控制请求并等待结构化结果返回。
    ///
    /// 参数:
    /// - `request`: 标准化 `WorkerRpcRequest`（覆盖 `spawn`/`send`/`wait`/`list`/`status`/`backends`/`merge`/`cancel`/`close`）
    ///
    /// 返回:
    /// - 结构化 `WorkerRpcResponse`
    fn dispatch<'a>(
        &'a self,
        request: WorkerRpcRequest,
    ) -> WorkerBridgeFuture<'a, WorkerRpcResponse>;
}
