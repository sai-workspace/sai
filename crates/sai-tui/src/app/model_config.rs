//! 【上下文配置与切模型联动】参考 `jswysnemc/sai` 实现 `/context` 上下文窗口甜点上限配置
//! （200k / 300k / 400k / 500k / 自定义输入 / 最大容量），以及切换模型后的自动联动配置：
//! 外部 ACP 后端自动附带一次思考等级配置，内置内核弹出「思考等级 + 上下文窗口」双栏配置。

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

use crate::acp::ConfigChoice;
use crate::kernel::context_budget::{
    CONTEXT_PRESETS, effective_context_tokens, format_context_tokens,
    parse_capacity_from_max_label, parse_context_tokens,
};
use crate::ui::overlay::{PickerItem, PickerKind, PickerState};
use crate::ui::{HoverTarget, OverlayFooterAction};

use super::App;
use super::commands::match_nearest_thought_choice;
use super::mouse::rect_contains;

/// 自定义输入行在上下文选项列表中的下标。
pub const CONTEXT_CUSTOM_INDEX: usize = CONTEXT_PRESETS.len();
/// 最大容量行在上下文选项列表中的下标。
pub const CONTEXT_MAXIMUM_INDEX: usize = CONTEXT_CUSTOM_INDEX + 1;
/// 上下文选项总行数（4 档预设 + 自定义输入 + 最大容量）。
pub const CONTEXT_OPTION_COUNT: usize = CONTEXT_MAXIMUM_INDEX + 1;

/// 切换模型后等待后端 `ConfigUpdated` 触发的后续配置上下文。
#[derive(Debug, Clone)]
pub struct PendingModelFollowup {
    pub target_model: String,
    pub model_label: String,
}

/// 模型配置弹窗当前聚焦列。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelConfigColumn {
    Thinking,
    Context,
}

/// 上下文窗口甜点上限编辑草稿（对齐 `jswysnemc/sai` 的 `ContextSelection` 交互语义）。
#[derive(Debug, Clone)]
pub struct ContextDraft {
    pub index: usize,
    pub input: String,
    pub capacity: u64,
    pub error: Option<String>,
}

impl ContextDraft {
    /// 根据模型当前已保存的上下文上限与原始容量初始化选择状态。
    pub fn new(current_limit: Option<u64>, capacity: u64) -> Self {
        let normalized = current_limit.filter(|&v| v > 0);
        let index = normalized
            .map(|limit| {
                CONTEXT_PRESETS
                    .iter()
                    .position(|&p| p == limit)
                    .unwrap_or(CONTEXT_CUSTOM_INDEX)
            })
            .unwrap_or(CONTEXT_MAXIMUM_INDEX);
        Self {
            index,
            input: normalized.map(format_context_tokens).unwrap_or_default(),
            capacity,
            error: None,
        }
    }

    pub fn select(&mut self, idx: usize) {
        if idx < CONTEXT_OPTION_COUNT {
            self.index = idx;
            self.error = None;
        }
    }

    pub fn move_up(&mut self) {
        self.index = self.index.saturating_sub(1);
        self.error = None;
    }

    pub fn move_down(&mut self) {
        self.index = (self.index + 1).min(CONTEXT_OPTION_COUNT - 1);
        self.error = None;
    }

    pub fn is_custom_selected(&self) -> bool {
        self.index == CONTEXT_CUSTOM_INDEX
    }

