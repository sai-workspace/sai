//! 键盘快捷键分发、括号/剪贴板粘贴、图片附件与外部编辑器协同。

use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

use crate::clipboard::{self, ClipboardContent};
use crate::completion::CompletionKind;
use crate::input::AtomKind;
use crate::paste::WindowsPasteOutcome;

use crate::ui::overlay::PickerKind;

use super::App;

impl App {
    #[cfg(test)]
    pub fn handle_key(&mut self, key: KeyEvent) {
        self.handle_key_queued(key, false);
    }

    pub fn handle_key_queued(&mut self, key: KeyEvent, has_more_queued_keys: bool) {
        // Windows crossterm 会同时上报 Release 事件，Kitty 增强协议可能上报裸修饰键，统一忽略
        if key.kind == KeyEventKind::Release || matches!(key.code, KeyCode::Modifier(_)) {
            return;
        }

        if self.stopping_bot || self.should_quit {
            return;
        }
        let ctrl_c = is_ctrl_char(key.code, key.modifiers, 'c');
        if !ctrl_c {
            self.last_ctrl_c = None;
        }
        if self
            .picker
            .as_ref()
            .is_some_and(|p| p.kind == PickerKind::Quit)
        {
            self.handle_picker_key(key);
            return;
        }

        if self.inspecting_context() {
            self.windows_paste.reset();
            self.context_key(key);
            return;
        }

        // -1. `/system-prompt` 全屏离屏阅读器独占捕获全部按键（q/Esc 返回主界面）
        if self.prompt_viewer.is_some() {
            self.windows_paste.reset();
            self.handle_prompt_viewer_key(key);
            return;
        }

        // -0.9 `/skills`、`/memory` 与 `/jev` 全屏离屏交互管理视图独占捕获全部按键
        if self.knowledge_manager.is_some() {
            self.windows_paste.reset();
            self.handle_knowledge_manager_key(key);
            return;
        }

        // -0.8 `/tree` 全屏离屏交互分支树视图独占捕获全部按键
        if self.tree_viewer.is_some() {
            self.windows_paste.reset();
            self.handle_tree_viewer_key(key);
            return;
        }

        // -0.7 `/bots`、`/inbox`、`/schedule` Personal Agent 全屏控制中心独占捕获全部按键
        if let Some(hub) = self.personal_hub.as_mut() {
            self.windows_paste.reset();
            if ctrl_c {
                self.request_quit();
                return;
            }
            let outcome = crate::personal::input::handle_personal_hub_key(hub, key);
            self.apply_personal_outcome(outcome);
            return;
        }

        // 0. 微信扫码登录浮层优先捕获按键（Esc 关闭 / R 刷新 / 验证码输入）
        if self.wechat.login_overlay.is_some() {
            self.windows_paste.reset();
            self.handle_wechat_login_key(key);
            return;
        }

        // 0.5 `/connect` 供应商接入向导弹窗优先捕获按键
        if self.connect_modal.is_some() {
            self.windows_paste.reset();
            self.handle_connect_key(key);
            return;
        }

        // 0.6 `/goal` 目标管理与编辑弹窗（与 ui::modals / mouse_overlay 保持严格一致的顶层优先级）
        if self.goal_modal.is_some() {
            self.windows_paste.reset();
            self.handle_goal_modal_key(key);
            return;
        }

        // 0.7 `/context` 及切模型后联动的「思考等级 + 上下文窗口」弹窗捕获按键
        if self.model_config_modal.is_some() {
            self.windows_paste.reset();
            self.handle_model_config_key(key);
            return;
        }

        // 0.75 `/acp config` 共享 ACP 入口与启动命令配置弹窗捕获按键
        if self.acp_config_modal.is_some() {
            self.windows_paste.reset();
            self.handle_acp_config_key(key);
            return;
        }

        // 0.76 `/prompt-config` 内置提示词配置弹窗捕获按键
        if self.prompt_config_modal.is_some() {
            self.windows_paste.reset();
            self.handle_prompt_config_key(key);
            return;
        }

        // 0.77 `/usage` AGY 账号额度弹窗捕获按键
        if self.usage_modal.is_some() {
            self.windows_paste.reset();
            self.handle_usage_modal_key(key);
            return;
        }

        // 0.78 `/btw` 旁路追问浮窗捕获按键
        if self.btw_modal.is_some() {
            self.windows_paste.reset();
            self.handle_btw_key(key);
            return;
        }

        // 1. 模态选择器（视觉与鼠标均位于底部抽屉之上，按键路由必须一致防止误操作隐藏抽屉）
        if self.picker.is_some() {
            self.windows_paste.reset();
            self.handle_picker_key(key);
            return;
        }

        if ctrl_c {
            self.windows_paste.reset();
            // 若存在鼠标划词选区，Ctrl+C 直接复制选区并取消高亮
            if let Some(sel) = self.selection.take() {
                let text = self.last_hits.extract_selection(sel);
                if !text.is_empty() {
                    let count = text.chars().count();
                    clipboard::copy_text(&text);
                    let msg = if crate::i18n::is_en(self.tool_labels) {
                        format!("Copied selection ({count} chars)")
                    } else {
                        format!("已复制选中内容 ({count} 字符)")
                    };
                    self.toast(msg, false);
                    return;
                }
            }
            // 【终端】【Bot 退出】在子标签和审批抽屉接管按键前确认退出，保留未发送的草稿
            if self.child_tabs.active.is_some() || self.current_bot_id().is_some() {
                self.request_quit();
                return;
            }
        }
        if is_ctrl_char(key.code, key.modifiers, 'h')
            && (self.child_tabs.active.is_some()
                || (self.permission.is_none() && self.elicitation.is_none()))
        {
            self.open_input_history();
            return;
        }
        if self.handle_preview_shortcut(key) {
            self.windows_paste.reset();
            return;
        }
        if self.child_tabs.active.is_some() {
            if self.child_waiting() {
                self.with_child_permission(|app| app.handle_permission_key(key));
            } else if !self.handle_child_key(key) {
                self.edit_child_message(key);
            }
            self.windows_paste.reset();
            return;
        }

        // 2. 权限审批抽屉与代理提问表单
        if self.permission.is_some() {
            self.windows_paste.reset();
            self.handle_permission_key(key);
            return;
        }
        if self.elicitation.is_some() {
            self.windows_paste.reset();
            self.handle_elicitation_key(key);
            return;
        }

        // 3. 全局快捷键
        if is_ctrl_char(key.code, key.modifiers, 'g')
            || (matches!(key.code, KeyCode::Char('g' | 'G')) && key.modifiers == KeyModifiers::ALT)
        {
            self.windows_paste.reset();
            self.selection = None;
            self.dragging = false;
            self.external_editor_pending = true;
            return;
        }
        if is_ctrl_char(key.code, key.modifiers, 'a') {
            self.windows_paste.reset();
            self.selection = None;
            self.dragging = false;
            self.editor.move_to_start();
            return;
        }
        if is_ctrl_char(key.code, key.modifiers, 'e') {
            self.windows_paste.reset();
            self.selection = None;
            self.dragging = false;
            self.editor.move_to_end();
            return;
        }
        if is_ctrl_char(key.code, key.modifiers, 't') {
            self.windows_paste.reset();
            self.toggle_todo_bar();
            return;
        }
        if is_ctrl_char(key.code, key.modifiers, 'v')
            || (matches!(key.code, KeyCode::Char('v' | 'V')) && key.modifiers == KeyModifiers::ALT)
        {
            self.windows_paste.reset();
            self.paste_from_clipboard(false);
            return;
        }
        // Alt+1..9 一键切入右侧边栏对应序号的 Worker（阻塞待审与报错已自动置顶）
        if key.modifiers == KeyModifiers::ALT
            && let KeyCode::Char(ch @ '1'..='9') = key.code
        {
            let idx = (ch as u8 - b'0') as usize;
            if self.switch_to_worker_by_hotkey(idx) {
                self.windows_paste.reset();
                self.selection = None;
                self.dragging = false;
                return;
            }
        }
        match (key.code, key.modifiers) {
            _ if ctrl_c => {
                if self
                    .last_ctrl_c
                    .is_some_and(|t| t.elapsed() < Duration::from_secs(2))
                {
                    self.request_quit();
                } else if self.is_generating() {
                    self.cancel_turn();
                    self.last_ctrl_c = Some(Instant::now());
                } else if !self.editor.is_empty() || !self.pending_images.is_empty() {
                    self.editor.clear();
                    self.pending_images.clear();
                    self.toast(
                        crate::i18n::t(
                            self.tool_labels,
                            "已清空输入框（再按一次 Ctrl+C 退出）",
                            "Input cleared (press Ctrl+C again to quit)",
                        ),
                        false,
                    );
                    self.last_ctrl_c = Some(Instant::now());
                } else {
                    self.last_ctrl_c = Some(Instant::now());
                    self.toast(
                        crate::i18n::t(
                            self.tool_labels,
                            "再按一次 Ctrl+C 退出",
                            "Press Ctrl+C again to quit",
                        ),
                        false,
                    );
                }
                return;
            }
            (KeyCode::Char('d'), KeyModifiers::CONTROL) => {
                self.windows_paste.reset();
                if self.editor.is_empty() {
                    self.request_quit();
                } else if let Some(atom) = self.editor.delete()
                    && atom.kind == AtomKind::Image
                {
                    self.prune_pending_images();
                }
                return;
            }
            (KeyCode::Char('b'), KeyModifiers::CONTROL) => {
                self.windows_paste.reset();
                self.toggle_sidebar();
                return;
            }
            (KeyCode::Char('b' | 'B'), KeyModifiers::ALT) => {
                if key.kind == KeyEventKind::Press && self.background_shortcut_available() {
                    self.request_background_tools();
                }
                return;
            }
            (KeyCode::Char('o'), KeyModifiers::CONTROL) => {
                self.windows_paste.reset();
                self.all_expanded = !self.all_expanded;
                self.transcript.toggle_all_details(self.all_expanded);
                let lang = self.tool_labels;
                self.toast(
                    if self.all_expanded {
                        crate::i18n::t(
                            lang,
                            "已展开全部思考与工具详情",
                            "Expanded all thinking & tool details",
                        )
                    } else {
                        crate::i18n::t(
                            lang,
                            "已折叠全部思考与工具详情",
                            "Collapsed all thinking & tool details",
                        )
                    },
                    false,
                );
                return;
            }
            (KeyCode::Char('s' | 'S'), KeyModifiers::CONTROL) => {
                self.windows_paste.reset();
                self.completion_dismissed_text = None;
                self.completion_selected = 0;
                let (_raw, expanded) = self.take_and_record_input();
                if !expanded.trim().is_empty() || !self.pending_images.is_empty() {
                    self.submit_message(expanded, true);
                } else if !self.send_queued_head_immediately() {
                    self.toast(
                        crate::i18n::t(
                            self.tool_labels,
                            "输入框与待发队列均为空",
                            "Input and queue are both empty",
                        ),
                        false,
                    );
                }
                return;
            }
            (KeyCode::BackTab, _) => {
                self.windows_paste.reset();
                self.cycle_mode();
                return;
            }
            (KeyCode::Tab, m) if m.contains(KeyModifiers::SHIFT) => {
                self.windows_paste.reset();
                self.cycle_mode();
                return;
            }
            (KeyCode::PageUp, _) => {
                self.windows_paste.reset();
                self.scroll_up(12);
                return;
            }
            (KeyCode::PageDown, _) => {
                self.windows_paste.reset();
                self.scroll_down(12);
                return;
            }
            (KeyCode::Up, KeyModifiers::ALT) => {
                self.windows_paste.reset();
                self.scroll_up(3);
                return;
            }
            (KeyCode::Down, KeyModifiers::ALT) => {
                self.windows_paste.reset();
                self.scroll_down(3);
                return;
            }
            (KeyCode::End, m) if self.editor.is_empty() || m.contains(KeyModifiers::CONTROL) => {
                self.windows_paste.reset();
                self.auto_follow = true;
                return;
            }
            (KeyCode::Home, m) if m.contains(KeyModifiers::CONTROL) => {
                self.windows_paste.reset();
                self.auto_follow = false;
                self.scroll = 0;
                return;
            }
            (KeyCode::Esc, _) => {
                self.windows_paste.reset();
                // 优先收起当前弹出的 `/ # @` 补全菜单，不误清空用户输入
                if self.active_completion_menu().is_some() {
                    self.completion_dismissed_text = Some(self.editor.text().to_string());
                    self.completion_selected = 0;
                    return;
                }
                if self.selection.take().is_some() {
                    self.dragging = false;
                } else if self.is_generating() {
                    self.cancel_turn();
                } else if !self.editor.is_empty() || !self.pending_images.is_empty() {
                    self.editor.clear();
                    self.pending_images.clear();
                }
                return;
            }
            _ => {}
        }

        // 3.5 Windows 无括号多行粘贴检测与回放吞并（Linux/macOS 原生支持 Bracketed Paste，避免误拦截快打）
        if cfg!(windows) {
            match self.windows_paste.handle_key(
                key,
                self.editor.text_before_cursor(),
                has_more_queued_keys,
                Instant::now(),
                clipboard::read_clipboard_text,
            ) {
                WindowsPasteOutcome::ConsumedReplay => {
                    self.windows_paste.drain_console_replay();
                    return;
                }
                WindowsPasteOutcome::ReplacePrefixWithPaste {
                    prefix_bytes,
                    full_text,
                } => {
                    self.editor.delete_bytes_before_cursor(prefix_bytes);
                    self.insert_pasted_text(full_text);
                    self.windows_paste.drain_console_replay();
                    return;
                }
                WindowsPasteOutcome::InsertBurstChar(ch) => {
                    self.editor.insert_char(ch);
                    return;
                }
                WindowsPasteOutcome::NotPaste => {}
            }
        }

        // 4. 统一输入补全菜单导航（`/` 命令、`#` Skills、`@` 文件）
        if let Some(menu) = self.active_completion_menu() {
            let len = menu.items.len();
            if len > 0 {
                let sel = self.completion_selected.min(len.saturating_sub(1));
                match key.code {
                    KeyCode::Up => {
                        self.completion_selected = if sel == 0 { len - 1 } else { sel - 1 };
                        return;
                    }
                    KeyCode::Down => {
                        self.completion_selected = (sel + 1) % len;
                        return;
                    }
                    KeyCode::Tab => {
                        if menu.kind == CompletionKind::Command {
                            if self.handle_command_completion_key(&menu, sel, KeyCode::Tab) {
                                return;
                            }
                        } else if let Some(item) = menu.items.get(sel) {
                            self.editor
                                .replace_before_cursor(menu.replace_start, &item.insert_text);
                            self.completion_selected = 0;
                            return;
                        }
                    }
                    KeyCode::Enter if key.modifiers.is_empty() => match menu.kind {
                        CompletionKind::Command => {
                            if self.handle_command_completion_key(&menu, sel, KeyCode::Enter) {
                                return;
                            }
                        }
                        CompletionKind::Skill | CompletionKind::File => {
                            if let Some(item) = menu.items.get(sel) {
                                self.editor
                                    .replace_before_cursor(menu.replace_start, &item.insert_text);
                                self.completion_selected = 0;
                            }
                            return;
                        }
                    },
                    _ => {}
                }
            } else if menu.loading && matches!(key.code, KeyCode::Up | KeyCode::Down | KeyCode::Tab)
            {
                return;
            }
        }

        // 5. 普通输入框编辑（开始输入时清除旧的划词高亮）
        if self.selection.is_some() {
            self.selection = None;
            self.dragging = false;
        }
        let input_w = self.last_hits.input_text_width.max(16);
        let prev_text = self.editor.text().to_string();
        match (key.code, key.modifiers) {
            (KeyCode::Enter, m)
                if m.contains(KeyModifiers::SHIFT)
                    || m.contains(KeyModifiers::ALT)
                    || m.contains(KeyModifiers::CONTROL) =>
            {
                self.editor.insert_char('\n');
            }
            (KeyCode::Char('\n'), _) | (KeyCode::Char('j' | 'J'), KeyModifiers::CONTROL) => {
                self.editor.insert_char('\n');
            }
            (KeyCode::Enter, KeyModifiers::NONE) => {
                self.windows_paste.reset();
                let (_raw, expanded) = self.take_and_record_input();
                if !expanded.trim().is_empty() || !self.pending_images.is_empty() {
                    self.submit_text(expanded);
                }
            }
            (KeyCode::Backspace, _) => {
                if let Some(atom) = self.editor.backspace()
                    && atom.kind == AtomKind::Image
                {
                    self.prune_pending_images();
                }
            }
            (KeyCode::Delete, _) => {
                if let Some(atom) = self.editor.delete()
                    && atom.kind == AtomKind::Image
                {
                    self.prune_pending_images();
                }
            }
            (KeyCode::Left, _)
                if self.editor.text().trim().is_empty()
                    && self.pending_images.is_empty()
                    && self.child_tabs.active.is_none() =>
            {
                self.handle_tree_command("");
            }
            (KeyCode::Left, _) => self.editor.move_left(),
            (KeyCode::Right, _) => self.editor.move_right(),
            (KeyCode::Home, _) => self.editor.move_home(),
            (KeyCode::End, _) => self.editor.move_end(),
            (KeyCode::Char('w'), KeyModifiers::CONTROL) => {
                self.editor.delete_word_back();
                self.prune_pending_images();
            }
            (KeyCode::Char('u'), KeyModifiers::CONTROL) => {
                self.editor.delete_to_start();
                self.prune_pending_images();
            }
            (KeyCode::Char('k'), KeyModifiers::CONTROL) => {
                self.editor.delete_to_end();
                self.prune_pending_images();
            }
            (KeyCode::Up, _) => {
                if !self.editor.move_up(input_w) {
                    if self.editor.is_empty()
                        && self.pending_images.is_empty()
                        && self.recall_last_queued_to_editor()
                    {
                        return;
                    }
                    self.editor.history_prev();
                }
            }
            (KeyCode::Down, _) => {
                if !self.editor.move_down(input_w) {
                    self.editor.history_next();
                }
            }
            (KeyCode::Char(c), m)
                if !m.contains(KeyModifiers::CONTROL) && !m.contains(KeyModifiers::ALT) =>
            {
                self.editor.insert_char(c);
            }
            _ => {}
        }
        if self.editor.text() != prev_text {
            self.completion_selected = 0;
        }
    }

