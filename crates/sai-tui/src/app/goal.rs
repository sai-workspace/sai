//! 【终端】【目标交互】命令、键盘和鼠标共用提交路径，目标与开关均以实际内核事件为准。

use super::goal_files::materialize_goal_draft;
pub use super::goal_modal_state::{
    GoalBadgeTone, GoalManageAction, GoalModalMode, GoalModalState, GoalViewState,
    format_goal_elapsed_seconds,
};
use super::mouse::rect_contains;
use super::{App, PendingImage};
use crate::acp::{
    AcpCommand, GoalCommandOp as Op, GoalDraft, ThreadGoal, ThreadGoalStatus as Status,
};
use crate::i18n::t;
use crate::kernel::goal::{
    GoalArgs, parse_goal_args, parse_positive_goal_budget, parse_turn_limit, persistent,
};
use crate::ui::{HoverTarget, OverlayFooterAction};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

impl App {
    /// 【终端】【持续模式】解析 arg 并请求当前会话切换；外部后端返回 false 以透传原始命令。
    pub(super) fn handle_persistent(&mut self, arg: &str) -> bool {
        if !self.active_backend_is_builtin() {
            return false;
        }
        let lang = self.tool_labels;
        let enabled = persistent::enabled(&self.config_options);
        if arg == "status" {
            self.toast(
                if enabled {
                    t(
                        lang,
                        "持续模式已开启，新任务自动建立目标",
                        "Persistent mode on: new tasks become goals",
                    )
                } else {
                    t(lang, "持续模式已关闭", "Persistent mode off")
                },
                false,
            );
        } else if let Err(err) = persistent::selection(arg, enabled) {
            self.toast(err, true);
        } else if let (Some(session_id), Some(client)) =
            (self.transcript.session_id.clone(), self.active_client())
        {
            let value = if arg.is_empty() { "toggle" } else { arg };
            client.send(AcpCommand::SetConfigOption {
                session_id,
                config_id: persistent::CONFIG_ID.into(),
                value: value.into(),
            });
        } else {
            self.toast(t(lang, "会话尚未就绪", "Session not ready"), true);
        }
        true
    }

    /// 【终端】【目标命令】解析 arg 与附图 images，内置会话本地处理返回 true，其余后端透传。
    pub(super) fn handle_goal_command(&mut self, arg: &str, images: Vec<PendingImage>) -> bool {
        if !self.active_backend_is_builtin() {
            return false;
        }
        if self.transcript.session_id.is_none() {
            self.toast(
                t(self.tool_labels, "会话尚未就绪", "Session not ready"),
                true,
            );
            return true;
        }
        let raw = arg.trim();
        let (word, rest) = raw.split_once(char::is_whitespace).unwrap_or((raw, ""));
        let single = rest.is_empty() && images.is_empty();
        match word.to_ascii_lowercase().as_str() {
            "" if single => self.open_goal_panel(),
            "pause" if single => self.control_goal(Some(Status::Paused)),
            "resume" if single => self.control_goal(Some(Status::Active)),
            "clear" if single => self.control_goal(None),
            "edit" if single => self.edit_goal(),
            sub => {
                let edit = sub == "edit";
                match parse_goal_args(if edit { rest } else { raw }) {
                    Ok(mut args) => {
                        let existing = self.current_goal.as_ref().map(|v| &v.goal);
                        if edit && let Some(g) = existing {
                            args.token_budget = args.token_budget.or(g.token_budget);
                            args.max_turns = args.max_turns.or(g.continuation.max_turns);
                        }
                        if let Err(err) =
                            self.submit_draft(args, &images, !edit || existing.is_none())
                        {
                            self.toast(err, true);
                        }
                    }
                    Err(err) => self.toast(err, true),
                }
            }
        }
        true
    }

    /// 【终端】【面板入口】打开当前会话的详情或空白表单，不隐式开启持续模式。
    pub(super) fn open_goal_panel(&mut self) {
        if !self.active_backend_is_builtin() {
            self.toast(
                t(
                    self.tool_labels,
                    "外部后端请使用 /goal 命令",
                    "Use /goal on the external backend",
                ),
                false,
            );
            return;
        }
        self.picker = None;
        self.model_config_modal = None;
        self.goal_modal = Some(self.current_goal.as_ref().map_or_else(
            || GoalModalState::form(None),
            |v| GoalModalState::manage_for(&v.goal, persistent::enabled(&self.config_options)),
        ));
    }

