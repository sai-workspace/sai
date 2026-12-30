//! 【Worker 编排】【运行时状态与只读投影】定义 `WorkerRuntime` 托管的单个 Worker 实体、
//! 挂起等待器、面向 GUI/HUD 展示的轻量详情快照以及状态汇总纯逻辑。

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use tokio::sync::oneshot;

use crate::acp::{BackendHandle, PermissionRequest};
use crate::transcript::{EntryKind, Transcript};
use crate::worker::worktree::{WorktreeHandle, collect_git_diff_summary};
use crate::worker::{WorkerPermissionPolicy, WorkerRpcResponse, WorkerSummary, worker_slot_key};

impl WorkerSummary {
    /// 【Worker 编排】【检查输入状态】根据当前摘要返回会话是否支持继续输入，忙碌时仍可编辑草稿
    pub fn is_interactive(&self) -> bool {
        !matches!(self.status.as_str(), "closed" | "disconnected")
            && !(self.oneshot && (self.turns_completed > 0 || self.status == "completed"))
    }

    /// 【Worker 编排】【区分编号】返回 target 是否为派生或纳管 Worker 的保留编号，防止已移除编号匹配到其他名称
    pub fn is_reserved_id(target: &str) -> bool {
        let key = target.trim().to_ascii_lowercase();
        key.strip_prefix("w-")
            .or_else(|| key.strip_prefix("wa-"))
            .is_some_and(|suffix| suffix.parse::<u64>().is_ok())
    }
}

/// 供 GUI 详情视图展示的单条紧凑对话/工具动态行。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct WorkerTranscriptLine {
    /// 条目角色分类（`"user"` / `"assistant"` / `"tool"` / `"thought"` / `"notice"` / `"error"`）
    pub kind: String,
    /// 可选简短标题（工具名或提示前缀）
    pub title: String,
    /// 规范化后的正文预览
    pub text: String,
    /// 工具条目的运行状态（如 `"running"` / `"completed"` / `"failed"`）
    pub status: Option<String>,
}

/// 面向前端 HUD 与 Worker 详情浮卡的完整只读快照。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct WorkerDetailSnapshot {
    /// 标准化 Worker 摘要（ID、名称、后端、状态、Worktree 与改动统计）
    pub summary: WorkerSummary,
    /// 当前是否仍在执行或建连中
    pub busy: bool,
    /// 当前挂起等待人工审批的权限请求（仅策略裁决为 `Ask` 时存在）
    pub pending_permission: Option<PermissionRequest>,
    pub config_options: Vec<crate::acp::ConfigOption>,
    /// 最近对话与工具动态记录（按时间正序，最多保留末尾 40 条）
    pub recent_lines: Vec<WorkerTranscriptLine>,
    /// 供 GUI 切换至子 Agent 视图时直接复用的完整结构化对话流快照（`Arc` 共享零拷贝传递）
    #[serde(with = "crate::transcript::worker_content")]
    pub transcript: Arc<Transcript>,
}

/// 挂起等待单个或多个 Worker 完成回合的屏障等待器。
pub(super) struct PendingWaiter {
    /// 目标 Worker ID 集合（全部进入非忙碌状态后即唤醒）
    pub targets: Vec<String>,
    /// 是否按单目标模式回传（`spawn --wait` / `send --wait`）
    pub single_target: Option<String>,
    /// 最晚截止时间戳
    pub deadline: Instant,
    /// 回复通道
    pub reply: oneshot::Sender<WorkerRpcResponse>,
}

/// 运行时内部托管的单个 Worker 完整状态。
pub(super) struct ManagedWorker {
    pub worker_id: String,
    pub slot_key: String,
    pub name: String,
    pub acp: String,
    pub acp_cmd: String,
    pub model: String,
    pub cwd: String,
    pub parent_session_id: String,
    pub session_id: Option<String>,
    pub permission: WorkerPermissionPolicy,
    pub oneshot: bool,
    pub depth: usize,
    pub role: Option<String>,
    pub group: Option<String>,
    pub scope: Option<String>,
    pub worktree: Option<WorktreeHandle>,
    pub timeout_secs: Option<u64>,
    pub status: String,
    pub busy: bool,
    pub connecting: bool,
    pub turns_completed: usize,
    pub tool_calls_count: usize,
    pub seen_tool_calls: HashSet<String>,
    pub changed_files: Vec<String>,
    pub diff_stat: Option<String>,
    pub exit_reason: Option<String>,
    pub artifact_path: Option<PathBuf>,
    pub last_reply: Option<String>,
    pub last_error: Option<String>,
    pub pending_prompt: Option<String>,
    /// 【子代理】【回合匹配】记录本次派发的编号，忽略取消后迟到的旧回合结束事件
    pub active_prompt_id: Option<u64>,
    pub pending_model: Option<String>,
    pub pending_effort: Option<String>,
    pub pending_mode: Option<String>,
    pub pending_permission: Option<PermissionRequest>,
    /// 【子任务】【审批映射】原编号可能在下一轮复用，对外仅展示本次申请的随机编号
    pub permission_source: Option<serde_json::Value>,
    pub config_options: Vec<crate::acp::ConfigOption>,
    pub turn_started_at: Option<Instant>,
    pub last_duration_ms: Option<u64>,
    pub transcript: Transcript,
    pub handle: Option<BackendHandle>,
    /// 本 Worker 自上次投影后状态或对话流是否发生变化
    pub snapshot_dirty: bool,
    /// 缓存的最近只读详情快照（未变时复用并 O(1) 共享 `Arc<Transcript>`）
    pub cached_detail: Option<WorkerDetailSnapshot>,
}

