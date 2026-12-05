//! 【内置内核】【后台任务托管与管理工具】托管显式后台或超时自动转后台的 Shell 子进程，
//! 保留流式落盘日志、支持 `list`/`status`/`wait`/`stop` 管理、完成时闭合前端 `BackgroundTracker`
//! 并主动唤醒空闲会话，且在会话关闭或内核退出时强杀整棵进程树杜绝孤儿进程。

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

use crate::acp::{AcpEvent, SessionUpdate};

use super::shell::{decode_shell_output, kill_process_tree};
use super::truncate::{DEFAULT_MAX_BYTES, DEFAULT_MAX_LINES, RollingOutputCapture, format_size};
use super::{BoxFuture, KernelTool, ToolContext, ToolOutput, ToolRisk};

/// 历史已完成后台任务的最大内存保留条数（防止长会话无限堆积）。
const MAX_FINISHED_HISTORY: usize = 64;

/// 后台任务生命周期状态。
#[derive(Debug, Clone, PartialEq)]
pub enum BackgroundTaskStatus {
    Running,
    Completed { exit_code: i32 },
    Failed { exit_code: i32 },
    TimedOut { secs: f64 },
    Stopped,
}

impl BackgroundTaskStatus {
    /// 返回状态简短英文标识。
    pub fn as_label(&self) -> String {
        match self {
            Self::Running => "running".into(),
            Self::Completed { exit_code } => format!("completed (exit {exit_code})"),
            Self::Failed { exit_code } => format!("failed (exit {exit_code})"),
            Self::TimedOut { secs } => format!("timed_out ({secs:.1}s)"),
            Self::Stopped => "stopped".into(),
        }
    }

    /// 映射为前端 ACP `ToolCallUpdate.status`。
    pub const fn acp_status(&self) -> &'static str {
        match self {
            Self::Running => "in_progress",
            Self::Completed { .. } => "completed",
            Self::Failed { .. } | Self::TimedOut { .. } => "failed",
            Self::Stopped => "cancelled",
        }
    }

    /// 是否已到达终态。
    pub const fn is_terminal(&self) -> bool {
        !matches!(self, Self::Running)
    }

    /// 是否属于异常失败终态（非零退出或超时）。
    pub const fn is_failure(&self) -> bool {
        matches!(self, Self::Failed { .. } | Self::TimedOut { .. })
    }
}

/// 后台任务结束时发往内核主调度循环的唤醒事件。
#[derive(Debug, Clone)]
pub struct BackgroundTaskCompleted {
    pub session_id: String,
    pub task_id: String,
    pub command: String,
    pub is_daemon: bool,
    pub status: BackgroundTaskStatus,
    pub elapsed: Duration,
    pub log_path: Option<PathBuf>,
    pub tail_output: String,
}

impl BackgroundTaskCompleted {
    /// 渲染为注入给模型的结构化完成通知文本。
    pub fn format_wakeup_prompt(&self) -> String {
        let mut out = format!(
            "[后台任务完成通知]\n- task_id: {}\n- 状态: {}\n- 耗时: {:.1}s\n- 命令: {}",
            self.task_id,
            self.status.as_label(),
            self.elapsed.as_secs_f64(),
            self.command
        );
        if self.is_daemon {
            out.push_str("\n- 类型: daemon（守护进程意外退出）");
        }
        if let Some(p) = &self.log_path {
            out.push_str(&format!("\n- 完整日志: {}", p.display()));
        }
        if self.tail_output.trim().is_empty() {
            out.push_str("\n\n(no output)");
        } else {
            out.push_str(&format!("\n\n最近输出：\n{}", self.tail_output));
        }
        out.push_str("\n\n请基于上述后台任务结果继续推进或简洁向用户汇报。");
        out
    }
}

/// 移交正在运行的 `bash` 子进程所需的全部上下文负载。
pub struct AdoptRunningCommand {
    pub session_id: String,
    pub call_id: String,
    pub command: String,
    pub title: String,
    pub cwd: PathBuf,
    pub is_daemon: bool,
    pub started_at: Instant,
    pub child: tokio::process::Child,
    pub pid: Option<u32>,
    pub out_task: Option<JoinHandle<()>>,
    pub err_task: Option<JoinHandle<()>>,
    pub capture: Arc<Mutex<RollingOutputCapture>>,
    pub pending_delta: Arc<Mutex<String>>,
    pub on_output_delta: Arc<dyn Fn(String) + Send + Sync>,
    pub remaining_timeout: Option<Duration>,
    pub total_timeout_secs: Option<f64>,
}

