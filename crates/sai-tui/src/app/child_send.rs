//! 【常驻 Bot】【Worker 消息】按提交时的目标发送文本，回执只处理原标签中的同一份草稿

use super::App;
use super::child_tabs::ChildKind;
use crate::personal::daemon_attach::DaemonAttachEvent;
use sai_server::ipc::attach::AttachClient;

impl App {
    /// 【常驻 Bot】【提交指令】读取当前子标签的文本与目标，成功发起后登记请求编号
    pub(super) fn submit_child_message(&mut self) {
        let Some(tab) = self.child_tabs.current() else {
            return;
        };
        if tab.kind != ChildKind::Interactive || tab.pending_send.is_some() {
            return;
        }
        let Some(worker_id) = tab.worker_id.clone() else {
            return;
        };
        let prompt = tab.editor.expanded_text();
        if self.handle_background_command(&prompt) {
            return;
        }
        if matches!(prompt.trim(), "/context info" | "/ctx info") {
            self.child_tabs
                .current_mut()
                .unwrap()
                .editor
                .take_and_record();
            self.open_context_inspector();
            return;
        }
        if matches!(prompt.trim(), "/model" | "/effort") {
            let model = prompt.trim() == "/model";
            self.child_tabs
                .current_mut()
                .unwrap()
                .editor
                .take_and_record();
            use crate::ui::overlay::PickerKind;
            if model {
                self.open_config_picker("model", "选择模型", PickerKind::Model);
            } else {
                self.open_config_picker("thought_level", "选择思考等级", PickerKind::Effort);
            }
            return;
        }
        if prompt.trim().is_empty() {
            return;
        }
        self.child_tabs.next_send = self.child_tabs.next_send.wrapping_add(1);
        let id = self.child_tabs.next_send;
        if self.send_daemon_worker(self.child_tabs.owner.clone(), worker_id, prompt, Some(id))
            && let Some(tab) = self.child_tabs.current_mut()
        {
            tab.pending_send = Some(id);
        }
    }

    /// 【常驻 Bot】【投递消息】向 bot_id 管理的 worker_id 发送 prompt，request_id 仅用于子标签，返回是否已发起
    pub(super) fn send_daemon_worker(
        &mut self,
        bot_id: String,
        worker_id: String,
        prompt: String,
        request_id: Option<u64>,
    ) -> bool {
        // 1. 【常驻 Bot】【固定目标】切换会话后禁止向旧目标发送或转投主会话
        if self.current_bot_id().as_deref() != Some(&bot_id) {
            self.toast("当前 Bot 已切换，未发送消息", true);
            return false;
        }
        let Some(tx) = self.personal_live.daemon_tx.clone() else {
            self.toast("守护进程尚未连接，未发送消息", true);
            return false;
        };
        // 2. 【常驻 Bot】【异步投递】交由守护进程判断实时忙碌状态，仅等待投递结果
        tokio::spawn(async move {
            let result = async {
                AttachClient::discover(None)
                    .await?
                    .bot_worker_send(&bot_id, &worker_id, &prompt, false, None)
                    .await
            }
            .await;
            let (ok, message) = result.unwrap_or_else(|err| (false, format!("发送失败：{err}")));
            let _ = tx.send(DaemonAttachEvent::WorkerSent {
                bot_id,
                worker_id,
                request_id,
                prompt,
                ok,
                message,
            });
        });
        true
    }

    /// 【常驻 Bot】【确认投递】按 bot_id、worker_id 和 request_id 匹配请求，仅在 ok 且草稿仍为 prompt 时清除，并显示 message
    pub(crate) fn finish_child_send(
        &mut self,
        bot_id: &str,
        worker_id: &str,
        request_id: Option<u64>,
        prompt: &str,
        ok: bool,
        message: String,
    ) {
        if self.current_bot_id().as_deref() != Some(bot_id) {
            return;
        }
        if let Some(id) = request_id {
            let Some(tab) = self.child_tabs.tabs.iter_mut().find(|tab| {
                tab.worker_id.as_deref() == Some(worker_id) && tab.pending_send == Some(id)
            }) else {
                return;
            };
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