impl ManagedWorker {
    /// 构造新建 Worker 初始状态（处于 `starting` 建连态）。
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new_starting(
        worker_id: String,
        name: String,
        acp: String,
        acp_cmd: String,
        cwd: String,
        parent_session_id: String,
        permission: WorkerPermissionPolicy,
        oneshot: bool,
        depth: usize,
        role: Option<String>,
        group: Option<String>,
        scope: Option<String>,
        worktree: Option<WorktreeHandle>,
        timeout_secs: Option<u64>,
        pending_prompt: Option<String>,
        pending_model: Option<String>,
        pending_effort: Option<String>,
        pending_mode: Option<String>,
        handle: BackendHandle,
    ) -> Self {
        let slot_key = worker_slot_key(&worker_id);
        let initial_busy = pending_prompt.is_some();
        Self {
            worker_id,
            slot_key,
            name,
            acp,
            acp_cmd,
            model: pending_model.clone().unwrap_or_default(),
            cwd,
            parent_session_id,
            session_id: None,
            permission,
            oneshot,
            depth,
            role,
            group,
            scope,
            worktree,
            timeout_secs,
            status: "starting".into(),
            busy: initial_busy,
            connecting: true,
            turns_completed: 0,
            tool_calls_count: 0,
            seen_tool_calls: HashSet::new(),
            changed_files: Vec::new(),
            diff_stat: None,
            exit_reason: None,
            artifact_path: None,
            last_reply: None,
            last_error: None,
            pending_prompt,
            active_prompt_id: None,
            pending_model,
            pending_effort,
            pending_mode,
            pending_permission: None,
            permission_source: None,
            config_options: Vec::new(),
            turn_started_at: initial_busy.then(Instant::now),
            last_duration_ms: None,
            transcript: Transcript::new(),
            handle: Some(handle),
            snapshot_dirty: true,
            cached_detail: None,
        }
    }

    /// 判断该 Worker 当前是否仍存活（未关闭且持有后端句柄）。
    pub(super) fn is_alive(&self) -> bool {
        self.handle.is_some() && self.status != "closed" && self.status != "disconnected"
    }

    /// 判断该 Worker 当前是否处于可被屏障等待完成的活跃运行态。
    pub(super) fn is_in_flight(&self) -> bool {
        self.connecting || self.busy
    }

    /// 若绑定隔离 Git Worktree，刷新变更文件列表与紧凑 diff 统计。
    pub(super) fn refresh_worktree_diff(&mut self) {
        if let Some(wt) = &self.worktree {
            let diff = collect_git_diff_summary(wt);
            self.changed_files = diff.changed_files;
            self.diff_stat = diff.diff_stat;
        }
    }

