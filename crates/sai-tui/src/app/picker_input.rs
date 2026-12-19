//! 【终端搜索】【选择器按键】处理列表筛选、分组导航和确认，不改变底层编辑器。

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::App;
use crate::i18n::t;
use crate::ui::overlay::PickerKind;

impl App {
    /// 【终端搜索】【键盘输入】按选择器类型处理按键 key，搜索变化时将焦点移至首项，无返回值。
    pub(super) fn handle_picker_key(&mut self, key: KeyEvent) {
        let Some(picker) = &mut self.picker else {
            return;
        };
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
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
            KeyCode::Tab | KeyCode::BackTab if picker.kind == PickerKind::Resume => {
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
