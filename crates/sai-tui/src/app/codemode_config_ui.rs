//! 【知识与能力管理】【Code Mode 交互配置状态机与键盘处理】承载 `[CodeMode]` 标签页的
//! 工具模式切换（`Direct` / `CodeMode` / `CodeModeOnly`）、非核心工具延迟开关、单次 `exec`
//! yield 等待时长编辑、Markdown 预览渲染、`models.json -> tools` 持久化与内核热重载。

use std::path::PathBuf;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use serde_json::json;

use crate::i18n::{UiLang, is_en, t};
use crate::input::InputEditor;
use crate::kernel::config_store::{load_tool_policy, save_tool_policy};
use crate::kernel::tools::exposure::{
    DEFAULT_CODE_MODE_YIELD_MS, MAX_CODE_MODE_YIELD_MS, MIN_CODE_MODE_YIELD_MS, ToolMode,
    ToolPolicyConfig,
};

use crate::ui::overlay_hits::KnowledgeManagerAction;

use super::App;

/// `[CodeMode]` 标签页的单个可配置字段枚举。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CodeModeSettingField {
    /// 顶层工具暴露模式（`direct` / `code_mode` / `code_mode_only`）
    Mode,
    /// 非核心工具延迟暴露开关
    DeferNonCore,
    /// `exec` 默认 yield 等待时长（毫秒）
    ExecYieldMs,
}

impl CodeModeSettingField {
    /// 左侧列表固定展示顺序。
    pub const ALL: [Self; 3] = [Self::Mode, Self::DeferNonCore, Self::ExecYieldMs];

    /// 返回配置项 JSON 路径标识。
    pub const fn json_path(self) -> &'static str {
        match self {
            Self::Mode => "tools.mode",
            Self::DeferNonCore => "tools.deferNonCore",
            Self::ExecYieldMs => "tools.defaultExecYieldTimeMs",
        }
    }

    /// 按当前界面语言返回字段标题。
    pub const fn label_styled(self, lang: UiLang) -> &'static str {
        match self {
            Self::Mode => t(lang, "Code Mode 模式", "Code Mode"),
            Self::DeferNonCore => t(lang, "延迟非核心工具", "Defer Non-Core Tools"),
            Self::ExecYieldMs => t(lang, "默认 Yield 等待 (ms)", "Default Exec Yield (ms)"),
        }
    }

    /// 按当前界面语言返回分组短标。
    pub const fn group_label_styled(self, lang: UiLang) -> &'static str {
        match self {
            Self::Mode => t(lang, "模式", "Mode"),
            Self::DeferNonCore => t(lang, "暴露", "Expose"),
            Self::ExecYieldMs => t(lang, "沙箱", "Sandbox"),
        }
    }

    /// 按当前界面语言返回字段说明文案。
    pub const fn description_styled(self, lang: UiLang) -> &'static str {
        match self {
            Self::Mode => t(
                lang,
                "切换内置内核工具暴露模式：Direct（关闭沙箱）、CodeMode（混合并存：直连业务工具 + exec/wait 持久 JS 沙箱）、CodeModeOnly（纯沙箱：顶层仅保留 exec/wait 与交互工具，其余业务工具在 JS 内编排）。",
                "Switch built-in tool mode: Direct (off), CodeMode (mixed direct tools + exec/wait JS sandbox), or CodeModeOnly (sandbox-only orchestration).",
            ),
            Self::DeferNonCore => t(
                lang,
                "开启后将非核心扩展工具统一置为延迟暴露，减少首轮前缀 Token 占用，按需通过 tool_search 或 Code Mode 调用。",
                "Defer non-core tools from initial top-level schema to save prefix tokens; invoke on demand via tool_search or Code Mode.",
            ),
            Self::ExecYieldMs => t(
                lang,
                "单次 `exec` 调用默认等待持久 JS Cell 产生输出的最大毫秒数（范围 500..=300000，默认 30000）。超时后 Cell 保持后台存活，模型可用 `wait` 续等或终止。",
                "Default milliseconds `exec` waits before yielding a running JS cell (500..=300000, default 30000). Yielded cells stay alive for `wait`.",
            ),
        }
    }

    /// 判断字段是否偏离默认值（用于展示 `*` 定制标记与重置按钮）。
    pub fn is_customized(self, cfg: &ToolPolicyConfig) -> bool {
        match self {
            Self::Mode => cfg.mode != ToolMode::Direct,
            Self::DeferNonCore => cfg.defer_non_core,
            Self::ExecYieldMs => cfg.effective_exec_yield_time_ms() != DEFAULT_CODE_MODE_YIELD_MS,
        }
    }

    /// 返回当前值的紧凑展示文案。
    pub fn short_value_styled(self, cfg: &ToolPolicyConfig, lang: UiLang) -> String {
        match self {
            Self::Mode => format_tool_mode_short(cfg.mode, lang).to_string(),
            Self::DeferNonCore => {
                if cfg.defer_non_core {
                    t(lang, "开启", "On").to_string()
                } else {
                    t(lang, "关闭", "Off").to_string()
                }
            }
            Self::ExecYieldMs => format!("{}ms", cfg.effective_exec_yield_time_ms()),
        }
    }

    /// 供内联编辑框回填的原始字符串。
    pub fn raw_edit_text(self, cfg: &ToolPolicyConfig) -> String {
        match self {
            Self::Mode => cfg.mode.as_str().to_string(),
            Self::DeferNonCore => cfg.defer_non_core.to_string(),
            Self::ExecYieldMs => cfg.effective_exec_yield_time_ms().to_string(),
        }
    }
}

