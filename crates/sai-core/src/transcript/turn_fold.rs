//! 【对话记录】【回合过程折叠】负责识别已完成回合中“最后一条非空助手正文之前”的过程条目区间，
//! 并维护各回合的折叠/展开状态（支持回合完成自动收起、历史回放批量折叠、单轮点击切换与侧栏跳转自动展开）。

use std::collections::HashMap;

use super::{Entry, EntryKind, Transcript};

impl EntryKind {
    /// 判断条目是否为新一轮对话/推进的边界起点（普通用户提问或 Goal 自动续跑回合起点）。
    pub const fn is_turn_start(&self) -> bool {
        matches!(self, Self::User { .. } | Self::GoalTurn { .. })
    }
}

/// 单轮已完成对话中“最后一条助手正文之前”的过程折叠区间描述。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TurnProcessFold {
    /// 折叠过程起始条目下标（含），紧跟本轮用户消息或上一轮结束边界之后
    pub start_idx: usize,
    /// 折叠过程结束条目下标（不含），即本轮最终非空助手正文的下标
    pub anchor_idx: usize,
    /// 本轮最终非空助手正文条目的稳定 ID（同时作为折叠状态键）
    pub anchor_id: u64,
    /// 当前是否处于折叠态（`true` 折叠为单行摘要，`false` 展开并显示顶/底收起条）
    pub collapsed: bool,
}

/// 【对话记录】【解析过程区间】给定最终助手正文下标，向前定位同一回合的过程条目起始下标。
///
/// 规则：
/// - 仅当 `entries[anchor_idx]` 为非空 `EntryKind::Assistant` 时有效；
/// - 向前扫描至最近的 `User`、上一轮带 `done_line` 的 `Assistant` 或已有折叠锚点即止，确保多轮互不越界；
/// - 跳过边界处紧邻的前导 `Notice`（如上一轮结束后用户执行斜杠命令产生的提示），避免误吞非本轮输出；
/// - 仅当区间至少包含 1 条过程条目（`start_idx < anchor_idx`）时返回 `Some(start_idx)`。
///
/// 参数:
/// - `entries`: 当前会话时间线条目切片
/// - `existing_folds`: 已记录的回合折叠状态映射（用于防止跨过历史回放锚点）
/// - `anchor_idx`: 候选最终非空助手正文在 `entries` 中的下标
///
/// 返回:
/// - 存在可折叠过程区间时返回 `Some(start_idx)`，否则返回 `None`
pub(crate) fn resolve_turn_process_start(
    entries: &[Entry],
    existing_folds: &HashMap<u64, bool>,
    anchor_idx: usize,
) -> Option<usize> {
    let anchor = entries.get(anchor_idx)?;
    if !matches!(anchor.kind, EntryKind::Assistant { .. }) || anchor.text.trim().is_empty() {
        return None;
    }

    // 1. 向前搜索本轮起始边界，遇到用户消息、上一轮收尾标记或已有折叠锚点即停止
    let mut start = anchor_idx;
    while start > 0 {
        let prev = &entries[start - 1];
        if prev.kind.is_turn_start()
            || matches!(prev.kind, EntryKind::Assistant { done_line: Some(_) })
            || existing_folds.contains_key(&prev.id)
        {
            break;
        }
        start -= 1;
    }

    // 2. 剔除边界后紧邻的前导 Notice（例如斜杠命令输出），仅折叠本轮实际执行过程
    while start < anchor_idx && matches!(entries[start].kind, EntryKind::Notice { .. }) {
        start += 1;
    }

    (start < anchor_idx).then_some(start)
}

impl Transcript {
    /// 追加一条长程目标（Goal）自动续跑回合起点标记（作为独立回合边界，永不被折叠吞并）。
    ///
    /// 参数:
    /// - `round`: 当前目标的 1-based 自动续跑轮次号
    /// - `objective`: 当前目标正文摘要
    /// - `tokens_used`: 本轮开始前该目标累计已消耗 Token 数
    /// - `token_budget`: 可选的 Token 预算上限
    /// - `time_used_seconds`: 本轮开始前该目标累计推进耗时（秒）
    ///
    /// 返回:
    /// - 新建条目的唯一 ID
    pub fn push_goal_turn(
        &mut self,
        round: u32,
        objective: impl Into<String>,
        tokens_used: u64,
        token_budget: Option<u64>,
        time_used_seconds: u64,
    ) -> u64 {
        self.finish_open_thoughts();
        let id = self.alloc_id();
        self.entries.push(Entry {
            id,
            text: objective.into(),
            kind: EntryKind::GoalTurn {
                round: round.max(1),
                tokens_used,
                token_budget,
                time_used_seconds,
            },
        });
        id
    }

    /// 【对话记录】【回合收尾折叠】在当前回合正常完成并产出最终非空助手正文后，自动折叠其前置全部过程条目。
    ///
    /// 参数:
    /// - `anchor_idx`: 本轮最终非空助手正文在 `entries` 中的下标
    /// - `stop_reason`: 回合结束原因（`cancelled` / `error` 时不自动折叠，便于排查异常）
    pub(crate) fn collapse_turn_before_anchor(&mut self, anchor_idx: usize, stop_reason: &str) {
        if matches!(stop_reason, "cancelled" | "error") {
            return;
        }
        let Some(anchor) = self.entries.get(anchor_idx) else {
            return;
        };
        let anchor_id = anchor.id;
        // 1. 先移除自身键再校验区间，确保重复调用时不会误把自己当成边界
        let prev_state = self.turn_process_folds.remove(&anchor_id);
        if resolve_turn_process_start(&self.entries, &self.turn_process_folds, anchor_idx).is_some()
        {
            self.turn_process_folds.insert(anchor_id, prev_state.unwrap_or(true));
        }
    }