    /// 准备写入外部编辑器（`$EDITOR` / `notepad.exe`）的输入正文（弹窗打开时优先编辑开头提示词）。
    pub fn prepare_external_editor_buffer(&self) -> String {
        if let Some(m) = &self.prompt_config_modal {
            return m.base_prompt.text().to_string();
        }
        self.editor.expanded_text()
    }

    /// 外部编辑器退出后，将编辑后的正文替换回弹窗提示词或主输入框并同步待发送图片附件。
    pub fn apply_external_editor_result(&mut self, result: Result<String, String>) {
        self.windows_paste.reset();
        if let Some(m) = &mut self.prompt_config_modal {
            match result {
                Ok(edited) => {
                    let clean = edited.replace("\r\n", "\n");
                    let prev = m.base_prompt.text().to_string();
                    m.base_prompt.replace_from_external(clean.clone(), &[]);
                    m.focused = super::prompt_config_modal::PromptConfigFocus::BasePrompt;
                    m.manual_scroll = false;
                    let note = if clean == prev {
                        crate::i18n::t(
                            self.tool_labels,
                            "外部编辑器未修改提示词内容",
                            "External editor left prompt unchanged",
                        )
                        .to_string()
                    } else if crate::i18n::is_en(self.tool_labels) {
                        format!(
                            "Loaded prompt from external editor ({} chars); press Ctrl+S to save",
                            clean.chars().count()
                        )
                    } else {
                        format!(
                            "已从外部编辑器载入提示词 ({} 字符)，按 Ctrl+S 保存生效",
                            clean.chars().count()
                        )
                    };
                    m.status_note = Some((note.clone(), false));
                    self.toast(note, false);
                }
                Err(err) => {
                    m.status_note = Some((err.clone(), true));
                    self.toast(err, true);
                }
            }
            return;
        }
        match result {
            Ok(edited) => {
                let prev = self.editor.expanded_text();
                let markers: Vec<String> = self
                    .pending_images
                    .iter()
                    .map(|img| img.label.clone())
                    .collect();
                self.editor.replace_from_external(edited.clone(), &markers);
                self.prune_pending_images();
                if edited == prev {
                    self.toast("外部编辑器未修改内容", false);
                } else {
                    let chars = edited.chars().count();
                    self.toast(format!("已从外部编辑器替换输入 ({chars} 字符)"), false);
                }
            }
            Err(err) => {
                self.toast(err, true);
            }
        }
    }