/// 返回指定 `ToolMode` 的双语短标签（供列表、顶栏与侧栏统一复用）。
pub const fn format_tool_mode_short(mode: ToolMode, lang: UiLang) -> &'static str {
    match mode {
        ToolMode::Direct => t(lang, "关闭 (Direct)", "Off (Direct)"),
        ToolMode::CodeMode => t(lang, "混合 (CodeMode)", "Mixed (CodeMode)"),
        ToolMode::CodeModeOnly => t(lang, "纯沙箱 (Only)", "Sandbox Only"),
    }
}

/// 返回侧边栏与状态栏使用的极简 Code Mode 徽标（`Direct` 返回 `None` 保持零噪点）。
pub const fn sidebar_badge_for_mode(mode: ToolMode) -> Option<&'static str> {
    match mode {
        ToolMode::Direct => None,
        ToolMode::CodeMode => Some("CM"),
        ToolMode::CodeModeOnly => Some("CM-Only"),
    }
}

/// `[CodeMode]` 数值字段内联编辑状态。
pub struct CodeModeFieldEditorState {
    pub field: CodeModeSettingField,
    pub input: InputEditor,
}

/// `[CodeMode]` 标签页独立状态机（挂在 `KnowledgeManagerState` 上）。
#[derive(Default)]
pub struct CodeModeConfigPanelState {
    pub config: ToolPolicyConfig,
    pub editor: Option<CodeModeFieldEditorState>,
}

impl CodeModeConfigPanelState {
    /// 从 `models.json` 重新加载 `ToolPolicyConfig`。
    pub fn reload_from(&mut self, models_path: Option<&PathBuf>) {
        self.config = load_tool_policy(models_path.map(PathBuf::as_path));
        self.editor = None;
    }

    /// 按搜索词过滤配置项列表。
    pub fn filtered_fields(&self, query: &str, lang: UiLang) -> Vec<CodeModeSettingField> {
        let needle = query.trim().to_ascii_lowercase();
        if needle.is_empty() {
            return CodeModeSettingField::ALL.to_vec();
        }
        CodeModeSettingField::ALL
            .into_iter()
            .filter(|f| {
                f.label_styled(lang).to_ascii_lowercase().contains(&needle)
                    || f.json_path().to_ascii_lowercase().contains(&needle)
                    || f.description_styled(lang)
                        .to_ascii_lowercase()
                        .contains(&needle)
            })
            .collect()
    }

