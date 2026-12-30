//! 【共享服务】【远程操作回执】负责子标签审批、配置与消息的异步转发，并消费执行结果更新界面。

use std::time::Duration;

use sai_core::worker::{WorkerRpcRequest, WorkerRpcResponse};
use serde_json::Value;

use super::App;
use super::worker_shared::SharedWorkerAction;

const SHARED_ACTION_TIMEOUT_SECS: u64 = 30;

impl App {
    /// 【共享服务】【提交审批】把子标签审批抽屉的选择转发至共享服务。
    ///
    /// 参数:
    /// - `parent`: 父会话 ID
    /// - `worker_id`: Worker 短 ID
    /// - `rpc_id`: 权限请求 JSON-RPC ID
    /// - `option_id`: 选中的选项 ID，`None` 表示拒绝
    pub(super) fn spawn_shared_answer_permission(
        &mut self,
        parent: String,
        worker_id: String,
        rpc_id: Value,
        option_id: Option<String>,
    ) -> bool {
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            self.toast("当前运行时不支持共享 Worker 审批", true);
            return false;
        };
        let client = match self.shared_worker_client(&parent) {
            Ok(client) => client,
            Err(reason) => {
                self.toast(reason, true);
                return false;
            }
        };
        let tx = self.workers.shared.action_sender();
        let wake = self.workers.event_tx.clone();
        handle.spawn(async move {
            let error =
                match tokio::time::timeout(Duration::from_secs(SHARED_ACTION_TIMEOUT_SECS), async {
                    client
                        .answer_worker(&parent, worker_id.clone(), rpc_id.clone(), option_id)
                        .await
                        .map_err(|err| format!("{err:#}"))
                })
                .await
                {
                    Ok(Ok(())) => None,
                    Ok(Err(err)) => Some(format!("审批未送达 · {err}")),
                    Err(_) => Some("审批响应超时，请核对最新状态".into()),
                };
            let _ = tx.send(SharedWorkerAction::PermissionFinished {
                parent,
                worker_id,
                rpc_id,
                error,
            });
            if let Some(wake) = wake {
                let _ = wake.send((u64::MAX, crate::acp::AcpEvent::HostConfigReloaded));
            }
        });
        true
    }

    /// 【共享服务】【提交配置】把子标签模型/思考等级选择转发至共享服务。
    ///
    /// 参数:
    /// - `parent`: 父会话 ID
    /// - `worker_id`: Worker 短 ID
    /// - `worker_session`: Worker 当前 ACP 会话 ID
    /// - `key`: 配置键
    /// - `value`: 目标配置值
    pub(super) fn spawn_shared_worker_option(
        &mut self,
        parent: String,
        worker_id: String,
        worker_session: String,
        key: String,
        value: String,
    ) -> bool {
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            self.toast("当前运行时不支持共享 Worker 配置", true);
            return false;
        };
        let client = match self.shared_worker_client(&parent) {
            Ok(client) => client,
            Err(reason) => {
                self.toast(reason, true);
                return false;
            }
        };
        let tx = self.workers.shared.action_sender();
        let wake = self.workers.event_tx.clone();
        handle.spawn(async move {
            let error =
                match tokio::time::timeout(Duration::from_secs(SHARED_ACTION_TIMEOUT_SECS), async {
                    let accepted = client
                        .worker_option(&parent, worker_id.clone(), worker_session, key, value)
                        .await
                        .map_err(|err| format!("{err:#}"))?;
                    if accepted {
                        Ok(())
                    } else {
                        Err("服务未接受该配置项".to_string())
                    }
                })
                .await
                {
                    Ok(Ok(())) => None,
                    Ok(Err(err)) => Some(format!("配置未送达 · {err}")),
                    Err(_) => Some("配置响应超时，请核对最新状态".into()),
                };
            let _ = tx.send(SharedWorkerAction::OptionFinished {
                parent,
                worker_id,
                error,
            });
            if let Some(wake) = wake {
                let _ = wake.send((u64::MAX, crate::acp::AcpEvent::HostConfigReloaded));
            }
        });
        true
    }

    /// 【共享服务】【提交消息】向共享 Worker 发送子标签输入文本。
    ///
    /// 参数:
    /// - `parent`: 父会话 ID
    /// - `worker_id`: Worker 短 ID
    /// - `request_id`: 子标签本地投递编号
    /// - `prompt`: 指令文本
    pub(super) fn spawn_shared_worker_send(
        &mut self,
        parent: String,
        worker_id: String,
        request_id: u64,
        prompt: String,
    ) -> bool {
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            self.toast("当前运行时不支持共享 Worker 消息发送", true);
            return false;
        };
        let client = match self.shared_worker_client(&parent) {
            Ok(client) => client,
            Err(reason) => {
                self.toast(reason, true);
                return false;
            }
        };
        let tx = self.workers.shared.action_sender();
        let wake = self.workers.event_tx.clone();
        handle.spawn(async move {
            let request = WorkerRpcRequest::Send {
                target: worker_id.clone(),
                prompt: prompt.clone(),
                timeout_secs: None,
                wait: false,
            };
            let response = run_shared_worker_request(client, parent.clone(), request).await;
            let (ok, message) = match response {
                WorkerRpcResponse::Ok { message, .. } => (true, message),
                WorkerRpcResponse::Sessions { message, .. } => (true, message),
                WorkerRpcResponse::Err { message } => (false, message),
            };
            let _ = tx.send(SharedWorkerAction::SendFinished {
                parent,
                worker_id,
                request_id,
                prompt,
                ok,
                message,
            });
            if let Some(wake) = wake {
                let _ = wake.send((u64::MAX, crate::acp::AcpEvent::HostConfigReloaded));
            }
        });
        true
    }

    /// 【共享服务】【应用回执】在定时节拍中消费远程操作结果，更新子标签与 Toast。
    ///
    /// 返回:
    /// - 有界面状态变化时返回 `true`
    pub(crate) fn drain_shared_worker_actions(&mut self) -> bool {
        let actions = self.workers.shared.drain_actions();
        if actions.is_empty() {
            return false;
        }
        for action in actions {
            match action {
                SharedWorkerAction::Toast { message, is_error } => {
                    self.toast(message, is_error);
                }
                SharedWorkerAction::PermissionFinished {
                    parent,
                    worker_id,
                    rpc_id,
                    error,
                } => {
                    if let Some(tab) = self.child_tabs.tabs.iter_mut().find(|tab| {
                        tab.shared_parent.as_deref() == Some(parent.as_str())
                            && tab
                                .worker_id
                                .as_deref()
                                .is_some_and(|wid| wid.eq_ignore_ascii_case(&worker_id))
                    }) {
                        if tab.controls.sending.as_ref() == Some(&rpc_id) {
                            tab.controls.sending = None;
                        }
                        if error.is_none()
                            && tab
                                .controls
                                .permission
                                .as_ref()
                                .is_some_and(|(req, _)| req.rpc_id == rpc_id)
                        {
                            tab.controls.permission = None;
                        }
                    }
                    if let Some(err) = error {
                        self.toast(format!("{worker_id} · {err}"), true);
                    }
                }
                SharedWorkerAction::OptionFinished {
                    parent,
                    worker_id,
                    error,
                } => {
                    let _ = (parent, worker_id);
                    if let Some(err) = error {
                        self.toast(err, true);
                    }
                }
                SharedWorkerAction::SendFinished {
                    parent,
                    worker_id,
                    request_id,
                    prompt,
                    ok,
                    message,
                } => {
                    if let Some(tab) = self.child_tabs.tabs.iter_mut().find(|tab| {
                        tab.shared_parent.as_deref() == Some(parent.as_str())
                            && tab
                                .worker_id
                                .as_deref()
                                .is_some_and(|wid| wid.eq_ignore_ascii_case(&worker_id))
                            && tab.pending_send == Some(request_id)
                    }) {
                        tab.pending_send = None;
                        if ok {
                            if tab.editor.expanded_text() == prompt {
                                tab.editor.take_and_record();
                            }
                            tab.follow = true;
                        }
                    }
                    self.toast(format!("{worker_id} · {message}"), !ok);
                }
            }
        }
        true
    }
}

