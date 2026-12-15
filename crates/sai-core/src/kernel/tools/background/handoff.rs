//! 【后台托管】【运行中移交】按会话和调用编号唤醒前台等待者，只接管已经开始的操作。

use super::{
    Arc, BackgroundTaskManager, BackgroundTaskStatus, Instant, Mutex, PathBuf,
    RollingOutputCapture, TaskSpec, wait_watch_true, watch,
};
use crate::kernel::tools::{BoxFuture, KernelTool, ToolOutput, UserSteerSignal};
use serde_json::Value;
use std::time::Duration;

/// 【后台托管】【监听范围】退出前台时清理本次订阅，后续相同编号的调用不继承旧请求。
pub(crate) struct ForegroundCall {
    manager: BackgroundTaskManager,
    key: (String, String),
    rx: watch::Receiver<bool>,
}

impl Drop for ForegroundCall {
    /// 【后台托管】【注销监听】销毁当前句柄时仅移除属于当前调用的监听。
    fn drop(&mut self) {
        let mut inner = self
            .manager
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(sender) = inner.foreground.get(&self.key)
            && sender.subscribe().same_channel(&self.rx)
        {
            inner.foreground.remove(&self.key);
        }
    }
}

impl ForegroundCall {
    /// 【后台托管】【等待移交】收到本次调用的手动移交请求时返回。
    pub(crate) async fn requested(&mut self) {
        wait_watch_true(&mut self.rx).await;
    }
}

impl BackgroundTaskManager {
    /// 【后台托管】【登记前台】按会话和调用编号注册一次性监听，返回随调用释放的句柄。
    pub(crate) fn foreground_call(&self, session_id: &str, call_id: &str) -> ForegroundCall {
        let key = (session_id.to_owned(), call_id.to_owned());
        let (tx, rx) = watch::channel(false);
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .foreground
            .insert(key.clone(), tx);
        ForegroundCall {
            manager: self.clone(),
            key,
            rx,
        }
    }

    /// 【后台托管】【请求移交】按会话和可选调用编号通知前台工具，空编号匹配当前会话全部监听。
    pub(crate) fn request_handoff(&self, session_id: &str, call_id: &str) {
        let inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for ((sid, cid), tx) in &inner.foreground {
            if sid == session_id && (call_id.is_empty() || cid == call_id) {
                let _ = tx.send(true);
            }
        }
    }

    /// 【后台托管】【检索范围】根据真实名称和调用编号判断是否允许顶层检索移交。
    pub(crate) fn supports_search(name: &str, call_id: &str) -> bool {
        matches!(name, "web_search" | "web_fetch" | "grep" | "find") && !call_id.contains("__cm_")
    }

    /// 【后台托管】【等待检索】接收原会话、调用、工具、参数、目录及控制信号，返回原执行结果或后台任务编号。
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn wait_search(
        &self,
        session_id: &str,
        call_id: &str,
        tool: &dyn KernelTool,
        args: Value,
        cwd: PathBuf,
        mut cancel: watch::Receiver<bool>,
        mut steer: UserSteerSignal,
        mut search: BoxFuture<'static, ToolOutput>,
    ) -> ToolOutput {
        // 1. 【后台托管】【等待检索】取消优先，已经就绪的结果直接返回，避免重复登记
        let started_at = Instant::now();
        let mut call = self.foreground_call(session_id, call_id);
        tokio::select! {
            biased;
            () = wait_watch_true(&mut cancel) => return ToolOutput::err_text("检索已取消"),
            out = &mut search => return out,
            () = call.requested() => {},
            () = steer.wait_triggered(Duration::from_millis(500)) => {},
        }
        drop(call);

        // 2. 【后台托管】【继续检索】将同一执行对象交给后台，后续只响应任务停止信号
        let title = tool.title_for_args(&args);
        let spec = TaskSpec {
            session_id: session_id.into(),
            call_id: call_id.into(),
            name: tool.name(),
            kind: tool.acp_kind(),
            command: title.clone(),
            title,
            cwd,
            is_daemon: false,
            started_at,
            pid: None,
            capture: Arc::new(Mutex::new(RollingOutputCapture::new("search", false))),
        };
        let (task, mut stop) = self.register(spec, args);
        let summary = task.summary();
        tokio::spawn(async move {
            let status = tokio::select! {
                biased;
                () = wait_watch_true(&mut stop) => BackgroundTaskStatus::Stopped,
                out = &mut search => {
                    let mut capture = task.spec.capture.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                    capture.push_bytes(out.display_output.as_bytes());
                    capture.flush();
                    if out.is_error { BackgroundTaskStatus::Failed { exit_code: 1 } }
                    else { BackgroundTaskStatus::Completed { exit_code: 0 } }
                }
            };
            drop(search);
            task.finish(status);
        });
        ToolOutput::backgrounded(format!(
            "{summary}\nThe result will arrive automatically. Use manage_task for status, wait or stop. Do not repeat the search."
        ))
    }
}
