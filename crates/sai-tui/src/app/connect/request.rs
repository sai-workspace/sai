//! 【供应商接入】【请求编辑】独立编辑已有配置，或在接入向导内保留尚未提交的两级草稿。

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::{App, ConnectModalState, ConnectRow, ConnectStep, FormSlot, input::wrap_step};
use crate::acp::AcpCommand;
use crate::i18n::{UiLang, is_en, t};
use crate::input::InputEditor;
use crate::kernel::ai::{RequestConfig, RequestField};
use crate::kernel::config_store::{ProviderRequests, read_models_file, save_request_config};

pub struct RequestPanel {
    pub provider: String,
    pub models: Vec<String>,
    pub selected: usize,
    pub editor: Option<RequestEditor>,
}

pub struct RequestEditor {
    pub model: Option<String>,
    pub fields: [InputEditor; 4],
    pub focus: usize,
    pub reveal: bool,
    pub error: Option<String>,
}

impl RequestEditor {
    /// 【模型请求】【打开编辑器】从 requests 中读取可选 model 的独立配置，返回默认遮盖请求头的编辑器。
    fn new(model: Option<String>, requests: &ProviderRequests) -> Self {
        let config = model.as_deref().map(|id| requests.model(id));
        Self {
            fields: config
                .as_ref()
                .unwrap_or(&requests.provider)
                .fields()
                .map(|text| {
                    let mut field = InputEditor::new();
                    field.set_text(text);
                    field
                }),
            model,
            focus: 0,
            reveal: false,
            error: None,
        }
    }

    /// 【模型请求】【读取草稿】根据 lang 定位第一个无效字段，校验成功时返回本级原始配置。
    fn parse(&mut self, lang: UiLang) -> Option<RequestConfig> {
        match RequestConfig::from_fields(self.fields.each_ref().map(InputEditor::text)) {
            Ok(config) => Some(config),
            Err(err) => {
                self.focus = err.0 as usize;
                self.error = Some(if is_en(lang) {
                    match err.0 {
                        RequestField::Headers => "Use a JSON object with unique, valid HTTP headers and string values",
                        RequestField::Body => "Use a JSON object without model, stream, conversation or tool fields",
                        RequestField::Timeout => "Timeout must be a positive whole number of seconds",
                        RequestField::Retries => "Retries must be an integer from 0 to 255",
                    }
                } else { err.1 }.to_owned());
                None
            }
        }
    }

    /// 【模型请求】【输入】处理 key 对字段、光标和明文开关的修改，无返回值。
    fn edit(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let field = &mut self.fields[self.focus];
        self.error = None;
        match key.code {
            KeyCode::Up | KeyCode::BackTab => self.focus = wrap_step(self.focus, 4, false),
            KeyCode::Tab | KeyCode::Down => {
                self.focus = wrap_step(self.focus, 4, !key.modifiers.contains(KeyModifiers::SHIFT))
            }
            KeyCode::Char('r' | 'R') if ctrl => self.reveal = !self.reveal,
            KeyCode::Char('u' | 'U') if ctrl => field.clear(),
            KeyCode::Left => field.move_left(),
            KeyCode::Right => field.move_right(),
            KeyCode::Home => field.move_to_start(),
            KeyCode::End => field.move_to_end(),
            KeyCode::Backspace => {
                field.backspace();
            }
            KeyCode::Delete => {
                field.delete();
            }
            KeyCode::Char(ch) if !ctrl && !key.modifiers.contains(KeyModifiers::ALT) => {
                field.insert_char(ch)
            }
            _ => {}
        }
    }
}

impl ConnectModalState {
    /// 【模型请求】【关联草稿】返回当前编辑的供应商表单，按模型 ID 关联，避免异步刷新改变行号。
    fn draft_requests(&mut self) -> Option<&mut ProviderRequests> {
        match &mut self.step {
            ConnectStep::EditForm(form)
            | ConnectStep::SelectModels {
                origin_form: Some(form),
                ..
            } => Some(&mut form.requests),
            _ => None,
        }
    }

    /// 【模型请求】【应用草稿】按 model 指定的范围写入 config，目标在刷新中消失时返回失败。
    fn apply_request(&mut self, model: Option<&str>, config: RequestConfig) -> bool {
        if let (Some(id), ConnectStep::SelectModels { models, .. }) = (model, &mut self.step) {
            let Some(target) = models.iter_mut().find(|m| m.id == id) else {
                return false;
            };
            target.selected = true;
        }
        let Some(requests) = self.draft_requests() else {
            return false;
        };
        if let Some(id) = model {
            requests.models.insert(id.to_ascii_lowercase(), config);
        } else {
            requests.provider = config;
        }
        true
    }
}

