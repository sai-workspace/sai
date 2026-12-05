//! 【TUI】【`/goal` 交互状态机与状态条格式化】像素级复刻 `openai/codex` `tui/src/chatwidget/goal_menu.rs`
//! 与 `goal_status.rs`：
//! 1. 支持 `/goal`、`/goal <目标> [--budget 500k]`、`/goal edit`、`/goal pause`、`/goal resume`、`/goal clear`；
//! 2. 活跃目标实时推进墙钟秒数并按预算/耗时格式化紧凑指示徽标；
//! 3. 提供管理面板（状态/耗时/预算/一键暂停恢复编辑清空）、双字段编辑表单（目标 + 可选预算）与暂停恢复确认弹窗。

use std::path::PathBuf;
use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

use crate::acp::{AcpCommand, GoalCommandOp, ThreadGoal, ThreadGoalStatus};
use crate::kernel::context_budget::format_context_tokens;
use crate::kernel::goal::{parse_positive_goal_budget, split_goal_objective_and_budget};
use crate::ui::format::format_compact_tokens;
use crate::ui::{HoverTarget, OverlayFooterAction};

use super::goal_files::{load_objective_for_edit, materialize_goal_draft};
use super::mouse::rect_contains;
use super::{App, PendingImage};

/// 底栏/侧栏 Goal 指示徽标的语义配色档位。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GoalBadgeTone {
    Active,
    Paused,
    Warning,
    Complete,
}

/// 挂在当前会话或并行槽位上的 Goal 视图状态（携带观测时间戳以支持实时跳秒）。
#[derive(Debug, Clone)]
pub struct GoalViewState {
    pub goal: ThreadGoal,
    pub observed_at: Instant,
}

impl GoalViewState {
    pub fn new(goal: ThreadGoal) -> Self {
        Self {
            goal,
            observed_at: Instant::now(),
        }
    }

    /// 计算包含当前在途回合流逝在内的实时累计秒数（对齐 Codex `GoalStatusState::indicator`）。
    pub fn live_time_used_seconds(&self, now: Instant, busy: bool) -> u64 {
        if self.goal.status == ThreadGoalStatus::Active && busy {
            let delta = now.saturating_duration_since(self.observed_at).as_secs();
            self.goal.time_used_seconds.saturating_add(delta)
        } else {
            self.goal.time_used_seconds
        }
    }

    /// 构造底栏紧凑 Goal 徽标文案与语义色调（对齐 Codex `goal_status_indicator_from_app_goal`）。
    pub fn footer_badge(&self, now: Instant, busy: bool) -> (String, GoalBadgeTone) {
        let elapsed = self.live_time_used_seconds(now, busy);
        match self.goal.status {
            ThreadGoalStatus::Active => {
                let usage = if let Some(budget) = self.goal.token_budget {
                    format!(
                        "{}/{}",
                        format_compact_tokens(self.goal.tokens_used),
                        format_compact_tokens(budget)
                    )
                } else {
                    format_goal_elapsed_seconds(elapsed)
                };
                (format!("◎ Goal {usage}"), GoalBadgeTone::Active)
            }
            ThreadGoalStatus::Paused => ("⏸ Goal paused".into(), GoalBadgeTone::Paused),
            ThreadGoalStatus::Blocked => ("⚠ Goal stalled".into(), GoalBadgeTone::Warning),
            ThreadGoalStatus::UsageLimited => {
                ("⚠ Goal usage limited".into(), GoalBadgeTone::Warning)
            }
            ThreadGoalStatus::BudgetLimited => {
                let text = match self.goal.token_budget {
                    Some(budget) => format!(
                        "■ Goal {}/{}",
                        format_compact_tokens(self.goal.tokens_used),
                        format_compact_tokens(budget)
                    ),
                    None => "■ Goal budget".into(),
                };
                (text, GoalBadgeTone::Warning)
            }
            ThreadGoalStatus::Complete => {
                let usage = if self.goal.token_budget.is_some() {
                    format!("{} tok", format_compact_tokens(self.goal.tokens_used))
                } else {
                    format_goal_elapsed_seconds(elapsed)
                };
                (format!("✓ Goal {usage}"), GoalBadgeTone::Complete)
            }
        }
    }
}