    /// 【对话记录】【回放批量折叠】在加载历史会话或切换 `/tree` 分支回放后，折叠每个已完成回合的最终正文前置过程。
    ///
    /// 规则：按 `EntryKind::User` 划分各历史回合，仅当回合末尾最后一个非空条目为 `EntryKind::Assistant`
    /// 且其前方存在至少 1 条过程条目时自动收起。
    pub fn collapse_completed_turns(&mut self) {
        self.turn_process_folds.clear();
        let len = self.entries.len();
        let mut seg_start = 0usize;

        while seg_start < len {
            if self.entries[seg_start].kind.is_turn_start() {
                seg_start += 1;
                continue;
            }
            // 1. 找到当前分段结束位置（下一条 User / GoalTurn 或数组末尾）
            let mut seg_end = seg_start;
            while seg_end < len && !self.entries[seg_end].kind.is_turn_start() {
                seg_end += 1;
            }

            // 2. 定位分段内最后一条有效非空条目（忽略仅含 done_line 的空占位助手条目）
            let last_meaningful = (seg_start..seg_end).rev().find(|&i| {
                let e = &self.entries[i];
                !matches!(
                    &e.kind,
                    EntryKind::Assistant { done_line: Some(_) } if e.text.trim().is_empty()
                )
            });

            if let Some(anchor_idx) = last_meaningful
                && matches!(self.entries[anchor_idx].kind, EntryKind::Assistant { .. })
                && !self.entries[anchor_idx].text.trim().is_empty()
                && resolve_turn_process_start(&self.entries, &self.turn_process_folds, anchor_idx)
                    .is_some()
            {
                let anchor_id = self.entries[anchor_idx].id;
                self.turn_process_folds.insert(anchor_id, true);
            }

            seg_start = seg_end;
        }
    }

    /// 【对话记录】【收集折叠区间】计算当前时间线中全部有效的回合过程折叠区间（按条目顺序排列且互不重叠）。
    ///
    /// 返回:
    /// - 所有有效 `TurnProcessFold` 区间列表
    pub fn active_turn_folds(&self) -> Vec<TurnProcessFold> {
        if self.turn_process_folds.is_empty() {
            return Vec::new();
        }
        let mut result = Vec::with_capacity(self.turn_process_folds.len());
        let mut last_end = 0usize;
        for (anchor_idx, entry) in self.entries.iter().enumerate() {
            let Some(&collapsed) = self.turn_process_folds.get(&entry.id) else {
                continue;
            };
            let Some(mut start_idx) =
                resolve_turn_process_start(&self.entries, &self.turn_process_folds, anchor_idx)
            else {
                continue;
            };
            if start_idx < last_end {
                start_idx = last_end;
            }
            if start_idx < anchor_idx {
                result.push(TurnProcessFold {
                    start_idx,
                    anchor_idx,
                    anchor_id: entry.id,
                    collapsed,
                });
                last_end = anchor_idx + 1;
            }
        }
        result
    }

    /// 切换指定回合过程折叠块的收起/展开状态。
    ///
    /// 参数:
    /// - `anchor_id`: 目标回合最终助手正文条目的 ID
    ///
    /// 返回:
    /// - 命中并翻转状态时返回 `true`，否则返回 `false`
    pub fn toggle_turn_fold(&mut self, anchor_id: u64) -> bool {
        if let Some(collapsed) = self.turn_process_folds.get_mut(&anchor_id) {
            *collapsed = !*collapsed;
            return true;
        }
        false
    }

    /// 查询指定最终助手正文条目对应的前置过程当前是否处于折叠态。
    ///
    /// 参数:
    /// - `anchor_id`: 目标回合最终助手正文条目的 ID
    ///
    /// 返回:
    /// - 已登记且处于收起态时返回 `true`
    pub fn is_turn_fold_collapsed(&self, anchor_id: u64) -> bool {
        self.turn_process_folds.get(&anchor_id).copied().unwrap_or(false)
    }

    /// 将当前会话所有已登记的回合过程折叠块统一设为展开态（保留可再次点击收起的控制条）。
    pub fn expand_all_turn_folds(&mut self) {
        for collapsed in self.turn_process_folds.values_mut() {
            *collapsed = false;
        }
    }

    /// 【对话记录】【包含条目自动展开】若目标条目位于某个已折叠回合过程中，自动展开该回合以便定位展示。
    ///
    /// 参数:
    /// - `entry_id`: 需展示的目标时间线条目 ID（如侧栏点击待办/子代理/后台任务）
    ///
    /// 返回:
    /// - 实际展开了所属回合时返回 `true`
    pub fn expand_turn_containing_entry(&mut self, entry_id: u64) -> bool {
        if self.turn_process_folds.is_empty() {
            return false;
        }
        let Some(target_idx) = self.entries.iter().position(|e| e.id == entry_id) else {
            return false;
        };
        let target_anchor = self
            .active_turn_folds()
            .into_iter()
            .find(|fold| fold.collapsed && target_idx >= fold.start_idx && target_idx < fold.anchor_idx)
            .map(|fold| fold.anchor_id);
        if let Some(anchor_id) = target_anchor
            && let Some(collapsed) = self.turn_process_folds.get_mut(&anchor_id)
        {
            *collapsed = false;
            return true;
        }
        false
    }
}
