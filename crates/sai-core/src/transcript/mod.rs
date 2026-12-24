//! 会话对话记录与格式化工具。

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::acp::{PlanItem, ToolDiff, ToolImage, TurnMetrics, TurnUsage};

mod changes;
mod fold;
mod context_history;
mod format;
mod live_rate;
mod metrics;
mod question;
pub mod tool_labels;
#[cfg(test)]
mod tool_labels_tests;
#[cfg(test)]
mod usage_tests;
mod tool_labels_ui;
mod tool_merge;
mod turn_fold;
mod user;
pub use context_history::{ContextHistoryPoint, MAX_CONTEXT_HISTORY_POINTS};
pub use changes::{FileChangeKind, FileChangeSummary};
pub use fold::{FoldReveal, FoldSection, ThoughtDisplay};
pub use format::{format_duration, format_short, short_id};
pub use live_rate::TokenSpeedState;
use metrics::format_turn_done_line;
pub use question::{
    QuestionAnswer, QuestionRecord, QuestionRecordItem, is_generic_elicitation_message,
    is_question_tool,
};
pub use tool_labels::{ToolLabelStyle, WorkStatusKind, is_code_mode_tool};
pub use turn_fold::TurnProcessFold;

/// 工具条目的合并状态快照（供子代理追踪器读取完整入参、输出与状态）。
#[derive(Debug, Clone)]
pub struct ToolSnapshot<'a> {
    pub entry_id: u64,
    pub name: &'a str,
    pub title: &'a str,
    pub status: &'a str,
    pub raw_input: Option<&'a Value>,
    pub output: &'a str,
}

#[derive(Debug, Clone)]
pub struct ImageChip {
    pub label: String,
    pub path: Option<String>,
    pub mime_type: Option<String>,
    pub base64_data: Option<String>,
    pub expanded: bool,
}

#[derive(Debug, Clone)]
pub enum EntryKind {
    User {
        images: Vec<ImageChip>,
        /// 是否为本轮执行期间并发插入的用户插话（steer），用于跨插话分段折叠回合过程
        steer: bool,
    },
    Thought {
        started: Instant,
        elapsed: Option<Duration>,
        display: ThoughtDisplay,
    },
    Tool {
        call_id: String,
        name: String,
        title: String,
        kind: String,
        status: String,
        raw_input: Option<Value>,
        output: String,
        diffs: Vec<ToolDiff>,
        images: Vec<ToolImage>,
        expanded: bool,
        image_collapsed: bool,
    },
    Assistant {
        done_line: Option<String>,
    },
    Plan {
        items: Vec<PlanItem>,
        expanded: bool,
    },
    Notice {
        is_error: bool,
    },
    /// 长程目标（Goal）自动续跑回合起点标记（作为独立回合边界，不被折叠吞并）。
    GoalTurn {
        round: u32,
        tokens_used: u64,
        token_budget: Option<u64>,
        time_used_seconds: u64,
    },
}

#[derive(Debug, Clone)]
pub struct Entry {
    pub id: u64,
    pub text: String,
    pub kind: EntryKind,
}

#[derive(Debug, Clone)]
pub struct Transcript {
    pub session_id: Option<String>,
    pub title: Option<String>,
    pub entries: Vec<Entry>,
    user_times: HashMap<u64, i64>,
    pub latest_plan: Vec<PlanItem>,
    pub latest_plan_entry_id: Option<u64>,
    /// 新建思考块的默认展示形态（可由 `/thought` 配置为单行收起或 3 行预览）
    pub default_thought_display: ThoughtDisplay,
    /// 新建待办卡片的默认展开状态（默认 `false`，即单行收起）
    pub default_plan_expanded: bool,
    pub context_used: u64,
    pub context_window: u64,
    /// 每次请求后的上下文占用与窗口容量趋势历史
    pub context_history: Vec<ContextHistoryPoint>,
    pub total_input: u64,
    pub total_output: u64,
    pub total_cached_read: u64,
    /// 当前回合通过逐请求事件已经累加的用量，用于在回合结束结算时避免重复累计
    turn_request_usage: TurnUsage,
    pub turn_started: Option<Instant>,
    pub turn_first_token: Option<Instant>,
    /// 当前回合最近测速值与上一回合最终测速值分离保存。
    pub last_turn_speed: Option<f64>,
    turn_stream_chunks: usize,
    live_rate: live_rate::LiveRate,
    fold_reveals: HashMap<(u64, FoldSection), FoldReveal>,
    full_file_reads: HashSet<u64>,
    expanded_read_groups: HashSet<u64>,
    /// 已完成回合的“最后一条非空助手正文之前”折叠状态（键为最终助手条目 ID，值为是否折叠）
    turn_process_folds: HashMap<u64, bool>,
    /// 当前会话已缓存的文件改动汇总（仅在工具写入 diffs 或变更状态时更新，渲染期零开销）
    file_changes: Vec<FileChangeSummary>,
    /// 各已完成回合的耗时记录（键为该轮最终助手正文条目 ID，供 `worked 22s` 折叠条展示）
    pub turn_elapsed: HashMap<u64, Duration>,
    /// 已完成最终答复的回合最终助手正文条目 ID 集合（含实时结束与历史恢复回合）
    pub completed_turns: HashSet<u64>,
    /// 已完成回合的结构化统计，键为最终助手正文或收尾占位条目 ID。
    pub turn_metrics: HashMap<u64, TurnMetrics>,
    pending_turn_metrics: Option<TurnMetrics>,
    pub(crate) question_records: HashMap<u64, QuestionRecord>,
    /// 正在流式准备参数、尚未进入时间线工具卡片的调用：`call_id -> name`。
    preparing_tools: HashMap<String, String>,
    next_id: u64,
}

