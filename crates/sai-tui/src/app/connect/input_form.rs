//! 【供应商接入】【表单与模型勾选键盘交互】独立承载第 2 步连接参数表单与第 3 步模型列表的键盘事件处理，
//! 包含协议循环、高级项展收、模型 ID 手工切换、模糊筛选实时选行、默认模型固定与上下文/思考微调。

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::kernel::ai::ThinkingLevel;
use crate::kernel::discovery::{DiscoveredModel, ProtocolChoice};

use super::input::wrap_step;
use super::{ConnectModalState, ConnectStep, EditFormState, FormSlot};
use crate::app::App;

impl App {
    /// 处理第 2 步连接参数表单内的全部键盘事件。
    pub(super) fn handle_edit_form_key(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl {
            match key.code {
                KeyCode::Char('r' | 'R') => {
                    if let Some(modal) = &mut self.connect_modal
                        && let ConnectStep::EditForm(form) = &mut modal.step
                    {
                        form.show_key = !form.show_key;
                    }
                    return;
                }
                KeyCode::Char('e' | 'E') => {
                    if let Some(modal) = &mut self.connect_modal
                        && let ConnectStep::EditForm(form) = &mut modal.step
                    {
                        form.concise = !form.concise;
                        form.clamp_focus();
                    }
                    return;
                }
                KeyCode::Char('m' | 'M') => {
                    if let Some(modal) = &mut self.connect_modal
                        && let ConnectStep::EditForm(form) = &mut modal.step
                    {
                        form.needs_model = !form.needs_model;
                        form.error = None;
                        if form.needs_model {
                            form.focus = FormSlot::ModelId;
                        } else {
                            form.clamp_focus();
                        }
                    }
                    return;
                }
                KeyCode::Char('u' | 'U') => {
                    if let Some(modal) = &mut self.connect_modal
                        && let ConnectStep::EditForm(form) = &mut modal.step
                    {
                        match form.focus {
                            FormSlot::ProviderId => form.provider_id.clear(),
                            FormSlot::BaseUrl => form.base_url.clear(),
                            FormSlot::ApiKey => form.api_key.clear(),
                            FormSlot::ModelId => form.model_id.clear(),
                            _ => {}
                        }
                    }
                    return;
                }
                KeyCode::Char('s' | 'S') => {
                    self.trigger_connect_fetch();
                    return;
                }
                _ => {}
            }
        }

        if key.code == KeyCode::F(2) {
            self.trigger_connect_fetch();
            return;
        }

        if key.code == KeyCode::Esc {
            let locals = self
                .connect_modal
                .as_ref()
                .map(|m| m.local_services.clone())
                .unwrap_or_default();
            let next_step = self.build_choose_preset_step(&locals, false);
            if let Some(modal) = &mut self.connect_modal {
                modal.step = next_step;
            }
            return;
        }

        enum EnterAction {
            None,
            Fetch,
            SaveAnyway,
            Request,
        }
        let mut action = EnterAction::None;
        if let Some(modal) = &mut self.connect_modal
            && let ConnectStep::EditForm(form) = &mut modal.step
        {
            let slots = form.slots();
            let cur_idx = slots.iter().position(|s| *s == form.focus).unwrap_or(0);
            let code = if key.code == KeyCode::Tab && key.modifiers.contains(KeyModifiers::SHIFT) {
                KeyCode::BackTab
            } else {
                key.code
            };
            match code {
                KeyCode::Up | KeyCode::BackTab => {
                    let prev = if cur_idx == 0 {
                        slots.len().saturating_sub(1)
                    } else {
                        cur_idx - 1
                    };
                    if let Some(&slot) = slots.get(prev) {
                        form.focus = slot;
                    }
                }
                KeyCode::Down | KeyCode::Tab => {
                    if !slots.is_empty() {
                        form.focus = slots[(cur_idx + 1) % slots.len()];
                    }
                }
                KeyCode::Left if form.focus == FormSlot::Protocol => {
                    form.protocol = cycle_protocol(form.protocol, false);
                }
                KeyCode::Right | KeyCode::Char(' ') if form.focus == FormSlot::Protocol => {
                    form.protocol = cycle_protocol(form.protocol, true);
                }
                KeyCode::Char(' ') if form.focus == FormSlot::ToggleAdvanced => {
                    form.concise = !form.concise;
                    form.clamp_focus();
                }
                KeyCode::Enter => match form.focus {
                    FormSlot::ToggleAdvanced => {
                        form.concise = !form.concise;
                        form.clamp_focus();
                    }
                    FormSlot::ProviderRequest | FormSlot::ModelRequest => {
                        action = EnterAction::Request
                    }
                    FormSlot::ActionTest | FormSlot::ModelId => {
                        action = EnterAction::Fetch;
                    }
                    FormSlot::ActionSaveAnyway => {
                        action = EnterAction::SaveAnyway;
                    }
                    FormSlot::ApiKey if !form.needs_model => {
                        action = EnterAction::Fetch;
                    }
                    _ => {
                        if let Some(&next_slot) = slots.get(cur_idx + 1) {
                            form.focus = next_slot;
                        }
                    }
                },
                KeyCode::Backspace => {
                    form.error = None;
                    match form.focus {
                        FormSlot::ProviderId => {
                            form.provider_id.pop();
                        }
                        FormSlot::BaseUrl => {
                            form.base_url.pop();
                        }
                        FormSlot::ApiKey => {
                            form.api_key.pop();
                        }
                        FormSlot::ModelId => {
                            form.model_id.pop();
                        }
                        _ => {}
                    }
                }
                KeyCode::Char(ch) if !ctrl && !key.modifiers.contains(KeyModifiers::ALT) => {
                    form.error = None;
                    match form.focus {
                        FormSlot::ProviderId => form.provider_id.push(ch),
                        FormSlot::BaseUrl => form.base_url.push(ch),
                        FormSlot::ApiKey => form.api_key.push(ch),
                        FormSlot::ModelId => form.model_id.push(ch),
                        _ => {}
                    }
                }
                _ => {}
            }
        }
        match action {
            EnterAction::Request => self.open_connect_request(),
            EnterAction::Fetch => self.trigger_connect_fetch(),
            EnterAction::SaveAnyway => self.trigger_save_anyway(),
            EnterAction::None => {}
        }
    }