/// 移交成功后的任务摘要信息。
#[derive(Debug, Clone)]
pub struct AdoptedTaskInfo {
    pub task_id: String,
    pub pid: Option<u32>,
    pub log_path: Option<PathBuf>,
}

struct ManagedTaskEntry {
    task_id: String,
    session_id: String,
    command: String,
    title: String,
    cwd: PathBuf,
    is_daemon: bool,
    started_at: Instant,
    finished_at: Option<Instant>,
    pid: Option<u32>,
    log_path: Option<PathBuf>,
    status: BackgroundTaskStatus,
    capture: Arc<Mutex<RollingOutputCapture>>,
    stop_tx: Option<watch::Sender<bool>>,
    done_rx: watch::Receiver<bool>,
    silent_stop: Arc<AtomicBool>,
}

#[derive(Default)]
struct ManagerInner {
    next_seq: u64,
    tasks: HashMap<String, ManagedTaskEntry>,
    order: Vec<String>,
}

/// 内核级后台任务托管器（按 `session_id` 隔离视图，内核关闭时统一强杀全部托管进程树）。
#[derive(Clone)]
pub struct BackgroundTaskManager {
    inner: Arc<Mutex<ManagerInner>>,
    event_tx: mpsc::UnboundedSender<AcpEvent>,
    completion_tx: mpsc::UnboundedSender<BackgroundTaskCompleted>,
}

impl BackgroundTaskManager {
    /// 创建后台任务托管器。
    pub fn new(
        event_tx: mpsc::UnboundedSender<AcpEvent>,
        completion_tx: mpsc::UnboundedSender<BackgroundTaskCompleted>,
    ) -> Self {
        Self {
            inner: Arc::new(Mutex::new(ManagerInner::default())),
            event_tx,
            completion_tx,
        }
    }

