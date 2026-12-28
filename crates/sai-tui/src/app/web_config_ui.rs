//! 【知识与能力管理】【Web 网络搜索交互配置状态机与键盘处理】承载 `[Web]` 标签页的
//! 配置加载、脱敏预览、内联字段编辑、`agent.json -> web` 持久化与内置内核 `__reload_web__` 热同步。

use std::path::PathBuf;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use serde_json::json;

use crate::acp::AcpCommand;
use crate::i18n::{UiLang, is_en, t};
use crate::input::InputEditor;
use crate::kernel::config_store::{load_web_config, save_web_config};
use crate::kernel::tools::web::WebConfig;
use crate::ui::overlay_hits::KnowledgeManagerAction;

use super::App;
pub use super::web_config_fields::{WebFieldKind, WebSettingField};

/// 单个 Web 字段的内联编辑表单状态。
pub struct WebFieldEditorState {
    pub field: WebSettingField,
    pub input: InputEditor,
}

/// `[Web]` 标签页独立状态子模块（挂在 `KnowledgeManagerState` 上）。
#[derive(Default)]
pub struct WebConfigPanelState {
    pub config: WebConfig,
    pub editor: Option<WebFieldEditorState>,
}

impl WebConfigPanelState {
    /// 从 `models.json` 重新加载 `WebConfig`。
    pub fn reload_from(&mut self, models_path: Option<&PathBuf>) {
        self.config = load_web_config(models_path.map(PathBuf::as_path));
        self.editor = None;
    }

    /// 按搜索词过滤可见的 Web 配置字段列表。
    pub fn filtered_fields(&self, query: &str, lang: UiLang) -> Vec<WebSettingField> {
        crate::fuzzy::ranked(query, WebSettingField::ALL, |f| {
            [
                f.label_styled(lang),
                f.json_path(),
                f.group_label_styled(lang),
                f.description_styled(lang),
            ]
        })
    }

    /// 打开指定字段的内联编辑框。
    pub fn open_editor(&mut self, field: WebSettingField) {
        let mut input = InputEditor::new();
        input.insert_str(&field.raw_edit_text(&self.config));
        self.editor = Some(WebFieldEditorState { field, input });
    }

    /// 校验并提交内联编辑框内容到 `agent.json -> web`。
    pub fn commit_editor(
        &mut self,
        models_path: Option<&PathBuf>,
        lang: UiLang,
    ) -> Result<String, String> {
        let Some(ed) = self.editor.as_ref() else {
            return Err(t(lang, "当前未处于编辑态", "No active field editor").into());
        };
        let field = ed.field;
        let raw = ed.input.text().trim().to_string();
        let mut next = self.config.clone();
        field.apply_text(&mut next, &raw)?;
        self.persist_config(models_path, next, lang)?;
        self.editor = None;
        Ok(format!(
            "{} `{}` = `{}`",
            t(lang, "已保存", "Saved"),
            field.json_path(),
            field.short_value_styled(&self.config, lang)
        ))
    }

    /// 循环切换或步进微调指定字段并立即落盘。
    pub fn step_field(
        &mut self,
        models_path: Option<&PathBuf>,
        field: WebSettingField,
        delta: i32,
        lang: UiLang,
    ) -> Result<String, String> {
        let mut next = self.config.clone();
        field.step_adjust(&mut next, delta, lang)?;
        self.persist_config(models_path, next, lang)?;
        Ok(format!(
            "{} `{}` = `{}`",
            t(lang, "已更新", "Updated"),
            field.json_path(),
            field.short_value_styled(&self.config, lang)
        ))
    }

    /// 重置单个字段为默认值并立即落盘。
    pub fn reset_field(
        &mut self,
        models_path: Option<&PathBuf>,
        field: WebSettingField,
        lang: UiLang,
    ) -> Result<String, String> {
        let mut next = self.config.clone();
        field.reset_to_default(&mut next);
        self.persist_config(models_path, next, lang)?;
        Ok(format!(
            "{} `{}` = `{}`",
            t(lang, "已重置", "Reset"),
            field.json_path(),
            field.short_value_styled(&self.config, lang)
        ))
    }

