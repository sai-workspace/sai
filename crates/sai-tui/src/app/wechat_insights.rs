//! 【微信接入】【移动端只读观测指令处理器】将 `/now`、增强版 `/status` 与 `/todo`、
//! `/tail`、`/diff`、`/bg`、`/pending`、`/goal` 绑定到 `App` 实时状态，零副作用返回紧凑微信卡片。

use std::time::Instant;

use crate::acp::ThreadGoalStatus;
use crate::transcript::{Entry, EntryKind};
use crate::wechat::commands::StatusSnapshot;
use crate::wechat::insights::{
    BgTaskSummary, GoalSummary, LiveExtras, ParallelSlotSummary, format_bg_card, format_diff_card,
    format_goal_card, format_now_card, format_status_card_with_extras, format_tail_card,
    format_todo_card_with_goal,
};
use crate::wechat::ipc::project_name_from_cwd;

use super::wechat_commands::WechatReplyTarget;
use super::{App, SessionLiveStatus};

impl App {
    /// 【微信接入】【一键综合概览 `/now`】在单屏内汇总实时状态、进行中动作、待审批提示、
    /// Todo 进度与末尾最近 4 条时间线动态。
    ///
    /// 参数:
    /// - `target`: 回复目标用户与上下文令牌
    pub(super) fn handle_wechat_now(&self, target: &WechatReplyTarget) {
        let card = self.render_wechat_live_card(true);
        self.reply_wechat_target(target, card);
    }

    /// 【微信接入】【增强状态卡片 `/status`】返回完整模型/上下文/队列信息并附带实时动作、
    /// 待审批摘要、长程目标、并行会话计数与当前进行中 Todo 步骤。
    ///
    /// 参数:
    /// - `target`: 回复目标用户与上下文令牌
    pub(super) fn handle_wechat_status(&self, target: &WechatReplyTarget) {
        let card = self.render_wechat_live_card(false);
        self.reply_wechat_target(target, card);
    }

    /// 【微信接入】【任务清单卡片 `/todo`】返回当前长程目标摘要（如有）与完整 Todo 清单及完成百分比。
    ///
    /// 参数:
    /// - `target`: 回复目标用户与上下文令牌
    pub(super) fn handle_wechat_todo(&self, target: &WechatReplyTarget) {
        let goal = self.build_wechat_goal_summary();
        let card = format_todo_card_with_goal(&self.transcript.latest_plan, goal.as_ref());
        self.reply_wechat_target(target, card);
    }

    /// 【微信接入】【末尾时间线动态 `/tail [n]`】展示最近 `count` 条工具、回复与异常动态，
    /// 支持生成中实时观察最新执行输出。
    ///
    /// 参数:
    /// - `count`: 请求展示的末尾条目数
    /// - `target`: 回复目标用户与上下文令牌
    pub(super) fn handle_wechat_tail(&self, count: usize, target: &WechatReplyTarget) {
        let card = format_tail_card(&self.transcript.entries, count, self.is_generating());
        self.reply_wechat_target(target, card);
    }

    /// 【微信接入】【文件改动汇总 `/diff [序号|文件名]`】汇总本会话全部结构化文件变更统计，
    /// 指定筛选词或序号时展示紧凑差异片段。
    ///
    /// 参数:
    /// - `filter`: 可选 1-based 序号或文件名子串
    /// - `target`: 回复目标用户与上下文令牌
    pub(super) fn handle_wechat_diff(&self, filter: &str, target: &WechatReplyTarget) {
        let card = format_diff_card(&self.transcript.entries, filter);
        self.reply_wechat_target(target, card);
    }

    /// 【微信接入】【后台与并行任务 `/bg`】汇总运行中后台命令、后台并行会话与 Workers 状态。
    ///
    /// 参数:
    /// - `target`: 回复目标用户与上下文令牌
    pub(super) fn handle_wechat_bg(&self, target: &WechatReplyTarget) {
        let bg_tasks = self.collect_bg_task_summaries();
        let slots = self.collect_parallel_slot_summaries();
        let card = format_bg_card(&bg_tasks, &slots);
        self.reply_wechat_target(target, card);
    }

    /// 【微信接入】【重发待审批卡片 `/pending`】按当前生效路由重发活跃权限卡或提问卡，
    /// 不修改或清空任何待处理状态。
    ///
    /// 参数:
    /// - `target`: 回复目标用户与上下文令牌
    pub(super) fn handle_wechat_pending(&self, target: &WechatReplyTarget) {
        let card = self
            .format_active_wechat_pending_card()
            .unwrap_or_else(|| "当前没有待确认的权限卡或提问卡。".into());
        self.reply_wechat_target(target, card);
    }