    /// 处理自定义 Token 数值输入、退格、Delete 与 Ctrl+U 清空。
    pub fn handle_key(&mut self, key: KeyEvent) -> bool {
        match key.code {
            KeyCode::Char('u' | 'U') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.input.clear();
            }
            KeyCode::Backspace => {
                self.input.pop();
            }
            KeyCode::Delete => {
                self.input.clear();
            }
            KeyCode::Char(ch)
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                if !ch.is_ascii_digit() && !matches!(ch, '.' | 'k' | 'K' | 'm' | 'M' | '_') {
                    return false;
                }
                if self.index != CONTEXT_CUSTOM_INDEX {
                    self.input.clear();
                }
                if self.input.len() < 32 {
                    self.input.push(ch);
                }
            }
            _ => return false,
        }
        self.index = CONTEXT_CUSTOM_INDEX;
        self.error = None;
        true
    }

    /// 净化粘贴内容并填入自定义上下文输入栏。
    pub fn paste_input(&mut self, text: &str) {
        let cleaned: String = text
            .chars()
            .filter(|ch| ch.is_ascii_digit() || matches!(ch, '.' | 'k' | 'K' | 'm' | 'M' | '_'))
            .collect();
        if cleaned.is_empty() {
            return;
        }
        if self.index != CONTEXT_CUSTOM_INDEX {
            self.input.clear();
        }
        for ch in cleaned.chars() {
            if self.input.len() >= 32 {
                break;
            }
            self.input.push(ch);
        }
        self.index = CONTEXT_CUSTOM_INDEX;
        self.error = None;
    }

    /// 解析当前选中的上限值：`Ok(None)` 表示使用模型最大容量，`Ok(Some(n))` 表示正数上限。
    pub fn selected_limit(&self) -> Result<Option<u64>, String> {
        match self.index {
            CONTEXT_MAXIMUM_INDEX => Ok(None),
            CONTEXT_CUSTOM_INDEX => {
                if self.input.trim().is_empty() {
                    return Err("请输入正数 token 数量，例如 300k、400k 或 350000".into());
                }
                match parse_context_tokens(&self.input) {
                    Ok(Some(v)) => Ok(Some(v)),
                    _ => Err("请输入正数 token 数量，例如 300k、400k 或 350000".into()),
                }
            }
            idx => Ok(CONTEXT_PRESETS.get(idx).copied()),
        }
    }

    /// 校验当前输入并在失败时记录错误提示供弹窗底栏展示。
    pub fn validate(&mut self) -> bool {
        self.error = self.selected_limit().err();
        self.error.is_none()
    }

    /// 按当前界面语言返回指定行号的展示文本。
    pub fn option_label_styled(&self, idx: usize, lang: crate::i18n::UiLang) -> String {
        use crate::i18n::{is_en, t};
        match idx {
            CONTEXT_CUSTOM_INDEX => format!(
                "{}{}",
                t(lang, "输入: ", "Input: "),
                if self.input.is_empty() {
                    "_"
                } else {
                    self.input.as_str()
                }
            ),
            CONTEXT_MAXIMUM_INDEX => {
                if self.capacity > 0 {
                    format!(
                        "{} ({})",
                        t(lang, "最大", "Max"),
                        format_context_tokens(self.capacity)
                    )
                } else {
                    t(lang, "最大 (模型默认)", "Max (model default)").into()
                }
            }
            i => match CONTEXT_PRESETS.get(i).copied() {
                Some(preset) => {
                    let base = format_context_tokens(preset);
                    if matches!(preset, 300_000 | 400_000) && self.capacity > preset {
                        if is_en(lang) {
                            format!("{base} · recommended")
                        } else {
                            format!("{base} · 甜点")
                        }
                    } else {
                        base
                    }
                }
                None => String::new(),
            },
        }
    }

    /// 返回指定行号的展示文本。
    #[allow(dead_code)]
    pub fn option_label(&self, idx: usize) -> String {
        self.option_label_styled(idx, crate::i18n::UiLang::Zh)
    }

    /// 按当前界面语言生成实时预览状态行与错误标记。
    pub fn status_line_styled(&self, lang: crate::i18n::UiLang) -> (String, bool) {
        use crate::i18n::{is_en, t};
        if let Some(err) = &self.error {
            return (err.clone(), true);
        }
        let Ok(limit) = self.selected_limit() else {
            return (
                t(
                    lang,
                    "请输入 token 数量，例如 300k、400k 或 350000",
                    "Enter a token count, e.g. 300k, 400k, or 350000",
                )
                .into(),
                false,
            );
        };
        let eff = effective_context_tokens(limit, self.capacity);
        let eff_text = if eff > 0 {
            format_context_tokens(eff)
        } else {
            t(lang, "默认", "Default").into()
        };
        let cap_text = if self.capacity > 0 {
            format_context_tokens(self.capacity)
        } else {
            t(lang, "未知", "Unknown").into()
        };
        let msg = if is_en(lang) {
            format!("Effective: {eff_text} · Model max: {cap_text}")
        } else {
            format!("生效上下文: {eff_text} · 模型容量: {cap_text}")
        };
        (msg, false)
    }

    /// 生成实时预览状态行与错误标记。
    #[allow(dead_code)]
    pub fn status_line(&self) -> (String, bool) {
        self.status_line_styled(crate::i18n::UiLang::Zh)
    }
}

