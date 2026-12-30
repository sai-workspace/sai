//! 【输入框】【粘贴路由】按当前窗口与输入模式区分终端文本、对话文本及图片附件。

use super::App;
use crate::clipboard::{self, ClipboardContent};

impl App {
    /// 【输入框】【粘贴内容】将 text 交给当前可见控件，禁止向被遮挡的输入框写入，无返回值。
    pub fn handle_paste(&mut self, text: String) {
        if self.should_quit || self.usage_page.is_some() {
            return;
        }
        if self.paste_search(&text) {
            return;
        }
        if let Some(hub) = self.personal_hub.as_mut() {
            use crate::personal::state::PersonalPromptMode::*;
            if let CreateBotId { buffer } | AnswerInbox { buffer, .. } = &mut hub.prompt {
                buffer.push_str(&text.replace(['\r', '\n', '\t'], " "));
            }
            return;
        }
        // 1. 浮层与子标签独占粘贴，不能把内容交给被遮挡的终端或草稿
        self.windows_paste.reset();
        if self.prompt_viewer.is_some()
            || self.knowledge_manager.as_mut().is_some_and(|mgr| {
                if let Some(draft) = mgr.config_draft_mut() {
                    draft.paste(&text);
                }
                true
            })
            || self.tree_viewer.is_some()
            || self.wechat.login_overlay.is_some()
            || self.handle_connect_paste(&text)
            || self.handle_goal_modal_paste(&text)
            || self.handle_model_config_paste(&text)
            || self.handle_acp_config_paste(&text)
            || self.handle_prompt_config_paste(&text)
            || self.usage_modal.is_some()
            || self.btw_modal.is_some()
        {
            return;
        }
        if let Some(tab) = self.child_tabs.current_mut() {
            if tab.kind == super::child_tabs::ChildKind::Interactive
                && tab.controls.permission.is_none()
            {
                tab.editor.insert_pasted_text(&text);
            }
            return;
        }
        if self.permission.is_some() {
            return;
        }
        if let Some(state) = self.elicitation.as_mut() {
            state.append_answer(&text);
            return;
        }
        // 2. 终端接收原始文本，只有对话输入框才会识别图片路径和文本块
        if self.paste_shell(&text) {
            return;
        }
        // 部分终端在剪贴板为图片时会发出空 Bracketed Paste 事件，趁机主动探测系统剪贴板图片
        if text.is_empty() {
            self.paste_from_clipboard(true);
            return;
        }
        self.insert_pasted_text(text);
    }

    /// 【输入框】【插入内容】将 text 写入对话草稿并识别图片路径，无返回值。
    pub(super) fn insert_pasted_text(&mut self, text: String) {
        self.transcript.dismiss_prediction();
        if let Some(imgs) = clipboard::try_load_pasted_image_paths(&text) {
            self.attach_images(imgs);
            return;
        }
        if let Some((_marker, lines, chars)) = self.editor.insert_pasted_text(&text) {
            self.toast(
                format!("已粘贴为原子文本块 ({lines} 行 / {chars} 字，退格一键删除)"),
                false,
            );
        }
    }

    /// 【输入框】【读取剪贴板】按 image_only 决定是否仅读取图片，将结果写入对话草稿，无返回值。
    pub(super) fn paste_from_clipboard(&mut self, image_only: bool) {
        match clipboard::read_clipboard(image_only) {
            ClipboardContent::Images(imgs) => self.attach_images(imgs),
            ClipboardContent::Text(s) => self.insert_pasted_text(s),
            ClipboardContent::Empty => {
                self.toast("剪贴板中没有图片或文字", true);
            }
        }
    }
}