    /// 【微信接入】【长程目标只读卡片 `/goal`】在无参数时快速返回目标状态、耗时与预算，
    /// 避免手机端被阻塞或误触发空指令。
    ///
    /// 参数:
    /// - `target`: 回复目标用户与上下文令牌
    pub(super) fn handle_wechat_goal_status(&self, target: &WechatReplyTarget) {
        let goal = self.build_wechat_goal_summary();
        let card = format_goal_card(goal.as_ref());
        self.reply_wechat_target(target, card);
    }

    /// 组装共享实时状态快照与扩展字段，并渲染 `/now` 或 `/status` 卡片。
    fn render_wechat_live_card(&self, compact_overview: bool) -> String {
        // 1. 采集基础会话快照（模型、思考等级、模式、上下文与队列状态）
        let instance_label = match &self.wechat.state {
            crate::wechat::WechatBridgeState::Running { instance_id, .. } => {
                format!("#{instance_id} {}", project_name_from_cwd(&self.cwd))
            }
            _ => project_name_from_cwd(&self.cwd),
        };
        let model = self.model_label();
        let effort = self.effort_label();
        let mode = self.mode_label();
        let activity = self.current_wechat_activity().label();
        let snap = StatusSnapshot {
            instance_label: &instance_label,
            cwd: &self.cwd,
            session_id: self.transcript.session_id.as_deref(),
            title: self.transcript.title.as_deref(),
            model: &model,
            effort: &effort,
            mode: &mode,
            activity_label: activity,
            queue_mode_label: self.queued_mode.label(),
            queued_count: self.queued_messages.len(),
            context_used: self.transcript.context_used,
            context_window: self.transcript.context_window,
            total_input: self.transcript.total_input,
            total_output: self.transcript.total_output,
            total_cached_read: self.transcript.total_cached_read,
            background_count: self.background.running_tasks().len(),
            plan_items: &self.transcript.latest_plan,
        };

        // 2. 采集实时动作、待审批、目标与并行会话计数扩展摘要
        let active_action = self.infer_live_action_summary();
        let pending_summary = self.pending_wechat_permission_summary();
        let goal = self.build_wechat_goal_summary();
        let (parallel_running, parallel_waiting) = self.count_parallel_activity();
        let extras = LiveExtras {
            active_action: active_action.as_deref(),
            pending_permission_summary: pending_summary.as_deref(),
            goal: goal.as_ref(),
            parallel_running,
            parallel_waiting,
        };

        // 3. 按目标卡片类型输出紧凑综合概览或完整状态报告
        if compact_overview {
            format_now_card(
                &snap,
                &extras,
                &self.transcript.entries,
                self.is_generating(),
            )
        } else {
            format_status_card_with_extras(&snap, &extras)
        }
    }

    /// 将当前会话的 `GoalViewState` 映射为微信只读摘要（实时推进活跃目标耗时）。
    fn build_wechat_goal_summary(&self) -> Option<GoalSummary> {
        let gv = self.current_goal.as_ref()?;
        let status_label = match gv.goal.status {
            ThreadGoalStatus::Active => "运行中",
            ThreadGoalStatus::Sleeping => "休眠待唤醒",
            ThreadGoalStatus::Paused => "已暂停",
            ThreadGoalStatus::Blocked => "已受阻",
            ThreadGoalStatus::UsageLimited => "额度受限",
            ThreadGoalStatus::BudgetLimited => "预算已达上限",
            ThreadGoalStatus::Complete => "已完成",
        };
        Some(GoalSummary {
            status_label: status_label.to_string(),
            objective: gv.goal.objective.clone(),
            tokens_used: gv.goal.tokens_used,
            token_budget: gv.goal.token_budget,
            elapsed_secs: gv.live_time_used_seconds(Instant::now(), self.is_generating()),
        })
    }

    /// 推断当前会话正在进行的实时动作摘要（优先显示未终结的工具调用，其次流式思考/回复）。
    fn infer_live_action_summary(&self) -> Option<String> {
        if let Some(tool_label) = find_running_tool_label(&self.transcript.entries) {
            return Some(format!("工具: {tool_label}"));
        }
        if !self.is_generating() {
            return None;
        }
        match self.transcript.entries.last().map(|e| (&e.kind, &e.text)) {
            Some((EntryKind::Thought { .. }, _)) => Some("正在思考中…".into()),
            Some((EntryKind::Assistant { done_line: None }, text)) => {
                if text.trim().is_empty() {
                    Some("等待模型响应…".into())
                } else {
                    Some("正在输出回复…".into())
                }
            }
            _ => Some("正在处理请求…".into()),
        }
    }

    /// 统计后台并行会话池中处于运行中与待输入/待审批的槽位数量。
    fn count_parallel_activity(&self) -> (usize, usize) {
        let mut running = 0usize;
        let mut waiting = 0usize;
        for slot in self.parallel_sessions.values() {
            match slot.live_status() {
                SessionLiveStatus::Running => running += 1,
                SessionLiveStatus::WaitingInput => waiting += 1,
                SessionLiveStatus::ActiveIdle { .. } | SessionLiveStatus::Inactive => {}
            }
        }
        (running, waiting)
    }

