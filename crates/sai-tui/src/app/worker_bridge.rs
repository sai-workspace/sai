//! 【Worker 编排】【TUI 宿主桥接】控制请求与可信授权分开传递，外部 RPC 无法构造后者。

#[cfg(test)]
mod tests;

use crate::kernel::personal::BotExecutionGuard;
use crate::worker::{
    WorkerControlCall, WorkerRpcRequest as Request, WorkerRpcResponse as Response,
    bridge::WorkerBridgeFuture,
};
use std::sync::Arc;
use tokio::sync::{mpsc, oneshot};

pub struct TuiWorkerBridge {
    pub tx: mpsc::UnboundedSender<WorkerControlCall>,
}

impl TuiWorkerBridge {
    /// 【个人助手】【终端分发】将请求和可选的内核授权交给主循环，返回本次调用的响应。
    fn forward(
        &self,
        request: Request,
        guard: Option<Arc<BotExecutionGuard>>,
    ) -> WorkerBridgeFuture<'_, Response> {
        Box::pin(async move {
            let (reply, rx) = oneshot::channel();
            if self
                .tx
                .send(WorkerControlCall {
                    request,
                    guard,
                    reply,
                })
                .is_err()
            {
                return Response::Err {
                    message: "TUI Worker 控制通道已关闭".into(),
                };
            }
            rx.await.unwrap_or_else(|_| Response::Err {
                message: "TUI Worker 控制器未返回响应".into(),
            })
        })
    }
}

impl sai_core::WorkerHostBridge for TuiWorkerBridge {
    /// 【个人助手】【受限派发】携带父级守卫发起子代理请求，返回终端调度结果。
    fn spawn_for_bot(
        &self,
        request: Request,
        guard: Arc<BotExecutionGuard>,
    ) -> WorkerBridgeFuture<'_, Response> {
        self.forward(request, Some(guard))
    }

    /// 【子代理】【常规控制】转发普通请求，不附带 Bot 授权，返回宿主响应。
    fn dispatch(&self, request: Request) -> WorkerBridgeFuture<'_, Response> {
        self.forward(request, None)
    }
}