    /// 【终端】【刷新目标】由 goal 事件更新快照，只刷新管理菜单，避免每次计费覆盖编辑中的正文。
    pub(super) fn apply_goal_snapshot(&mut self, goal: Option<ThreadGoal>) {
        let changed = self
            .current_goal
            .as_ref()
            .map(|v| (&v.goal.goal_id, v.goal.status))
            != goal.as_ref().map(|g| (&g.goal_id, g.status));
        self.current_goal = goal.map(GoalViewState::new);
        if !changed {
            return;
        }
        if let Some(modal) = &self.goal_modal {
            match modal.mode {
                GoalModalMode::Manage { .. } if self.current_goal.is_some() => {
                    self.open_goal_panel()
                }
                GoalModalMode::EditForm { .. } => {}
                _ => self.goal_modal = None,
            }
        }
    }

    /// 【终端】【恢复选择】历史会话中暂停、配额受限与阻塞的目标必须经用户确认才能恢复。
    pub(super) fn maybe_prompt_resume_paused_goal(&mut self) {
        if self.goal_modal.is_some()
            || self.picker.is_some()
            || self.connect_modal.is_some()
            || self.model_config_modal.is_some()
        {
            return;
        }
        if let Some(v) = &self.current_goal
            && matches!(
                v.goal.status,
                Status::Paused | Status::Blocked | Status::UsageLimited
            )
        {
            self.goal_modal = Some(GoalModalState {
                expected: Some(v.goal.goal_id.clone()),
                mode: GoalModalMode::ResumePrompt { selected: 0 },
            });
        }
    }

    /// 【终端】【目标编辑】从当前快照还原表单，保留材料文件引用的原始正文。
    fn edit_goal(&mut self) {
        self.goal_modal = Some(GoalModalState::form(
            self.current_goal.as_ref().map(|v| &v.goal),
        ));
    }

    /// 【终端】【发送目标】提交 op，不在收到内核快照前修改展示状态。
    fn send_goal_op(&mut self, op: Op) {
        if let (Some(session_id), Some(client)) =
            (self.transcript.session_id.clone(), self.active_client())
        {
            client.send(AcpCommand::GoalOp { session_id, op });
            self.goal_modal = None;
        } else {
            self.toast(
                t(self.tool_labels, "会话未连接", "Session disconnected"),
                true,
            );
        }
    }

    /// 【终端】【控制目标】将 status 绑定当前快照编号，空状态表示清除。
    fn control_goal(&mut self, status: Option<Status>) {
        if let Some(view) = &self.current_goal {
            self.send_goal_op(Op::Control {
                goal_id: view.goal.goal_id.clone(),
                status,
            });
        } else {
            self.toast(
                t(
                    self.tool_labels,
                    "当前会话暂无目标",
                    "No goal in this session",
                ),
                true,
            );
        }
    }

    /// 【终端】【保存草稿】物化 args 和 images，replace 指示新建；覆盖未完成目标时先确认，失败返回原因。
    fn submit_draft(
        &mut self,
        args: GoalArgs,
        images: &[PendingImage],
        replace: bool,
    ) -> Result<(), String> {
        let root = self
            .primary_host
            .builtin_launch
            .sessions_dir
            .clone()
            .unwrap_or_else(crate::paths::kernel_sessions_dir)
            .join("goal-attachments");
        let objective = materialize_goal_draft(&root, &args.objective, images)?;
        let current = self.current_goal.as_ref().map(|v| &v.goal);
        let status = current
            .filter(|g| !replace && !g.status.is_terminal())
            .map_or(Status::Active, |g| g.status);
        let draft = GoalDraft {
            expected_goal_id: current.map(|g| g.goal_id.clone()),
            replace,
            objective,
            token_budget: args.token_budget,
            max_turns: args.max_turns,
            status,
        };
        if replace && current.is_some_and(|g| g.status != Status::Complete) {
            self.goal_modal = Some(GoalModalState {
                expected: draft.expected_goal_id.clone(),
                mode: GoalModalMode::Replace { selected: 1, draft },
            });
        } else {
            self.send_goal_op(Op::Configure(draft));
        }
        Ok(())
    }

    /// 【终端】【表单校验】解析 fields 的正文、预算和上限，返回规范参数或输入错误。
    fn parse_form(fields: &[String; 3]) -> Result<GoalArgs, String> {
        let [objective, budget, turns] = fields;
        Ok(GoalArgs {
            objective: objective.clone(),
            token_budget: (!budget.trim().is_empty())
                .then(|| parse_positive_goal_budget(budget))
                .transpose()?,
            max_turns: (!turns.trim().is_empty())
                .then(|| parse_turn_limit(turns))
                .transpose()?,
        })
    }

