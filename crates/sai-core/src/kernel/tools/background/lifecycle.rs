//! 【后台托管】【任务生命周期】统一登记后台命令和检索任务，串行发布同一工具卡的移交与终态。

use serde_json::Value;

use super::{
    AcpEvent, AdoptedTaskInfo, Arc, AtomicBool, BackgroundTaskCompleted, BackgroundTaskManager,
    BackgroundTaskStatus, DEFAULT_MAX_BYTES, DEFAULT_MAX_LINES, Instant, ManagedTaskEntry, Mutex,
    Ordering, PathBuf, RollingOutputCapture, decode_shell_output, format_ui_terminal_summary,
    prune_finished_history, watch,
};
use crate::acp::SessionUpdate;

pub(super) struct TaskSpec {
    pub session_id: String,
    pub call_id: String,
    pub name: &'static str,
    pub kind: &'static str,
    pub title: String,
    pub command: String,
    pub cwd: PathBuf,
    pub is_daemon: bool,
    pub started_at: Instant,
    pub pid: Option<u32>,
    pub capture: Arc<Mutex<RollingOutputCapture>>,
}

pub(super) struct RunningTask {
    pub info: AdoptedTaskInfo,
    pub spec: TaskSpec,
    manager: BackgroundTaskManager,
    done_tx: watch::Sender<bool>,
    silent_stop: Arc<AtomicBool>,
}

impl BackgroundTaskManager {
    /// 【后台托管】【登记任务】接收任务元数据和原始参数，返回监管句柄和停止信号。
    pub(super) fn register(
        &self,
        spec: TaskSpec,
        mut args: Value,
    ) -> (RunningTask, watch::Receiver<bool>) {
        // 1. 【后台托管】【登记任务】先开放管理接口，收到移交事件后即可查询或停止
        let log_path = spec
            .capture
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .promote_to_log_file();
        let (stop_tx, stop_rx) = watch::channel(false);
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
                    session_id: spec.session_id.clone(),
                    command: spec.command.clone(),
                    title: spec.title.clone(),
                    cwd: spec.cwd.clone(),
                    is_daemon: spec.is_daemon,
                    started_at: spec.started_at,
                    finished_at: None,
                    pid: spec.pid,
                    log_path: log_path.clone(),
                    status: BackgroundTaskStatus::Running,
                    capture: Arc::clone(&spec.capture),
                    stop_tx: Some(stop_tx),
                    done_rx,
                    silent_stop: Arc::clone(&silent_stop),
                },
            );
            prune_finished_history(&mut inner);
            tid
        };
        let info = AdoptedTaskInfo {
            task_id,
            pid: spec.pid,
            log_path,
        };
        let task = RunningTask {
            info,
            spec,
            manager: self.clone(),
            done_tx,
            silent_stop,
        };

        // 2. 【后台托管】【工具卡移交】启动监管协程之前发送，避免快速完成后再次写入运行状态
        if !args.is_object() {
            args = serde_json::json!({"input":args});
        }
        args["background"] = Value::Bool(true);
        task.update(&BackgroundTaskStatus::Running, Some(args), task.summary());
        (task, stop_rx)
    }
}

impl RunningTask {
    /// 【后台托管】【任务摘要】返回供前端和模型查询任务的编号与日志位置。
    pub(super) fn summary(&self) -> String {
        let mut text = format!(
            "Running in the background (task_id: `{}`).",
            self.info.task_id
        );
        if let Some(path) = &self.info.log_path {
            text.push_str(&format!("\nlog_path: {}", path.display()));
        }
        text
    }

    /// 【后台托管】【工具卡更新】按状态、可选入参和输出更新原调用，无返回值。
    fn update(&self, status: &BackgroundTaskStatus, raw_input: Option<Value>, output: String) {
        let _ = self.manager.event_tx.send(AcpEvent::Update {
            session_id: self.spec.session_id.clone(),
            update: SessionUpdate::ToolCallUpdate {
                call_id: self.spec.call_id.clone(),
                name: Some(self.spec.name.into()),
                title: Some(self.spec.title.clone()),
                kind: Some(self.spec.kind.into()),
                status: Some(status.acp_status().into()),
                raw_input,
                output: Some(output),
                diffs: Vec::new(),
                images: Vec::new(),
            },
        });
    }

    /// 【后台托管】【完成任务】接收最终状态，消费监管句柄并通知等待者和原会话。
    pub(super) fn finish(self, status: BackgroundTaskStatus) {
        // 1. 【后台托管】【完成任务】落定状态，更新工具卡后才唤醒等待者
        let tail_output = self
            .spec
            .capture
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .render_tail_output(decode_shell_output, DEFAULT_MAX_LINES, DEFAULT_MAX_BYTES);
        let elapsed = self.spec.started_at.elapsed();
        {
            let mut inner = self
                .manager
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(entry) = inner.tasks.get_mut(&self.info.task_id) {
                entry.status = status.clone();
                entry.finished_at = Some(Instant::now());
                entry.stop_tx = None;
            }
            prune_finished_history(&mut inner);
        }
        let summary = format_ui_terminal_summary(
            &self.info.task_id,
            &status,
            elapsed,
            self.info.log_path.as_deref(),
            &tail_output,
        );
        self.update(&status, None, summary);
        let _ = self.done_tx.send(true);

        // 2. 【后台托管】【完成通知】主动停止和正常退出的守护进程不唤醒模型
        if !self.silent_stop.load(Ordering::SeqCst) && (!self.spec.is_daemon || status.is_failure())
        {
            let _ = self.manager.completion_tx.send(BackgroundTaskCompleted {
                session_id: self.spec.session_id,
                call_id: self.spec.call_id,
                name: self.spec.name,
                task_id: self.info.task_id,
                command: self.spec.command,
                is_daemon: self.spec.is_daemon,
                status,
                elapsed,
                log_path: self.info.log_path,
                tail_output,
            });
        }
    }
}
