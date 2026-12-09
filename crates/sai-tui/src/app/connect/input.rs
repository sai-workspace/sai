//! 【供应商接入】【顶层键盘、粘贴与滚轮分发】处理剪贴板粘贴、滚轮滚动、第 1 步供应商分组浏览、
//! 全目录搜索浮层与探测取消按键，表单与模型列表按键委派给 `input_form.rs`。

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::clipboard::{self, ClipboardContent};
use crate::i18n::t;

use super::catalog_overlay::CatalogKeyOutcome;
use super::{ConnectModalState, ConnectRow, ConnectStep, EditFormState, FormSlot};
use crate::app::App;

impl App {
    /// 处理处于 `/connect` 弹窗时的括号粘贴或剪贴板文本粘贴。
    ///
    /// 参数:
    /// - `text`: 粘贴的原始文本
    ///
    /// 返回:
    /// - 若当前处于 `/connect` 弹窗并消费了粘贴事件返回 `true`，否则返回 `false`
    pub fn handle_connect_paste(&mut self, text: &str) -> bool {
        let Some(modal) = &mut self.connect_modal else {
            return false;
        };
        let cleaned = text.replace(['\r', '\n'], "").trim().to_string();
        if cleaned.is_empty() {
            return true;
        }
        match &mut modal.step {
            ConnectStep::ChoosePreset {
                filter,
                filtering,
                selected,
                ..
            } => {
                *filtering = true;
                filter.push_str(&cleaned);
                *selected = 0;
            }
            ConnectStep::CatalogOverlay(overlay) => {
                overlay.query.push_str(&cleaned);
                overlay.selected = 0;
            }
            ConnectStep::EditForm(form) => {
                form.error = None;
                form.warning = None;
                match form.focus {
                    FormSlot::ProviderId => form.provider_id.push_str(&cleaned),
                    FormSlot::BaseUrl => form.base_url.push_str(&cleaned),
                    FormSlot::ApiKey => form.api_key.push_str(&cleaned),
                    FormSlot::ModelId => form.model_id.push_str(&cleaned),
                    _ => {
                        if !form.is_local {
                            form.focus = FormSlot::ApiKey;
                            form.api_key.push_str(&cleaned);
                        }
                    }
                }
            }
            ConnectStep::SelectModels {
                filter,
                filtering,
                selected_row,
                ..
            } => {
                *filtering = true;
                filter.push_str(&cleaned);
                *selected_row = 0;
            }
            ConnectStep::Fetching { .. } => {}
        }
        true
    }

    /// 处理 `/connect` 弹窗的鼠标滚轮事件，用于上下移动高亮行。
    pub(crate) fn scroll_connect_modal(&mut self, up: bool) -> bool {
        let filtered_preset = self
            .connect_modal
            .as_ref()
            .map(ConnectModalState::filtered_preset_row_indices)
            .unwrap_or_default();
        let filtered_models = self
            .connect_modal
            .as_ref()
            .map(ConnectModalState::filtered_model_indices)
            .unwrap_or_default();
        let Some(modal) = &mut self.connect_modal else {
            return false;
        };
        match &mut modal.step {
            ConnectStep::ChoosePreset {
                rows,
                selected,
                filter,
                ..
            } => {
                if filter.trim().is_empty() {
                    step_selectable_row(rows, selected, !up)
                } else if !filtered_preset.is_empty() {
                    *selected = wrap_step(*selected, filtered_preset.len(), !up);
                    true
                } else {
                    false
                }
            }
            ConnectStep::CatalogOverlay(overlay) => {
                let len = overlay.filtered_indices().len();
                if len == 0 {
                    return false;
                }
                if up {
                    overlay.move_up(len);
                } else {
                    overlay.move_down(len);
                }
                true
            }
            ConnectStep::SelectModels { selected_row, .. } if !filtered_models.is_empty() => {
                *selected_row = wrap_step(*selected_row, filtered_models.len(), !up);
                true
            }
            _ => false,
        }
    }

