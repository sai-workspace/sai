//! 【子会话】【操作路由】复用普通会话的审批和选项控件，保持请求归属独立。
use super::App;
use crate::acp::{ConfigOption, PermissionRequest};
use crate::personal::daemon_attach::DaemonAttachEvent;
use sai_server::ipc::attach::AttachClient;
use serde_json::Value;

#[derive(Default)]
pub(crate) struct ChildControls {
    pub permission: Option<(PermissionRequest, usize)>,
    pub expanded: bool,
    pub todo_expanded: bool,
    pub cwd: String,
    pub model: String,
    pub scroll: usize,
    pub options: Vec<ConfigOption>,
    sending: Option<Value>,
}

impl ChildControls {
    /// 【子会话】【同步状态】用 permission 和 options 刷新控件，同一审批保留选择和滚动位置
    pub fn refresh(&mut self, permission: Option<PermissionRequest>, options: Vec<ConfigOption>) {
        self.options = options;
        let same = self
            .permission
            .as_ref()
            .zip(permission.as_ref())
            .is_some_and(|((old, _), new)| {
                old.rpc_id == new.rpc_id
                    && old.session_id == new.session_id
                    && old.tool_call_id == new.tool_call_id
            });
        if !same {
            self.scroll = 0;
            self.sending = None;
        }
        let selection = self
            .permission
            .as_ref()
            .filter(|_| same)
            .and_then(|(old, i)| old.options.get(*i));
        self.permission = permission.map(|req| {
            let index = selection
                .and_then(|opt| {
                    req.options
                        .iter()
                        .position(|o| o.option_id == opt.option_id)
                })
                .unwrap_or(0);
            (req, index)
        });
    }

    /// 【子会话】【模型选项】按类型 key 返回后端声明的实际配置
    pub fn option(&self, key: &str) -> Option<&ConfigOption> {
        self.options.iter().find(|o| {
            o.category == key
                || o.id == key
                || (key == "thought_level" && o.id == "reasoning_effort")
        })
    }
}

enum Control {
    Permission(Value, bool, Option<String>),
    Option(String, String, String),
}

impl App {
    /// 【子会话】【判断审批】返回前台子标签是否有待处理请求
    pub(super) fn child_waiting(&self) -> bool {
        self.child_tabs
            .current()
            .is_some_and(|tab| tab.controls.permission.is_some())
    }

    /// 【子会话】【审批抽屉】用子标签状态执行同步交互 action，恢复父标签后返回交互结果
    pub(super) fn with_child_permission<T>(&mut self, action: impl FnOnce(&mut Self) -> T) -> T {
        let controls = &mut self.child_tabs.current_mut().unwrap().controls;
        std::mem::swap(&mut self.permission, &mut controls.permission);
        std::mem::swap(&mut self.permission_detail_scroll, &mut controls.scroll);
        let result = action(self);
        let controls = &mut self.child_tabs.current_mut().unwrap().controls;
        std::mem::swap(&mut self.permission, &mut controls.permission);
        std::mem::swap(&mut self.permission_detail_scroll, &mut controls.scroll);
        result
    }

    /// 【子会话】【审批选择】把选中的 option 绑定到当前抽屉对应的 Worker 请求
    pub(super) fn submit_child_permission(&mut self, option: Option<String>) {
        let Some((req, _)) = &self.permission else {
            return;
        };
        let rpc = req.rpc_id.clone();
        let Some(tab) = self.child_tabs.current() else {
            return;
        };
        if tab.controls.sending.is_some() {
            return;
        }
        let allow = req
            .options
            .iter()
            .any(|o| Some(&o.option_id) == option.as_ref() && o.kind.starts_with("allow"));
        if self.dispatch_control(Control::Permission(rpc.clone(), allow, option)) {
            self.child_tabs.current_mut().unwrap().controls.sending = Some(rpc);
        }
    }

    /// 【子会话】【配置选择】将 key 和 value 发给实际子会话，等待新快照确认
    pub(super) fn submit_child_option(&mut self, key: &str, value: String) {
        let Some(tab) = self.child_tabs.current() else {
            return;
        };
        let Some(opt) = tab.controls.option(key) else {
            return;
        };
        let Some(session) = tab.transcript.session_id.clone() else {
            return;
        };
        if opt.current_value != value && opt.options.iter().any(|o| o.value == value) {
            self.dispatch_control(Control::Option(session, opt.id.clone(), value));
        }
    }

    /// 【子会话】【异步投递】绑定当前 Bot 和 Worker 后提交 control，返回是否启动请求
    fn dispatch_control(&mut self, control: Control) -> bool {
        let bot = self.child_tabs.owner.clone();
        let Some(worker) = self.child_tabs.current().and_then(|t| t.worker_id.clone()) else {
            return false;
        };
        let Some(tx) = self
            .personal_live
            .daemon_tx
            .clone()
            .filter(|_| self.current_bot_id().as_ref() == Some(&bot))
        else {
            self.toast("未连接当前 Bot 的守护进程", true);
            return false;
        };
        tokio::spawn(async move {
            let rpc = match &control {
                Control::Permission(id, ..) => Some(id.clone()),
                _ => None,
            };
            let result = tokio::time::timeout(std::time::Duration::from_secs(8), async {
                let client = AttachClient::discover(None).await?;
                match control {
                    Control::Permission(id, allow, option) => {
                        client
                            .resolve_worker_request(&bot, &worker, &id, allow, option)
                            .await
                    }
                    Control::Option(session, key, value) => {
                        client
                            .configure_worker(&bot, &worker, &session, &key, &value)
                            .await
                    }
                }
            })
            .await;
            let error = match result {
                Ok(Ok(())) => None,
                Ok(Err(e)) => Some(format!("操作未送达 · {e}")),
                Err(_) => Some("响应超时，请核对最新状态".into()),
            };
            let _ = tx.send(DaemonAttachEvent::WorkerControl {
                bot,
                worker,
                rpc,
                error,
            });
        });
        true
    }

    /// 【子会话】【投递回执】仅向匹配 bot、worker 和 rpc 的标签反馈 error，失败时恢复重试
    pub(crate) fn finish_worker_control(
        &mut self,
        bot: String,
        worker: String,
        rpc: Option<Value>,
        error: Option<String>,
    ) {
        if self.child_tabs.owner != bot {
            return;
        }
        let Some(tab) = self
            .child_tabs
            .tabs
            .iter_mut()
            .find(|t| t.worker_id.as_ref() == Some(&worker))
        else {
            return;
        };
        if let Some(id) = rpc {
            if tab.controls.sending.as_ref() != Some(&id) {
                return;
            }
            tab.controls.sending = None;
            if error.is_none() {
                tab.controls.permission = None;
            }
        }
        if let Some(msg) = error {
            self.toast(format!("{worker} · {msg}"), true);
        }
    }
}
