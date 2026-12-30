//! 【终端】【目标面板】管理当前快照、计时基线、操作列表和未提交的编辑草稿。

use super::goal_files::load_objective_for_edit;
use crate::acp::{GoalDraft, ThreadGoal, ThreadGoalStatus as Status};
use crate::i18n::{UiLang, is_en, t};
use crate::kernel::goal::display;
use crate::ui::format::format_compact_tokens;
use std::time::Instant;

pub use display::elapsed as format_goal_elapsed_seconds;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GoalBadgeTone {
    Active,
    Paused,
    Warning,
    Complete,
}

#[derive(Debug, Clone)]
pub struct GoalViewState {
    pub goal: ThreadGoal,
    pub observed_at: Instant,
}

impl GoalViewState {
    /// 【终端】【接收快照】从内核 goal 创建视图，以收到快照的时间为计时下界。
    pub fn new(goal: ThreadGoal) -> Self {
        Self {
            goal,
            observed_at: Instant::now(),
        }
    }

    /// 【终端】【有效时长】根据当前时间 now 和回合起点 started 计算累计秒数。
    pub fn live_time_used_seconds(&self, now: Instant, started: Option<Instant>) -> u64 {
        display::live_seconds(&self.goal, self.observed_at, started, now)
    }

    /// 【终端】【底栏摘要】根据 started、语言 lang 和会话开关 persistent 返回标签及色调。
    pub fn footer_badge(
        &self,
        started: Option<Instant>,
        lang: UiLang,
        persistent: bool,
    ) -> (String, GoalBadgeTone) {
        let g = &self.goal;
        let prefix = if persistent {
            t(lang, "持续", "Persistent")
        } else {
            t(lang, "目标", "Goal")
        };
        let tone = match g.status {
            Status::Active => GoalBadgeTone::Active,
            Status::Complete => GoalBadgeTone::Complete,
            Status::Paused | Status::Sleeping => GoalBadgeTone::Paused,
            _ => GoalBadgeTone::Warning,
        };
        let label = if g.status.is_active() {
            let usage = if let Some(cap) = g.token_budget {
                format!(
                    "{}/{}",
                    format_compact_tokens(g.tokens_used),
                    format_compact_tokens(cap)
                )
            } else {
                display::elapsed(self.live_time_used_seconds(Instant::now(), started))
            };
            let c = g.continuation;
            let progress = c
                .max_turns
                .map(|max| format!(" {}/{max}{}", c.run_turns, t(lang, "轮", " turns")))
                .unwrap_or_default();
            let phase = if started.is_some() {
                ""
            } else {
                t(lang, " 等待", " waiting")
            };
            format!("{prefix}{phase}{progress} {usage}")
        } else {
            format!("{prefix} {}", display::status_label(g, is_en(lang)))
        };
        (label, tone)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GoalManageAction {
    Resume,
    Pause,
    Edit,
    Clear,
    Persistent(bool),
}

impl GoalManageAction {
    /// 【终端】【操作名称】按语言 lang 返回带快捷命令的操作文案。
    pub fn label_styled(self, lang: UiLang) -> &'static str {
        match self {
            Self::Resume => t(lang, "恢复目标  /goal resume", "Resume  /goal resume"),
            Self::Pause => t(lang, "暂停目标  /goal pause", "Pause  /goal pause"),
            Self::Edit => t(
                lang,
                "编辑目标、预算与轮次  /goal edit",
                "Edit objective and limits  /goal edit",
            ),
            Self::Clear => t(lang, "清除目标  /goal clear", "Clear goal  /goal clear"),
            Self::Persistent(true) => t(
                lang,
                "关闭持续模式  /persistent off",
                "Disable persistent mode  /persistent off",
            ),
            Self::Persistent(false) => t(
                lang,
                "开启持续模式  /persistent on",
                "Enable persistent mode  /persistent on",
            ),
        }
    }
}

#[derive(Debug, Clone)]
pub enum GoalModalMode {
    Manage {
        selected: usize,
        actions: Vec<GoalManageAction>,
    },
    EditForm {
        is_new: bool,
        focused: usize,
        fields: [String; 3],
        error: Option<String>,
    },
    ResumePrompt {
        selected: usize,
    },
    Replace {
        selected: usize,
        draft: GoalDraft,
    },
}

#[derive(Debug, Clone)]
pub struct GoalModalState {
    pub mode: GoalModalMode,
    pub expected: Option<String>,
}

impl GoalModalState {
    /// 【终端】【管理菜单】根据 goal 和 persistent 开关生成可用选项，终态不直接恢复。
    pub fn manage_for(goal: &ThreadGoal, persistent: bool) -> Self {
        let mut actions = Vec::new();
        if let Some(target) = display::toggle(goal.status) {
            actions.push(if target == Status::Active {
                GoalManageAction::Resume
            } else {
                GoalManageAction::Pause
            });
        }
        actions.extend([
            GoalManageAction::Edit,
            GoalManageAction::Persistent(persistent),
            GoalManageAction::Clear,
        ]);
        Self {
            expected: Some(goal.goal_id.clone()),
            mode: GoalModalMode::Manage {
                selected: 0,
                actions,
            },
        }
    }

    /// 【终端】【目标表单】按 goal 初始化正文和原始精确整数，空值表示新建。
    pub fn form(goal: Option<&ThreadGoal>) -> Self {
        let fields = goal
            .map(|g| {
                [
                    load_objective_for_edit(&g.objective),
                    g.token_budget.map(|n| n.to_string()).unwrap_or_default(),
                    g.continuation
                        .max_turns
                        .map(|n| n.to_string())
                        .unwrap_or_default(),
                ]
            })
            .unwrap_or_default();
        Self {
            expected: goal.map(|g| g.goal_id.clone()),
            mode: GoalModalMode::EditForm {
                is_new: goal.is_none(),
                focused: 0,
                fields,
                error: None,
            },
        }
    }
}