    /// 处理 `/connect` 向导模态弹窗内的全部键盘交互。
    pub(crate) fn handle_connect_key(&mut self, key: KeyEvent) {
        if self.connect_modal.is_none() {
            return;
        }

        // 1. Ctrl+V 直接从系统剪贴板粘贴到当前活跃文本槽位或筛选框
        if key.modifiers.contains(KeyModifiers::CONTROL)
            && matches!(key.code, KeyCode::Char('v' | 'V'))
        {
            if let ClipboardContent::Text(txt) = clipboard::read_clipboard(false) {
                self.handle_connect_paste(&txt);
            }
            return;
        }

        // 2. 按向导所处阶段分发按键
        let stage = self.connect_modal.as_ref().map(|m| match &m.step {
            ConnectStep::ChoosePreset { .. } => 0u8,
            ConnectStep::CatalogOverlay(_) => 1,
            ConnectStep::EditForm(_) => 2,
            ConnectStep::Fetching { .. } => 3,
            ConnectStep::SelectModels { .. } => 4,
        });
        match stage {
            Some(0) => self.handle_choose_preset_key(key),
            Some(1) => self.handle_catalog_overlay_key(key),
            Some(2) => self.handle_edit_form_key(key),
            Some(3) => self.handle_fetching_key(key),
            Some(4) => self.handle_select_models_key(key),
            _ => {}
        }
    }

    fn handle_choose_preset_key(&mut self, key: KeyEvent) {
        let filtered = self
            .connect_modal
            .as_ref()
            .map(ConnectModalState::filtered_preset_row_indices)
            .unwrap_or_default();
        let existing_ids: Vec<String> = self
            .connect_configured_providers()
            .into_iter()
            .map(|p| p.id)
            .collect();
        let lang = self.tool_labels;

        // 1. 若处于删除供应商确认态，仅消费 Y / Enter / N / Esc
        let pending_delete = self.connect_modal.as_ref().and_then(|m| {
            if let ConnectStep::ChoosePreset { confirm_delete, .. } = &m.step {
                confirm_delete.clone()
            } else {
                None
            }
        });
        if let Some(target_id) = pending_delete {
            match key.code {
                KeyCode::Char('y' | 'Y') | KeyCode::Enter => {
                    self.execute_delete_provider(&target_id);
                }
                KeyCode::Char('n' | 'N') | KeyCode::Esc => {
                    if let Some(modal) = &mut self.connect_modal
                        && let ConnectStep::ChoosePreset { confirm_delete, .. } = &mut modal.step
                    {
                        *confirm_delete = None;
                    }
                }
                _ => {}
            }
            return;
        }

        let Some(modal) = &mut self.connect_modal else {
            return;
        };
        let ConnectStep::ChoosePreset {
            rows,
            selected,
            filter,
            filtering,
            confirm_delete,
            ..
        } = &mut modal.step
        else {
            return;
        };

        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        // 2. 筛选输入态：支持打字过滤的同时使用 ↑↓ / Ctrl+J/K/N/P 移动选中行
        if *filtering {
            match key.code {
                KeyCode::Esc => {
                    *filtering = false;
                    filter.clear();
                    *selected = rows.iter().position(ConnectRow::selectable).unwrap_or(0);
                }
                KeyCode::Enter => {
                    *filtering = false;
                }
                KeyCode::Up => {
                    if !filtered.is_empty() {
                        *selected = wrap_step(*selected, filtered.len(), false);
                    }
                }
                KeyCode::Down => {
                    if !filtered.is_empty() {
                        *selected = wrap_step(*selected, filtered.len(), true);
                    }
                }
                KeyCode::Char('k' | 'K' | 'p' | 'P') if ctrl => {
                    if !filtered.is_empty() {
                        *selected = wrap_step(*selected, filtered.len(), false);
                    }
                }
                KeyCode::Char('j' | 'J' | 'n' | 'N') if ctrl => {
                    if !filtered.is_empty() {
                        *selected = wrap_step(*selected, filtered.len(), true);
                    }
                }
                KeyCode::Char('u' | 'U') if ctrl => {
                    filter.clear();
                    *selected = 0;
                }
                KeyCode::Backspace => {
                    filter.pop();
                    *selected = if filter.trim().is_empty() {
                        rows.iter().position(ConnectRow::selectable).unwrap_or(0)
                    } else {
                        0
                    };
                }
                KeyCode::Char(ch) if !ctrl && !key.modifiers.contains(KeyModifiers::ALT) => {
                    filter.push(ch);
                    *selected = 0;
                }
                _ => {}
            }
            return;
        }

        let is_filtered = !filter.trim().is_empty();
        let active_row = if is_filtered {
            filtered.get(*selected).and_then(|&idx| rows.get(idx)).cloned()
        } else {
            rows.get(*selected).cloned()
        };

        match key.code {
            KeyCode::Esc => {
                if is_filtered {
                    filter.clear();
                    *selected = rows.iter().position(ConnectRow::selectable).unwrap_or(0);
                } else {
                    self.connect_modal = None;
                }
            }
            KeyCode::Char('/') => {
                *filtering = true;
                filter.clear();
                *selected = 0;
            }
            KeyCode::Up | KeyCode::Char('k') => {
                if is_filtered {
                    if !filtered.is_empty() {
                        *selected = wrap_step(*selected, filtered.len(), false);
                    }
                } else {
                    step_selectable_row(rows, selected, false);
                }
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if is_filtered {
                    if !filtered.is_empty() {
                        *selected = wrap_step(*selected, filtered.len(), true);
                    }
                } else {
                    step_selectable_row(rows, selected, true);
                }
            }
            KeyCode::Char('r' | 'R') => {
                if let Some(ConnectRow::Provider(preset)) = active_row
                    && (preset.is_existing || preset.is_local || preset.detected_env.is_some())
                {
                    self.quick_probe_preset(preset);
                }
            }
            KeyCode::Char('d' | 'D') | KeyCode::Delete => {
                if let Some(ConnectRow::Provider(preset)) = active_row
                    && preset.is_existing
                {
                    *confirm_delete = Some(preset.provider_id);
                }
            }
            KeyCode::Enter => match active_row {
                Some(ConnectRow::Provider(preset)) => {
                    let form = EditFormState::from_preset(preset, existing_ids);
                    modal.step = ConnectStep::EditForm(Box::new(form));
                }
                Some(ConnectRow::MoreCatalog) => {
                    self.open_connect_catalog_overlay();
                }
                Some(ConnectRow::Custom) => {
                    let form = EditFormState::new_custom(existing_ids, lang);
                    modal.step = ConnectStep::EditForm(Box::new(form));
                }
                _ => {}
            },
            _ => {}
        }
    }