/// 将秒数格式化为简洁可读时长（与 Codex `format_goal_elapsed_seconds` 一致：`45s` / `2m` / `2m 15s` / `1h 05m`）。
pub fn format_goal_elapsed_seconds(seconds: u64) -> String {
    if seconds < 60 {
        return format!("{seconds}s");
    }
    let mins = seconds / 60;
    let rem_secs = seconds % 60;
    if mins < 60 {
        if rem_secs == 0 {
            format!("{mins}m")
        } else {
            format!("{mins}m {rem_secs}s")
        }
    } else {
        let hours = mins / 60;
        let rem_mins = mins % 60;
        if rem_mins == 0 {
            format!("{hours}h")
        } else {
            format!("{hours}h {rem_mins}m")
        }
    }
}

/// `/goal` 管理弹窗中的动作条目。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GoalManageAction {
    Resume,
    Pause,
    Edit,
    Clear,
}

impl GoalManageAction {
    pub fn label(self) -> &'static str {
        match self {
            Self::Resume => "恢复目标并继续推进 (/goal resume)",
            Self::Pause => "暂停目标 (/goal pause)",
            Self::Edit => "编辑目标与预算 (/goal edit)",
            Self::Clear => "清空当前目标 (/goal clear)",
        }
    }
}

/// `/goal` 模态弹窗的三种视图模式。
#[derive(Debug, Clone)]
pub enum GoalModalMode {
    /// 现有目标详情与快捷操作面板
    Manage {
        selected: usize,
        actions: Vec<GoalManageAction>,
    },
    /// 新建或编辑目标双字段表单（0: 目标正文, 1: 可选 Token 预算）
    EditForm {
        is_new: bool,
        focused: usize,
        objective: String,
        budget: String,
        error: Option<String>,
    },
    /// 恢复已暂停目标的二次确认弹窗（对齐 Codex `show_resume_paused_goal_prompt`）
    ResumePrompt {
        selected: usize,
        objective: String,
    },
}

/// 挂载在 `App` 上的 `/goal` 交互弹窗状态。
#[derive(Debug, Clone)]
pub struct GoalModalState {
    pub mode: GoalModalMode,
}

impl GoalModalState {
    pub fn manage_for(goal: &ThreadGoal) -> Self {
        let mut actions = Vec::new();
        match goal.status {
            ThreadGoalStatus::Active => {
                actions.push(GoalManageAction::Pause);
                actions.push(GoalManageAction::Edit);
                actions.push(GoalManageAction::Clear);
            }
            ThreadGoalStatus::Paused
            | ThreadGoalStatus::Blocked
            | ThreadGoalStatus::UsageLimited => {
                actions.push(GoalManageAction::Resume);
                actions.push(GoalManageAction::Edit);
                actions.push(GoalManageAction::Clear);
            }
            ThreadGoalStatus::BudgetLimited | ThreadGoalStatus::Complete => {
                actions.push(GoalManageAction::Edit);
                actions.push(GoalManageAction::Clear);
            }
        }
        Self {
            mode: GoalModalMode::Manage {
                selected: 0,
                actions,
            },
        }
    }

    pub fn new_form() -> Self {
        Self {
            mode: GoalModalMode::EditForm {
                is_new: true,
                focused: 0,
                objective: String::new(),
                budget: String::new(),
                error: None,
            },
        }
    }

    pub fn edit_form(goal: &ThreadGoal) -> Self {
        Self {
            mode: GoalModalMode::EditForm {
                is_new: false,
                focused: 0,
                objective: load_objective_for_edit(&goal.objective),
                budget: goal
                    .token_budget
                    .map(format_context_tokens)
                    .unwrap_or_default(),
                error: None,
            },
        }
    }

    pub fn resume_prompt(objective: String) -> Self {
        Self {
            mode: GoalModalMode::ResumePrompt {
                selected: 0,
                objective,
            },
        }
    }
}

