//! 【知识与能力管理】【Web 网络搜索交互配置状态机与键盘处理】承载 `[Web]` 标签页的
//! 配置加载、脱敏预览、内联字段编辑、`agent.json -> web` 持久化与内置内核 `__reload_web__` 热同步。

use std::path::PathBuf;

use super::config_draft::Draft;
use serde_json::json;

use super::App;
pub use super::web_config_fields::WebSettingField;
use crate::acp::AcpCommand;
use crate::i18n::{UiLang, is_en, t};
use crate::kernel::config_store::{load_web_config, save_web_config};
use crate::kernel::tools::web::WebConfig;

/// 单个 Web 字段的内联编辑表单状态。
pub struct WebFieldEditorState {
    pub field: WebSettingField,
    pub draft: Draft,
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

    /// 【配置面板】【打开 Web 字段】用 field 的原值初始化草稿，choose 为真时显示枚举候选，无返回值。
    pub fn open_editor(&mut self, field: WebSettingField, choose: bool) {
        let options = if choose {
            field.options(&self.config)
        } else {
            Vec::new()
        };
        let draft = Draft::new(field.kind(), field.raw_edit_text(&self.config), options);
        self.editor = Some(WebFieldEditorState { field, draft });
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
        let mut next = self.config.clone();
        field.apply_text(&mut next, ed.draft.input.text())?;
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
}