    fn handle_catalog_overlay_key(&mut self, key: KeyEvent) {
        let outcome = match self.connect_modal.as_mut().map(|m| &mut m.step) {
            Some(ConnectStep::CatalogOverlay(overlay)) => overlay.handle_key(key),
            _ => return,
        };
        match outcome {
            CatalogKeyOutcome::Stay => {}
            CatalogKeyOutcome::Close => {
                let locals = self
                    .connect_modal
                    .as_ref()
                    .map(|m| m.local_services.clone())
                    .unwrap_or_default();
                let next_step = self.build_choose_preset_step(&locals, false);
                if let Some(modal) = &mut self.connect_modal {
                    modal.step = next_step;
                }
            }
            CatalogKeyOutcome::Picked(preset) => {
                let existing_ids: Vec<String> = self
                    .connect_configured_providers()
                    .into_iter()
                    .map(|p| p.id)
                    .collect();
                let form = EditFormState::from_preset(preset, existing_ids);
                if let Some(modal) = &mut self.connect_modal {
                    modal.step = ConnectStep::EditForm(Box::new(form));
                }
            }
        }
    }

    fn handle_fetching_key(&mut self, key: KeyEvent) {
        if key.code != KeyCode::Esc {
            return;
        }
        let lang = self.tool_labels;
        let Some(modal) = &mut self.connect_modal else {
            return;
        };
        if let ConnectStep::Fetching { mut form, .. } = modal.step.clone() {
            form.warning = Some(
                t(
                    lang,
                    "已取消探测，可修改参数后重新测试",
                    "Probe cancelled; edit parameters and retry",
                )
                .into(),
            );
            form.clamp_focus();
            modal.step = ConnectStep::EditForm(form);
        }
    }
}

/// 在带分组标题的行列表中上下移动并自动跳过不可选的 `Section` 行（支持首尾回绕）。
fn step_selectable_row(rows: &[ConnectRow], selected: &mut usize, down: bool) -> bool {
    let selectable: Vec<usize> = rows
        .iter()
        .enumerate()
        .filter_map(|(idx, r)| r.selectable().then_some(idx))
        .collect();
    if selectable.is_empty() {
        return false;
    }
    let pos = selectable.iter().position(|&i| i == *selected);
    let next_idx = match pos {
        Some(p) => selectable[wrap_step(p, selectable.len(), down)],
        None => selectable[0],
    };
    let changed = next_idx != *selected;
    *selected = next_idx;
    changed
}

pub(super) fn wrap_step(cur: usize, len: usize, down: bool) -> usize {
    if len == 0 {
        return 0;
    }
    if down {
        (cur + 1) % len
    } else if cur == 0 {
        len - 1
    } else {
        cur - 1
    }
}