    /// 打开指定数值字段的内联编辑框。
    pub fn open_editor(&mut self, field: CodeModeSettingField) {
        let mut input = InputEditor::new();
        input.insert_str(&field.raw_edit_text(&self.config));
        self.editor = Some(CodeModeFieldEditorState { field, input });
    }

    /// 循环切换或翻转指定配置项并立即持久化。
    pub fn step_field(
        &mut self,
        models_path: Option<&PathBuf>,
        field: CodeModeSettingField,
        delta: i32,
        lang: UiLang,
    ) -> Result<String, String> {
        let mut next = self.config.clone();
        match field {
            CodeModeSettingField::Mode => {
                next.mode = cycle_tool_mode(next.mode, delta);
            }
            CodeModeSettingField::DeferNonCore => {
                next.defer_non_core = !next.defer_non_core;
            }
            CodeModeSettingField::ExecYieldMs => {
                let cur = next.effective_exec_yield_time_ms() as i64;
                let step = if cur >= 30_000 { 5_000 } else { 1_000 };
                let updated = (cur + i64::from(delta) * step)
                    .clamp(MIN_CODE_MODE_YIELD_MS as i64, MAX_CODE_MODE_YIELD_MS as i64)
                    as u64;
                next.default_exec_yield_time_ms = updated;
            }
        }
        self.persist_config(models_path, next)?;
        Ok(format!(
            "{} `{}` = `{}`",
            t(lang, "已更新", "Updated"),
            field.json_path(),
            field.short_value_styled(&self.config, lang)
        ))
    }

    /// 校验并提交内联编辑框内容到 `models.json`。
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
        match field {
            CodeModeSettingField::Mode => {
                next.mode = if raw.is_empty() {
                    ToolMode::Direct
                } else {
                    ToolMode::parse(&raw).ok_or_else(|| {
                        t(
                            lang,
                            "无效模式，可选 direct / code_mode / code_mode_only",
                            "Invalid mode; expected direct / code_mode / code_mode_only",
                        )
                        .to_string()
                    })?
                };
            }
            CodeModeSettingField::DeferNonCore => {
                next.defer_non_core = matches!(
                    raw.to_ascii_lowercase().as_str(),
                    "true" | "on" | "1" | "yes"
                );
            }
            CodeModeSettingField::ExecYieldMs => {
                if raw.is_empty() {
                    next.default_exec_yield_time_ms = DEFAULT_CODE_MODE_YIELD_MS;
                } else {
                    let parsed = raw.parse::<u64>().map_err(|_| {
                        t(lang, "请输入合法整数毫秒值", "Enter a valid integer in ms").to_string()
                    })?;
                    next.default_exec_yield_time_ms = parsed;
                    next.validate()?;
                }
            }
        }
        self.persist_config(models_path, next)?;
        self.editor = None;
        Ok(format!(
            "{} `{}` = `{}`",
            t(lang, "已保存", "Saved"),
            field.json_path(),
            field.short_value_styled(&self.config, lang)
        ))
    }

    /// 重置单个字段为默认值并落盘。
    pub fn reset_field(
        &mut self,
        models_path: Option<&PathBuf>,
        field: CodeModeSettingField,
        lang: UiLang,
    ) -> Result<String, String> {
        let mut next = self.config.clone();
        match field {
            CodeModeSettingField::Mode => next.mode = ToolMode::Direct,
            CodeModeSettingField::DeferNonCore => next.defer_non_core = false,
            CodeModeSettingField::ExecYieldMs => {
                next.default_exec_yield_time_ms = DEFAULT_CODE_MODE_YIELD_MS;
            }
        }
        self.persist_config(models_path, next)?;
        Ok(format!(
            "{} `{}` = `{}`",
            t(lang, "已重置", "Reset"),
            field.json_path(),
            field.short_value_styled(&self.config, lang)
        ))
    }

    /// 构造右侧详情区双语 Markdown 说明与实时 `models.json -> tools` 预览片段。
    pub fn build_preview_markdown_styled(
        &self,
        selected: Option<CodeModeSettingField>,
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
        let preview_json = json!({
            "mode": self.config.mode.as_str(),
            "deferNonCore": self.config.defer_non_core,
            "defaultExecYieldTimeMs": self.config.effective_exec_yield_time_ms(),
        });
        let pretty = serde_json::to_string_pretty(&preview_json).unwrap_or_default();
        if en {
            md.push_str(&format!(
                "#### Code Mode Runtime\n\n\
                 - `Direct`: Standard tool exposure without JS sandbox.\n\
                 - `CodeMode`: Exposes `exec` / `wait` persistent QuickJS sandbox alongside direct tools.\n\
                 - `CodeModeOnly`: Top-level keeps only `exec` / `wait` & interactive tools; business tools run inside JS cells.\n\
                 - Slash shortcuts: `/codemode off` · `/codemode on` · `/codemode only` · `/codemode status`\n\n\
                 #### Effective `models.json -> tools`\n\n```json\n{pretty}\n```\n"
            ));
        } else {
            md.push_str(&format!(
                "#### Code Mode 运行模式说明\n\n\
                 - `Direct`（关闭）：常规直连工具暴露，不注入 JS 沙箱。\n\
                 - `CodeMode`（混合并存）：同时暴露 `exec` / `wait` 持久 QuickJS 沙箱与直连业务工具。\n\
                 - `CodeModeOnly`（纯沙箱）：顶层仅保留 `exec` / `wait` 与交互发现工具，业务工具统一在 JS Cell 内并发编排。\n\
                 - 快捷指令：`/codemode off` · `/codemode on` · `/codemode only` · `/codemode status`\n\n\
                 #### 当前生效 `models.json -> tools`\n\n```json\n{pretty}\n```\n"
            ));
        }
        md
    }

    fn persist_config(
        &mut self,
        models_path: Option<&PathBuf>,
        next: ToolPolicyConfig,
    ) -> Result<(), String> {
        let path = models_path
            .cloned()
            .or_else(crate::paths::kernel_models_path)
            .ok_or_else(|| "无法定位 models.json 配置路径".to_string())?;
        let saved = save_tool_policy(&path, &next).map_err(|e| e.to_string())?;
        self.config = saved;
        Ok(())
    }
}

