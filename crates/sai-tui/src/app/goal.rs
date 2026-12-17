//! 【TUI】【`/goal` 交互状态机与状态条格式化】像素级复刻 `openai/codex` `tui/src/chatwidget/goal_menu.rs`
//! 与 `goal_status.rs`：
//! 1. 支持 `/goal`、`/goal <目标> [--budget 500k]`、`/goal edit`、`/goal pause`、`/goal resume`、`/goal clear`；
//! 2. 活跃目标实时推进墙钟秒数并按预算/耗时格式化紧凑指示徽标；
//! 3. 提供管理面板（状态/耗时/预算/一键暂停恢复编辑清空）、双字段编辑表单（目标 + 可选预算）与暂停恢复确认弹窗。

use std::path::PathBuf;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

use crate::acp::{AcpCommand, GoalCommandOp, ThreadGoalStatus};
use crate::kernel::context_budget::format_context_tokens;
use crate::kernel::goal::{parse_positive_goal_budget, split_goal_objective_and_budget};
use crate::ui::{HoverTarget, OverlayFooterAction};

use super::goal_files::materialize_goal_draft;
pub use super::goal_modal_state::{
    GoalBadgeTone, GoalManageAction, GoalModalMode, GoalModalState, GoalViewState,
    format_goal_elapsed_seconds,
};
use super::mouse::rect_contains;
use super::{App, PendingImage};

impl App {
    /// 处理 `/goal` 本地命令（内置内核走结构化 `GoalOp` + 弹窗，外部 ACP 后端返回 `false` 透传给后端）。
    pub(super) fn handle_goal_command(&mut self, arg: &str, images: Vec<PendingImage>) -> bool {
        if self.active_backend_id == 0 && !self.primary_host.is_builtin {
            return false;
        }
        if self.transcript.session_id.is_none() {
            self.toast(
                crate::i18n::t(
                    self.tool_labels,
                    "会话尚未就绪，请稍候",
                    "Session not ready yet",
                ),
                true,
            );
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
                self.toast(
                    crate::i18n::t(self.tool_labels, "已暂停当前目标", "Goal paused"),
                    false,
                );
            }
            "resume" if rest.is_empty() && images.is_empty() => {
                self.send_goal_op(GoalCommandOp::UpdateStatus(ThreadGoalStatus::Active));
                self.toast(
                    crate::i18n::t(self.tool_labels, "已恢复目标并继续推进", "Goal resumed"),
                    false,
                );
            }
            "clear" if rest.is_empty() && images.is_empty() => {
                self.send_goal_op(GoalCommandOp::Clear);
                self.toast(
                    crate::i18n::t(self.tool_labels, "已清空当前目标", "Goal cleared"),
                    false,
                );
            }
            "edit" if rest.is_empty() && images.is_empty() => {
                self.picker = None;
                self.model_config_modal = None;
                if let Some(state) = &self.current_goal {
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
                    self.toast(
                        crate::i18n::t(
                            self.tool_labels,
                            "已更新目标（运行中将自动转向）",
                            "Goal updated (will steer automatically)",
                        ),
                        false,
                    );
                } else {
                    self.send_goal_op(GoalCommandOp::Set {
                        objective: materialized,
                        token_budget,
                    });
                    self.toast(
                        crate::i18n::t(self.tool_labels, "已启动长程目标", "Goal started"),
                        false,
                    );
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
                let en = crate::i18n::is_en(self.tool_labels);
                let budget_note = token_budget
                    .map(|b| {
                        if en {
                            format!(" · budget {}", format_context_tokens(b))
                        } else {
                            format!(" · 预算 {}", format_context_tokens(b))
                        }
                    })
                    .unwrap_or_default();
                let prefix = if en {
                    "Goal started"
                } else {
                    "已启动长程目标"
                };
                self.toast(format!("{prefix}{budget_note}"), false);
            }
        }
        true
    }

    /// 打开 `/goal` 管理或新建弹窗（由 `/goal` 命令、底栏徽标或侧栏卡片触发）。
    pub(super) fn open_goal_panel(&mut self) {
        if self.active_backend_id == 0 && !self.primary_host.is_builtin {
            self.toast(
                crate::i18n::t(
                    self.tool_labels,
                    "外部 ACP 后端请直接输入 `/goal <目标>`",
                    "On external ACP backends, enter `/goal <objective>` directly",
                ),
                false,
            );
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

    fn materialize_goal_text(&self, raw: &str, images: &[PendingImage]) -> Result<String, String> {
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
                    } else if (ch.is_ascii_digit()
                        || matches!(ch, '.' | 'k' | 'K' | 'm' | 'M' | '_'))
                        && budget.len() < 24
                    {
                        budget.push(ch);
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
                                GoalModalMode::ResumePrompt { selected, .. } => {
                                    (2u8, *selected, None)
                                }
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
                                self.toast(
                                    crate::i18n::t(
                                        self.tool_labels,
                                        "已恢复目标并继续推进",
                                        "Goal resumed",
                                    ),
                                    false,
                                );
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
                self.toast(
                    crate::i18n::t(self.tool_labels, "已恢复目标并继续推进", "Goal resumed"),
                    false,
                );
            }
            GoalManageAction::Pause => {
                self.goal_modal = None;
                self.send_goal_op(GoalCommandOp::UpdateStatus(ThreadGoalStatus::Paused));
                self.toast(
                    crate::i18n::t(self.tool_labels, "已暂停当前目标", "Goal paused"),
                    false,
                );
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
                self.toast(
                    crate::i18n::t(self.tool_labels, "已清空当前目标", "Goal cleared"),
                    false,
                );
            }
        }
    }

    fn submit_goal_edit_form(&mut self) {
        let lang = self.tool_labels;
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
            *error = Some(
                crate::i18n::t(lang, "目标内容不能为空", "Goal objective cannot be empty").into(),
            );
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
            self.toast(
                crate::i18n::t(lang, "已启动长程目标", "Goal started"),
                false,
            );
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
            self.toast(
                crate::i18n::t(
                    lang,
                    "已更新目标（运行中将自动转向）",
                    "Goal updated (will steer automatically)",
                ),
                false,
            );
        }
    }
}
