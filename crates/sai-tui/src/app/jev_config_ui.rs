//! 【知识与能力管理】【Jev System One 交互配置状态机与键盘编辑处理】承载 `[Jev]` 标签页的
//! 配置加载、脱敏预览构建、内联字段编辑器、持久化落盘与内置内核热重载同步。

use std::path::PathBuf;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use serde_json::json;

use crate::input::InputEditor;
use crate::kernel::config_store::{read_models_file, save_jev_config};
use crate::kernel::jev::JevConfig;
use crate::kernel::jev::config::{JEV_DEFAULT_MODEL, JEV_OFFICIAL_ENDPOINT};

use super::App;
use super::jev_config_fields::mask_api_key_for_preview_styled;
pub use super::jev_config_fields::{JevFieldKind, JevSettingField};

/// 单个 Jev 字段的内联编辑表单状态。
pub struct JevFieldEditorState {
    pub field: JevSettingField,
    pub input: InputEditor,
}

/// `[Jev]` 标签页的独立状态子模块（挂在 `KnowledgeManagerState` 上）。
#[derive(Default)]
pub struct JevConfigPanelState {
    pub config: JevConfig,
    pub editor: Option<JevFieldEditorState>,
}

impl JevConfigPanelState {
    /// 从 `agent.json` 重新加载 `JevConfig`。
    pub fn reload_from(&mut self, models_path: Option<&PathBuf>) {
        self.config = models_path
            .and_then(|p| read_models_file(p))
            .and_then(|doc| doc.jev)
            .unwrap_or_default();
        self.editor = None;
    }

    /// 按搜索词过滤可见的 Jev 字段列表。
    pub fn filtered_fields(&self, query: &str) -> Vec<JevSettingField> {
        let needle = query.trim().to_ascii_lowercase();
        if needle.is_empty() {
            return JevSettingField::ALL.to_vec();
        }
        JevSettingField::ALL
            .into_iter()
            .filter(|f| {
                f.label().to_ascii_lowercase().contains(&needle)
                    || f.json_path().to_ascii_lowercase().contains(&needle)
                    || f.group_label().contains(&needle)
                    || f.description().to_ascii_lowercase().contains(&needle)
            })
            .collect()
    }

    /// 打开指定字段的内联编辑表单。
    pub fn open_editor(&mut self, field: JevSettingField) {
        let mut input = InputEditor::new();
        input.insert_str(&field.raw_edit_text(&self.config));
        self.editor = Some(JevFieldEditorState { field, input });
    }

    /// 校验并持久化当前内联编辑框内容到 `agent.json`。
    pub fn commit_editor(&mut self, models_path: Option<&PathBuf>) -> Result<String, String> {
        let Some(ed) = self.editor.as_ref() else {
            return Err("当前未处于字段编辑态".into());
        };
        let field = ed.field;
        let text = ed.input.text().to_string();
        let mut next = self.config.clone();
        field.apply_text(&mut next, &text)?;
        self.persist_config(models_path, next)?;
        self.editor = None;
        Ok(format!(
            "已保存 `{}` = `{}`",
            field.json_path(),
            field.short_value(&self.config)
        ))
    }

    /// 对目标字段执行布尔翻转或步进微调并立即落盘。
    pub fn step_field(
        &mut self,
        models_path: Option<&PathBuf>,
        field: JevSettingField,
        delta: i32,
    ) -> Result<String, String> {
        let mut next = self.config.clone();
        field.step_adjust(&mut next, delta)?;
        next.validate().map_err(|e| e.to_string())?;
        self.persist_config(models_path, next)?;
        Ok(format!(
            "已更新 `{}` = `{}`",
            field.json_path(),
            field.short_value(&self.config)
        ))
    }

    /// 重置单个字段为默认值并落盘。
    pub fn reset_field(
        &mut self,
        models_path: Option<&PathBuf>,
        field: JevSettingField,
    ) -> Result<String, String> {
        let mut next = self.config.clone();
        field.reset_to_default(&mut next);
        self.persist_config(models_path, next)?;
        Ok(format!(
            "已将 `{}` 重置为默认值 `{}`",
            field.json_path(),
            field.short_value(&self.config)
        ))
    }

