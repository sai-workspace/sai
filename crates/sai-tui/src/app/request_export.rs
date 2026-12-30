//! 【终端】【请求导出】在本地处理调试命令，导出过程不发送消息、不占用对话队列。

use std::path::PathBuf;

use crate::acp::AcpCommand;
use crate::i18n::{is_en, t};

use super::App;

impl App {
    /// 【终端】【请求导出】把可选文件名 arg 和前台会话编号发送给内置后端，无返回值。
    pub(super) fn export_request(&mut self, arg: &str) {
        let lang = self.tool_labels;
        // 1. 不把导出命令或本机路径转交外部模型
        let Some(session_id) = self
            .transcript
            .session_id
            .clone()
            .filter(|_| !self.connecting)
        else {
            self.toast(
                t(
                    lang,
                    "会话尚未就绪，请稍后重试",
                    "Session not ready yet. Please try again.",
                ),
                true,
            );
            return;
        };
        let Some(client) = self
            .active_client()
            .filter(|_| self.active_backend_is_builtin())
        else {
            self.toast(
                t(
                    lang,
                    "仅内置内核支持 /export-request",
                    "Only the built-in backend supports /export-request",
                ),
                true,
            );
            return;
        };
        // 2. 相对路径由内核按照会话工作目录解析，保留路径中的空格
        client.send(AcpCommand::ExportRequest {
            session_id,
            path: (!arg.is_empty()).then(|| PathBuf::from(arg)),
        });
    }

    /// 【终端】【导出回执】只为当前 backend_id 与 session_id 展示 result 中的路径或错误，无返回值。
    pub(super) fn request_exported(
        &mut self,
        backend_id: u64,
        session_id: String,
        result: std::io::Result<Option<PathBuf>>,
    ) {
        if self.active_backend_id != backend_id
            || self.transcript.session_id.as_ref() != Some(&session_id)
        {
            return;
        }
        let lang = self.tool_labels;
        match result {
            Ok(Some(path)) => {
                let location = crate::paths::collapse_home_dir(&path.to_string_lossy());
                let message = if is_en(lang) {
                    format!("Request saved to {location} (contains conversation data)")
                } else {
                    format!("请求已导出至 {location}（含会话内容）")
                };
                self.toast(message, false);
            }
            Ok(None) => self.toast(
                t(
                    lang,
                    "本次会话还没有可导出的模型请求",
                    "No model request to export in this session yet",
                ),
                true,
            ),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => self.toast(
                t(
                    lang,
                    "文件已存在，请指定其他导出路径",
                    "File exists. Choose a different export path.",
                ),
                true,
            ),
            Err(err) => {
                let prefix = t(lang, "请求导出失败", "Request export failed");
                self.toast(format!("{prefix}: {err}"), true);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::AcpEvent;
    use crate::backend::BackendHandle;
    use crate::i18n::UiLang;
    use crossterm::event::KeyCode;
    use tokio::sync::mpsc;

    /// 【终端】【请求导出】用模拟命令通道构造已连接的应用，无参数，返回应用和命令接收端。
    fn connected() -> (App, mpsc::UnboundedReceiver<AcpCommand>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let mut app = App::new(
            Some(BackendHandle::dummy_for_test(tx)),
            "/tmp".into(),
            None,
            true,
            false,
        );
        app.connecting = false;
        app.transcript.session_id = Some("main".into());
        (app, rx)
    }

    /// 【终端】【请求导出】验证补全、回车和带空格的文件名，忙碌时也不能发起新的对话或排队。
    #[test]
    fn export_request_completes_and_bypasses_prompt_queue() {
        let (mut app, mut rx) = connected();
        app.busy = true;
        app.editor.set_text("/export-req");
        app.handle_key(KeyCode::Tab.into());
        assert_eq!(app.editor.text(), "/export-request");
        app.handle_key(KeyCode::Enter.into());
        assert!(
            matches!(rx.try_recv(), Ok(AcpCommand::ExportRequest { session_id, path: None }) if session_id == "main")
        );
        app.editor.set_text("/export-request with spaces.json");
        app.handle_key(KeyCode::Enter.into());
        assert!(
            matches!(rx.try_recv(), Ok(AcpCommand::ExportRequest { path: Some(path), .. }) if path == std::path::Path::new("with spaces.json"))
        );
        assert!(app.busy && app.queued_messages.is_empty());
        assert!(app.transcript.entries.is_empty() && rx.try_recv().is_err());
    }

    /// 【终端】【请求导出】不向外部后端发送路径，未就绪、无快照或过期回执不改变会话内容。
    #[test]
    fn export_request_rejects_external_and_ignores_unrelated_receipts() {
        let (mut app, mut rx) = connected();
        app.tool_labels = UiLang::Semantic;
        app.primary_host.is_builtin = false;
        app.submit_text("/export-request private.json".into());
        assert!(rx.try_recv().is_err());
        assert!(app.toast.take().unwrap().0.contains("built-in"));
        app.primary_host.is_builtin = true;
        app.connecting = true;
        app.submit_text("/export-request".into());
        assert!(rx.try_recv().is_err());
        assert!(app.toast.take().unwrap().1);
        app.connecting = false;
        app.handle_acp_event(AcpEvent::RequestExported {
            session_id: "other".into(),
            result: Ok(None),
        });
        assert!(app.toast.is_none());
        app.handle_acp_event(AcpEvent::RequestExported {
            session_id: "main".into(),
            result: Ok(None),
        });
        assert!(app.toast.take().unwrap().0.contains("No model request"));
        app.handle_acp_event(AcpEvent::RequestExported {
            session_id: "main".into(),
            result: Ok(Some("selected.json".into())),
        });
        assert!(app.toast.take().unwrap().0.contains("selected.json"));
        assert!(app.transcript.entries.is_empty());
    }
}
