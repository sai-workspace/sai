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
        if let Some(panel) = &mut modal.request_panel {
            if let Some(editor) = &mut panel.editor {
                editor.error = None;
                editor.fields[editor.focus].insert_str(&cleaned.replace('\t', " "));
            }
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
        if self
            .connect_modal
            .as_ref()
            .is_some_and(|m| m.request_panel.is_some())
        {
            self.handle_request_key(KeyEvent::new(
                if up { KeyCode::Up } else { KeyCode::Down },
                KeyModifiers::NONE,
            ));
            return true;
        }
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
                confirm_delete: None,
                ..
            } => step_preset(rows, &filtered_preset, selected, !up, false),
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

        if self
            .connect_modal
            .as_ref()
            .is_some_and(|m| m.request_panel.is_some())
        {
            self.handle_request_key(key);
            return;
        }
        if key.code == KeyCode::F(4) {
            self.open_connect_request();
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
        // 2. 【供应商接入】【列表导航】搜索与浏览共用可选行，空查询时也跳过标题
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        let down = match key.code {
            KeyCode::Tab => Some(!shift),
            KeyCode::BackTab | KeyCode::Up => Some(false),
            KeyCode::Down => Some(true),
            KeyCode::Char('k' | 'K' | 'p' | 'P') if ctrl => Some(false),
            KeyCode::Char('j' | 'J' | 'n' | 'N') if ctrl => Some(true),
            KeyCode::Char('k') if !*filtering => Some(false),
            KeyCode::Char('j') if !*filtering => Some(true),
            _ => None,
        };
        if let Some(down) = down {
            let section = shift && matches!(key.code, KeyCode::Up | KeyCode::Down);
            step_preset(rows, &filtered, selected, down, section);
            return;
        }

        // 3. 【供应商接入】【修改筛选】仅在查询发生变化时重置选中项
        if *filtering {
            match key.code {
                KeyCode::Esc => {
                    *filtering = false;
                    filter.clear();
                }
                KeyCode::Enter => {
                    *filtering = false;
                    return;
                }
                KeyCode::Char('u' | 'U') if ctrl => filter.clear(),
                KeyCode::Backspace => {
                    filter.pop();
                }
                KeyCode::Char(ch) if !ctrl && !key.modifiers.contains(KeyModifiers::ALT) => {
                    filter.push(ch);
                }
                _ => return,
            }
            *selected = if filter.trim().is_empty() {
                super::first_selectable_row(rows)
            } else {
                0
            };
            return;
        }

        let is_filtered = !filter.trim().is_empty();
        let active_row = filtered
            .get(*selected)
            .and_then(|&idx| rows.get(idx))
            .cloned();

        match key.code {
            KeyCode::Esc => {
                if is_filtered {
                    filter.clear();
                    *selected = super::first_selectable_row(rows);
                } else {
                    self.connect_modal = None;
                }
            }
            KeyCode::Char('/') => {
                *filtering = true;
                filter.clear();
                *selected = super::first_selectable_row(rows);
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

/// 【供应商接入】【移动焦点】按 down 方向在 filtered 中逐行或逐组移动 selected，返回焦点是否变化。
fn step_preset(
    rows: &[ConnectRow],
    filtered: &[usize],
    selected: &mut usize,
    down: bool,
    by_section: bool,
) -> bool {
    // 1. 【供应商接入】【定位标题】搜索会隐藏标题，按相邻命中项之间的原始行判断分组
    let mut stops = Vec::new();
    let mut start = 0;
    for (view, &raw) in filtered.iter().enumerate() {
        if !rows[raw].selectable() {
            continue;
        }
        if !by_section || stops.is_empty() || rows[start..raw].iter().any(|r| !r.selectable()) {
            stops.push(view);
        }
        start = raw + 1;
    }
    if stops.is_empty() || (by_section && stops.len() == 1) {
        return false;
    }
    // 2. 【供应商接入】【循环跳转】从组内任意位置跳到相邻组的首个命中项
    let pos = stops.partition_point(|&i| i <= *selected);
    let next = if pos == 0 {
        0
    } else {
        wrap_step(pos - 1, stops.len(), down)
    };
    let changed = *selected != stops[next];
    *selected = stops[next];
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