    /// 【后台托管】【接管运行中子进程】将前台 `bash` 子进程转入后台异步监管并立即返回 `task_id`。
    pub fn adopt_running(&self, req: AdoptRunningCommand) -> AdoptedTaskInfo {
        let log_path = req
            .capture
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .promote_to_log_file();
        let (stop_tx, mut stop_rx) = watch::channel(false);
        let (done_tx, done_rx) = watch::channel(false);
        let silent_stop = Arc::new(AtomicBool::new(false));

        let task_id = {
            let mut inner = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            inner.next_seq = inner.next_seq.saturating_add(1);
            let tid = format!("bg-{}", inner.next_seq);
            inner.order.push(tid.clone());
            inner.tasks.insert(
                tid.clone(),
                ManagedTaskEntry {
                    task_id: tid.clone(),
                    session_id: req.session_id.clone(),
                    command: req.command.clone(),
                    title: req.title.clone(),
                    cwd: req.cwd.clone(),
                    is_daemon: req.is_daemon,
                    started_at: req.started_at,
                    finished_at: None,
                    pid: req.pid,
                    log_path: log_path.clone(),
                    status: BackgroundTaskStatus::Running,
                    capture: Arc::clone(&req.capture),
                    stop_tx: Some(stop_tx),
                    done_rx,
                    silent_stop: Arc::clone(&silent_stop),
                },
            );
            prune_finished_history(&mut inner);
            tid
        };

        let inner_arc = Arc::clone(&self.inner);
        let event_tx = self.event_tx.clone();
        let completion_tx = self.completion_tx.clone();
        let tid_bg = task_id.clone();
        let sid = req.session_id;
        let call_id = req.call_id;
        let command = req.command;
        let title = req.title;
        let is_daemon = req.is_daemon;
        let started_at = req.started_at;
        let mut child = req.child;
        let pid = req.pid;
        let out_task = req.out_task;
        let err_task = req.err_task;
        let capture = req.capture;
        let pending_delta = req.pending_delta;
        let on_output_delta = req.on_output_delta;
        let remaining_timeout = req.remaining_timeout;
        let total_timeout_secs = req.total_timeout_secs;
        let log_path_bg = log_path.clone();

        tokio::spawn(async move {
            let timeout_fut = async {
                match remaining_timeout {
                    Some(dur) => tokio::time::sleep(dur).await,
                    None => std::future::pending::<()>().await,
                }
            };
            tokio::pin!(timeout_fut);

            let final_status = tokio::select! {
                biased;
                () = wait_watch_true(&mut stop_rx) => {
                    kill_process_tree(pid, &mut child).await;
                    BackgroundTaskStatus::Stopped
                }
                () = &mut timeout_fut => {
                    kill_process_tree(pid, &mut child).await;
                    BackgroundTaskStatus::TimedOut {
                        secs: total_timeout_secs.unwrap_or_else(|| started_at.elapsed().as_secs_f64()),
                    }
                }
                res = child.wait() => {
                    match res {
                        Ok(st) if st.success() => BackgroundTaskStatus::Completed {
                            exit_code: st.code().unwrap_or(0),
                        },
                        Ok(st) => BackgroundTaskStatus::Failed {
                            exit_code: st.code().unwrap_or(-1),
                        },
                        Err(_) => BackgroundTaskStatus::Failed { exit_code: -1 },
                    }
                }
            };

            if let Some(t) = out_task {
                let _ = tokio::time::timeout(Duration::from_millis(200), t).await;
            }
            if let Some(t) = err_task {
                let _ = tokio::time::timeout(Duration::from_millis(200), t).await;
            }
            {
                let mut rem = pending_delta
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if !rem.is_empty() {
                    let chunk = std::mem::take(&mut *rem);
                    (on_output_delta)(chunk);
                }
            }

            let tail_output = capture
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .render_tail_output(decode_shell_output, DEFAULT_MAX_LINES, DEFAULT_MAX_BYTES);
            let elapsed = started_at.elapsed();

            {
                let mut inner = inner_arc
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if let Some(entry) = inner.tasks.get_mut(&tid_bg) {
                    entry.status = final_status.clone();
                    entry.finished_at = Some(Instant::now());
                    entry.stop_tx = None;
                }
                prune_finished_history(&mut inner);
            }
            let _ = done_tx.send(true);

            // 1. 立即向前端推送终态 ToolCallUpdate，使 BackgroundTracker 消除徽标并弹出完成通知
            let ui_summary = format_ui_terminal_summary(
                &tid_bg,
                &final_status,
                elapsed,
                log_path_bg.as_deref(),
                &tail_output,
            );
            let _ = event_tx.send(AcpEvent::Update {
                session_id: sid.clone(),
                update: SessionUpdate::ToolCallUpdate {
                    call_id,
                    name: Some("bash".into()),
                    title: Some(title.clone()),
                    kind: Some("execute".into()),
                    status: Some(final_status.acp_status().into()),
                    raw_input: None,
                    output: Some(ui_summary),
                    diffs: Vec::new(),
                    images: Vec::new(),
                },
            });

            // 2. 非显式停止且（普通后台任务 或 守护进程意外失败）时唤醒内核主循环通知模型
            let is_silent = silent_stop.load(Ordering::SeqCst);
            let should_notify = !is_silent && (!is_daemon || final_status.is_failure());
            if should_notify {
                let _ = completion_tx.send(BackgroundTaskCompleted {
                    session_id: sid,
                    task_id: tid_bg,
                    command,
                    is_daemon,
                    status: final_status,
                    elapsed,
                    log_path: log_path_bg,
                    tail_output,
                });
            }
        });

        AdoptedTaskInfo {
            task_id,
            pid,
            log_path,
        }
    }

    /// 列出指定会话的全部后台任务摘要（按创建时间倒序展示，运行中优先）。
    pub fn list_for_session(&self, session_id: &str) -> String {
        let inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut items: Vec<&ManagedTaskEntry> = inner
            .order
            .iter()
            .filter_map(|id| inner.tasks.get(id))
            .filter(|e| e.session_id == session_id)
            .collect();
        if items.is_empty() {
            return "当前会话暂无后台任务。".into();
        }
        items.sort_by_key(|e| (e.status.is_terminal(), std::cmp::Reverse(e.started_at)));

        let mut lines = Vec::with_capacity(items.len() + 1);
        let running_n = items.iter().filter(|e| !e.status.is_terminal()).count();
        lines.push(format!(
            "当前会话后台任务（共 {} 个，运行中 {} 个）：",
            items.len(),
            running_n
        ));
        for e in items {
            let elapsed = e
                .finished_at
                .unwrap_or_else(Instant::now)
                .saturating_duration_since(e.started_at)
                .as_secs_f64();
            let daemon_tag = if e.is_daemon { " [daemon]" } else { "" };
            let pid_tag = e.pid.map(|p| format!(" pid={p}")).unwrap_or_default();
            let log_tag = e
                .log_path
                .as_ref()
                .map(|p| format!(" | log: {}", p.display()))
                .unwrap_or_default();
            lines.push(format!(
                "- `{}` [{}]{}{} ({:.1}s): `{}`{}",
                e.task_id,
                e.status.as_label(),
                daemon_tag,
                pid_tag,
                elapsed,
                e.title,
                log_tag
            ));
        }
        lines.join("\n")
    }