    /// 处理第 3 步模型多选预览表内的全部键盘事件。
    pub(super) fn handle_select_models_key(&mut self, key: KeyEvent) {
        let filtered = self
            .connect_modal
            .as_ref()
            .map(ConnectModalState::filtered_model_indices)
            .unwrap_or_default();
        let Some(modal) = &mut self.connect_modal else {
            return;
        };
        let ConnectStep::SelectModels {
            origin_form,
            provider_id,
            base_url,
            api,
            api_key,
            models,
            default_model_id,
            probe_kind,
            selected_row,
            filter,
            filtering,
            ..
        } = &mut modal.step
        else {
            return;
        };

        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        // 1. 筛选态：支持打字过滤的同时使用 ↑↓ / Ctrl+J/K/N/P 移动选行
        if *filtering {
            match key.code {
                KeyCode::Esc | KeyCode::Enter => {
                    *filtering = false;
                }
                KeyCode::Up => {
                    if !filtered.is_empty() {
                        *selected_row = wrap_step(*selected_row, filtered.len(), false);
                    }
                }
                KeyCode::Down => {
                    if !filtered.is_empty() {
                        *selected_row = wrap_step(*selected_row, filtered.len(), true);
                    }
                }
                KeyCode::Char('k' | 'K' | 'p' | 'P') if ctrl => {
                    if !filtered.is_empty() {
                        *selected_row = wrap_step(*selected_row, filtered.len(), false);
                    }
                }
                KeyCode::Char('j' | 'J' | 'n' | 'N') if ctrl => {
                    if !filtered.is_empty() {
                        *selected_row = wrap_step(*selected_row, filtered.len(), true);
                    }
                }
                KeyCode::Char('u' | 'U') if ctrl => {
                    filter.clear();
                    *selected_row = 0;
                }
                KeyCode::Backspace => {
                    filter.pop();
                    *selected_row = 0;
                }
                KeyCode::Char(ch) if !ctrl && !key.modifiers.contains(KeyModifiers::ALT) => {
                    filter.push(ch);
                    *selected_row = 0;
                }
                _ => {}
            }
            return;
        }

        // 2. 列表浏览态：勾选、微调、设默认与保存
        match key.code {
            KeyCode::Esc => {
                if !filter.trim().is_empty() {
                    filter.clear();
                    *selected_row = 0;
                    return;
                }
                let restored = origin_form.take().unwrap_or_else(|| {
                    let mut f = EditFormState::new_custom(Vec::new(), self.tool_labels);
                    f.provider_id = provider_id.clone();
                    f.base_url = base_url.clone();
                    f.api_key = api_key.clone();
                    f.protocol = ProtocolChoice::from_wire_api(*api);
                    f.focus = FormSlot::BaseUrl;
                    Box::new(f)
                });
                modal.step = ConnectStep::EditForm(restored);
            }
            KeyCode::Char('/') => {
                *filtering = true;
                filter.clear();
                *selected_row = 0;
            }
            KeyCode::Up | KeyCode::Char('k') => {
                if !filtered.is_empty() {
                    *selected_row = wrap_step(*selected_row, filtered.len(), false);
                }
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if !filtered.is_empty() {
                    *selected_row = wrap_step(*selected_row, filtered.len(), true);
                }
            }
            KeyCode::PageUp => {
                *selected_row = selected_row.saturating_sub(8);
            }
            KeyCode::PageDown => {
                if !filtered.is_empty() {
                    *selected_row = (*selected_row + 8).min(filtered.len() - 1);
                }
            }
            KeyCode::Char(' ') => {
                if let Some(&idx) = filtered.get(*selected_row)
                    && let Some(m) = models.get_mut(idx)
                {
                    m.selected = !m.selected;
                }
            }
            KeyCode::Char('d' | 'D') => {
                if let Some(&idx) = filtered.get(*selected_row)
                    && let Some(m) = models.get_mut(idx)
                {
                    m.selected = true;
                    *default_model_id = Some(m.id.clone());
                }
            }
            KeyCode::Char('a' | 'A') => {
                let any_unchecked = filtered
                    .iter()
                    .filter_map(|&i| models.get(i))
                    .any(|m| !m.is_non_chat && !m.selected);
                for &i in &filtered {
                    if let Some(m) = models.get_mut(i)
                        && !m.is_non_chat
                    {
                        m.selected = any_unchecked;
                    }
                }
            }
            KeyCode::Char('c' | 'C') => {
                if let Some(&idx) = filtered.get(*selected_row)
                    && let Some(m) = models.get_mut(idx)
                {
                    m.context_window = next_context_preset(m.context_window);
                    if let super::ProbeSuccessKind::Cached { context_edits, .. } = probe_kind {
                        context_edits.insert(m.id.clone());
                    }
                }
            }
            KeyCode::Char('t' | 'T') => {
                if let Some(&idx) = filtered.get(*selected_row)
                    && let Some(m) = models.get_mut(idx)
                {
                    cycle_model_thinking_preset(m);
                    if let super::ProbeSuccessKind::Cached { thinking_edits, .. } = probe_kind {
                        thinking_edits.insert(m.id.clone());
                    }
                }
            }
            KeyCode::Enter => {
                self.confirm_connect_save();
            }
            _ => {}
        }
    }
}