impl Default for Transcript {
    fn default() -> Self {
        Self::new()
    }
}

impl Transcript {
    pub fn new() -> Self {
        Self {
            session_id: None,
            title: None,
            entries: Vec::new(),
            user_times: HashMap::new(),
            latest_plan: Vec::new(),
            latest_plan_entry_id: None,
            default_thought_display: ThoughtDisplay::Preview,
            default_plan_expanded: false,
            context_used: 0,
            context_window: 0,
            context_history: Vec::new(),
            total_input: 0,
            total_output: 0,
            total_cached_read: 0,
            turn_request_usage: TurnUsage::default(),
            turn_started: None,
            turn_first_token: None,
            last_turn_speed: None,
            turn_stream_chunks: 0,
            live_rate: Default::default(),
            fold_reveals: HashMap::new(),
            full_file_reads: HashSet::new(),
            expanded_read_groups: HashSet::new(),
            turn_process_folds: HashMap::new(),
            file_changes: Vec::new(),
            turn_elapsed: HashMap::new(),
            completed_turns: HashSet::new(),
            turn_metrics: HashMap::new(),
            pending_turn_metrics: None,
            question_records: HashMap::new(),
            preparing_tools: HashMap::new(),
            next_id: 1,
        }
    }

    #[allow(dead_code)]
    pub fn clear(&mut self) {
        self.entries.clear();
        self.user_times.clear();
        self.latest_plan.clear();
        self.latest_plan_entry_id = None;
        self.title = None;
        self.context_used = 0;
        self.context_history.clear();
        self.total_input = 0;
        self.total_output = 0;
        self.total_cached_read = 0;
        self.turn_request_usage = TurnUsage::default();
        self.turn_started = None;
        self.turn_first_token = None;
        self.last_turn_speed = None;
        self.turn_stream_chunks = 0;
        self.live_rate = Default::default();
        self.fold_reveals.clear();
        self.full_file_reads.clear();
        self.expanded_read_groups.clear();
        self.turn_process_folds.clear();
        self.file_changes.clear();
        self.turn_elapsed.clear();
        self.completed_turns.clear();
        self.turn_metrics.clear();
        self.pending_turn_metrics = None;
        self.question_records.clear();
        self.preparing_tools.clear();
    }

    /// 标记新回合开始，重置首字延迟与流式输出块计数。
    pub fn begin_turn(&mut self) {
        if let Some(rate) = self.live_rate.last_valid_rate() {
            self.last_turn_speed = Some(rate);
        }
        self.turn_started = Some(Instant::now());
        self.live_rate = Default::default();
        self.turn_first_token = None;
        self.turn_stream_chunks = 0;
        self.turn_request_usage = TurnUsage::default();
        self.preparing_tools.clear();
    }

    /// 【会话】【逐请求用量】将单次模型请求的用量即时累加到会话累计统计，并登记本回合已应用部分。
    ///
    /// 参数:
    /// - `usage`: 单次模型请求返回的用量快照
    pub fn apply_request_usage(&mut self, usage: &TurnUsage) {
        self.add_usage_totals(usage);
        self.turn_request_usage.accumulate(usage);
    }