    /// 返回供 `/session` 展示的当前运行中后台任务紧凑摘要。
    pub fn running_summary_for_session(&self, session_id: &str) -> String {
        let inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let running: Vec<String> = inner
            .order
            .iter()
            .filter_map(|id| inner.tasks.get(id))
            .filter(|e| e.session_id == session_id && !e.status.is_terminal())
            .map(|e| {
                let elapsed = e.started_at.elapsed().as_secs();
                let d = if e.is_daemon { ", daemon" } else { "" };
                format!("`{}`（{}s{} · {}）", e.task_id, elapsed, d, e.title)
            })
            .collect();
        if running.is_empty() {
            "无运行中任务".into()
        } else {
            format!("{} 个运行中：{}", running.len(), running.join("；"))
        }
    }

    /// 查询单个后台任务的状态与最新尾部输出。
    pub fn status_and_output(
        &self,
        session_id: &str,
        task_id: &str,
        tail_lines: usize,
    ) -> Result<String, String> {
        let (header, capture) = {
            let inner = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(entry) = inner
                .tasks
                .get(task_id)
                .filter(|e| e.session_id == session_id)
            else {
                return Err(format!(
                    "未找到当前会话的后台任务 `{task_id}`（可先用 manage_task(action=\"list\") 查看）。"
                ));
            };
            let elapsed = entry
                .finished_at
                .unwrap_or_else(Instant::now)
                .saturating_duration_since(entry.started_at)
                .as_secs_f64();
            let (total_bytes, total_lines) = {
                let cap = entry
                    .capture
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                (cap.total_bytes(), cap.total_lines())
            };
            let mut h = format!(
                "task_id: {}\nstatus: {}\nis_daemon: {}\nelapsed: {:.1}s\ncwd: {}\ncommand: {}\noutput_stats: {} lines / {}",
                entry.task_id,
                entry.status.as_label(),
                entry.is_daemon,
                elapsed,
                entry.cwd.display(),
                entry.command,
                total_lines,
                format_size(total_bytes.min(usize::MAX as u64) as usize)
            );
            if let Some(pid) = entry.pid {
                h.push_str(&format!("\npid: {pid}"));
            }
            if let Some(p) = &entry.log_path {
                h.push_str(&format!("\nlog_path: {}", p.display()));
            }
            (h, Arc::clone(&entry.capture))
        };

        let clamped_lines = tail_lines.clamp(1, DEFAULT_MAX_LINES);
        let tail = capture
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .render_tail_output(decode_shell_output, clamped_lines, DEFAULT_MAX_BYTES);
        if tail.trim().is_empty() {
            Ok(format!("{header}\n\n(no output yet)"))
        } else {
            Ok(format!("{header}\n\n{tail}"))
        }
    }

    /// 阻塞等待指定后台任务完成（最多 `wait_secs` 秒），支持 `cancel` 取消等待而不杀死后台任务。
    pub async fn wait_task(
        &self,
        session_id: &str,
        task_id: &str,
        wait_secs: f64,
        tail_lines: usize,
        mut cancel: watch::Receiver<bool>,
    ) -> Result<String, String> {
        let mut done_rx = {
            let inner = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(entry) = inner
                .tasks
                .get(task_id)
                .filter(|e| e.session_id == session_id)
            else {
                return Err(format!("未找到当前会话的后台任务 `{task_id}`。"));
            };
            entry.done_rx.clone()
        };

        let mut cancelled_wait = false;
        if !*done_rx.borrow() {
            tokio::select! {
                biased;
                () = wait_watch_true(&mut cancel) => {
                    cancelled_wait = true;
                }
                () = wait_watch_true(&mut done_rx) => {}
                () = tokio::time::sleep(Duration::from_secs_f64(wait_secs)) => {}
            }
        }

        let mut report = self.status_and_output(session_id, task_id, tail_lines)?;
        if cancelled_wait {
            report.push_str("\n\n[已取消本次等待，后台任务仍在运行]");
        }
        Ok(report)
    }