pub(super) fn cycle_protocol(current: ProtocolChoice, forward: bool) -> ProtocolChoice {
    let all = ProtocolChoice::all();
    let idx = all.iter().position(|x| *x == current).unwrap_or(0);
    let next = if forward {
        (idx + 1) % all.len()
    } else if idx == 0 {
        all.len() - 1
    } else {
        idx - 1
    };
    all[next]
}

fn next_context_preset(cur: u64) -> u64 {
    const PRESETS: &[u64] = &[32_000, 64_000, 128_000, 200_000, 256_000, 1_000_000];
    PRESETS
        .iter()
        .copied()
        .find(|&p| p > cur)
        .unwrap_or(PRESETS[0])
}

fn cycle_model_thinking_preset(m: &mut DiscoveredModel) {
    if !m.reasoning {
        m.reasoning = true;
        m.thinking_levels = vec![
            ThinkingLevel::Off,
            ThinkingLevel::Low,
            ThinkingLevel::Medium,
            ThinkingLevel::High,
        ];
    } else if !m.thinking_levels.contains(&ThinkingLevel::Max) {
        m.thinking_levels = vec![
            ThinkingLevel::Off,
            ThinkingLevel::Low,
            ThinkingLevel::Medium,
            ThinkingLevel::High,
            ThinkingLevel::Max,
        ];
    } else {
        m.reasoning = false;
        m.thinking_levels.clear();
    }
}
