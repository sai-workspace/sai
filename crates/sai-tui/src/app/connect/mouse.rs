//! 【供应商接入】【/connect 弹窗鼠标交互】处理弹窗全阶段的鼠标点击、滚轮、悬停高亮
//! 与点击外框外部关闭，统一通过 `ConnectModalHits` 与渲染层坐标对齐。

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

use crate::ui::{HoverTarget, OverlayFooterAction};

use super::input_form::cycle_protocol;
use super::{ConnectRow, ConnectStep, EditFormState, FormSlot};
use crate::app::App;
use crate::app::mouse::rect_contains;

impl App {
    /// 处理 `/connect` 向导弹窗内的鼠标滚轮、悬停与左键点击事件。
    ///
    /// 参数:
    /// - `mouse`: crossterm 鼠标事件
    ///
    /// 返回:
    /// - 产生界面状态变化需要重绘时返回 `true`
    pub(crate) fn handle_connect_mouse(&mut self, mouse: MouseEvent) -> bool {
        let had_selection = self.selection.take().is_some();
        self.dragging = false;
        self.dragging_scrollbar = false;

        let col = mouse.column;
        let row = mouse.row;
        let hits = self.last_hits.overlay.connect_modal.clone();
        let footer_hit = hits
            .footer_actions
            .iter()
            .find(|(rect, _)| rect_contains(*rect, col, row))
            .map(|(_, action)| *action);

        match mouse.kind {
            MouseEventKind::Moved => {
                let next_hover = footer_hit
                    .map(HoverTarget::OverlayAction)
                    .unwrap_or(HoverTarget::None);
                let changed = had_selection || next_hover != self.hover;
                self.hover = next_hover;
                changed
            }
            MouseEventKind::ScrollUp => {
                self.hover = HoverTarget::None;
                self.scroll_connect_modal(true) || had_selection
            }
            MouseEventKind::ScrollDown => {
                self.hover = HoverTarget::None;
                self.scroll_connect_modal(false) || had_selection
            }
            MouseEventKind::Down(MouseButton::Left) => {
                self.hover = HoverTarget::None;
                // 1. 底栏边框动作按钮（确认 / 返回关闭）
                if let Some(action) = footer_hit {
                    match action {
                        OverlayFooterAction::EditRequest => self.open_connect_request(),
                        OverlayFooterAction::RevealHeaders => self.handle_request_key(
                            KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL),
                        ),
                        OverlayFooterAction::Confirm => {
                            self.handle_connect_key(KeyEvent::new(
                                KeyCode::Enter,
                                KeyModifiers::NONE,
                            ));
                        }
                        OverlayFooterAction::Close => {
                            self.handle_connect_key(KeyEvent::new(
                                KeyCode::Esc,
                                KeyModifiers::NONE,
                            ));
                        }
                        _ => {}
                    }
                    return true;
                }

                if let Some(panel) = self
                    .connect_modal
                    .as_mut()
                    .and_then(|m| m.request_panel.as_mut())
                {
                    if !rect_contains(hits.popup, col, row) {
                        self.handle_request_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
                    } else if let Some(&(_, idx)) = hits
                        .list_items
                        .iter()
                        .find(|(r, _)| rect_contains(*r, col, row))
                    {
                        if let Some(editor) = panel.editor.as_mut() {
                            if idx < editor.fields.len() {
                                editor.focus = idx;
                            }
                        } else {
                            panel.selected = idx;
                            self.handle_request_key(KeyEvent::new(
                                KeyCode::Enter,
                                KeyModifiers::NONE,
                            ));
                        }
                    }
                    return true;
                }
                // 2. 点击弹窗外框之外：非探测态下关闭弹窗
                if hits.popup.width > 0 && !rect_contains(hits.popup, col, row) {
                    if !self.is_connect_fetching() {
                        self.connect_modal = None;
                    }
                    return true;
                }

                // 3. 点击列表项（第 1 步供应商、全目录项或第 3 步模型行）
                if let Some(&(_, idx)) = hits
                    .list_items
                    .iter()
                    .find(|(rect, _)| rect_contains(*rect, col, row))
                {
                    return self.click_connect_list_item(idx);
                }

                // 4. 点击表单槽位（输入聚焦、切换协议、展开高级项、测试连接或仍然保存）
                if let Some(&(_, slot)) = hits
                    .form_slots
                    .iter()
                    .find(|(rect, _)| rect_contains(*rect, col, row))
                {
                    return self.click_connect_form_slot(slot);
                }

                had_selection
            }
            _ => had_selection,
        }
    }

    fn click_connect_list_item(&mut self, idx: usize) -> bool {
        let existing_ids: Vec<String> = self
            .connect_configured_providers()
            .into_iter()
            .map(|p| p.id)
            .collect();
        let lang = self.tool_labels;

        let kind = self.connect_modal.as_ref().map(|m| match &m.step {
            ConnectStep::ChoosePreset { .. } => 0u8,
            ConnectStep::CatalogOverlay(_) => 1,
            ConnectStep::SelectModels { .. } => 2,
            _ => 9,
        });

        match kind {
            Some(0) => {
                let filtered = self
                    .connect_modal
                    .as_ref()
                    .map(super::ConnectModalState::filtered_preset_row_indices)
                    .unwrap_or_default();
                let target_row = self.connect_modal.as_mut().and_then(|modal| {
                    let ConnectStep::ChoosePreset {
                        rows,
                        selected,
                        filter,
                        filtering,
                        confirm_delete,
                        ..
                    } = &mut modal.step
                    else {
                        return None;
                    };
                    *filtering = false;
                    *confirm_delete = None;
                    *selected = idx;
                    if filter.trim().is_empty() {
                        rows.get(idx).cloned()
                    } else {
                        filtered.get(idx).and_then(|&ri| rows.get(ri)).cloned()
                    }
                });
                match target_row {
                    Some(ConnectRow::Provider(preset)) => {
                        let form = EditFormState::from_preset(preset, existing_ids);
                        if let Some(modal) = &mut self.connect_modal {
                            modal.step = ConnectStep::EditForm(Box::new(form));
                        }
                    }
                    Some(ConnectRow::MoreCatalog) => {
                        self.open_connect_catalog_overlay();
                    }
                    Some(ConnectRow::Custom) => {
                        let form = EditFormState::new_custom(existing_ids, lang);
                        if let Some(modal) = &mut self.connect_modal {
                            modal.step = ConnectStep::EditForm(Box::new(form));
                        }
                    }
                    _ => {}
                }
                true
            }
            Some(1) => {
                let picked = self.connect_modal.as_mut().and_then(|modal| {
                    let ConnectStep::CatalogOverlay(overlay) = &mut modal.step else {
                        return None;
                    };
                    overlay.selected = idx;
                    overlay.pick_at(idx)
                });
                if let Some(preset) = picked {
                    let form = EditFormState::from_preset(preset, existing_ids);
                    if let Some(modal) = &mut self.connect_modal {
                        modal.step = ConnectStep::EditForm(Box::new(form));
                    }
                }
                true
            }
            Some(2) => {
                let filtered = self
                    .connect_modal
                    .as_ref()
                    .map(|m| m.filtered_model_indices())
                    .unwrap_or_default();
                if let Some(modal) = &mut self.connect_modal
                    && let ConnectStep::SelectModels {
                        models,
                        selected_row,
                        filtering,
                        ..
                    } = &mut modal.step
                {
                    *filtering = false;
                    *selected_row = idx;
                    if let Some(&model_idx) = filtered.get(idx)
                        && let Some(m) = models.get_mut(model_idx)
                    {
                        m.selected = !m.selected;
                    }
                }
                true
            }
            _ => false,
        }
    }

    fn click_connect_form_slot(&mut self, slot: FormSlot) -> bool {
        let mut trigger_fetch = false;
        let mut trigger_save_anyway = false;
        if let Some(modal) = &mut self.connect_modal
            && let ConnectStep::EditForm(form) = &mut modal.step
        {
            form.focus = slot;
            match slot {
                FormSlot::Protocol => {
                    form.protocol = cycle_protocol(form.protocol, true);
                }
                FormSlot::ToggleAdvanced => {
                    form.concise = !form.concise;
                    form.clamp_focus();
                }
                FormSlot::ActionTest => {
                    trigger_fetch = true;
                }
                FormSlot::ActionSaveAnyway => {
                    trigger_save_anyway = true;
                }
                _ => {}
            }
        }
        if matches!(slot, FormSlot::ProviderRequest | FormSlot::ModelRequest) {
            self.open_connect_request();
        } else if trigger_fetch {
            self.trigger_connect_fetch();
        } else if trigger_save_anyway {
            self.trigger_save_anyway();
        }
        true
    }
}