    /// 停止指定后台任务（或 `task_id == "all"` 停止当前会话全部运行中任务），强杀整棵进程树。
    pub async fn stop_task(&self, session_id: &str, task_id: &str) -> Result<String, String> {
        if task_id.eq_ignore_ascii_case("all") {
            let targets: Vec<(String, watch::Sender<bool>, watch::Receiver<bool>)> = {
                let inner = self
                    .inner
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                inner
                    .order
                    .iter()
                    .filter_map(|id| inner.tasks.get(id))
                    .filter(|e| e.session_id == session_id && !e.status.is_terminal())
                    .filter_map(|e| {
                        e.silent_stop.store(true, Ordering::SeqCst);
                        e.stop_tx
                            .clone()
                            .map(|tx| (e.task_id.clone(), tx, e.done_rx.clone()))
                    })
                    .collect()
            };
            if targets.is_empty() {
                return Ok("当前会话没有运行中的后台任务。".into());
            }
            let mut stopped_ids = Vec::with_capacity(targets.len());
            for (tid, tx, mut done_rx) in targets {
                let _ = tx.send(true);
                let _ = tokio::time::timeout(Duration::from_secs(3), wait_watch_true(&mut done_rx))
                    .await;
                stopped_ids.push(tid);
            }
            return Ok(format!(
                "已停止当前会话全部后台任务：{}",
                stopped_ids.join(", ")
            ));
        }

        let (stop_tx, mut done_rx) = {
            let inner = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(entry) = inner
                .tasks
                .get(task_id)
                .filter(|e| e.session_id == session_id)
            else {
                return Err(format!("未找到当前会话的后台任务 `{task_id}`。"));
            };
            if entry.status.is_terminal() {
                return self.status_and_output(session_id, task_id, 100);
            }
            entry.silent_stop.store(true, Ordering::SeqCst);
            (entry.stop_tx.clone(), entry.done_rx.clone())
        };

        if let Some(tx) = stop_tx {
            let _ = tx.send(true);
            let _ =
                tokio::time::timeout(Duration::from_secs(3), wait_watch_true(&mut done_rx)).await;
        }
        self.status_and_output(session_id, task_id, 100)
    }

    /// 内核关闭时强杀全部会话的全部托管后台进程树，杜绝孤儿进程残留。
    pub async fn stop_all(&self) {
        let waiters: Vec<watch::Receiver<bool>> = {
            let inner = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut out = Vec::new();
            for entry in inner.tasks.values() {
                if !entry.status.is_terminal() {
                    entry.silent_stop.store(true, Ordering::SeqCst);
                    if let Some(tx) = &entry.stop_tx {
                        let _ = tx.send(true);
                        out.push(entry.done_rx.clone());
                    }
                }
            }
            out
        };
        let deadline = Instant::now() + Duration::from_secs(2);
        for mut done_rx in waiters {
            let remain = deadline.saturating_duration_since(Instant::now());
            if remain.is_zero() {
                break;
            }
            let _ = tokio::time::timeout(remain, wait_watch_true(&mut done_rx)).await;
        }
    }
}

/// 内置后台任务管理工具（`list` / `status` / `wait` / `stop`）。
pub struct ManageTaskTool;