    /// 按当前界面语言构造右侧详情区 Markdown 预览文档（含当前字段说明、生效策略与脱敏 `agent.json -> jev` 片段）。
    pub fn build_preview_markdown_styled(
        &self,
        selected: Option<JevSettingField>,
        lang: crate::i18n::UiLang,
    ) -> String {
        let en = crate::i18n::is_en(lang);
        let info = self.config.connection_info();
        let key_status = if info.has_api_key {
            if en { "Ready" } else { "已就绪" }
        } else if en {
            "Unset (set apiKey or TYPESAFE_API_KEY)"
        } else {
            "未配置（请填 apiKey 或设置 TYPESAFE_API_KEY）"
        };
        let mut md = String::new();
        if let Some(field) = selected {
            if en {
                md.push_str(&format!(
                    "### {} (`{}`)\n\n{}\n\n- Current Value: `{}`\n",
                    field.label_styled(lang),
                    field.json_path(),
                    field.description_styled(lang),
                    field.short_value_styled(&self.config, lang)
                ));
            } else {
                md.push_str(&format!(
                    "### {} (`{}`)\n\n{}\n\n- 当前展示值：`{}`\n",
                    field.label(),
                    field.json_path(),
                    field.description(),
                    field.short_value(&self.config)
                ));
            }
            if field == JevSettingField::Endpoint {
                if en {
                    md.push_str(&format!(
                        "- Effective Endpoint: `{}` (default `{}`)\n",
                        info.endpoint, JEV_OFFICIAL_ENDPOINT
                    ));
                } else {
                    md.push_str(&format!(
                        "- 规范化生效地址：`{}`（默认 `{}`）\n",
                        info.endpoint, JEV_OFFICIAL_ENDPOINT
                    ));
                }
            } else if field == JevSettingField::Model {
                if en {
                    md.push_str(&format!(
                        "- Effective Model: `{}` (default `{}`)\n",
                        info.model, JEV_DEFAULT_MODEL
                    ));
                } else {
                    md.push_str(&format!(
                        "- 生效模型：`{}`（默认 `{}`）\n",
                        info.model, JEV_DEFAULT_MODEL
                    ));
                }
            } else if field == JevSettingField::AuditPolicy {
                if en {
                    md.push_str(&format!(
                        "\n#### Active Audit Policy\n\n> {}\n",
                        self.config.audit.effective_policy()
                    ));
                } else {
                    md.push_str(&format!(
                        "\n#### 当前生效审核策略\n\n> {}\n",
                        self.config.audit.effective_policy()
                    ));
                }
            }
            md.push('\n');
        }

        let masked_key = mask_api_key_for_preview_styled(self.config.api_key.as_deref(), en);
        let default_policy_tag = if en {
            "(built-in default policy)"
        } else {
            "(内置安全默认策略)"
        };
        let preview_json = json!({
            "endpoint": self.config.endpoint.as_deref().unwrap_or(JEV_OFFICIAL_ENDPOINT),
            "apiKey": masked_key,
            "model": info.model,
            "routing": {
                "enabled": self.config.routing.enabled,
                "threshold": self.config.routing.threshold,
                "maxTools": self.config.routing.max_tools,
                "maxSkills": self.config.routing.max_skills,
                "maxMemories": self.config.routing.max_memories,
                "timeoutSeconds": self.config.routing.timeout_seconds,
                "contextChars": self.config.routing.context_chars,
            },
            "audit": {
                "enabled": self.config.audit.enabled,
                "minimumProbability": self.config.audit.minimum_probability,
                "minimumConfidence": self.config.audit.minimum_confidence,
                "timeoutSeconds": self.config.audit.timeout_seconds,
                "policy": self.config.audit.policy.as_deref().unwrap_or(default_policy_tag),
            }
        });
        if en {
            md.push_str(&format!(
                "### Connection Summary\n\n- Credentials: {key_status}\n- Active Endpoint: `{}`\n\n### Current `jev` Config Preview (redacted)\n\n```json\n{}\n```",
                info.endpoint,
                serde_json::to_string_pretty(&preview_json).unwrap_or_default()
            ));
        } else {
            md.push_str(&format!(
                "### 连接摘要\n\n- 凭据状态：{key_status}\n- 生效端点：`{}`\n\n### 当前 `jev` 配置预览（密钥已脱敏）\n\n```json\n{}\n```",
                info.endpoint,
                serde_json::to_string_pretty(&preview_json).unwrap_or_default()
            ));
        }
        md
    }

    fn persist_config(
        &mut self,
        models_path: Option<&PathBuf>,
        next: JevConfig,
    ) -> Result<(), String> {
        if let Some(path) = models_path {
            save_jev_config(path, &next).map_err(|e| format!("保存 Jev 配置失败: {e}"))?;
        }
        self.config = next;
        Ok(())
    }
}

