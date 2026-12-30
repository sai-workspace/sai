//! 【子会话】【操作路由】复用普通会话的审批和选项控件，保持请求归属独立。
use super::App;
use crate::acp::{ConfigOption, PermissionRequest};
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
    #[allow(dead_code)]
    pub(super) sending: Option<Value>,
}

impl ChildControls {
    /// 【子会话】【同步状态】用 permission 和 options 刷新控件，同一审批保留选择和滚动位置
    #[allow(dead_code)]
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

    /// 【共享服务】【审批选择】把选中的 option 绑定到当前共享 Worker 权限请求并转发服务端。
    ///
    /// 参数:
    /// - `option`: 选中的选项 ID，`None` 表示拒绝
    pub(super) fn submit_child_permission(&mut self, option: Option<String>) {
        let Some((req, _)) = &self.permission else {
            return;
        };
        let rpc = req.rpc_id.clone();
        let Some(tab) = self.child_tabs.current() else {
            return;
        };
        let parent = tab.shared_parent.clone();
        let worker_id = tab.worker_id.clone();
        let sending = tab.controls.sending.is_some();
        let Some(parent) = parent else {
            self.toast("仅共享服务托管的 Worker 支持远程审批", true);
            return;
        };
        let Some(worker_id) = worker_id else {
            return;
        };
        if sending {
            return;
        }
        if self.spawn_shared_answer_permission(parent, worker_id, rpc.clone(), option)
            && let Some(tab) = self.child_tabs.current_mut()
        {
            tab.controls.sending = Some(rpc);
        }
    }

    /// 【共享服务】【配置选择】将 key 和 value 发给共享 Worker 的实际子会话，等待新快照确认。
    ///
    /// 参数:
    /// - `key`: 逻辑配置键（`model` / `thought_level`）
    /// - `value`: 目标配置值
    pub(super) fn submit_child_option(&mut self, key: &str, value: String) {
        let Some(tab) = self.child_tabs.current() else {
            return;
        };
        let parent = tab.shared_parent.clone();
        let worker_id = tab.worker_id.clone();
        let option = tab.controls.option(key).map(|opt| {
            (
                opt.id.clone(),
                opt.current_value.clone(),
                opt.options.iter().any(|o| o.value == value),
            )
        });
        let worker_session = tab.transcript.session_id.clone();
        let Some(parent) = parent else {
            self.toast("仅共享服务托管的 Worker 支持远程配置", true);
            return;
        };
        let Some(worker_id) = worker_id else {
            return;
        };
        let Some((config_id, current_value, accepts)) = option else {
            return;
        };
        if current_value == value || !accepts {
            return;
        }
        let Some(worker_session) = worker_session else {
            self.toast("Worker 会话尚未就绪，未发送配置", true);
            return;
        };
        self.spawn_shared_worker_option(parent, worker_id, worker_session, config_id, value);
    }
}