impl App {
    /// 【模型请求】【选择配置范围】按当前页面和焦点打开已保存的目标列表或连接草稿，无返回值。
    pub(super) fn open_connect_request(&mut self) {
        let path = self.connect_models_path();
        let Some(modal) = &mut self.connect_modal else {
            return;
        };
        let (provider, model) = match &modal.step {
            ConnectStep::ChoosePreset {
                rows,
                selected,
                confirm_delete: None,
                ..
            } => {
                let indices = modal.filtered_preset_row_indices();
                let Some(ConnectRow::Provider(preset)) =
                    indices.get(*selected).and_then(|&i| rows.get(i))
                else {
                    return;
                };
                if !preset.is_existing {
                    return;
                }
                let Some(entry) = path
                    .as_deref()
                    .and_then(read_models_file)
                    .and_then(|mut file| file.providers.remove(&preset.provider_id))
                else {
                    return;
                };
                modal.request_panel = Some(RequestPanel {
                    provider: preset.provider_id.clone(),
                    models: entry.models.into_iter().map(|m| m.id).collect(),
                    selected: 0,
                    editor: None,
                });
                return;
            }
            ConnectStep::EditForm(form) => {
                let id =
                    (form.focus == FormSlot::ModelRequest).then(|| form.model_id.trim().to_owned());
                (form.provider_id.clone(), id)
            }
            ConnectStep::SelectModels {
                provider_id,
                models,
                selected_row,
                ..
            } => {
                let indices = modal.filtered_model_indices();
                let Some(target) = indices.get(*selected_row).and_then(|&i| models.get(i)) else {
                    return;
                };
                (provider_id.clone(), Some(target.id.clone()))
            }
            _ => return,
        };
        if let Some(requests) = modal.draft_requests() {
            modal.request_panel = Some(RequestPanel {
                provider,
                models: Vec::new(),
                selected: 0,
                editor: Some(RequestEditor::new(model, requests)),
            });
        }
    }

    /// 【模型请求】【保存与返回】按 key 编辑配置或退出，已有条目独立写入，新接入项仅更新父表单，无返回值。
    pub(super) fn handle_request_key(&mut self, key: KeyEvent) {
        let path = self.connect_models_path();
        let lang = self.tool_labels;
        let Some(modal) = &mut self.connect_modal else {
            return;
        };
        let Some(mut panel) = modal.request_panel.take() else {
            return;
        };
        let direct = matches!(modal.step, ConnectStep::ChoosePreset { .. });
        if key.code == KeyCode::Esc {
            if direct && panel.editor.take().is_some() {
                modal.request_panel = Some(panel);
            }
            return;
        }
        let confirm = matches!(key.code, KeyCode::Enter | KeyCode::F(2))
            || (key.modifiers.contains(KeyModifiers::CONTROL)
                && matches!(key.code, KeyCode::Char('s' | 'S')));
        if let Some(editor) = panel.editor.as_mut() {
            // 1. 【模型请求】【校验】输入不合法或写入失败时保留当前草稿
            if !confirm {
                editor.edit(key);
            } else if let Some(config) = editor.parse(lang) {
                let model = editor.model.as_deref();
                if !direct {
                    if modal.apply_request(model, config) {
                        return;
                    }
                    editor.error =
                        Some(t(lang, "模型已从列表移除", "Model no longer available").into());
                } else if let Some(path) = path.as_deref() {
                    match save_request_config(path, &panel.provider, model, config) {
                        Ok(()) => {
                            // 2. 【模型请求】【热重载】同一内核中的会话分别刷新自己的模型，跳过独立 Worker
                            if self.primary_host.is_builtin
                                && let Some(client) = &self.client
                            {
                                let foreground = self
                                    .transcript
                                    .session_id
                                    .as_ref()
                                    .filter(|_| self.active_backend_id == 0);
                                let background = self
                                    .parallel_sessions
                                    .values()
                                    .filter(|slot| slot.backend_id == 0)
                                    .map(|slot| &slot.session_id);
                                for sid in foreground.into_iter().chain(background) {
                                    client.send(AcpCommand::SetConfigOption {
                                        session_id: sid.clone(),
                                        config_id: "__reload_models__".into(),
                                        value: String::new(),
                                    });
                                }
                            }
                            self.connect_modal = None;
                            self.toast(t(lang, "请求配置已保存", "Request settings saved"), false);
                            return;
                        }
                        Err(err) => editor.error = Some(err.to_string()),
                    }
                }
            }
        } else if confirm {
            let id = panel
                .selected
                .checked_sub(1)
                .and_then(|i| panel.models.get(i))
                .cloned();
            if let Some(entry) = path
                .as_deref()
                .and_then(read_models_file)
                .and_then(|mut file| file.providers.remove(&panel.provider))
            {
                panel.editor = Some(RequestEditor::new(
                    id,
                    &ProviderRequests::from_entry(&entry),
                ));
            }
        } else if matches!(
            key.code,
            KeyCode::Up
                | KeyCode::Down
                | KeyCode::Tab
                | KeyCode::BackTab
                | KeyCode::Char('j' | 'k')
        ) {
            let down = matches!(key.code, KeyCode::Down | KeyCode::Tab | KeyCode::Char('j'));
            panel.selected = wrap_step(panel.selected, panel.models.len() + 1, down);
        }
        modal.request_panel = Some(panel);
    }
}