impl App {
    /// 激活当前选中的 Jev 配置项：布尔开关直接翻转并落盘，其余字段打开内联编辑框。
    pub(super) fn activate_selected_jev_field(&mut self) {
        let Some(field) = self
            .knowledge_manager
            .as_ref()
            .and_then(|m| m.selected_jev_field())
        else {
            return;
        };
        if field.kind() == JevFieldKind::Bool {
            self.step_selected_jev_field(1);
        } else if let Some(mgr) = &mut self.knowledge_manager {
            mgr.jev.open_editor(field);
        }
    }

    /// 对当前选中的 Jev 布尔或数值字段执行步进微调、写盘持久化并通知内置内核热重载。
    pub(super) fn step_selected_jev_field(&mut self, delta: i32) {
        let outcome = self.knowledge_manager.as_mut().and_then(|mgr| {
            let field = mgr.selected_jev_field()?;
            let res = mgr.jev.step_field(mgr.models_path.as_ref(), field, delta);
            if res.is_ok() {
                mgr.invalidate_preview();
            }
            Some(res)
        });
        if let Some(res) = outcome {
            match res {
                Ok(msg) => {
                    self.notify_kernel_jev_reloaded();
                    self.toast(msg, false);
                }
                Err(err) => self.toast(err, true),
            }
        }
    }

    /// 将当前选中的 Jev 配置项重置为系统默认值、落盘并通知内核热重载。
    pub(super) fn reset_selected_jev_field(&mut self) {
        let outcome = self.knowledge_manager.as_mut().and_then(|mgr| {
            let field = mgr.selected_jev_field()?;
            let res = mgr.jev.reset_field(mgr.models_path.as_ref(), field);
            if res.is_ok() {
                mgr.invalidate_preview();
            }
            Some(res)
        });
        if let Some(res) = outcome {
            match res {
                Ok(msg) => {
                    self.notify_kernel_jev_reloaded();
                    self.toast(msg, false);
                }
                Err(err) => self.toast(err, true),
            }
        }
    }

    /// 处理 Jev 字段内联编辑框按键（单行 Enter / 多行 Ctrl+S 校验并保存，Esc 取消）。
    pub(super) fn handle_jev_editor_key(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        let is_multiline = self
            .knowledge_manager
            .as_ref()
            .and_then(|m| m.jev.editor.as_ref())
            .is_some_and(|e| e.field.kind() == JevFieldKind::Multiline);

        if (ctrl && matches!(key.code, KeyCode::Char('s' | 'S')))
            || (!is_multiline && key.code == KeyCode::Enter)
        {
            let outcome = self.knowledge_manager.as_mut().map(|mgr| {
                let res = mgr.jev.commit_editor(mgr.models_path.as_ref());
                if res.is_ok() {
                    mgr.invalidate_preview();
                }
                res
            });
            if let Some(res) = outcome {
                match res {
                    Ok(msg) => {
                        self.notify_kernel_jev_reloaded();
                        self.toast(msg, false);
                    }
                    Err(err) => self.toast(err, true),
                }
            }
            return;
        }
        if key.code == KeyCode::Esc {
            if let Some(mgr) = &mut self.knowledge_manager {
                mgr.jev.editor = None;
            }
            return;
        }

        let Some(ed) = self
            .knowledge_manager
            .as_mut()
            .and_then(|m| m.jev.editor.as_mut())
        else {
            return;
        };
        let target = &mut ed.input;
        match key.code {
            KeyCode::Enter if is_multiline => target.insert_char('\n'),
            KeyCode::Backspace => {
                let _ = target.backspace();
            }
            KeyCode::Delete => {
                let _ = target.delete();
            }
            KeyCode::Left => target.move_left(),
            KeyCode::Right => target.move_right(),
            KeyCode::Home => target.move_to_start(),
            KeyCode::End => target.move_to_end(),
            KeyCode::Up if is_multiline => {
                let _ = target.move_up(60);
            }
            KeyCode::Down if is_multiline => {
                let _ = target.move_down(60);
            }
            KeyCode::Char('a') if ctrl => target.move_to_start(),
            KeyCode::Char('e') if ctrl => target.move_to_end(),
            KeyCode::Char('u') if ctrl => target.clear(),
            KeyCode::Char(c) if !ctrl && !alt && (!shift || !c.is_control()) => {
                target.insert_char(c);
            }
            _ => {}
        }
    }
}
