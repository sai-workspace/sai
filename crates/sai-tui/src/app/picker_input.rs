//! 【终端搜索】【选择器按键】处理列表筛选、分组导航和确认，不改变底层编辑器。

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::App;
use crate::i18n::t;
use crate::ui::overlay::PickerKind;

impl App {
    /// 【终端搜索】【键盘输入】按选择器类型处理按键 key，搜索变化时将焦点移至首项，无返回值。
    pub(super) fn handle_picker_key(&mut self, key: KeyEvent) {
        let Some(kind) = self.picker.as_ref().map(|p| p.kind) else {
            return;
        };
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        // 0. 删除确认态只响应 y/Enter 确认与 n/Esc 取消，屏蔽其他按键避免误操作
        if self
            .picker
            .as_ref()
            .is_some_and(|p| p.delete_confirmation_open())
        {
            match key.code {
                KeyCode::Char('y' | 'Y') | KeyCode::Enter => {
                    self.confirm_picker_session_delete();
                }
                KeyCode::Char('n' | 'N') | KeyCode::Esc => {
                    self.cancel_picker_pending_delete();
                }
                _ => {}
            }
            return;
        }
        // 1. 会话选择器中使用 Delete 或 Ctrl+D 发起删除二次确认
        if kind.is_session_picker()
            && (key.code == KeyCode::Delete
                || (ctrl && matches!(key.code, KeyCode::Char('d' | 'D'))))
        {
            self.request_picker_session_delete();
            return;
        }
        if kind == PickerKind::Sessions && ctrl && matches!(key.code, KeyCode::Char('a' | 'A')) {
            self.toggle_all_picker_session_selection();
            return;
        }
        // 兼容 Kitty 协议的 Ctrl+Space 与旧终端 NUL 键码，避免筛选状态下多选无响应
        let ctrl_space = matches!(key.code, KeyCode::Char('\0') | KeyCode::Null)
            || (ctrl && key.code == KeyCode::Char(' '));
        let empty_query = self
            .picker
            .as_ref()
            .is_some_and(|picker| picker.query.is_empty());
        if kind == PickerKind::Sessions
            && (ctrl_space || (key.code == KeyCode::Char(' ') && empty_query))
        {
            self.toggle_picker_session_selection();
            return;
        }
        let Some(picker) = &mut self.picker else {
            return;
        };
        let mut selection_moved = false;
        match key.code {
            KeyCode::Esc => {
                self.dismiss_picker();
                return;
            }
            KeyCode::Tab | KeyCode::Right if picker.kind == PickerKind::AcpBackend => {
                if let Some(id) = picker.selected_item().map(|item| item.id.clone()) {
                    self.open_acp_config_modal_for_backend(&id);
                }
                return;
            }
            KeyCode::Tab | KeyCode::BackTab if picker.kind.is_session_picker() => {
                picker.toggle_scope();
            }
            KeyCode::Tab | KeyCode::BackTab if picker.kind == PickerKind::Model => {
                let forward =
                    key.code == KeyCode::Tab && !key.modifiers.contains(KeyModifiers::SHIFT);
                picker.jump_model_group(false, forward);
            }
            KeyCode::Up | KeyCode::Down
                if picker.kind == PickerKind::Model
                    && key.modifiers.contains(KeyModifiers::SHIFT) =>
            {
                picker.jump_model_group(true, key.code == KeyCode::Down);
            }
            KeyCode::Up => {
                picker.move_up();
                selection_moved = true;
            }
            KeyCode::Down => {
                picker.move_down();
                selection_moved = true;
            }
            KeyCode::PageUp => {
                picker.page_up(5);
                selection_moved = true;
            }
            KeyCode::PageDown => {
                picker.page_down(5);
                selection_moved = true;
            }
            KeyCode::Char('y' | 'Y') if picker.kind == PickerKind::YoloConfirm => {
                let confirm = picker
                    .items
                    .iter()
                    .find(|item| item.id != "cancel")
                    .cloned();
                self.picker = None;
                if let Some(item) = confirm {
                    self.apply_picker_choice(PickerKind::YoloConfirm, item);
                }
                return;
            }
            KeyCode::Char('n' | 'N') if picker.kind == PickerKind::YoloConfirm => {
                self.dismiss_picker();
                self.toast(
                    t(
                        self.tool_labels,
                        "已取消切换 YOLO 模式",
                        "Cancelled YOLO mode switch",
                    ),
                    false,
                );
                return;
            }
            KeyCode::Char('u' | 'U') if ctrl && picker.kind.searchable() => {
                picker.query.clear();
                picker.selected = 0;
                selection_moved = true;
            }
            KeyCode::Char('n' | 'N' | 'p' | 'P') if ctrl && picker.kind.searchable() => {
                if matches!(key.code, KeyCode::Char('n' | 'N')) {
                    picker.move_down();
                } else {
                    picker.move_up();
                }
                selection_moved = true;
            }
            KeyCode::Backspace if picker.kind.searchable() => {
                picker.query.pop();
                picker.selected = 0;
                selection_moved = true;
            }
            KeyCode::Char(c)
                if picker.kind.searchable()
                    && !ctrl
                    && !key.modifiers.contains(KeyModifiers::ALT) =>
            {
                picker.query.push(c);
                picker.selected = 0;
                selection_moved = true;
            }
            KeyCode::Enter => {
                self.confirm_picker_selection();
                return;
            }
            _ => {}
        }
        if selection_moved {
            self.preview_selected_theme();
        }
    }
}