impl App {
    /// 处理 `/goal` 本地命令（内置内核走结构化 `GoalOp` + 弹窗，外部 ACP 后端返回 `false` 透传给后端）。
    pub(super) fn handle_goal_command(&mut self, arg: &str, images: Vec<PendingImage>) -> bool {
        if self.active_backend_id == 0 && !self.primary_host.is_builtin {
            return false;
        }
        if self.transcript.session_id.is_none() {
            self.toast("会话尚未就绪，请稍候", true);
            return true;
        }

        let trimmed = arg.trim();
        if trimmed.is_empty() && images.is_empty() {
            self.open_goal_panel();
            return true;
        }

        let mut parts = trimmed.splitn(2, char::is_whitespace);
        let sub = parts.next().unwrap_or("").to_ascii_lowercase();
        let rest = parts.next().map(str::trim).unwrap_or("");

        match sub.as_str() {
            "pause" if rest.is_empty() && images.is_empty() => {
                self.send_goal_op(GoalCommandOp::UpdateStatus(ThreadGoalStatus::Paused));
                self.toast("已暂停当前目标", false);
            }
            "resume" if rest.is_empty() && images.is_empty() => {
                self.send_goal_op(GoalCommandOp::UpdateStatus(ThreadGoalStatus::Active));
                self.toast("已恢复目标并继续推进", false);
            }
            "clear" if rest.is_empty() && images.is_empty() => {
                self.send_goal_op(GoalCommandOp::Clear);
                self.toast("已清空当前目标", false);
            }
            "edit" if rest.is_empty() && images.is_empty() => {
                if let Some(state) = &self.current_goal {
                    self.picker = None;
                    self.model_config_modal = None;
                    self.goal_modal = Some(GoalModalState::edit_form(&state.goal));
                } else {
                    self.goal_modal = Some(GoalModalState::new_form());
                }
            }
            "edit" => {
                let (raw_obj, parsed_budget) = match split_goal_objective_and_budget(rest) {
                    Ok(v) => v,
                    Err(err) => {
                        self.toast(err, true);
                        return true;
                    }
                };
                let materialized = match self.materialize_goal_text(&raw_obj, &images) {
                    Ok(s) => s,
                    Err(err) => {
                        self.toast(err, true);
                        return true;
                    }
                };
                let existing = self.current_goal.as_ref().map(|g| &g.goal);
                let status = existing
                    .map(|g| match g.status {
                        ThreadGoalStatus::BudgetLimited | ThreadGoalStatus::Complete => {
                            ThreadGoalStatus::Active
                        }
                        other => other,
                    })
                    .unwrap_or(ThreadGoalStatus::Active);
                let token_budget = parsed_budget.or_else(|| existing.and_then(|g| g.token_budget));
                if existing.is_some() {
                    self.send_goal_op(GoalCommandOp::Edit {
                        objective: materialized,
                        token_budget,
                        status,
                    });
                    self.toast("已更新目标（运行中将自动转向）", false);
                } else {
                    self.send_goal_op(GoalCommandOp::Set {
                        objective: materialized,
                        token_budget,
                    });
                    self.toast("已启动长程目标", false);
                }
            }
            _ => {
                let (raw_obj, token_budget) = match split_goal_objective_and_budget(trimmed) {
                    Ok(v) => v,
                    Err(err) => {
                        self.toast(err, true);
                        return true;
                    }
                };
                let materialized = match self.materialize_goal_text(&raw_obj, &images) {
                    Ok(s) => s,
                    Err(err) => {
                        self.toast(err, true);
                        return true;
                    }
                };
                self.send_goal_op(GoalCommandOp::Set {
                    objective: materialized,
                    token_budget,
                });
                let budget_note = token_budget
                    .map(|b| format!(" · 预算 {}", format_context_tokens(b)))
                    .unwrap_or_default();
                self.toast(format!("已启动长程目标{budget_note}"), false);
            }
        }
        true
    }