impl KernelTool for ManageTaskTool {
    fn name(&self) -> &'static str {
        "manage_task"
    }

    fn description(&self) -> &'static str {
        "Inspect, wait for, or stop background commands launched by `bash` in the current session. \
         Actions: 'list' (list all tasks), 'status' (show task status, log path, and recent tail output), \
         'wait' (wait up to wait_seconds for completion), 'stop' (terminate task process tree; pass task_id='all' to stop all running tasks). \
         Prefer waiting for automatic completion notifications instead of polling in a tight loop."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ["list", "status", "wait", "stop"],
                    "description": "Operation to perform on background tasks"
                },
                "task_id": {
                    "type": "string",
                    "description": "Target task ID (e.g. 'bg-1'; for 'stop' also accepts 'all'). Required for status, wait, and stop."
                },
                "tail_lines": {
                    "type": "integer",
                    "description": "Optional number of trailing output lines to return for status/wait (default 100, max 2000)"
                },
                "wait_seconds": {
                    "type": "number",
                    "description": "Optional max seconds to wait when action='wait' (default 30, max 300)"
                }
            },
            "required": ["action"]
        })
    }

    fn risk(&self) -> ToolRisk {
        ToolRisk::Read
    }

    fn title_for_args(&self, args: &Value) -> String {
        let action = args["action"].as_str().unwrap_or("list").trim();
        let tid = args["task_id"].as_str().unwrap_or("").trim();
        if tid.is_empty() {
            format!("manage_task {action}")
        } else {
            format!("manage_task {action} {tid}")
        }
    }

    fn execute<'a>(
        &'a self,
        _call_id: &'a str,
        args: Value,
        ctx: ToolContext,
    ) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            let Some(mgr) = ctx.background_tasks.as_ref() else {
                return ToolOutput::err_text("当前运行环境未启用后台任务托管器。");
            };
            let action = args["action"].as_str().unwrap_or("").trim();
            let tail_lines = args["tail_lines"]
                .as_u64()
                .map(|n| n as usize)
                .unwrap_or(100);
            match action {
                "list" => ToolOutput::ok_text(mgr.list_for_session(&ctx.session_id)),
                "status" => {
                    let Some(tid) = args["task_id"].as_str().map(str::trim).filter(|s| !s.is_empty())
                    else {
                        return ToolOutput::err_text("manage_task(status) 缺少必填参数: task_id");
                    };
                    match mgr.status_and_output(&ctx.session_id, tid, tail_lines) {
                        Ok(text) => ToolOutput::ok_text(text),
                        Err(err) => ToolOutput::err_text(err),
                    }
                }
                "wait" => {
                    let Some(tid) = args["task_id"].as_str().map(str::trim).filter(|s| !s.is_empty())
                    else {
                        return ToolOutput::err_text("manage_task(wait) 缺少必填参数: task_id");
                    };
                    let wait_secs = args["wait_seconds"].as_f64().unwrap_or(30.0);
                    if !wait_secs.is_finite() || wait_secs <= 0.0 || wait_secs > 300.0 {
                        return ToolOutput::err_text(
                            "manage_task(wait) 参数无效: wait_seconds 必须为 (0, 300] 范围内的正数",
                        );
                    }
                    match mgr
                        .wait_task(&ctx.session_id, tid, wait_secs, tail_lines, ctx.cancel)
                        .await
                    {
                        Ok(text) => ToolOutput::ok_text(text),
                        Err(err) => ToolOutput::err_text(err),
                    }
                }
                "stop" => {
                    let Some(tid) = args["task_id"].as_str().map(str::trim).filter(|s| !s.is_empty())
                    else {
                        return ToolOutput::err_text("manage_task(stop) 缺少必填参数: task_id");
                    };
                    match mgr.stop_task(&ctx.session_id, tid).await {
                        Ok(text) => ToolOutput::ok_text(text),
                        Err(err) => ToolOutput::err_text(err),
                    }
                }
                other => ToolOutput::err_text(format!(
                    "manage_task 无效 action `{other}`（可选: list / status / wait / stop）"
                )),
            }
        })
    }
}

fn format_ui_terminal_summary(
    task_id: &str,
    status: &BackgroundTaskStatus,
    elapsed: Duration,
    log_path: Option<&std::path::Path>,
    tail: &str,
) -> String {
    let mut head = format!(
        "[{}] {} ({:.1}s)",
        task_id,
        status.as_label(),
        elapsed.as_secs_f64()
    );
    if let Some(p) = log_path {
        head.push_str(&format!("\nFull output: {}", p.display()));
    }
    if tail.trim().is_empty() {
        head
    } else {
        format!("{tail}\n\n{head}")
    }
}

fn prune_finished_history(inner: &mut ManagerInner) {
    let finished_count = inner
        .order
        .iter()
        .filter(|id| {
            inner
                .tasks
                .get(*id)
                .is_some_and(|e| e.status.is_terminal())
        })
        .count();
    if finished_count <= MAX_FINISHED_HISTORY {
        return;
    }
    let mut to_remove = finished_count - MAX_FINISHED_HISTORY;
    inner.order.retain(|id| {
        if to_remove > 0
            && inner
                .tasks
                .get(id)
                .is_some_and(|e| e.status.is_terminal())
        {
            inner.tasks.remove(id);
            to_remove -= 1;
            false
        } else {
            true
        }
    });
}

async fn wait_watch_true(rx: &mut watch::Receiver<bool>) {
    if *rx.borrow() {
        return;
    }
    while rx.changed().await.is_ok() {
        if *rx.borrow() {
            return;
        }
    }
    std::future::pending::<()>().await
}