    pub fn handle_paste(&mut self, text: String) {
        if self.stopping_bot || self.should_quit {
            return;
        }
        if let Some(picker) = &mut self.picker {
            if picker.kind.searchable() {
                picker.query.push_str(text.trim());
                picker.selected = 0;
            }
            return;
        }
        if let Some(view) = self.context_inspector.as_mut() {
            view.push_query(&text);
            return;
        }
        if let Some(hub) = self.personal_hub.as_mut() {
            use crate::personal::state::PersonalPromptMode::*;
            if let CreateBotId { buffer } | AnswerInbox { buffer, .. } = &mut hub.prompt {
                buffer.push_str(&text.replace(['\r', '\n', '\t'], " "));
            }
            return;
        }
        if let Some(tab) = self.child_tabs.current_mut() {
            if tab.kind == super::child_tabs::ChildKind::Interactive {
                tab.editor.insert_pasted_text(&text);
            }
            return;
        }
        self.windows_paste.reset();
        if self.handle_connect_paste(&text) {
            return;
        }
        if self.handle_model_config_paste(&text) {
            return;
        }
        if self.handle_acp_config_paste(&text) {
            return;
        }
        if self.handle_prompt_config_paste(&text) {
            return;
        }
        if self.handle_goal_modal_paste(&text) {
            return;
        }
        if self.permission.is_some() {
            return;
        }
        // 部分终端在剪贴板为图片时会发出空 Bracketed Paste 事件，趁机主动探测系统剪贴板图片
        if text.is_empty() {
            self.paste_from_clipboard(true);
            return;
        }
        // 拖拽图片进终端或粘贴图片文件路径时自动加载为图片芯片
        if let Some(imgs) = clipboard::try_load_pasted_image_paths(&text) {
            self.attach_images(imgs);
            return;
        }
        self.insert_pasted_text(text);
    }

    fn insert_pasted_text(&mut self, text: String) {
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

fn is_ctrl_char(code: KeyCode, modifiers: KeyModifiers, target: char) -> bool {
    let lower = target.to_ascii_lowercase();
    let upper = target.to_ascii_uppercase();
    if modifiers == KeyModifiers::CONTROL
        && matches!(code, KeyCode::Char(c) if c == lower || c == upper)
    {
        return true;
    }
    // 兼容部分终端直接发送 ASCII 控制字符（Ctrl+A = 0x01 .. Ctrl+Z = 0x1A）
    if lower.is_ascii_lowercase() {
        let ctrl_ch = ((lower as u8) - b'a' + 1) as char;
        if matches!(code, KeyCode::Char(c) if c == ctrl_ch)
            && !modifiers.contains(KeyModifiers::ALT)
        {
            return true;
        }
    }
    false
}

#[cfg(test)]
#[path = "keyboard_tests.rs"]
mod tests;