/// 执行一次共享服务 Worker RPC，统一包装连接、超时与错误消息。
///
/// 参数:
/// - `client`: 父会话原订阅绑定的服务实例
/// - `parent`: 父会话 ID
/// - `request`: 控制请求
///
/// 返回:
/// - 服务端响应或本地包装的错误响应
pub(super) async fn run_shared_worker_request(
    client: sai_client::Client,
    parent: String,
    request: WorkerRpcRequest,
) -> WorkerRpcResponse {
    let result = tokio::time::timeout(Duration::from_secs(SHARED_ACTION_TIMEOUT_SECS), async {
        client
            .worker(&parent, request)
            .await
            .map_err(|err| format!("{err:#}"))
    })
    .await;
    match result {
        Ok(Ok(response)) => response,
        Ok(Err(err)) => WorkerRpcResponse::Err {
            message: format!("共享服务 Worker 请求失败: {err}"),
        },
        Err(_) => WorkerRpcResponse::Err {
            message: "共享服务 Worker 请求超时".into(),
        },
    }
}

/// 将控制响应压缩为 Toast 文案与错误标记。
///
/// 参数:
/// - `response`: Worker RPC 响应
///
/// 返回:
/// - `(文案, 是否错误)`
pub(super) fn response_to_toast(response: &WorkerRpcResponse) -> (String, bool) {
    match response {
        WorkerRpcResponse::Ok { message, .. } => (message.clone(), false),
        WorkerRpcResponse::Sessions { message, .. } => (message.clone(), false),
        WorkerRpcResponse::Err { message } => (message.clone(), true),
    }
}