    /// 【终端】【统一确认】提交选中项或表单；操作前复核打开弹窗时的目标编号。
    fn confirm_goal_modal(&mut self) {
        let Some(modal) = &self.goal_modal else {
            return;
        };
        if modal.expected.as_ref() != self.current_goal.as_ref().map(|v| &v.goal.goal_id) {
            self.toast(
                t(
                    self.tool_labels,
                    "目标已更换，请重新打开 /goal",
                    "Goal changed. Reopen /goal.",
                ),
                true,
            );
            return;
        }
        match &modal.mode {
            GoalModalMode::Manage { selected, actions } => match actions[*selected] {
                GoalManageAction::Pause => self.control_goal(Some(Status::Paused)),
                GoalManageAction::Resume => self.control_goal(Some(Status::Active)),
                GoalManageAction::Clear => self.control_goal(None),
                GoalManageAction::Edit => self.edit_goal(),
                GoalManageAction::Persistent(on) => {
                    self.goal_modal = None;
                    self.handle_persistent(if on { "off" } else { "on" });
                }
            },
            GoalModalMode::ResumePrompt { selected: 0 } => self.control_goal(Some(Status::Active)),
            GoalModalMode::Replace { selected: 0, draft } => {
                self.send_goal_op(Op::Configure(draft.clone()))
            }
            GoalModalMode::EditForm { is_new, fields, .. } => {
                let new = *is_new;
                if let Err(err) =
                    Self::parse_form(fields).and_then(|args| self.submit_draft(args, &[], new))
                    && let Some(GoalModalState {
                        mode: GoalModalMode::EditForm { error, .. },
                        ..
                    }) = &mut self.goal_modal
                {
                    *error = Some(err);
                }
            }
            _ => self.goal_modal = None,
        }
    }

    /// 【终端】【键盘操作】按 key 移动焦点、修改字段或明确确认选择。
    pub(super) fn handle_goal_modal_key(&mut self, key: KeyEvent) {
        let Some(modal) = &mut self.goal_modal else {
            return;
        };
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if key.code == KeyCode::Esc || (ctrl && matches!(key.code, KeyCode::Char('c' | 'C'))) {
            self.goal_modal = None;
            return;
        }
        let newline = key.modifiers.contains(KeyModifiers::SHIFT)
            && matches!(modal.mode, GoalModalMode::EditForm { focused: 0, .. });
        if key.code == KeyCode::Enter && !newline {
            self.confirm_goal_modal();
            return;
        }
        match &mut modal.mode {
            GoalModalMode::EditForm {
                focused,
                fields,
                error,
                ..
            } => {
                let field = &mut fields[*focused];
                match key.code {
                    KeyCode::Tab => *focused = (*focused + 1) % 3,
                    KeyCode::BackTab => *focused = (*focused + 2) % 3,
                    KeyCode::Up => *focused = focused.saturating_sub(1),
                    KeyCode::Down => *focused = (*focused + 1).min(2),
                    KeyCode::Enter => field.push('\n'),
                    KeyCode::Backspace => {
                        field.pop();
                    }
                    KeyCode::Char('u' | 'U') if ctrl => field.clear(),
                    KeyCode::Char(c) if !ctrl && !key.modifiers.contains(KeyModifiers::ALT) => {
                        field.push(c)
                    }
                    _ => return,
                }
                *error = None;
            }
            mode => {
                let (selected, last) = match mode {
                    GoalModalMode::Manage { selected, actions } => (selected, actions.len() - 1),
                    GoalModalMode::Replace { selected, .. }
                    | GoalModalMode::ResumePrompt { selected } => (selected, 1),
                    _ => return,
                };
                match key.code {
                    KeyCode::Up => *selected = selected.saturating_sub(1),
                    KeyCode::Down => *selected = (*selected + 1).min(last),
                    _ => {}
                }
            }
        }
    }

    /// 【终端】【粘贴字段】保留 text 原始输入，非法限制在提交时提示，返回弹窗是否接管输入。
    pub(super) fn handle_goal_modal_paste(&mut self, text: &str) -> bool {
        let Some(modal) = &mut self.goal_modal else {
            return false;
        };
        if let GoalModalMode::EditForm {
            focused,
            fields,
            error,
            ..
        } = &mut modal.mode
        {
            fields[*focused].push_str(text);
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
                        OverlayFooterAction::Confirm => self.confirm_goal_modal(),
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
                    if let Some(modal) = &mut self.goal_modal {
                        match &mut modal.mode {
                            GoalModalMode::EditForm { focused, error, .. } => {
                                *focused = (*idx).min(2);
                                *error = None;
                                return true;
                            }
                            GoalModalMode::Manage { selected, actions } => {
                                *selected = (*idx).min(actions.len() - 1)
                            }
                            GoalModalMode::ResumePrompt { selected }
                            | GoalModalMode::Replace { selected, .. } => *selected = (*idx).min(1),
                        }
                        self.confirm_goal_modal();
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
}
