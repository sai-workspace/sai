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

    /// 【子会话】【审批选择】已移除守护进程托管 Worker 的远程审批通道。
    pub(super) fn submit_child_permission(&mut self, _option: Option<String>) {
        self.toast("子会话远程审批已移除", true);
    }

    /// 【子会话】【配置选择】已移除守护进程托管 Worker 的远程配置通道。
    pub(super) fn submit_child_option(&mut self, _key: &str, _value: String) {
        self.toast("子会话远程配置已移除", true);
    }
}