/// 模态配置弹窗状态（支持 `/context` 单栏配置与内置内核切模型后的「思考等级 + 上下文窗口」双栏配置）。
#[derive(Debug, Clone)]
pub struct ModelConfigModalState {
    pub model_label: String,
    pub thinking_config_id: Option<String>,
    pub thinking_choices: Vec<ConfigChoice>,
    pub thinking_index: usize,
    pub context_config_id: String,
    pub context: ContextDraft,
    pub focused: ModelConfigColumn,
}

impl ModelConfigModalState {
    /// 判断是否处于「思考等级 + 上下文窗口」双栏模式。
    pub fn has_thinking(&self) -> bool {
        self.thinking_config_id.is_some() && !self.thinking_choices.is_empty()
    }

    /// 按当前界面语言返回弹窗标题。
    pub fn title_styled(&self, lang: crate::i18n::UiLang) -> String {
        if self.has_thinking() {
            format!(
                "{} · {}",
                crate::i18n::t(lang, "模型配置", "Model Config"),
                self.model_label
            )
        } else {
            format!(
                "{} · {}",
                crate::i18n::t(lang, "上下文窗口 (/context)", "Context Window (/context)"),
                self.model_label
            )
        }
    }

    /// 返回弹窗标题。
    #[allow(dead_code)]
    pub fn title(&self) -> String {
        self.title_styled(crate::i18n::UiLang::Zh)
    }

    /// 返回当前选中的思考等级条目。
    pub fn selected_thinking(&self) -> Option<&ConfigChoice> {
        self.thinking_choices.get(self.thinking_index)
    }

    /// 按当前界面语言返回底部实时摘要行与错误状态。
    pub fn status_line_styled(&self, lang: crate::i18n::UiLang) -> (String, bool) {
        let (ctx_status, is_err) = self.context.status_line_styled(lang);
        if is_err {
            return (ctx_status, true);
        }
        if let Some(th) = self.selected_thinking() {
            (
                format!(
                    "{}{} · {ctx_status}",
                    crate::i18n::t(lang, "思考: ", "Effort: "),
                    th.name
                ),
                false,
            )
        } else {
            (ctx_status, false)
        }
    }

    /// 返回底部实时摘要行与错误状态。
    #[allow(dead_code)]
    pub fn status_line(&self) -> (String, bool) {
        self.status_line_styled(crate::i18n::UiLang::Zh)
    }
}

impl App {
    /// 从当前后端 `config_options` 中提取 `context_limit` 的当前覆盖值与模型原始容量。
    pub(super) fn current_context_option_info(&self) -> Option<(String, Option<u64>, u64)> {
        let opt = self
            .config_options
            .iter()
            .find(|c| c.id == "context_limit" || c.category == "context_limit")?;
        let current_limit = parse_context_tokens(&opt.current_value).ok().flatten();
        let capacity = opt
            .options
            .iter()
            .find(|o| o.value.eq_ignore_ascii_case("max"))
            .and_then(|o| parse_capacity_from_max_label(&o.name))
            .unwrap_or(self.transcript.context_window);
        Some((opt.id.clone(), current_limit, capacity))
    }

    /// 处理 `/context [200k|300k|400k|500k|350000|max]` 命令。
    pub(super) fn handle_context_command(&mut self, arg: &str) {
        let lang = self.tool_labels;
        let Some((config_id, _, capacity)) = self.current_context_option_info() else {
            self.toast(
                crate::i18n::t(
                    lang,
                    "当前后端不支持上下文窗口配置（仅内置内核 builtin 支持）",
                    "Context window configuration is only supported by the builtin kernel",
                ),
                true,
            );
            return;
        };
        let trimmed = arg.trim();
        if trimmed.is_empty() {
            self.open_context_modal();
            return;
        }
        match parse_context_tokens(trimmed) {
            Ok(limit) => {
                let wire = limit.map(|v| v.to_string()).unwrap_or_else(|| "max".into());
                self.set_config_option(&config_id, &wire);
                let eff = effective_context_tokens(limit, capacity);
                let msg = match limit {
                    Some(_) if crate::i18n::is_en(lang) => format!(
                        "Context window set to {} (model capacity {})",
                        format_context_tokens(eff),
                        format_context_tokens(capacity)
                    ),
                    Some(_) => format!(
                        "已设置上下文窗口：{}（模型容量 {}）",
                        format_context_tokens(eff),
                        format_context_tokens(capacity)
                    ),
                    None if crate::i18n::is_en(lang) => format!(
                        "Context window restored to model max ({})",
                        format_context_tokens(capacity)
                    ),
                    None => format!(
                        "已恢复上下文窗口为模型最大容量（{}）",
                        format_context_tokens(capacity)
                    ),
                };
                self.toast(msg, false);
            }
            Err(err) => self.toast(err, true),
        }
    }

