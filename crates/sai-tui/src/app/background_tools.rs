//! 【终端】【工具转后台】校验当前主会话并直接发送移交请求。

use super::App;
use crate::acp::AcpCommand;
use crate::backend::BackendHandle;
use crate::i18n::t;

#[cfg(test)]
#[path = "background_tools_tests.rs"]
mod tests;

impl App {
    /// 【终端】【检查移交目标】返回当前内置主会话的客户端和会话 ID，无法移交时返回提示。
    fn background_tool_target(&self) -> Result<(&BackendHandle, &str), &'static str> {
        let lang = self.tool_labels;
        if self.active_backend_id != 0
            || !self.primary_host.is_builtin
            || self.active_worker.is_some()
            || self.child_tabs.active.is_some()
            || self.current_bot_id().is_some()
        {
            return Err(t(
                lang,
                "仅内置内核主会话支持转后台",
                "Requires the built-in main session",
            ));
        }
        let Some((client, session_id)) = self
            .client
            .as_ref()
            .zip(self.transcript.session_id.as_deref())
            .filter(|(_, id)| !self.connecting && !id.is_empty())
        else {
            return Err(t(lang, "会话尚未就绪", "Session not ready"));
        };
        if !self.background.has_backgroundable_tool() {
            return Err(t(
                lang,
                "当前没有可转后台的工具",
                "No tools available to background",
            ));
        }
        Ok((client, session_id))
    }

    /// 【终端】【移交快捷键】当前主会话有可移交工具且没有输入和附件时返回 `true`。
    pub(super) fn background_shortcut_available(&self) -> bool {
        self.editor.is_empty()
            && self.pending_images.is_empty()
            && self.background_tool_target().is_ok()
    }

    /// 【终端】【移交命令】识别输入 text 中的 `/bg-tools`，返回是否已在本地处理。
    pub(super) fn handle_background_command(&mut self, text: &str) -> bool {
        let mut parts = text.split_whitespace();
        if !parts
            .next()
            .is_some_and(|cmd| cmd.eq_ignore_ascii_case("/bg-tools"))
        {
            return false;
        }
        if parts.next().is_some() {
            self.toast(
                t(self.tool_labels, "用法: /bg-tools", "Usage: /bg-tools"),
                true,
            );
        } else {
            self.request_background_tools();
        }
        true
    }

    /// 【终端】【请求移交】立即请求移交全部可用工具，等待内核的工具更新确认后台状态。
    pub(super) fn request_background_tools(&mut self) {
        match self.background_tool_target() {
            Ok((client, session_id)) => client.send(AcpCommand::SetConfigOption {
                session_id: session_id.into(),
                config_id: "__background_tool__".into(),
                value: String::new(),
            }),
            Err(message) => self.toast(message, true),
        }
    }
}