    /// 【会话】【累计用量】把用量快照累加到会话级输入、输出与缓存读取合计。
    ///
    /// 参数:
    /// - `usage`: 待累加的用量快照
    fn add_usage_totals(&mut self, usage: &TurnUsage) {
        self.total_input = self.total_input.saturating_add(usage.input_tokens);
        self.total_output = self.total_output.saturating_add(usage.output_tokens);
        self.total_cached_read = self
            .total_cached_read
            .saturating_add(usage.cached_read_tokens);
    }

    /// 记录当前活跃回合首个模型输出到达时刻并累计流式输出块数。
    fn note_turn_token(&mut self) {
        if self.turn_started.is_some() {
            self.turn_first_token.get_or_insert_with(Instant::now);
            self.turn_stream_chunks = self.turn_stream_chunks.saturating_add(1);
        }
    }

    fn alloc_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    pub fn append_thought(&mut self, chunk: &str) {
        if chunk.is_empty() {
            return;
        }
        self.note_text_chunk(chunk);
        if let Some(last) = self.entries.last_mut()
            && let EntryKind::Thought { elapsed, .. } = &mut last.kind
            && elapsed.is_none()
        {
            last.text.push_str(chunk);
            return;
        }
        // 避免模型/ACP 后端在收尾阶段补发纯空白思考增量时凭空新建空白思考块，破坏回合末尾锚点
        if chunk.trim().is_empty() {
            return;
        }
        let id = self.alloc_id();
        self.entries.push(Entry {
            id,
            text: chunk.to_string(),
            kind: EntryKind::Thought {
                started: Instant::now(),
                elapsed: None,
                display: self.default_thought_display,
            },
        });
    }

    pub fn finish_open_thoughts(&mut self) {
        for e in self.entries.iter_mut().rev() {
            if let EntryKind::Thought {
                started, elapsed, ..
            } = &mut e.kind
                && elapsed.is_none()
            {
                *elapsed = Some(started.elapsed());
            }
        }
    }

    /// 标记模型已开始准备一个工具调用（参数尚在流式生成、未产生时间线卡片），并关闭未结束思考块。
    pub fn mark_tool_call_preparing(&mut self, call_id: &str, name: &str) {
        let call_id = call_id.trim();
        if call_id.is_empty() {
            return;
        }
        if !self.preparing_tools.contains_key(call_id) {
            self.finish_open_thoughts();
            self.preparing_tools
                .insert(call_id.to_string(), name.trim().to_string());
        } else if let Some(existing) = self.preparing_tools.get_mut(call_id)
            && existing.trim().is_empty()
            && !name.trim().is_empty()
        {
            *existing = name.trim().to_string();
        }
    }

    /// 返回当前是否有正在流式准备参数的工具调用。
    pub fn is_preparing_tool_call(&self) -> bool {
        !self.preparing_tools.is_empty()
    }

    /// 清除全部工具准备态（用于错误收尾、断连或回合结束）。
    pub fn clear_preparing_tool_calls(&mut self) {
        self.preparing_tools.clear();
    }

    pub fn append_assistant(&mut self, chunk: &str) {
        if chunk.is_empty() {
            return;
        }
        self.note_text_chunk(chunk);
        self.finish_open_thoughts();
        if let Some(last) = self.entries.last_mut()
            && let EntryKind::Assistant { done_line } = &last.kind
            && done_line.is_none()
        {
            last.text.push_str(chunk);
            return;
        }
        if chunk.trim().is_empty() {
            return;
        }
        let id = self.alloc_id();
        self.entries.push(Entry {
            id,
            text: chunk.to_string(),
            kind: EntryKind::Assistant { done_line: None },
        });
    }

    /// 向指定工具条目追加解析出的图片附件（自动去重）。
    ///
    /// 参数:
    /// - `entry_id`: 目标工具条目 ID
    /// - `new_images`: 新增图片附件列表
    pub fn attach_tool_images(&mut self, entry_id: u64, new_images: Vec<ToolImage>) {
        if new_images.is_empty() {
            return;
        }
        if let Some(entry) = self.entries.iter_mut().rev().find(|e| e.id == entry_id)
            && let EntryKind::Tool { images, .. } = &mut entry.kind
        {
            for img in new_images {
                if !images.contains(&img) {
                    images.push(img);
                }
            }
        }
    }