    /// 构造右侧详情区双语 Markdown 说明与脱敏后的 `web` 配置预览片段。
    pub fn build_preview_markdown_styled(
        &self,
        selected: Option<WebSettingField>,
        lang: UiLang,
    ) -> String {
        let en = is_en(lang);
        let mut md = String::new();
        if let Some(field) = selected {
            if en {
                md.push_str(&format!(
                    "### {} (`{}`)\n\n{}\n\n- Current Value: `{}`\n\n",
                    field.label_styled(lang),
                    field.json_path(),
                    field.description_styled(lang),
                    field.short_value_styled(&self.config, lang)
                ));
            } else {
                md.push_str(&format!(
                    "### {} (`{}`)\n\n{}\n\n- 当前值：`{}`\n\n",
                    field.label_styled(lang),
                    field.json_path(),
                    field.description_styled(lang),
                    field.short_value_styled(&self.config, lang)
                ));
            }
        }
        let mut redacted = self.config.clone();
        for entry in redacted.providers.values_mut() {
            if entry.api_key.is_some() {
                entry.api_key = Some("***".into());
            }
        }
        let preview_json = json!({
            "searchProvider": redacted.search_provider,
            "fetchProvider": redacted.fetch_provider,
            "fallbackSearchProviders": redacted.fallback_search_providers,
            "fallbackFetchProviders": redacted.fallback_fetch_providers,
            "fallbackToDirectFetch": redacted.fallback_to_direct_fetch,
            "timeoutSecs": redacted.effective_timeout_secs(),
            "providers": redacted.providers,
        });
        let pretty = serde_json::to_string_pretty(&preview_json).unwrap_or_default();
        if en {
            md.push_str(&format!(
                "#### Search Providers\n\n\
                 - `deepseek`: DeepSeek /v1/tools/search & /v1/tools/fetch (requires API key).\n\
                 - `keenable`: Keenable /v1/search & /v1/fetch (API key or keyless /public mode).\n\
                 - `direct_http`: Built-in keyless SSRF-guarded page fetch.\n\
                 - Slash shortcuts: `/web` · `/web status` · `/web provider <id>`\n\n\
                 #### Effective `web` config (secrets masked)\n\n```json\n{pretty}\n```\n"
            ));
        } else {
            md.push_str(&format!(
                "#### 网络搜索供应商说明\n\n\
                 - `deepseek`：DeepSeek `/v1/tools/search` 与 `/v1/tools/fetch`（需要 API Key）。\n\
                 - `keenable`：Keenable `/v1/search` 与 `/v1/fetch`（支持 API Key 或免密钥 `/public` 模式）。\n\
                 - `direct_http`：内置零凭据 SSRF 安全网页抓取。\n\
                 - 快捷指令：`/web` · `/web status` · `/web provider <id>`\n\n\
                 #### 当前生效 `web` 配置（密钥已脱敏）\n\n```json\n{pretty}\n```\n"
            ));
        }
        md
    }

    fn persist_config(
        &mut self,
        models_path: Option<&PathBuf>,
        next: WebConfig,
        lang: UiLang,
    ) -> Result<(), String> {
        let path = models_path
            .cloned()
            .or_else(crate::paths::kernel_models_path)
            .ok_or_else(|| {
                t(
                    lang,
                    "无法定位 models.json 配置路径",
                    "Unable to locate models.json",
                )
                .to_string()
            })?;
        let saved = save_web_config(&path, &next).map_err(|e| e.to_string())?;
        self.config = saved;
        Ok(())
    }
}

impl App {
    /// 通知内置内核热重载 `agent.json -> web` 网络搜索供应商与密钥配置。
    pub(super) fn notify_kernel_web_reloaded(&mut self) {
        if self.active_backend_is_builtin()
            && let (Some(client), Some(sid)) =
                (self.active_client(), self.transcript.session_id.clone())
        {
            client.send(AcpCommand::SetConfigOption {
                session_id: sid,
                config_id: "__reload_web__".into(),
                value: String::new(),
            });
        }
    }

    /// 激活当前选中的 `[Web]` 配置项（枚举/布尔直接切换，文本/数值/密钥打开编辑框）。
    pub(super) fn activate_selected_web_field(&mut self) {
        let lang = self.tool_labels;
        let Some(field) = self
            .knowledge_manager
            .as_ref()
            .and_then(|m| m.selected_web_field(lang))
        else {
            return;
        };
        match field.kind() {
            WebFieldKind::Bool | WebFieldKind::Choice => self.step_selected_web_field(1),
            WebFieldKind::Number | WebFieldKind::Text | WebFieldKind::Secret => {
                if let Some(mgr) = &mut self.knowledge_manager {
                    mgr.web.open_editor(field);
                }
            }
        }
    }

    /// 步进切换或微调当前选中的 `[Web]` 配置项并热重载内核。
    pub(super) fn step_selected_web_field(&mut self, delta: i32) {
        let lang = self.tool_labels;
        let res = self.knowledge_manager.as_mut().and_then(|mgr| {
            let field = mgr.selected_web_field(lang)?;
            let r = mgr
                .web
                .step_field(mgr.models_path.as_ref(), field, delta, lang);
            if r.is_ok() {
                mgr.invalidate_preview();
            }
            Some(r)
        });
        if let Some(res) = res {
            match res {
                Ok(msg) => {
                    self.notify_kernel_web_reloaded();
                    self.toast(msg, false);
                }
                Err(err) => self.toast(err, true),
            }
        }
    }