    /// 收集当前运行中的后台 Shell/异步命令摘要列表。
    fn collect_bg_task_summaries(&self) -> Vec<BgTaskSummary> {
        self.background
            .running_tasks()
            .into_iter()
            .map(|task| {
                let elapsed_secs = task.elapsed().as_secs();
                BgTaskSummary {
                    label: task.label,
                    elapsed_secs,
                }
            })
            .collect()
    }

    /// 收集后台并行会话与 Workers 摘要列表（含当前前台查看中的 Worker），按活跃优先级排序。
    fn collect_parallel_slot_summaries(&self) -> Vec<ParallelSlotSummary> {
        let mut ranked: Vec<(u8, ParallelSlotSummary)> = Vec::new();

        // 1. 若当前前台处于某个 Worker 视图，一并展示以便手机端全面掌握 Worker 进度
        if let Some(w) = &self.active_worker {
            let status = if w.closed {
                "已关闭".to_string()
            } else if self.permission.is_some() || self.elicitation.is_some() {
                SessionLiveStatus::WaitingInput.badge_label().to_string()
            } else if self.is_generating() || w.pending_config_acks > 0 {
                SessionLiveStatus::Running.badge_label().to_string()
            } else {
                "空闲".to_string()
            };
            let rank = if self.permission.is_some() || self.elicitation.is_some() {
                0
            } else if self.is_generating() {
                1
            } else {
                2
            };
            let elapsed_secs = w
                .turn_started_at
                .map(|t| t.elapsed().as_secs())
                .or_else(|| w.last_duration_ms.map(|ms| ms / 1000));
            let action = w
                .current_action
                .clone()
                .or_else(|| find_running_tool_label(&self.transcript.entries));
            ranked.push((
                rank,
                ParallelSlotSummary {
                    label: format!("Worker [{}]（当前前台）", w.name),
                    status,
                    elapsed_secs,
                    action,
                    has_pending_permission: self.permission.is_some(),
                },
            ));
        }

        // 2. 遍历全部后台并行槽位（含普通并行会话与后台 Workers）
        for slot in self.parallel_sessions.values() {
            let live = slot.live_status();
            let (label, status, elapsed_secs, action) = if let Some(w) = &slot.worker {
                let role_suffix = w
                    .role
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|r| format!("/{r}"))
                    .unwrap_or_default();
                let st = if w.closed {
                    "已关闭".to_string()
                } else {
                    live.badge_label().to_string()
                };
                let dur = w
                    .turn_started_at
                    .map(|t| t.elapsed().as_secs())
                    .or_else(|| w.last_duration_ms.map(|ms| ms / 1000));
                let act = w
                    .current_action
                    .clone()
                    .or_else(|| find_running_tool_label(&slot.transcript.entries));
                (format!("Worker [{}{role_suffix}]", w.name), st, dur, act)
            } else {
                let dur = matches!(
                    live,
                    SessionLiveStatus::Running | SessionLiveStatus::WaitingInput
                )
                .then(|| slot.last_activity_at.elapsed().as_secs());
                let act = find_running_tool_label(&slot.transcript.entries);
                (
                    format!("会话「{}」", slot.display_title()),
                    live.badge_label().to_string(),
                    dur,
                    act,
                )
            };
            ranked.push((
                live.sort_rank(),
                ParallelSlotSummary {
                    label,
                    status,
                    elapsed_secs,
                    action,
                    has_pending_permission: slot.permission.is_some(),
                },
            ));
        }

        ranked.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.label.cmp(&b.1.label)));
        ranked.into_iter().map(|(_, s)| s).collect()
    }
}

/// 从时间线末尾查找最近一条仍处于非终态的工具调用标题或名称。
///
/// 参数:
/// - `entries`: 会话时间线条目切片
///
/// 返回:
/// - 找到运行中工具时返回其紧凑标题，否则返回 `None`
fn find_running_tool_label(entries: &[Entry]) -> Option<String> {
    for entry in entries.iter().rev() {
        if let EntryKind::Tool {
            name,
            title,
            status,
            ..
        } = &entry.kind
        {
            let st = status.trim().to_ascii_lowercase();
            let is_terminal = matches!(
                st.as_str(),
                "completed" | "done" | "succeeded" | "failed" | "error" | "cancelled" | "canceled"
            );
            if !is_terminal {
                let text = if title.trim().is_empty() {
                    name.trim()
                } else {
                    title.trim()
                };
                if !text.is_empty() {
                    return Some(text.to_string());
                }
            }
        }
    }
    None
}
