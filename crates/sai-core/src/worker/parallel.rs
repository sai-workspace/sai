//! 【子代理】【并行限制】由各宿主在串行处理派发请求时读取配置并核对当前任务数。

use super::{DEFAULT_MAX_WORKERS, WorkerRpcRequest, WorkerRpcResponse};
use crate::kernel::config_store::load_config_checked;
use std::path::Path;

/// 【子代理】【派发检查】根据 request、模型文件路径 path 和当前任务数 running 返回拒绝响应，放行时返回空值。
pub fn rejection(
    request: &WorkerRpcRequest,
    path: Option<&Path>,
    running: impl FnOnce() -> usize,
) -> Option<WorkerRpcResponse> {
    if !matches!(
        request,
        WorkerRpcRequest::Spawn { .. }
            | WorkerRpcRequest::Send { .. }
            | WorkerRpcRequest::Attach { .. }
    ) {
        return None;
    }
    // 1. 每次派发都读取当前宿主的配置，调低上限不打断正在执行的任务
    let config = match path.map(load_config_checked).transpose() {
        Ok(value) => value.flatten(),
        Err(_) => {
            return Some(WorkerRpcResponse::Err {
                message: "无法读取子代理并行配置，请检查 agent.json 和关联配置后重试".into(),
            });
        }
    };
    let limit = config
        .and_then(|c| c.subagent)
        .and_then(|s| s.max_parallel)
        .unwrap_or(DEFAULT_MAX_WORKERS);
    let active = running();
    // 2. 满额时直接拒绝，不分配后端、工作目录或等待队列
    (active >= limit).then(|| WorkerRpcResponse::Err {
        message: format!("SUBAGENT_PARALLEL_LIMIT: 已达子代理并行上限（当前 {active}，subagent.maxParallel={limit}），本次未派发。{}", if limit == 0 { "配置已暂停派发。" } else { "请等待已有任务结束后重试。" }),
    })
}
