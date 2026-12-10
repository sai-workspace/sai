//! 【Worker 编排】【TUI 宿主桥接】将内置内核原生 `worker` 工具的 RPC 调用路由至 TUI 主循环。

use tokio::sync::mpsc;

use crate::worker::WorkerControlCall;

/// 将 TUI 主循环的 `worker_call_tx` 通道适配为 `sai-core` 统一 [`sai_core::WorkerHostBridge`]。
pub struct TuiWorkerBridge {
    pub tx: mpsc::UnboundedSender<WorkerControlCall>,
}

impl sai_core::WorkerHostBridge for TuiWorkerBridge {
    fn dispatch<'a>(
        &'a self,
        request: sai_core::WorkerRpcRequest,
    ) -> sai_core::worker::bridge::WorkerBridgeFuture<'a, sai_core::WorkerRpcResponse> {
        let tx = self.tx.clone();
        Box::pin(async move {
            let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
            if tx
                .send(WorkerControlCall {
                    request,
                    reply: reply_tx,
                })
                .is_err()
            {
                return sai_core::WorkerRpcResponse::Err {
                    message: "TUI Worker 控制通道已关闭".into(),
                };
            }
            reply_rx
                .await
                .unwrap_or_else(|_| sai_core::WorkerRpcResponse::Err {
                    message: "TUI Worker 控制器未返回响应".into(),
                })
        })
    }
}