    /// 更新当前会话的任务清单：同步持久化最新状态，并在当前回合内原地更新已有任务卡片避免刷屏。
    ///
    /// 参数:
    /// - `items`: 最新的完整任务步骤列表
    pub fn update_plan(&mut self, items: Vec<PlanItem>) {
        self.latest_plan = items.clone();
        if items.is_empty() {
            self.latest_plan_entry_id = None;
            // 1. 收到空任务清单时同步移除当前回合已有的任务卡片，避免正文与底栏状态不一致
            let mut remove_idx = None;
            for (idx, e) in self.entries.iter().enumerate().rev() {
                if e.kind.is_turn_start() {
                    break;
                }
                if matches!(e.kind, EntryKind::Plan { .. }) {
                    remove_idx = Some(idx);
                    break;
                }
            }
            if let Some(idx) = remove_idx {
                self.entries.remove(idx);
            }
            return;
        }
        // 2. 若当前回合（最近一条用户消息或 Goal 回合起点之后）已存在任务卡片，则原地更新内容，不重复堆叠多张清单
        for e in self.entries.iter_mut().rev() {
            if e.kind.is_turn_start() {
                break;
            }
            if let EntryKind::Plan {
                items: existing, ..
            } = &mut e.kind
            {
                *existing = items;
                self.latest_plan_entry_id = Some(e.id);
                return;
            }
        }
        // 3. 当前回合首次出现任务清单时新建单行折叠卡片（完整清单固定展示在底部任务栏）
        let id = self.alloc_id();
        self.latest_plan_entry_id = Some(id);
        self.entries.push(Entry {
            id,
            text: String::new(),
            kind: EntryKind::Plan {
                items,
                expanded: self.default_plan_expanded,
            },
        });
    }

    pub fn push_notice(&mut self, text: impl Into<String>, is_error: bool) {
        let id = self.alloc_id();
        self.entries.push(Entry {
            id,
            text: text.into(),
            kind: EntryKind::Notice { is_error },
        });
    }

    pub fn finish_turn(&mut self, model_label: &str, stop_reason: &str, usage: Option<&TurnUsage>) {
        self.finish_open_thoughts();
        self.preparing_tools.clear();
        let finished_at = Instant::now();
        let persisted_metrics = self.pending_turn_metrics.take();
        if let Some(rate) = self.live_rate.last_valid_rate() {
            self.last_turn_speed = Some(rate);
        }
        let started = self.turn_started.take();
        let first_token = self.turn_first_token.take();
        let stream_chunks = std::mem::take(&mut self.turn_stream_chunks);
        let elapsed = persisted_metrics
            .as_ref()
            .map(|m| Duration::from_millis(m.elapsed_ms))
            .unwrap_or_else(|| {
                started
                    .map(|t| finished_at.saturating_duration_since(t))
                    .unwrap_or_default()
            });
        let ttft = persisted_metrics
            .as_ref()
            .and_then(|m| m.ttft_ms.map(Duration::from_millis))
            .or_else(|| {
                started
                    .zip(first_token)
                    .map(|(s, f)| f.saturating_duration_since(s))
            });

        if let Some(u) = usage {
            let remaining = u.saturating_sub(&self.turn_request_usage);
            self.add_usage_totals(&remaining);
        }
        self.turn_request_usage = TurnUsage::default();

        let meta = format_turn_done_line(
            model_label,
            stop_reason,
            usage,
            persisted_metrics.as_ref(),
            elapsed,
            ttft,
            stream_chunks,
            self.context_used,
        );
        // 0. 定位本轮未闭合区间起点（紧接上一轮 done_line 之后），确保并发插话拆分的多段过程一并收起
        let mut turn_span_start = self.entries.len();
        while turn_span_start > 0 {
            if matches!(
                self.entries[turn_span_start - 1].kind,
                EntryKind::Assistant { done_line: Some(_) }
            ) {
                break;
            }
            turn_span_start -= 1;
        }

        // 1. 末条为未关闭的助手回答时直接附着轮次结束行，并在存在最终正文时自动折叠其前置过程与登记耗时
        if let Some(last) = self.entries.last_mut()
            && let EntryKind::Assistant { done_line } = &mut last.kind
            && done_line.is_none()
        {
            let last_id = last.id;
            let has_prose = !last.text.trim().is_empty();
            *done_line = Some(meta);
            let end_idx = self.entries.len();
            self.collapse_unclosed_turn_segments(turn_span_start, end_idx, stop_reason);
            if stop_reason != "cancelled" && has_prose {
                self.record_completed_turn(last_id, elapsed);
            }
            if let Some(metrics) = persisted_metrics {
                self.turn_metrics.insert(last_id, metrics);
            }
            return;
        }
        // 2. 本轮以工具/计划/思考结尾或被中断时，追加独立的轮次结束行，避免 ▣ 汇总丢失
        let pre_done_len = self.entries.len();
        let has_turn_output = self
            .entries
            .iter()
            .rev()
            .take_while(|e| !e.kind.is_turn_start())
            .any(|e| {
                !matches!(
                    &e.kind,
                    EntryKind::Assistant { done_line: Some(_) } if e.text.trim().is_empty()
                )
            });
        if has_turn_output || stop_reason == "cancelled" {
            self.collapse_unclosed_turn_segments(turn_span_start, pre_done_len, stop_reason);
            if stop_reason != "cancelled" {
                self.record_latest_turn_completed(elapsed);
            }
            let id = self.alloc_id();
            self.entries.push(Entry {
                id,
                text: String::new(),
                kind: EntryKind::Assistant {
                    done_line: Some(meta),
                },
            });
            if let Some(metrics) = persisted_metrics {
                self.turn_metrics.insert(id, metrics);
            }
        }
    }