    /// 打开 `/context` 单栏上下文窗口配置弹窗。
    pub(super) fn open_context_modal(&mut self) {
        let Some((config_id, current_limit, capacity)) = self.current_context_option_info() else {
            self.toast(
                crate::i18n::t(
                    self.tool_labels,
                    "当前后端不支持上下文窗口配置（仅内置内核 builtin 支持）",
                    "Context window configuration is only supported by the builtin kernel",
                ),
                true,
            );
            return;
        };
        self.picker = None;
        self.goal_modal = None;
        self.model_config_modal = Some(ModelConfigModalState {
            model_label: self.model_label(),
            thinking_config_id: None,
            thinking_choices: Vec::new(),
            thinking_index: 0,
            context_config_id: config_id,
            context: ContextDraft::new(current_limit, capacity),
            focused: ModelConfigColumn::Context,
        });
    }

    /// 在模型切换完成并拿到目标模型最新配置选项后，自动触发后续配置：
    /// - 内置内核（存在 `context_limit`）：弹出「思考等级 + 上下文窗口」双栏配置；
    /// - 外部 ACP 后端：若存在多档思考等级，弹出思考等级选择器。
    pub(super) fn open_post_model_config(&mut self, model_label: &str) {
        let thought_opt = self
            .config_options
            .iter()
            .find(|c| {
                c.id == "thought_level"
                    || c.category == "thought_level"
                    || c.id == "reasoning_effort"
            })
            .cloned();

        // 1. 内置内核：同时配置思考等级与上下文窗口甜点上限
        if let Some((ctx_id, current_limit, capacity)) = self.current_context_option_info() {
            let (thinking_config_id, thinking_choices, thinking_index) = match thought_opt {
                Some(opt) if !opt.options.is_empty() => {
                    let default_idx = self.resolve_initial_thought_index(&opt);
                    (Some(opt.id), opt.options, default_idx)
                }
                _ => (None, Vec::new(), 0),
            };
            let focused = if thinking_choices.len() > 1 {
                ModelConfigColumn::Thinking
            } else {
                ModelConfigColumn::Context
            };
            self.picker = None;
            self.goal_modal = None;
            self.model_config_modal = Some(ModelConfigModalState {
                model_label: model_label.to_string(),
                thinking_config_id,
                thinking_choices,
                thinking_index,
                context_config_id: ctx_id,
                context: ContextDraft::new(current_limit, capacity),
                focused,
            });
            return;
        }

        // 2. 外部 ACP 后端：自动附带一次思考等级配置
        if let Some(opt) = thought_opt
            && opt.options.len() > 1
        {
            let selected = self.resolve_initial_thought_index(&opt);
            let lang = self.tool_labels;
            let items: Vec<PickerItem> = opt
                .options
                .iter()
                .map(|o| {
                    let detail = if o.description.is_empty() {
                        o.value.clone()
                    } else {
                        crate::i18n::localize_builtin_choice_desc(&o.description, lang)
                    };
                    PickerItem::simple(
                        o.value.clone(),
                        o.name.clone(),
                        detail,
                        o.value == opt.current_value,
                    )
                })
                .collect();
            self.picker = Some(PickerState::new(
                PickerKind::Effort,
                format!(
                    "{} · {model_label}",
                    crate::i18n::t(lang, "配置思考等级", "Configure Reasoning Effort")
                ),
                items,
                selected,
            ));
        }
    }