    /// 打开 `/goal` 管理或新建弹窗（由 `/goal` 命令、底栏徽标或侧栏卡片触发）。
    pub(super) fn open_goal_panel(&mut self) {
        if self.active_backend_id == 0 && !self.primary_host.is_builtin {
            self.toast("外部 ACP 后端请直接输入 `/goal <目标>`", false);
            return;
        }
        self.picker = None;
        self.model_config_modal = None;
        if let Some(state) = &self.current_goal {
            self.goal_modal = Some(GoalModalState::manage_for(&state.goal));
        } else {
            self.goal_modal = Some(GoalModalState::new_form());
        }
    }

    /// 会话恢复后若存在已暂停的 Goal，主动弹出恢复确认框（对齐 Codex UX）。
    pub(super) fn maybe_prompt_resume_paused_goal(&mut self) {
        if self.goal_modal.is_some()
            || self.picker.is_some()
            || self.connect_modal.is_some()
            || self.model_config_modal.is_some()
        {
            return;
        }
        if let Some(state) = &self.current_goal
            && state.goal.status == ThreadGoalStatus::Paused
        {
            self.goal_modal = Some(GoalModalState::resume_prompt(state.goal.objective.clone()));
        }
    }

    fn goal_attachments_root(&self) -> PathBuf {
        self.primary_host
            .builtin_launch
            .sessions_dir
            .clone()
            .unwrap_or_else(crate::paths::kernel_sessions_dir)
            .join("goal-attachments")
    }

    fn materialize_goal_text(
        &self,
        raw: &str,
        images: &[PendingImage],
    ) -> Result<String, String> {
        let root = self.goal_attachments_root();
        materialize_goal_draft(&root, raw, images)
    }

    fn send_goal_op(&self, op: GoalCommandOp) {
        let Some(sid) = self.transcript.session_id.clone() else {
            return;
        };
        if let Some(client) = self.active_client() {
            client.send(AcpCommand::GoalOp {
                session_id: sid,
                op,
            });
        }
    }

