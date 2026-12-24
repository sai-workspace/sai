//! 【子会话】【输入提交】仅保留只读子会话查看；守护进程托管 Worker 的远程发送已移除。

use super::App;

impl App {
    /// 【子会话】【提交指令】只读子会话不允许发送消息。
    pub(super) fn submit_child_message(&mut self) {
        self.toast("子会话为只读记录，远程 Worker 发送已移除", true);
    }
}