    /// 重置当前选中的 `[Web]` 配置项为默认值并热重载内核。
    pub(super) fn reset_selected_web_field(&mut self) {
        let lang = self.tool_labels;
        let res = self.knowledge_manager.as_mut().and_then(|mgr| {
            let field = mgr.selected_web_field(lang)?;
            let r = mgr.web.reset_field(mgr.models_path.as_ref(), field, lang);
            if r.is_ok() {
                mgr.invalidate_preview();
            }
            Some(r)
        });
        if let Some(res) = res {
            match res {
                Ok(msg) => {
                    self.notify_kernel_web_reloaded();
                    self.toast(msg, false);
                }
                Err(err) => self.toast(err, true),
            }
        }
    }

    /// 处理 `[Web]` 标签页的常规快捷键（Space/Enter/Left/Right/e/0）。
    pub(super) fn handle_web_tab_key(&mut self, code: KeyCode) -> bool {
        let lang = self.tool_labels;
        match code {
            KeyCode::Enter | KeyCode::Char(' ') => self.activate_selected_web_field(),
            KeyCode::Char('e' | 'E') => {
                if let Some(mgr) = &mut self.knowledge_manager
                    && let Some(field) = mgr.selected_web_field(lang)
                {
                    mgr.web.open_editor(field);
                }
            }
            KeyCode::Left => self.step_selected_web_field(-1),
            KeyCode::Right => self.step_selected_web_field(1),
            KeyCode::Char('0') => self.reset_selected_web_field(),
            _ => return false,
        }
        true
    }

    /// 处理 `[Web]` 标签页的鼠标按钮动作（返回 `true` 表示已消费）。
    pub(super) fn handle_web_mouse_action(&mut self, action: KnowledgeManagerAction) -> bool {
        let lang = self.tool_labels;
        match action {
            KnowledgeManagerAction::WebToggleOrEdit => self.activate_selected_web_field(),
            KnowledgeManagerAction::WebStep { delta } => self.step_selected_web_field(delta),
            KnowledgeManagerAction::WebResetField => self.reset_selected_web_field(),
            KnowledgeManagerAction::WebSaveEdit => {
                let res = self.knowledge_manager.as_mut().map(|mgr| {
                    let r = mgr.web.commit_editor(mgr.models_path.as_ref(), lang);
                    if r.is_ok() {
                        mgr.invalidate_preview();
                    }
                    r
                });
                if let Some(res) = res {
                    match res {
                        Ok(msg) => {
                            self.notify_kernel_web_reloaded();
                            self.toast(msg, false);
                        }
                        Err(err) => self.toast(err, true),
                    }
                }
            }
            KnowledgeManagerAction::WebCancelEdit => {
                if let Some(mgr) = &mut self.knowledge_manager {
                    mgr.web.editor = None;
                }
            }
            _ => return false,
        }
        true
    }

    /// 处理 `[Web]` 字段内联编辑器的键盘输入。
    pub(super) fn handle_web_editor_key(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        let lang = self.tool_labels;

        if key.code == KeyCode::Esc {
            if let Some(mgr) = &mut self.knowledge_manager {
                mgr.web.editor = None;
            }
            return;
        }
        if key.code == KeyCode::Enter || (ctrl && matches!(key.code, KeyCode::Char('s' | 'S'))) {
            let res = self.knowledge_manager.as_mut().map(|mgr| {
                let r = mgr.web.commit_editor(mgr.models_path.as_ref(), lang);
                if r.is_ok() {
                    mgr.invalidate_preview();
                }
                r
            });
            if let Some(res) = res {
                match res {
                    Ok(msg) => {
                        self.notify_kernel_web_reloaded();
                        self.toast(msg, false);
                    }
                    Err(err) => self.toast(err, true),
                }
            }
            return;
        }
        let Some(mgr) = &mut self.knowledge_manager else {
            return;
        };
        let Some(ed) = &mut mgr.web.editor else {
            return;
        };
        match key.code {
            KeyCode::Backspace => {
                let _ = ed.input.backspace();
            }
            KeyCode::Delete => {
                let _ = ed.input.delete();
            }
            KeyCode::Left => ed.input.move_left(),
            KeyCode::Right => ed.input.move_right(),
            KeyCode::Home => ed.input.move_to_start(),
            KeyCode::End => ed.input.move_to_end(),
            KeyCode::Char('a') if ctrl => ed.input.move_to_start(),
            KeyCode::Char('e') if ctrl => ed.input.move_to_end(),
            KeyCode::Char('u') if ctrl => ed.input.clear(),
            KeyCode::Char(c) if !ctrl && !alt && (!shift || !c.is_control()) => {
                ed.input.insert_char(c);
            }
            _ => {}
        }
    }
}
