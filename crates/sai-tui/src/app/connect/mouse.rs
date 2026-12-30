//! 【供应商接入】【/connect 弹窗鼠标交互】处理弹窗全阶段的鼠标点击、滚轮、悬停高亮
//! 与点击外框外部关闭，统一通过 `ConnectModalHits` 与渲染层坐标对齐。

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

use crate::ui::{HoverTarget, OverlayFooterAction};

use super::input_form::cycle_protocol;
use super::{ConnectStep, FormSlot};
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
                        OverlayFooterAction::HideProvider => {
                            let code = if matches!(
                                self.connect_modal.as_ref().map(|m| &m.step),
                                Some(ConnectStep::CatalogOverlay(_))
                            ) {
                                KeyCode::F(2)
                            } else {
                                KeyCode::Char('h')
                            };
                            self.handle_connect_key(KeyEvent::new(code, KeyModifiers::NONE));
                        }
                        OverlayFooterAction::HiddenProviders => self.handle_connect_key(
                            KeyEvent::new(KeyCode::Char('v'), KeyModifiers::NONE),
                        ),
                        OverlayFooterAction::DeleteProvider => self
                            .handle_connect_key(KeyEvent::new(KeyCode::Delete, KeyModifiers::NONE)),
                        OverlayFooterAction::Refresh => self.handle_connect_key(KeyEvent::new(
                            KeyCode::Char('r'),
                            KeyModifiers::NONE,
                        )),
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

    /// 【供应商接入】【选择行】按可见下标 idx 选择供应商或勾选模型，返回是否需要重绘。
    fn click_connect_list_item(&mut self, idx: usize) -> bool {
        let Some(modal) = &mut self.connect_modal else {
            return false;
        };
        match &mut modal.step {
            ConnectStep::ChoosePreset {
                selected,
                filtering,
                confirm_delete: None,
                ..
            } => {
                *selected = idx;
                *filtering = false;
            }
            ConnectStep::CatalogOverlay(overlay) => overlay.selected = idx,
            ConnectStep::SelectModels {
                selected_row,
                filtering,
                ..
            } => {
                *selected_row = idx;
                *filtering = false;
                self.handle_connect_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE));
                return true;
            }
            _ => return false,
        }
        self.handle_connect_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        true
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