    /// 显式设置思考或工具条目的展开状态（侧栏点击子代理自动展开时使用）。
    ///
    /// 参数:
    /// - `id`: 时间线条目 ID
    /// - `expand`: 目标展开状态
    ///
    /// 返回:
    /// - 找到并更新目标条目时返回 `true`
    pub fn set_entry_expanded(&mut self, id: u64, expand: bool) -> bool {
        let mut matched = false;
        for e in &mut self.entries {
            if e.id == id {
                match &mut e.kind {
                    EntryKind::Thought { display, .. } => {
                        *display = if expand {
                            ThoughtDisplay::Expanded
                        } else {
                            ThoughtDisplay::Collapsed
                        };
                        matched = true;
                    }
                    EntryKind::Plan { expanded, .. } => {
                        *expanded = expand;
                        matched = true;
                    }
                    EntryKind::Tool {
                        expanded,
                        image_collapsed,
                        ..
                    } => {
                        *expanded = expand;
                        *image_collapsed = !expand;
                        matched = true;
                    }
                    EntryKind::User { .. } => {
                        matched = true;
                        if expand {
                            self.reveal_fold(id, FoldSection::UserText, true);
                        }
                    }
                    _ => {}
                }
                break;
            }
        }
        if matched {
            if expand {
                self.expand_turn_containing_entry(id);
            } else {
                self.reset_entry_reveals(id);
            }
        }
        matched
    }

    /// 提取当前回合的最后一条非空助手正文（用于回合结束后向微信推送最终答复）。
    ///
    /// 返回:
    /// - 命中时返回 `Some((entry_id, text))`，无正文时返回 `None`
    pub fn last_turn_final_assistant_text(&self) -> Option<(u64, String)> {
        format::last_turn_final_assistant_text(&self.entries)
    }

    pub fn toggle_entry(&mut self, id: u64) -> bool {
        let mut collapsed = false;
        let mut matched = false;
        for e in &mut self.entries {
            if e.id == id {
                match &mut e.kind {
                    EntryKind::Thought { display, .. } => {
                        // 常态 3 行预览或展开态点击即完全收起为单行；单行收起态点击恢复常态 3 行预览
                        *display = match *display {
                            ThoughtDisplay::Collapsed => ThoughtDisplay::Preview,
                            ThoughtDisplay::Preview | ThoughtDisplay::Expanded => {
                                ThoughtDisplay::Collapsed
                            }
                        };
                        collapsed = *display == ThoughtDisplay::Collapsed;
                        matched = true;
                        break;
                    }
                    EntryKind::Tool { expanded, .. } => {
                        *expanded = !*expanded;
                        collapsed = !*expanded;
                        matched = true;
                        break;
                    }
                    EntryKind::Plan { expanded, .. } => {
                        *expanded = !*expanded;
                        collapsed = !*expanded;
                        matched = true;
                        break;
                    }
                    _ => {}
                }
            }
        }
        if collapsed {
            self.reset_entry_reveals(id);
        }
        matched
    }

