//! 【供应商接入】【键盘与粘贴交互】处理 `/connect` 弹窗四个阶段的键盘导航、
//! 表单编辑、剪贴板粘贴、搜索过滤以及单模型上下文/思考变体快捷微调。

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::clipboard::{self, ClipboardContent};
use crate::kernel::ai::ThinkingLevel;
use crate::kernel::discovery::match_score::derive_provider_id_from_url;
use crate::kernel::discovery::{DiscoveredModel, ProtocolChoice};

use super::{ConnectModalState, ConnectStep, build_connect_presets};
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
            ConnectStep::EditForm {
                focused,
                provider_id,
                base_url,
                api_key,
                manual_mode,
                manual_model_id,
                error,
                ..
            } => {
                *error = None;
                if *manual_mode {
                    manual_model_id.push_str(&cleaned);
                    return true;
                }
                match *focused {
                    0 => provider_id.push_str(&cleaned),
                    2 => {
                        base_url.push_str(&cleaned);
                        if provider_id.trim().is_empty() {
                            *provider_id = derive_provider_id_from_url(base_url);
                        }
                    }
                    3 => api_key.push_str(&cleaned),
                    _ => {}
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
            _ => {}
        }
        true
    }

    /// 处理 `/connect` 弹窗的鼠标滚轮事件，用于上下移动预设或模型高亮行。
    ///
    /// 参数:
    /// - `up`: `true` 为向上滚动，`false` 为向下滚动
    ///
    /// 返回:
    /// - 产生选中行变更时返回 `true`
    pub(crate) fn scroll_connect_modal(&mut self, up: bool) -> bool {
        let filtered_len = self
            .connect_modal
            .as_ref()
            .map(|m| m.filtered_model_indices().len())
            .unwrap_or(0);
        let Some(modal) = &mut self.connect_modal else {
            return false;
        };
        match &mut modal.step {
            ConnectStep::ChoosePreset { presets, selected } if !presets.is_empty() => {
                *selected = if up {
                    if *selected == 0 {
                        presets.len() - 1
                    } else {
                        *selected - 1
                    }
                } else {
                    (*selected + 1) % presets.len()
                };
                true
            }
            ConnectStep::SelectModels { selected_row, .. } if filtered_len > 0 => {
                *selected_row = if up {
                    if *selected_row == 0 {
                        filtered_len - 1
                    } else {
                        *selected_row - 1
                    }
                } else {
                    (*selected_row + 1) % filtered_len
                };
                true
            }
            _ => false,
        }
    }

    /// 处理 `/connect` 向导模态弹窗内的全部键盘交互。
    ///
    /// 参数:
    /// - `key`: 终端按键事件
    pub(crate) fn handle_connect_key(&mut self, key: KeyEvent) {
        let Some(modal) = &mut self.connect_modal else {
            return;
        };

        // 1. Ctrl+V 直接从系统剪贴板粘贴到当前表单输入框或模型过滤框
        if key.modifiers.contains(KeyModifiers::CONTROL)
            && matches!(key.code, KeyCode::Char('v' | 'V'))
        {
            if let ClipboardContent::Text(txt) = clipboard::read_clipboard(false) {
                self.handle_connect_paste(&txt);
            }
            return;
        }

        // 2. 按向导所处阶段分发按键
        match &mut modal.step {
            ConnectStep::ChoosePreset { presets, selected } => match key.code {
                KeyCode::Esc => {
                    self.connect_modal = None;
                }
                KeyCode::Up => {
                    if !presets.is_empty() {
                        *selected = if *selected == 0 {
                            presets.len() - 1
                        } else {
                            *selected - 1
                        };
                    }
                }
                KeyCode::Down => {
                    if !presets.is_empty() {
                        *selected = (*selected + 1) % presets.len();
                    }
                }
                KeyCode::Enter => {
                    if let Some(p) = presets.get(*selected).cloned() {
                        let initial_focus = if p.base_url.is_empty() { 2 } else { 3 };
                        modal.step = ConnectStep::EditForm {
                            focused: initial_focus,
                            provider_id: p.provider_id,
                            protocol: p.protocol,
                            base_url: p.base_url,
                            api_key: p.api_key,
                            show_key: false,
                            error: None,
                            manual_mode: false,
                            manual_model_id: String::new(),
                        };
                    }
                }
                _ => {}
            },
            ConnectStep::EditForm {
                focused,
                provider_id,
                protocol,
                base_url,
                api_key,
                show_key,
                error,
                manual_mode,
                manual_model_id,
            } => {
                if key.modifiers.contains(KeyModifiers::CONTROL) {
                    match key.code {
                        KeyCode::Char('r' | 'R') => {
                            *show_key = !*show_key;
                            return;
                        }
                        KeyCode::Char('m' | 'M') => {
                            *manual_mode = !*manual_mode;
                            *error = None;
                            return;
                        }
                        KeyCode::Char('u' | 'U') => {
                            if *manual_mode {
                                manual_model_id.clear();
                            } else {
                                match *focused {
                                    0 => provider_id.clear(),
                                    2 => base_url.clear(),
                                    3 => api_key.clear(),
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

                if *manual_mode {
                    match key.code {
                        KeyCode::Esc => {
                            *manual_mode = false;
                        }
                        KeyCode::Backspace => {
                            manual_model_id.pop();
                        }
                        KeyCode::Enter => {
                            self.trigger_manual_model_enrich();
                        }
                        KeyCode::Char(ch) if !key.modifiers.contains(KeyModifiers::ALT) => {
                            manual_model_id.push(ch);
                        }
                        _ => {}
                    }
                    return;
                }

                match key.code {
                    KeyCode::Esc => {
                        let presets = build_connect_presets(self.tool_labels);
                        modal.step = ConnectStep::ChoosePreset {
                            presets,
                            selected: 0,
                        };
                    }
                    KeyCode::Up | KeyCode::BackTab => {
                        *focused = if *focused == 0 { 3 } else { *focused - 1 };
                    }
                    KeyCode::Down | KeyCode::Tab => {
                        *focused = (*focused + 1) % 4;
                    }
                    KeyCode::Left if *focused == 1 => {
                        *protocol = cycle_protocol(*protocol, false);
                    }
                    KeyCode::Right | KeyCode::Char(' ') if *focused == 1 => {
                        *protocol = cycle_protocol(*protocol, true);
                    }
                    KeyCode::F(2) => {
                        self.trigger_connect_fetch();
                    }
                    KeyCode::Enter => {
                        if *focused < 3 {
                            *focused += 1;
                        } else {
                            self.trigger_connect_fetch();
                        }
                    }
                    KeyCode::Backspace => {
                        *error = None;
                        match *focused {
                            0 => {
                                provider_id.pop();
                            }
                            2 => {
                                base_url.pop();
                            }
                            3 => {
                                api_key.pop();
                            }
                            _ => {}
                        }
                    }
                    KeyCode::Char(ch)
                        if !key.modifiers.contains(KeyModifiers::CONTROL)
                            && !key.modifiers.contains(KeyModifiers::ALT) =>
                    {
                        *error = None;
                        match *focused {
                            0 => provider_id.push(ch),
                            2 => base_url.push(ch),
                            3 => api_key.push(ch),
                            _ => {}
                        }
                    }
                    _ => {}
                }
            }
            ConnectStep::Fetching {
                provider_id,
                protocol,
                base_url,
                api_key,
                ..
            } => {
                if key.code == KeyCode::Esc {
                    let prev_prov = provider_id.clone();
                    let prev_proto = *protocol;
                    let prev_url = base_url.clone();
                    let prev_key = api_key.clone();
                    modal.step = ConnectStep::EditForm {
                        focused: 2,
                        provider_id: prev_prov,
                        protocol: prev_proto,
                        base_url: prev_url,
                        api_key: prev_key,
                        show_key: false,
                        error: Some(
                            crate::i18n::t(
                                self.tool_labels,
                                "已取消拉取，可修改参数后重新发起",
                                "Fetch cancelled; edit parameters and retry",
                            )
                            .into(),
                        ),
                        manual_mode: false,
                        manual_model_id: String::new(),
                    };
                }
            }
            ConnectStep::SelectModels { .. } => {
                self.handle_select_models_key(key);
            }
        }
    }

    fn handle_select_models_key(&mut self, key: KeyEvent) {
        let filtered = self
            .connect_modal
            .as_ref()
            .map(ConnectModalState::filtered_model_indices)
            .unwrap_or_default();
        let Some(modal) = &mut self.connect_modal else {
            return;
        };
        let ConnectStep::SelectModels {
            provider_id,
            base_url,
            api,
            api_key,
            models,
            selected_row,
            filter,
            filtering,
            ..
        } = &mut modal.step
        else {
            return;
        };

        if *filtering {
            match key.code {
                KeyCode::Esc | KeyCode::Enter => {
                    *filtering = false;
                }
                KeyCode::Backspace => {
                    filter.pop();
                    *selected_row = 0;
                }
                KeyCode::Char(ch)
                    if !key.modifiers.contains(KeyModifiers::CONTROL)
                        && !key.modifiers.contains(KeyModifiers::ALT) =>
                {
                    filter.push(ch);
                    *selected_row = 0;
                }
                _ => {}
            }
            return;
        }

        match key.code {
            KeyCode::Esc => {
                let prev_prov = provider_id.clone();
                let prev_url = base_url.clone();
                let prev_key = api_key.clone();
                let prev_proto = ProtocolChoice::from_wire_api(*api);
                modal.step = ConnectStep::EditForm {
                    focused: 2,
                    provider_id: prev_prov,
                    protocol: prev_proto,
                    base_url: prev_url,
                    api_key: prev_key,
                    show_key: false,
                    error: None,
                    manual_mode: false,
                    manual_model_id: String::new(),
                };
            }
            KeyCode::Char('/') => {
                *filtering = true;
            }
            KeyCode::Up => {
                if !filtered.is_empty() {
                    *selected_row = if *selected_row == 0 {
                        filtered.len() - 1
                    } else {
                        *selected_row - 1
                    };
                }
            }
            KeyCode::Down => {
                if !filtered.is_empty() {
                    *selected_row = (*selected_row + 1) % filtered.len();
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
                }
            }
            KeyCode::Char('t' | 'T') => {
                if let Some(&idx) = filtered.get(*selected_row)
                    && let Some(m) = models.get_mut(idx)
                {
                    cycle_model_thinking_preset(m);
                }
            }
            KeyCode::Enter => {
                self.confirm_connect_save();
            }
            _ => {}
        }
    }
}

fn cycle_protocol(current: ProtocolChoice, forward: bool) -> ProtocolChoice {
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