    /// 处理 `/goal` 模态弹窗键盘输入。
    pub(super) fn handle_goal_modal_key(&mut self, key: KeyEvent) {
        let Some(modal) = &mut self.goal_modal else {
            return;
        };
        if key.code == KeyCode::Esc
            || (matches!(key.code, KeyCode::Char('c' | 'C'))
                && key.modifiers.contains(KeyModifiers::CONTROL))
        {
            self.goal_modal = None;
            return;
        }

        match &mut modal.mode {
            GoalModalMode::Manage { selected, actions } => match key.code {
                KeyCode::Up => *selected = selected.saturating_sub(1),
                KeyCode::Down => {
                    if !actions.is_empty() {
                        *selected = (*selected + 1).min(actions.len() - 1);
                    }
                }
                KeyCode::Enter => {
                    if let Some(&act) = actions.get(*selected) {
                        self.execute_goal_manage_action(act);
                    }
                }
                _ => {}
            },
            GoalModalMode::ResumePrompt { selected, .. } => match key.code {
                KeyCode::Up => *selected = 0,
                KeyCode::Down => *selected = 1,
                KeyCode::Enter => {
                    let resume = *selected == 0;
                    self.goal_modal = None;
                    if resume {
                        self.send_goal_op(GoalCommandOp::UpdateStatus(ThreadGoalStatus::Active));
                        self.toast("已恢复目标并继续推进", false);
                    }
                }
                _ => {}
            },
            GoalModalMode::EditForm {
                focused,
                objective,
                budget,
                error,
                ..
            } => match key.code {
                KeyCode::Tab | KeyCode::BackTab => {
                    *focused = if *focused == 0 { 1 } else { 0 };
                    *error = None;
                }
                KeyCode::Up => {
                    *focused = 0;
                    *error = None;
                }
                KeyCode::Down => {
                    *focused = 1;
                    *error = None;
                }
                KeyCode::Enter if key.modifiers.contains(KeyModifiers::SHIFT) && *focused == 0 => {
                    objective.push('\n');
                    *error = None;
                }
                KeyCode::Enter => {
                    self.submit_goal_edit_form();
                }
                KeyCode::Backspace => {
                    if *focused == 0 {
                        objective.pop();
                    } else {
                        budget.pop();
                    }
                    *error = None;
                }
                KeyCode::Char('u' | 'U') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    if *focused == 0 {
                        objective.clear();
                    } else {
                        budget.clear();
                    }
                    *error = None;
                }
                KeyCode::Char(ch)
                    if !key
                        .modifiers
                        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
                {
                    if *focused == 0 {
                        objective.push(ch);
                    } else if ch.is_ascii_digit()
                        || matches!(ch, '.' | 'k' | 'K' | 'm' | 'M' | '_')
                    {
                        if budget.len() < 24 {
                            budget.push(ch);
                        }
                    }
                    *error = None;
                }
                _ => {}
            },
        }
    }

    /// 处理 `/goal` 表单内的终端粘贴事件。
    pub(super) fn handle_goal_modal_paste(&mut self, text: &str) -> bool {
        let Some(modal) = &mut self.goal_modal else {
            return false;
        };
        if let GoalModalMode::EditForm {
            focused,
            objective,
            budget,
            error,
            ..
        } = &mut modal.mode
        {
            if *focused == 0 {
                objective.push_str(text);
            } else {
                let cleaned: String = text
                    .chars()
                    .filter(|ch| {
                        ch.is_ascii_digit() || matches!(ch, '.' | 'k' | 'K' | 'm' | 'M' | '_')
                    })
                    .take(24usize.saturating_sub(budget.len()))
                    .collect();
                budget.push_str(&cleaned);
            }
            *error = None;
        }
        true
    }

    /// 处理 `/goal` 模态弹窗的鼠标悬停、滚轮与点击事件。
    pub(super) fn handle_goal_modal_mouse(&mut self, mouse: MouseEvent) -> bool {
        let had_selection = self.selection.is_some();
        self.selection = None;
        self.dragging = false;
        self.dragging_scrollbar = false;

        let col = mouse.column;
        let row = mouse.row;
        let hits = self.last_hits.overlay.goal_modal.clone();
        let footer_hit = hits
            .footer_actions
            .iter()
            .find(|(rect, _)| rect_contains(*rect, col, row))
            .map(|(_, a)| *a);

        match mouse.kind {
            MouseEventKind::Moved => {
                let next = footer_hit.map_or(HoverTarget::None, HoverTarget::OverlayAction);
                let changed = next != self.hover;
                self.hover = next;
                had_selection || changed
            }
            MouseEventKind::Down(MouseButton::Left) => {
                let next = footer_hit.map_or(HoverTarget::None, HoverTarget::OverlayAction);
                let changed = next != self.hover;
                self.hover = next;
                had_selection || changed
            }
            MouseEventKind::Up(MouseButton::Left) => {
                self.hover = HoverTarget::None;
                if let Some(action) = footer_hit {
                    match action {
                        OverlayFooterAction::Confirm => {
                            let mode_kind = self.goal_modal.as_ref().map(|m| match &m.mode {
                                GoalModalMode::Manage { selected, actions } => {
                                    (0u8, *selected, actions.get(*selected).copied())
                                }
                                GoalModalMode::EditForm { .. } => (1u8, 0, None),
                                GoalModalMode::ResumePrompt { selected, .. } => (2u8, *selected, None),
                            });
                            match mode_kind {
                                Some((0, _, Some(act))) => self.execute_goal_manage_action(act),
                                Some((1, _, _)) => self.submit_goal_edit_form(),
                                Some((2, sel, _)) => {
                                    self.goal_modal = None;
                                    if sel == 0 {
                                        self.send_goal_op(GoalCommandOp::UpdateStatus(
                                            ThreadGoalStatus::Active,
                                        ));
                                        self.toast("已恢复目标并继续推进", false);
                                    }
                                }
                                _ => {}
                            }
                        }
                        OverlayFooterAction::Close => self.goal_modal = None,
                        _ => {}
                    }
                    return true;
                }
                if let Some((_, idx)) = hits
                    .items
                    .iter()
                    .find(|(rect, _)| rect_contains(*rect, col, row))
                {
                    let action_to_run = if let Some(modal) = &mut self.goal_modal {
                        match &mut modal.mode {
                            GoalModalMode::Manage { selected, actions } => {
                                *selected = *idx;
                                actions.get(*idx).copied().map(Ok)
                            }
                            GoalModalMode::EditForm { focused, error, .. } => {
                                *focused = (*idx).min(1);
                                *error = None;
                                None
                            }
                            GoalModalMode::ResumePrompt { selected, .. } => {
                                *selected = (*idx).min(1);
                                Some(Err(*selected == 0))
                            }
                        }
                    } else {
                        None
                    };
                    match action_to_run {
                        Some(Ok(act)) => self.execute_goal_manage_action(act),
                        Some(Err(resume)) => {
                            self.goal_modal = None;
                            if resume {
                                self.send_goal_op(GoalCommandOp::UpdateStatus(
                                    ThreadGoalStatus::Active,
                                ));
                                self.toast("已恢复目标并继续推进", false);
                            }
                        }
                        None => {}
                    }
                    return true;
                }
                if hits.popup.width > 0 && !rect_contains(hits.popup, col, row) {
                    self.goal_modal = None;
                    return true;
                }
                had_selection
            }
            _ => had_selection,
        }
    }

    fn execute_goal_manage_action(&mut self, action: GoalManageAction) {
        match action {
            GoalManageAction::Resume => {
                self.goal_modal = None;
                self.send_goal_op(GoalCommandOp::UpdateStatus(ThreadGoalStatus::Active));
                self.toast("已恢复目标并继续推进", false);
            }
            GoalManageAction::Pause => {
                self.goal_modal = None;
                self.send_goal_op(GoalCommandOp::UpdateStatus(ThreadGoalStatus::Paused));
                self.toast("已暂停当前目标", false);
            }
            GoalManageAction::Edit => {
                if let Some(state) = &self.current_goal {
                    self.goal_modal = Some(GoalModalState::edit_form(&state.goal));
                } else {
                    self.goal_modal = Some(GoalModalState::new_form());
                }
            }
            GoalManageAction::Clear => {
                self.goal_modal = None;
                self.send_goal_op(GoalCommandOp::Clear);
                self.toast("已清空当前目标", false);
            }
        }
    }

    fn submit_goal_edit_form(&mut self) {
        let Some(modal) = &mut self.goal_modal else {
            return;
        };
        let GoalModalMode::EditForm {
            is_new,
            objective,
            budget,
            error,
            ..
        } = &mut modal.mode
        else {
            return;
        };

        let raw_obj = objective.trim().to_string();
        if raw_obj.is_empty() {
            *error = Some("目标内容不能为空".into());
            return;
        }
        let budget_raw = budget.trim();
        let parsed_budget = if budget_raw.is_empty() {
            None
        } else {
            match parse_positive_goal_budget(budget_raw) {
                Ok(v) => Some(v),
                Err(err) => {
                    *error = Some(err);
                    return;
                }
            }
        };
        let is_new_goal = *is_new;
        let materialized = match self.materialize_goal_text(&raw_obj, &[]) {
            Ok(s) => s,
            Err(err) => {
                if let Some(GoalModalState {
                    mode: GoalModalMode::EditForm { error, .. },
                }) = &mut self.goal_modal
                {
                    *error = Some(err);
                }
                return;
            }
        };

        self.goal_modal = None;
        if is_new_goal || self.current_goal.is_none() {
            self.send_goal_op(GoalCommandOp::Set {
                objective: materialized,
                token_budget: parsed_budget,
            });
            self.toast("已启动长程目标", false);
        } else {
            let status = self
                .current_goal
                .as_ref()
                .map(|g| match g.goal.status {
                    ThreadGoalStatus::BudgetLimited | ThreadGoalStatus::Complete => {
                        ThreadGoalStatus::Active
                    }
                    other => other,
                })
                .unwrap_or(ThreadGoalStatus::Active);
            self.send_goal_op(GoalCommandOp::Edit {
                objective: materialized,
                token_budget: parsed_budget,
                status,
            });
            self.toast("已更新目标（运行中将自动转向）", false);
        }
    }
}
