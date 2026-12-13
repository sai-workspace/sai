//! 【个人助手】【子代理授权】将父 Bot 的约束带进内置后端，控制指令只使用本 Bot 拥有的任务编号。

use super::{BotExecutionGuard, BotPermissionMode};
use crate::worker::bridge::{WorkerBridgeFuture, WorkerHostBridge};
use crate::worker::{
    WorkerPermissionPolicy, WorkerRpcRequest as Request, WorkerRpcResponse as Response,
};
use std::path::PathBuf;
use std::sync::Arc;

pub(crate) struct ScopedWorkers {
    pub bridge: Arc<dyn WorkerHostBridge>,
    pub guard: Arc<BotExecutionGuard>,
    pub parent: String,
    pub cwd: PathBuf,
    pub readonly: bool,
}

/// 【个人助手】【拒绝派发】接收原因，返回统一的子代理错误结果。
fn reject(message: &str) -> Response {
    Response::Err {
        message: message.into(),
    }
}

impl WorkerHostBridge for ScopedWorkers {
    /// 【个人助手】【子代理控制】接收工具请求，按所属 Bot 过滤任务和派发范围，返回受限结果。
    fn dispatch<'a>(&'a self, mut request: Request) -> WorkerBridgeFuture<'a, Response> {
        Box::pin(async move {
            if (self.readonly || self.guard.policy.mode == BotPermissionMode::ReadOnly)
                && matches!(
                    &request,
                    Request::Attach { .. } | Request::Send { .. } | Request::Merge { .. }
                )
            {
                return reject("只读模式不允许接管、追加子任务或合并改动");
            }
            // 1. 父级权限只经内部通道传递，不能通过模型或外部请求自行声明
            match &mut request {
                Request::Spawn {
                    cwd,
                    mode,
                    permission,
                    readonly,
                    wait,
                    parent_session_id,
                    scope,
                    acp,
                    ..
                } => {
                    let mut ceiling = (*self.guard).clone();
                    let Some(root) = self
                        .cwd
                        .join(&*cwd)
                        .canonicalize()
                        .ok()
                        .filter(|p| p.is_dir() && ceiling.inside(&self.cwd, p))
                    else {
                        return reject("子代理工作目录超出授权范围");
                    };
                    *cwd = root.to_string_lossy().into_owned();
                    if let Some(sub) = scope {
                        let Ok(subroot) = root.join(&*sub).canonicalize() else {
                            return reject("子代理范围不存在");
                        };
                        if !subroot.starts_with(&root) || !subroot.is_dir() {
                            return reject("子代理范围超出工作目录");
                        }
                        *sub = subroot.to_string_lossy().into_owned();
                    }
                    *wait = false;
                    *parent_session_id = Some(self.parent.clone());
                    if self.readonly
                        || ceiling.policy.mode == BotPermissionMode::ReadOnly
                        || *readonly
                        || *permission == Some(WorkerPermissionPolicy::Readonly)
                        || mode.as_deref() == Some("plan")
                    {
                        ceiling.policy.mode = BotPermissionMode::ReadOnly;
                        *readonly = true;
                    }
                    if acp.as_deref().is_some_and(|s| s != "builtin")
                        && ceiling.policy.mode != BotPermissionMode::FullAccess
                    {
                        return reject(
                            "当前授权范围要求使用内置子代理，外部后端无法继承目录和工具限制",
                        );
                    }
                    return self.bridge.spawn_for_bot(request, Arc::new(ceiling)).await;
                }
                Request::Backends | Request::Sessions => {
                    return self.bridge.dispatch(request).await;
                }
                Request::Attach {
                    permission,
                    wait,
                    parent_session_id,
                    ..
                } => {
                    *wait = false;
                    *permission = Some(WorkerPermissionPolicy::Ask);
                    *parent_session_id = Some(self.parent.clone());
                    return self.bridge.dispatch(request).await;
                }
                _ => {}
            }
            // 【个人助手】【任务来源】访客输入不得接续已获得所有者工作区授权的子会话
            if !self.guard.owner_request && matches!(request, Request::Send { .. }) {
                return reject("只有所有者可以向既有子会话追加指令");
            }
            // 2. 名称只在本 Bot 内解析，操作前换成不可混淆的任务编号
            let Response::Ok { mut workers, .. } = self.bridge.dispatch(Request::List).await else {
                return reject("无法核对子代理归属");
            };
            workers.retain(|w| w.parent_session_id == self.parent);
            let target = match &mut request {
                Request::List => {
                    return Response::Ok {
                        message: format!("共 {} 个子代理", workers.len()),
                        workers,
                        worker: None,
                        reply: None,
                        capabilities: None,
                    };
                }
                Request::Status { target, .. }
                | Request::Cancel { target }
                | Request::Merge { target, .. }
                | Request::Send { target, .. }
                | Request::Close {
                    target: Some(target),
                    all: false,
                }
                | Request::Detach {
                    target: Some(target),
                } => target,
                _ => return reject("请指定本 Bot 下的单个子代理"),
            };
            let found = workers.iter().find(|w| w.worker_id == *target).or_else(|| {
                let mut named = workers.iter().filter(|w| w.name == *target);
                let first = named.next()?;
                named.next().is_none().then_some(first)
            });
            let Some(worker) = found else {
                return reject("本 Bot 下没有唯一匹配的子代理");
            };
            *target = worker.worker_id.clone();
            self.bridge.dispatch(request).await
        })
    }
}
