//! 【共享服务】【子标签输入提交】向共享服务托管的交互态 Worker 转发指令文本。

use super::App;
use super::child_tabs::ChildKind;

impl App {
    /// 【共享服务】【提交指令】读取当前子标签的文本与目标，成功发起后登记本地投递编号。
    pub(super) fn submit_child_message(&mut self) {
        let Some(tab) = self.child_tabs.current() else {
            return;
        };
        if tab.kind != ChildKind::Interactive || tab.pending_send.is_some() {
            return;
        }
        let Some(parent) = tab.shared_parent.clone() else {
            self.toast("子会话为只读记录，无法发送消息", true);
            return;
        };
        let Some(worker_id) = tab.worker_id.clone() else {
            return;
        };
        let prompt = tab.editor.expanded_text();
        if prompt.trim().is_empty() {
            return;
        }
        self.child_tabs.next_send = self.child_tabs.next_send.wrapping_add(1);
        let request_id = self.child_tabs.next_send;
        if self.spawn_shared_worker_send(parent, worker_id, request_id, prompt)
            && let Some(tab) = self.child_tabs.current_mut()
        {
            tab.pending_send = Some(request_id);
        }
    }
}