    /// 整条切换指定用户消息下全部附加小图的展开/收起状态（任意一张展开则全部收起，否则全部展开）。
    ///
    /// 参数:
    /// - `entry_id`: 用户消息条目 ID
    ///
    /// 返回:
    /// - 找到对应用户消息且存在图片时返回 `true`，否则返回 `false`
    pub fn toggle_user_images_all(&mut self, entry_id: u64) -> bool {
        for e in &mut self.entries {
            if e.id == entry_id {
                if let EntryKind::User { images, .. } = &mut e.kind
                    && !images.is_empty()
                {
                    let next = !images.iter().any(|img| img.expanded);
                    for img in images.iter_mut() {
                        img.expanded = next;
                    }
                    return true;
                }
                break;
            }
        }
        false
    }

    /// 读取指定用户消息中的第 `image_index` 张图片芯片（供鼠标点击用外部看图器打开）。
    ///
    /// 参数:
    /// - `entry_id`: 用户消息条目 ID
    /// - `image_index`: 图片下标
    ///
    /// 返回:
    /// - 命中时返回 `Some(&ImageChip)`，否则返回 `None`
    pub fn user_image_chip(&self, entry_id: u64, image_index: usize) -> Option<&ImageChip> {
        self.entries.iter().find_map(|e| {
            if e.id == entry_id
                && let EntryKind::User { images, .. } = &e.kind
            {
                images.get(image_index)
            } else {
                None
            }
        })
    }

    /// 批量设置默认及当前会话所有思考块的展示形态（供 `/thought` 即时生效）。
    ///
    /// 参数:
    /// - `display`: 目标思考展示形态（单行收起 / 3 行预览 / 全部展开）
    pub fn apply_thought_display_all(&mut self, display: ThoughtDisplay) {
        self.default_thought_display = display;
        for e in &mut self.entries {
            if let EntryKind::Thought { display: cur, .. } = &mut e.kind {
                *cur = display;
                if display == ThoughtDisplay::Collapsed {
                    self.fold_reveals.retain(|(id, _), _| *id != e.id);
                }
            }
        }
    }

    /// 批量设置默认及当前会话待办卡片的展开状态（供 `/todos` 即时生效）。
    ///
    /// 参数:
    /// - `expanded`: 是否展开待办列表（`false` 表示收起为单行）
    pub fn apply_plan_expanded_all(&mut self, expanded: bool) {
        self.default_plan_expanded = expanded;
        for e in &mut self.entries {
            if let EntryKind::Plan { expanded: cur, .. } = &mut e.kind {
                *cur = expanded;
            }
        }
    }

    /// 判断以 `group_id` 为首条的连续读取探索组是否已展开为逐条 `读取 ...` 明细。
    pub fn is_read_group_expanded(&self, group_id: u64) -> bool {
        self.expanded_read_groups.contains(&group_id)
    }

    /// 切换指定连续读取探索组的展开/收起状态。
    pub fn toggle_read_group(&mut self, group_id: u64) -> bool {
        if !self.expanded_read_groups.remove(&group_id) {
            self.expanded_read_groups.insert(group_id);
        }
        true
    }

    pub fn toggle_all_details(&mut self, expand: bool) {
        self.fold_reveals.clear();
        self.full_file_reads.clear();
        self.expanded_read_groups.clear();
        for collapsed in self.turn_process_folds.values_mut() {
            *collapsed = !expand;
        }
        for e in &mut self.entries {
            match &mut e.kind {
                EntryKind::Thought { display, .. } => {
                    *display = if expand {
                        ThoughtDisplay::Expanded
                    } else {
                        ThoughtDisplay::Collapsed
                    };
                }
                EntryKind::Tool {
                    expanded,
                    image_collapsed,
                    ..
                } => {
                    *expanded = expand;
                    *image_collapsed = !expand;
                    if expand {
                        self.expanded_read_groups.insert(e.id);
                    }
                }
                EntryKind::User { images, .. } => {
                    for img in images {
                        img.expanded = expand;
                    }
                }
                _ => {}
            }
        }
    }

    pub fn nth_assistant_text(&self, n: usize) -> Option<&str> {
        self.entries
            .iter()
            .rev()
            .filter(|e| matches!(e.kind, EntryKind::Assistant { .. }) && !e.text.trim().is_empty())
            .nth(n.saturating_sub(1))
            .map(|e| e.text.as_str())
    }

    pub fn full_conversation_markdown(&self) -> String {
        format::export_conversation_markdown(&self.entries)
    }

    pub fn user_prompts(&self, limit: usize) -> Vec<(u64, String)> {
        format::collect_user_prompts(&self.entries, limit)
    }
}