fn cycle_tool_mode(mode: ToolMode, delta: i32) -> ToolMode {
    const ORDER: [ToolMode; 3] = [ToolMode::Direct, ToolMode::CodeMode, ToolMode::CodeModeOnly];
    let idx = ORDER.iter().position(|&m| m == mode).unwrap_or(0) as i32;
    let next = (idx + delta).rem_euclid(ORDER.len() as i32) as usize;
    ORDER[next]
}

impl App {
    /// 激活当前选中的 `[CodeMode]` 配置项（模式/布尔直接切换，毫秒数值打开编辑框）。
    pub(super) fn activate_selected_codemode_field(&mut self) {
        let lang = self.tool_labels;
        let Some(field) = self
            .knowledge_manager
            .as_ref()
            .and_then(|m| m.selected_codemode_field(lang))
        else {
            return;
        };
        if field == CodeModeSettingField::ExecYieldMs {
            if let Some(mgr) = &mut self.knowledge_manager {
                mgr.codemode.open_editor(field);
            }
        } else {
            self.step_selected_codemode_field(1);
        }
    }

    /// 步进切换或微调当前选中的 `[CodeMode]` 配置项并热重载内核。
    pub(super) fn step_selected_codemode_field(&mut self, delta: i32) {
        let lang = self.tool_labels;
        let res = self.knowledge_manager.as_mut().and_then(|mgr| {
            let field = mgr.selected_codemode_field(lang)?;
            let r = mgr
                .codemode
                .step_field(mgr.models_path.as_ref(), field, delta, lang);
            if r.is_ok() {
                mgr.invalidate_preview();
            }
            Some(r)
        });
        if let Some(res) = res {
            match res {
                Ok(msg) => {
                    self.notify_kernel_tools_reloaded();
                    self.toast(msg, false);
                }
                Err(err) => self.toast(err, true),
            }
        }
    }