    /// 生成标准化 `WorkerSummary` 结构用于工具返回、CLI 展示与状态快照。
    ///
    /// 参数:
    /// - `include_last`: 为 `true` 时携带 `last_reply`
    ///
    /// 返回:
    /// - 填充完整的 `WorkerSummary`
    pub(super) fn to_summary(&self, include_last: bool) -> WorkerSummary {
        let duration_ms = self.last_duration_ms.or_else(|| {
            self.turn_started_at
                .map(|t| t.elapsed().as_millis().min(u64::MAX as u128) as u64)
        });
        WorkerSummary {
            worker_id: self.worker_id.clone(),
            name: self.name.clone(),
            status: self.status.clone(),
            acp: self.acp.clone(),
            acp_cmd: self.acp_cmd.clone(),
            model: self.model.clone(),
            cwd: self.cwd.clone(),
            parent_session_id: self.parent_session_id.clone(),
            session_id: self.session_id.clone(),
            permission: self.permission,
            oneshot: self.oneshot,
            depth: self.depth,
            turns_completed: self.turns_completed,
            progress: crate::kernel::personal::coordinator::plan_progress(
                &self.transcript.latest_plan,
            ),
            role: self.role.clone(),
            group: self.group.clone(),
            scope: self.scope.clone(),
            worktree_branch: self.worktree.as_ref().map(|w| w.branch.clone()),
            worktree_path: self
                .worktree
                .as_ref()
                .map(|w| w.worktree_path.to_string_lossy().into_owned()),
            timeout_secs: self.timeout_secs,
            duration_ms,
            tool_calls_count: self.tool_calls_count,
            changed_files: self.changed_files.clone(),
            diff_stat: self.diff_stat.clone(),
            exit_reason: self.exit_reason.clone(),
            artifact_path: self
                .artifact_path
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned()),
            last_reply: if include_last {
                self.last_reply.clone()
            } else {
                None
            },
            last_error: self.last_error.clone(),
        }
    }

    /// 返回缓存或增量重建的只读详情快照，未发生变化的 Worker 仅 O(1) 复用 `Arc<Transcript>`。
    pub(super) fn detail_snapshot_cached(&mut self) -> WorkerDetailSnapshot {
        if self.snapshot_dirty || self.cached_detail.is_none() {
            let snap = self.to_detail_snapshot();
            self.cached_detail = Some(snap.clone());
            self.snapshot_dirty = false;
            return snap;
        }
        self.cached_detail
            .as_ref()
            .cloned()
            .unwrap_or_else(|| self.to_detail_snapshot())
    }

    /// 生成面向 GUI HUD 与详情浮卡的完整只读投影快照。
    pub(super) fn to_detail_snapshot(&self) -> WorkerDetailSnapshot {
        WorkerDetailSnapshot {
            summary: self.to_summary(true),
            busy: self.is_in_flight(),
            pending_permission: self.pending_permission.clone(),
            config_options: self.config_options.clone(),
            recent_lines: build_worker_recent_lines(&self.transcript),
            transcript: Arc::new(self.transcript.clone()),
        }
    }
}

/// 从结构化 [`Transcript`] 提取末尾最多 40 条紧凑动态行，供 Worker 详情浮卡展示。
///
/// 参数:
/// - `transcript`: 目标 Worker 或已纳管会话的对话流
///
/// 返回:
/// - 按时间正序排列的 [`WorkerTranscriptLine`] 列表
pub fn build_worker_recent_lines(transcript: &Transcript) -> Vec<WorkerTranscriptLine> {
    let mut recent_lines = Vec::new();
    for entry in transcript.entries.iter().rev() {
        if recent_lines.len() == 40 {
            break;
        }
        match &entry.kind {
            EntryKind::User { .. } => {
                recent_lines.push(WorkerTranscriptLine {
                    kind: "user".into(),
                    title: "任务指令".into(),
                    text: truncate_preview(&entry.text, 600),
                    status: None,
                });
            }
            EntryKind::Assistant { .. } => {
                if !entry.text.trim().is_empty() {
                    recent_lines.push(WorkerTranscriptLine {
                        kind: "assistant".into(),
                        title: "回复".into(),
                        text: truncate_preview(&entry.text, 1600),
                        status: None,
                    });
                }
            }
            EntryKind::Thought { .. } => {
                if !entry.text.trim().is_empty() {
                    recent_lines.push(WorkerTranscriptLine {
                        kind: "thought".into(),
                        title: "思考".into(),
                        text: truncate_preview(&entry.text, 240),
                        status: None,
                    });
                }
            }
            EntryKind::Tool {
                name,
                title,
                status,
                output,
                ..
            } => {
                let heading = if title.trim().is_empty() {
                    name.clone()
                } else {
                    title.clone()
                };
                recent_lines.push(WorkerTranscriptLine {
                    kind: "tool".into(),
                    title: heading,
                    text: truncate_preview(output, 320),
                    status: Some(status.clone()),
                });
            }
            EntryKind::Plan { items, .. } => {
                let done = items.iter().filter(|i| i.status == "completed").count();
                recent_lines.push(WorkerTranscriptLine {
                    kind: "notice".into(),
                    title: "执行计划".into(),
                    text: format!("已完成 {done}/{} 项", items.len()),
                    status: None,
                });
            }
            EntryKind::ContextCompacted => continue,
            EntryKind::Notice { is_error } => {
                recent_lines.push(WorkerTranscriptLine {
                    kind: if *is_error { "error" } else { "notice" }.into(),
                    title: if *is_error { "错误" } else { "状态" }.into(),
                    text: truncate_preview(&entry.text, 400),
                    status: None,
                });
            }
            EntryKind::GoalTurn { round, .. } => {
                recent_lines.push(WorkerTranscriptLine {
                    kind: "notice".into(),
                    title: format!("目标 · 第 {round} 轮"),
                    text: truncate_preview(&entry.text, 240),
                    status: None,
                });
            }
        }
    }
    recent_lines.reverse();
    recent_lines
}

/// 按字符上限安全截断展示文本，避免单条超长输出阻塞 GUI 排版。
fn truncate_preview(raw: &str, max_chars: usize) -> String {
    let trimmed = raw.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_string();
    }
    let head: String = trimmed.chars().take(max_chars).collect();
    format!("{head}...")
}