    /// 按「持久化思考偏好（精确或就近收敛） > 后端当前值 > 0」计算默认高亮的思考等级下标。
    fn resolve_initial_thought_index(&self, opt: &crate::acp::ConfigOption) -> usize {
        if let Some(pref) = self
            .preferred_thought_level
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if let Some(idx) = opt.options.iter().position(|o| {
                o.value == pref
                    || o.value.eq_ignore_ascii_case(pref)
                    || o.name.eq_ignore_ascii_case(pref)
            }) {
                return idx;
            }
            if let Some(nearest) = match_nearest_thought_choice(pref, &opt.options)
                && let Some(idx) = opt.options.iter().position(|o| o.value == nearest.value)
            {
                return idx;
            }
        }
        opt.options
            .iter()
            .position(|o| o.value == opt.current_value)
            .unwrap_or(0)
    }

    /// 处理模型/上下文配置弹窗的键盘输入。
    pub(super) fn handle_model_config_key(&mut self, key: KeyEvent) {
        let Some(modal) = &mut self.model_config_modal else {
            return;
        };

        // 聚焦在上下文列时优先将数字/单位/退格交由自定义输入处理
        if modal.focused == ModelConfigColumn::Context && modal.context.handle_key(key) {
            return;
        }

        match key.code {
            KeyCode::Esc => {
                self.model_config_modal = None;
            }
            KeyCode::Char('c' | 'C') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.model_config_modal = None;
            }
            KeyCode::Left if modal.has_thinking() => {
                modal.focused = ModelConfigColumn::Thinking;
            }
            KeyCode::Right if modal.has_thinking() => {
                modal.focused = ModelConfigColumn::Context;
            }
            KeyCode::Tab | KeyCode::BackTab if modal.has_thinking() => {
                modal.focused = match modal.focused {
                    ModelConfigColumn::Thinking => ModelConfigColumn::Context,
                    ModelConfigColumn::Context => ModelConfigColumn::Thinking,
                };
            }
            KeyCode::Up => match modal.focused {
                ModelConfigColumn::Thinking => {
                    modal.thinking_index = modal.thinking_index.saturating_sub(1);
                }
                ModelConfigColumn::Context => modal.context.move_up(),
            },
            KeyCode::Down => match modal.focused {
                ModelConfigColumn::Thinking => {
                    if !modal.thinking_choices.is_empty() {
                        modal.thinking_index =
                            (modal.thinking_index + 1).min(modal.thinking_choices.len() - 1);
                    }
                }
                ModelConfigColumn::Context => modal.context.move_down(),
            },
            KeyCode::Enter => {
                self.confirm_model_config_modal();
            }
            _ => {}
        }
    }

    /// 在弹窗打开且聚焦上下文列时接管终端粘贴事件。
    pub(super) fn handle_model_config_paste(&mut self, text: &str) -> bool {
        let Some(modal) = &mut self.model_config_modal else {
            return false;
        };
        if modal.focused == ModelConfigColumn::Context || !modal.has_thinking() {
            modal.focused = ModelConfigColumn::Context;
            modal.context.paste_input(text);
        }
        true
    }

    /// 校验并提交弹窗中的思考等级与上下文窗口配置。
    pub(super) fn confirm_model_config_modal(&mut self) {
        let Some(modal) = &mut self.model_config_modal else {
            return;
        };
        if !modal.context.validate() {
            modal.focused = ModelConfigColumn::Context;
            return;
        }
        let modal = self.model_config_modal.take().unwrap();
        let limit = modal.context.selected_limit().ok().flatten();
        let ctx_wire = limit.map(|v| v.to_string()).unwrap_or_else(|| "max".into());
        let eff_ctx = effective_context_tokens(limit, modal.context.capacity);
        let ctx_label = if eff_ctx > 0 {
            format_context_tokens(eff_ctx)
        } else {
            ctx_wire.clone()
        };

        let lang = self.tool_labels;
        let mut summary_parts = Vec::new();
        if let (Some(th_id), Some(th_choice)) = (
            modal.thinking_config_id.as_deref(),
            modal.selected_thinking(),
        ) {
            self.set_config_option(th_id, &th_choice.value);
            summary_parts.push(format!(
                "{}{}",
                crate::i18n::t(lang, "思考: ", "Effort: "),
                th_choice.name
            ));
        }
        self.set_config_option(&modal.context_config_id, &ctx_wire);
        summary_parts.push(format!(
            "{}{ctx_label}",
            crate::i18n::t(lang, "上下文: ", "Context: ")
        ));

        self.toast(
            format!(
                "{}{} · {}",
                crate::i18n::t(lang, "已配置 ", "Configured "),
                modal.model_label,
                summary_parts.join(" · ")
            ),
            false,
        );
    }

    /// 处理模型/上下文配置弹窗的鼠标悬停、滚动与点击事件。
    pub(super) fn handle_model_config_mouse(&mut self, mouse: MouseEvent) -> bool {
        let had_selection = self.selection.is_some();
        self.selection = None;
        self.dragging = false;
        self.dragging_scrollbar = false;

        let col = mouse.column;
        let row = mouse.row;
        let hits = self.last_hits.overlay.model_config.clone();
        let footer_hit = hits
            .footer_actions
            .iter()
            .find(|(rect, _)| rect_contains(*rect, col, row))
            .map(|(_, a)| *a);

        match mouse.kind {
            MouseEventKind::Moved => {
                let next_hover = footer_hit.map_or(HoverTarget::None, HoverTarget::OverlayAction);
                let changed = next_hover != self.hover;
                self.hover = next_hover;
                had_selection || changed
            }
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                self.hover = HoverTarget::None;
                let up = matches!(mouse.kind, MouseEventKind::ScrollUp);
                if let Some(modal) = &mut self.model_config_modal {
                    let target_col =
                        if modal.has_thinking() && rect_contains(hits.thinking_col, col, row) {
                            ModelConfigColumn::Thinking
                        } else if rect_contains(hits.context_col, col, row) {
                            ModelConfigColumn::Context
                        } else {
                            modal.focused
                        };
                    modal.focused = target_col;
                    match target_col {
                        ModelConfigColumn::Thinking => {
                            if up {
                                modal.thinking_index = modal.thinking_index.saturating_sub(1);
                            } else if !modal.thinking_choices.is_empty() {
                                modal.thinking_index = (modal.thinking_index + 1)
                                    .min(modal.thinking_choices.len() - 1);
                            }
                        }
                        ModelConfigColumn::Context => {
                            if up {
                                modal.context.move_up();
                            } else {
                                modal.context.move_down();
                            }
                        }
                    }
                }
                true
            }
            MouseEventKind::Down(MouseButton::Left) => {
                let next_hover = footer_hit.map_or(HoverTarget::None, HoverTarget::OverlayAction);
                let changed = next_hover != self.hover;
                self.hover = next_hover;
                had_selection || changed
            }
            MouseEventKind::Up(MouseButton::Left) => {
                self.hover = HoverTarget::None;
                if let Some(action) = footer_hit {
                    match action {
                        OverlayFooterAction::Confirm => self.confirm_model_config_modal(),
                        OverlayFooterAction::Close => self.model_config_modal = None,
                        _ => {}
                    }
                    return true;
                }
                if let Some((_, idx)) = hits
                    .thinking_items
                    .iter()
                    .find(|(rect, _)| rect_contains(*rect, col, row))
                {
                    if let Some(modal) = &mut self.model_config_modal {
                        modal.focused = ModelConfigColumn::Thinking;
                        if *idx < modal.thinking_choices.len() {
                            modal.thinking_index = *idx;
                        }
                    }
                    return true;
                }
                if let Some((_, idx)) = hits
                    .context_items
                    .iter()
                    .find(|(rect, _)| rect_contains(*rect, col, row))
                {
                    let should_confirm = if let Some(modal) = &mut self.model_config_modal {
                        modal.focused = ModelConfigColumn::Context;
                        modal.context.select(*idx);
                        // 单栏 /context 模式下点击预设或「最大」直接生效，点击「输入:」聚焦编辑
                        !modal.has_thinking() && *idx != CONTEXT_CUSTOM_INDEX
                    } else {
                        false
                    };
                    if should_confirm {
                        self.confirm_model_config_modal();
                    }
                    return true;
                }
                if hits.popup.width > 0 && !rect_contains(hits.popup, col, row) {
                    self.model_config_modal = None;
                    return true;
                }
                had_selection
            }
            _ => had_selection,
        }
    }
}