    /// 重置当前选中的 `[CodeMode]` 配置项为默认值并热重载内核。
    pub(super) fn reset_selected_codemode_field(&mut self) {
        let lang = self.tool_labels;
        let res = self.knowledge_manager.as_mut().and_then(|mgr| {
            let field = mgr.selected_codemode_field(lang)?;
            let r = mgr
                .codemode
                .reset_field(mgr.models_path.as_ref(), field, lang);
            if r.is_ok() {
                mgr.invalidate_preview();
            }
            Some(r)
        });
        if let Some(res) = res {
            match res {
                Ok(msg) => {
                    self.notify_kernel_tools_reloaded();
                    self.toast(msg, false);
                }
                Err(err) => self.toast(err, true),
            }
        }
    }

    /// 处理 `[CodeMode]` 标签页的常规快捷键（Space/Enter/Left/Right/e/0）。
    pub(super) fn handle_codemode_tab_key(&mut self, code: KeyCode) -> bool {
        let lang = self.tool_labels;
        match code {
            KeyCode::Enter | KeyCode::Char(' ') => self.activate_selected_codemode_field(),
            KeyCode::Char('e' | 'E') => {
                if let Some(mgr) = &mut self.knowledge_manager
                    && let Some(field) = mgr.selected_codemode_field(lang)
                {
                    mgr.codemode.open_editor(field);
                }
            }
            KeyCode::Left => self.step_selected_codemode_field(-1),
            KeyCode::Right => self.step_selected_codemode_field(1),
            KeyCode::Char('0') => self.reset_selected_codemode_field(),
            _ => return false,
        }
        true
    }

    /// 处理 `[CodeMode]` 标签页的鼠标按钮动作（返回 `true` 表示已消费）。
    pub(super) fn handle_codemode_mouse_action(&mut self, action: KnowledgeManagerAction) -> bool {
        let lang = self.tool_labels;
        match action {
            KnowledgeManagerAction::CodeModeToggleOrEdit => self.activate_selected_codemode_field(),
            KnowledgeManagerAction::CodeModeStep { delta } => {
                self.step_selected_codemode_field(delta);
            }
            KnowledgeManagerAction::CodeModeResetField => self.reset_selected_codemode_field(),
            KnowledgeManagerAction::CodeModeSaveEdit => {
                let res = self.knowledge_manager.as_mut().map(|mgr| {
                    let r = mgr.codemode.commit_editor(mgr.models_path.as_ref(), lang);
                    if r.is_ok() {
                        mgr.invalidate_preview();
                    }
                    r
                });
                if let Some(res) = res {
                    match res {
                        Ok(msg) => {
                            self.notify_kernel_tools_reloaded();
                            self.toast(msg, false);
                        }
                        Err(err) => self.toast(err, true),
                    }
                }
            }
            KnowledgeManagerAction::CodeModeCancelEdit => {
                if let Some(mgr) = &mut self.knowledge_manager {
                    mgr.codemode.editor = None;
                }
            }
            _ => return false,
        }
        true
    }

    /// 处理 `[CodeMode]` 字段内联编辑器的键盘输入。
    pub(super) fn handle_codemode_editor_key(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        let lang = self.tool_labels;

        if key.code == KeyCode::Esc {
            if let Some(mgr) = &mut self.knowledge_manager {
                mgr.codemode.editor = None;
            }
            return;
        }
        if key.code == KeyCode::Enter || (ctrl && matches!(key.code, KeyCode::Char('s' | 'S'))) {
            let res = self.knowledge_manager.as_mut().map(|mgr| {
                let r = mgr.codemode.commit_editor(mgr.models_path.as_ref(), lang);
                if r.is_ok() {
                    mgr.invalidate_preview();
                }
                r
            });
            if let Some(res) = res {
                match res {
                    Ok(msg) => {
                        self.notify_kernel_tools_reloaded();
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
        let Some(ed) = &mut mgr.codemode.editor else {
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
