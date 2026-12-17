//! 【TUI】【`/goal` 视图与弹窗状态模型】定义长程目标底栏徽标格式化、时长展示以及
//! 管理/编辑/恢复弹窗的数据模型。

use std::time::Instant;

use crate::acp::{ThreadGoal, ThreadGoalStatus};
use crate::kernel::context_budget::format_context_tokens;
use crate::ui::format::format_compact_tokens;

use super::goal_files::load_objective_for_edit;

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

    /// 计算包含当前在途与活跃推进流逝在内的实时累计秒数（与内核 `GoalWallClockAccounting` 单调对齐）。
    pub fn live_time_used_seconds(&self, now: Instant, _busy: bool) -> u64 {
        if self.goal.status == ThreadGoalStatus::Active {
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
            ThreadGoalStatus::Sleeping => ("◷ Goal sleeping".into(), GoalBadgeTone::Paused),
            ThreadGoalStatus::Paused => ("‖ Goal paused".into(), GoalBadgeTone::Paused),
            ThreadGoalStatus::Blocked => ("△ Goal stalled".into(), GoalBadgeTone::Warning),
            ThreadGoalStatus::UsageLimited => {
                ("△ Goal usage limited".into(), GoalBadgeTone::Warning)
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
    #[allow(dead_code)]
    pub fn label(self) -> &'static str {
        self.label_styled(crate::i18n::UiLang::Zh)
    }

    /// 按当前界面语言返回目标管理操作项文案。
    pub fn label_styled(self, lang: crate::i18n::UiLang) -> &'static str {
        use crate::i18n::t;
        match self {
            Self::Resume => t(
                lang,
                "恢复目标并继续推进 (/goal resume)",
                "Resume goal (/goal resume)",
            ),
            Self::Pause => t(lang, "暂停目标 (/goal pause)", "Pause goal (/goal pause)"),
            Self::Edit => t(
                lang,
                "编辑目标与预算 (/goal edit)",
                "Edit goal & budget (/goal edit)",
            ),
            Self::Clear => t(
                lang,
                "清空当前目标 (/goal clear)",
                "Clear goal (/goal clear)",
            ),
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
    ResumePrompt { selected: usize, objective: String },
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
            ThreadGoalStatus::Sleeping
            | ThreadGoalStatus::Paused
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
