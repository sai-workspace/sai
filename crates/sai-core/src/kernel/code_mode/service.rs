//! 【内置内核】【Code Mode 持久 Cell 服务】管理会话级活跃 `exec` Cell 表、跨 Cell `store`
//! 事务存储、并发嵌套工具分发与对标 Codex 的 `Yielded` / `Terminated` / `Completed` 增量输出渲染。

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc as std_mpsc;
use std::time::{Duration, Instant};

use base64::Engine;
use serde_json::Value;
use tokio::sync::{Mutex as AsyncMutex, Notify, mpsc as tokio_mpsc, watch};

use crate::acp::ToolImage;
use crate::kernel::ai::ContentBlock;
use crate::kernel::tools::{BoxFuture, ToolOutput, UserSteerSignal};

use super::diagnostics::{
    NestedCallRecord, NestedCallStatus, format_args_preview, format_failure_attribution,
};
use super::diffs::CodeModeDiffCollector;
use super::protocol::{
    CellLaunchPayload, CellObservation, CellOutputItem, HostToolReply, WorkerCatalogEntry,
    WorkerEvent,
};
use super::worker::spawn_cell_worker;

/// 嵌套工具异步分发回调抽象（由 Agent 桥接实现，走真实权限/文件锁/读写屏障流水线）。
pub trait NestedToolDispatcher: Send + Sync {
    /// 执行单次来自 JS Cell 的嵌套工具调用并返回可序列化给 JS 的结果或错误文本。
    fn dispatch<'a>(
        &'a self,
        tool_name: String,
        arguments: Value,
        cell_cancel: watch::Receiver<bool>,
    ) -> BoxFuture<'a, Result<Value, String>>;
}

/// 单个运行中或已缓存待取回的 Cell 状态。
struct CellState {
    buffered: Vec<CellOutputItem>,
    call_traces: Vec<NestedCallRecord>,
    yield_requested: bool,
    terminated: bool,
    /// `Some(None)` 表示已成功完成，`Some(Some(err))` 表示异常结束，`None` 表示仍在运行
    finished: Option<Option<String>>,
}

/// 受托管的持久 Cell 句柄。
struct LiveCell {
    cell_id: String,
    interrupt: Arc<AtomicBool>,
    /// 单 Cell 取消广播通道：触发 `terminate: true`、回合取消或会话关闭时同步中止所有在途嵌套工具
    cancel_tx: watch::Sender<bool>,
    /// 脚本级聚合 Diff 收集器（在终态观测时挂载至外层 `ToolOutput.diffs`）
    diff_collector: Arc<CodeModeDiffCollector>,
    state: AsyncMutex<CellState>,
    notify: Arc<Notify>,
}

/// 会话级 Code Mode 运行时服务（支持多并发持久 Cell、跨 Cell `store` 与清理关闭）。
#[derive(Clone, Default)]
pub struct CodeModeService {
    inner: Arc<CodeModeServiceInner>,
}

#[derive(Default)]
struct CodeModeServiceInner {
    next_id: AtomicU64,
    store: AsyncMutex<BTreeMap<String, Value>>,
    cells: AsyncMutex<HashMap<String, Arc<LiveCell>>>,
}

impl CodeModeService {
    /// 创建全新的会话级 Code Mode 服务实例。
    pub fn new() -> Self {
        Self::default()
    }

    /// 返回当前仍处于常驻运行中的 Cell 数量。
    pub async fn live_cell_count(&self) -> usize {
        self.inner.cells.lock().await.len()
    }

    /// 启动一个新 `exec` Cell 并在 `yield_time_ms` 窗口内观测首段输出或终态结果。
    ///
    /// 参数:
    /// - `code`: 剥离 Pragma 与输入块后的纯 JS 源码
    /// - `inputs`: 从 `// @input:` Heredoc 块提取的只读输入字典
    /// - `catalog`: 本次暴露给沙箱的嵌套工具目录
    /// - `yield_time_ms`: 首次返回前的最长等待毫秒数
    /// - `dispatcher`: 嵌套工具分发桥接
    /// - `diff_collector`: 单 Cell 嵌套文件变更聚合器
    /// - `on_notify`: `notify(...)` 实时输出回调
    /// - `cancel`: 回合取消监听端
    /// - `user_steer`: 实时用户插话监听句柄（收到 `Ctrl+S` 时立刻 yield 返回）
    ///
    /// 返回:
    /// - `Result<CellObservation, String>`
    #[allow(clippy::too_many_arguments)]
    pub async fn execute_cell(
        &self,
        code: String,
        inputs: BTreeMap<String, String>,
        catalog: Vec<WorkerCatalogEntry>,
        yield_time_ms: u64,
        dispatcher: Arc<dyn NestedToolDispatcher>,
        diff_collector: Arc<CodeModeDiffCollector>,
        on_notify: Arc<dyn Fn(String) + Send + Sync>,
        cancel: watch::Receiver<bool>,
        user_steer: Option<UserSteerSignal>,
    ) -> Result<CellObservation, String> {
        let seq = self.inner.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        let cell_id = format!("cell-{seq}");
        let store_snapshot = self.inner.store.lock().await.clone();

        let (event_tx, mut event_rx) = tokio_mpsc::unbounded_channel::<WorkerEvent>();
        let (reply_tx, reply_rx) = std_mpsc::channel::<HostToolReply>();
        let interrupt = Arc::new(AtomicBool::new(false));
        let (cell_cancel_tx, cell_cancel_rx) = watch::channel(*cancel.borrow());
        let notify = Arc::new(Notify::new());

        let live = Arc::new(LiveCell {
            cell_id: cell_id.clone(),
            interrupt: Arc::clone(&interrupt),
            cancel_tx: cell_cancel_tx,
            diff_collector,
            state: AsyncMutex::new(CellState {
                buffered: Vec::new(),
                call_traces: Vec::new(),
                yield_requested: false,
                terminated: false,
                finished: None,
            }),
            notify: Arc::clone(&notify),
        });
        self.inner
            .cells
            .lock()
            .await
            .insert(cell_id.clone(), Arc::clone(&live));

        let launch = CellLaunchPayload {
            code,
            catalog,
            store: store_snapshot,
            inputs,
        };
        if let Err(err) = spawn_cell_worker(launch, Arc::clone(&interrupt), event_tx, reply_rx) {
            self.inner.cells.lock().await.remove(&cell_id);
            return Err(err.to_string());
        }

        // 1. 拉起异步监护任务：并发分发嵌套工具调用、汇集增量输出并在完成时事务提交 store
        let service_inner = Arc::clone(&self.inner);
        let live_sup = Arc::clone(&live);
        tokio::spawn(async move {
            while let Some(ev) = event_rx.recv().await {
                match ev {
                    WorkerEvent::Output {
                        kind,
                        value,
                        previewed,
                    } => {
                        let item = if kind == "image" {
                            CellOutputItem::ImageDataUrl {
                                url: value,
                                previewed,
                            }
                        } else {
                            CellOutputItem::Text(value)
                        };
                        live_sup.state.lock().await.buffered.push(item);
                    }
                    WorkerEvent::Notify { value } => {
                        on_notify(value);
                    }
                    WorkerEvent::YieldControl => {
                        live_sup.state.lock().await.yield_requested = true;
                        live_sup.notify.notify_waiters();
                    }
                    WorkerEvent::ToolCall {
                        id,
                        tool_name,
                        arguments,
                    } => {
                        let args_preview = format_args_preview(&arguments);
                        live_sup
                            .state
                            .lock()
                            .await
                            .call_traces
                            .push(NestedCallRecord {
                                id,
                                tool_name: tool_name.clone(),
                                args_preview,
                                status: NestedCallStatus::Running,
                            });
                        let disp = Arc::clone(&dispatcher);
                        let tx = reply_tx.clone();
                        let nested_cancel = cell_cancel_rx.clone();
                        let live_call = Arc::clone(&live_sup);
                        tokio::spawn(async move {
                            let res = disp.dispatch(tool_name, arguments, nested_cancel).await;
                            let next_status = if res.is_ok() {
                                NestedCallStatus::Completed
                            } else {
                                NestedCallStatus::Error
                            };
                            {
                                let mut st = live_call.state.lock().await;
                                if let Some(rec) = st.call_traces.iter_mut().find(|r| r.id == id) {
                                    rec.status = next_status;
                                }
                            }
                            let reply = match res {
                                Ok(val) => HostToolReply {
                                    id,
                                    ok: true,
                                    value: val,
                                    error: None,
                                },
                                Err(err) => HostToolReply {
                                    id,
                                    ok: false,
                                    value: Value::Null,
                                    error: Some(err),
                                },
                            };
                            let _ = tx.send(reply);
                        });
                    }
                    WorkerEvent::Done { error, writes } => {
                        let was_terminated = {
                            let mut st = live_sup.state.lock().await;
                            st.finished = Some(error.clone());
                            st.terminated
                        };
                        if error.is_none() && !was_terminated && !writes.is_empty() {
                            let mut store = service_inner.store.lock().await;
                            for (k, maybe_val) in writes {
                                match maybe_val {
                                    Some(wrapper) => {
                                        store.insert(k, wrapper.value);
                                    }
                                    None => {
                                        store.remove(&k);
                                    }
                                }
                            }
                        }
                        live_sup.notify.notify_waiters();
                        break;
                    }
                }
            }
            // 若工作线程异常退出未发 Done，确保收尾唤醒等待方
            let mut st = live_sup.state.lock().await;
            if st.finished.is_none() {
                st.finished = Some(Some("Code Mode worker exited unexpectedly".into()));
                live_sup.notify.notify_waiters();
            }
        });

        Ok(self
            .observe_cell(&live, yield_time_ms, cancel, user_steer)
            .await)
    }

    /// 等待已 yield 的 Cell 产生新输出或运行结束；若 `terminate == true` 则立即硬中断并关闭。
    ///
    /// 参数:
    /// - `cell_id`: 目标 Cell ID
    /// - `yield_time_ms`: 最长等待毫秒数
    /// - `terminate`: 为 `true` 时强制终止该 Cell
    /// - `cancel`: 回合取消监听端
    /// - `user_steer`: 实时用户插话监听句柄
    ///
    /// 返回:
    /// - `Result<CellObservation, String>`
    pub async fn wait_cell(
        &self,
        cell_id: &str,
        yield_time_ms: u64,
        terminate: bool,
        cancel: watch::Receiver<bool>,
        user_steer: Option<UserSteerSignal>,
    ) -> Result<CellObservation, String> {
        let Some(live) = self.inner.cells.lock().await.get(cell_id).cloned() else {
            return Err(format!(
                "未找到运行中的 Code Mode Cell `{cell_id}`（可能已结束或关闭）"
            ));
        };
        if terminate {
            let started = Instant::now();
            live.interrupt.store(true, Ordering::SeqCst);
            let _ = live.cancel_tx.send(true);
            let items = {
                let mut st = live.state.lock().await;
                st.terminated = true;
                std::mem::take(&mut st.buffered)
            };
            live.notify.notify_waiters();
            self.inner.cells.lock().await.remove(cell_id);
            return Ok(CellObservation::Terminated {
                cell_id: cell_id.to_string(),
                items,
                diffs: live.diff_collector.snapshot(),
                wall_time: started.elapsed(),
            });
        }
        Ok(self
            .observe_cell(&live, yield_time_ms, cancel, user_steer)
            .await)
    }

    /// 终止并清理当前会话全部活跃 Cell（在会话关闭或取消时调用）。
    pub async fn shutdown_all(&self) {
        let cells: Vec<Arc<LiveCell>> = self
            .inner
            .cells
            .lock()
            .await
            .drain()
            .map(|(_, c)| c)
            .collect();
        for cell in cells {
            cell.interrupt.store(true, Ordering::SeqCst);
            let _ = cell.cancel_tx.send(true);
            cell.state.lock().await.terminated = true;
            cell.notify.notify_waiters();
        }
    }

    /// 在指定窗口内等待 Cell 终态、主动 `yield_control()`、超时或插话/取消事件。
    async fn observe_cell(
        &self,
        live: &Arc<LiveCell>,
        yield_time_ms: u64,
        mut cancel: watch::Receiver<bool>,
        mut user_steer: Option<UserSteerSignal>,
    ) -> CellObservation {
        let started = Instant::now();
        let deadline =
            tokio::time::Instant::now() + Duration::from_millis(yield_time_ms.clamp(50, 600_000));

        loop {
            // 1. 必须在加锁检查状态前注册并启用 Notify 等待者，避免监督任务在放锁与 select 之间发送通知导致丢唤醒悬挂
            let notified = live.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();

            {
                let mut st = live.state.lock().await;
                if let Some(err_opt) = st.finished.clone() {
                    let items = std::mem::take(&mut st.buffered);
                    let call_traces = std::mem::take(&mut st.call_traces);
                    let was_term = st.terminated;
                    drop(st);
                    self.inner.cells.lock().await.remove(&live.cell_id);
                    let diffs = live.diff_collector.snapshot();
                    return if was_term {
                        CellObservation::Terminated {
                            cell_id: live.cell_id.clone(),
                            items,
                            diffs,
                            wall_time: started.elapsed(),
                        }
                    } else {
                        CellObservation::Completed {
                            cell_id: live.cell_id.clone(),
                            items,
                            error: err_opt,
                            call_traces,
                            diffs,
                            wall_time: started.elapsed(),
                        }
                    };
                }
                if st.yield_requested {
                    st.yield_requested = false;
                    let items = std::mem::take(&mut st.buffered);
                    return CellObservation::Yielded {
                        cell_id: live.cell_id.clone(),
                        items,
                        wall_time: started.elapsed(),
                    };
                }
            }

            if *cancel.borrow() {
                live.interrupt.store(true, Ordering::SeqCst);
                let _ = live.cancel_tx.send(true);
                let items = {
                    let mut st = live.state.lock().await;
                    st.terminated = true;
                    std::mem::take(&mut st.buffered)
                };
                self.inner.cells.lock().await.remove(&live.cell_id);
                return CellObservation::Terminated {
                    cell_id: live.cell_id.clone(),
                    items,
                    diffs: live.diff_collector.snapshot(),
                    wall_time: started.elapsed(),
                };
            }

            let sleep = tokio::time::sleep_until(deadline);
            let steer_fut = async {
                match user_steer.as_mut() {
                    Some(sig) => sig.wait_triggered(Duration::from_millis(300)).await,
                    None => std::future::pending::<()>().await,
                }
            };

            tokio::select! {
                biased;
                _ = &mut notified => {}
                res = cancel.changed() => {
                    if res.is_ok() && *cancel.borrow() {
                        continue;
                    }
                }
                () = steer_fut => {
                    let items = std::mem::take(&mut live.state.lock().await.buffered);
                    return CellObservation::Yielded {
                        cell_id: live.cell_id.clone(),
                        items,
                        wall_time: started.elapsed(),
                    };
                }
                () = sleep => {
                    let items = std::mem::take(&mut live.state.lock().await.buffered);
                    return CellObservation::Yielded {
                        cell_id: live.cell_id.clone(),
                        items,
                        wall_time: started.elapsed(),
                    };
                }
            }
        }
    }
}

/// 将 `CellObservation` 渲染为对标 Codex 格式的结构化 `ToolOutput`（支持文本预算截断与多模态图片块）。
///
/// 参数:
/// - `obs`: Cell 单次观测结果
/// - `max_tokens`: 近似输出 Token 上限
///
/// 返回:
/// - 可直接回传给 LLM 与前端时间线的 `ToolOutput`
pub fn format_cell_observation(obs: CellObservation, max_tokens: usize) -> ToolOutput {
    let max_chars = max_tokens.clamp(64, 100_000).saturating_mul(4);
    let (header, items, error_text, attribution, diffs, is_error) = match obs {
        CellObservation::Completed {
            items,
            error,
            call_traces,
            diffs,
            wall_time,
            ..
        } => {
            let ms = wall_time.as_millis();
            let hdr = if error.is_some() {
                format!("Script failed\nWall time {ms}ms")
            } else {
                format!("Script completed\nWall time {ms}ms")
            };
            let is_err = error.is_some();
            let attr = if is_err {
                format_failure_attribution(&call_traces)
            } else {
                None
            };
            (hdr, items, error, attr, diffs, is_err)
        }
        CellObservation::Yielded {
            cell_id,
            items,
            wall_time,
        } => (
            format!(
                "Script running with cell ID {cell_id}\nWall time {}ms",
                wall_time.as_millis()
            ),
            items,
            None,
            None,
            Vec::new(),
            false,
        ),
        CellObservation::Terminated {
            cell_id,
            items,
            diffs,
            wall_time,
        } => (
            format!(
                "Script terminated ({cell_id})\nWall time {}ms",
                wall_time.as_millis()
            ),
            items,
            None,
            None,
            diffs,
            false,
        ),
    };

    let mut text_lines = Vec::new();
    let mut content_blocks: Vec<ContentBlock> = Vec::new();
    let mut images: Vec<ToolImage> = Vec::new();
    for item in items {
        match item {
            CellOutputItem::Text(t) => text_lines.push(t),
            CellOutputItem::ImageDataUrl { url, previewed } => {
                if let Some((mime, b64)) = parse_image_data_url(&url) {
                    // 【内置内核】【图片预览】exec 和 wait 只补充尚未展示的附件，模型始终接收图片块
                    if !previewed
                        && base64::engine::general_purpose::STANDARD
                            .decode(&b64)
                            .is_ok()
                    {
                        images.push(ToolImage {
                            path: None,
                            mime_type: Some(mime.clone()),
                            base64_data: Some(b64.clone()),
                        });
                    }
                    content_blocks.push(ContentBlock::Image {
                        data: b64,
                        mime_type: mime,
                    });
                }
            }
        }
    }

    let mut body = header;
    let joined = text_lines.join("\n");
    if !joined.is_empty() {
        body.push_str("\nOutput:\n");
        body.push_str(&truncate_chars(&joined, max_chars));
    }
    if let Some(err) = error_text {
        body.push_str("\nError:\n");
        body.push_str(&truncate_chars(&err, 4_000));
    }
    if let Some(attr) = attribution {
        body.push_str("\n\n");
        body.push_str(&attr);
    }

    content_blocks.insert(0, ContentBlock::Text { text: body.clone() });
    ToolOutput {
        content: content_blocks,
        is_error,
        display_output: body,
        diffs,
        images,
        terminate: false,
        keep_open: false,
    }
}

fn parse_image_data_url(url: &str) -> Option<(String, String)> {
    let rest = url.strip_prefix("data:")?;
    let (meta, data) = rest.split_once(";base64,")?;
    let clean: String = data.chars().filter(|c| !c.is_whitespace()).collect();
    if meta.starts_with("image/") && !clean.is_empty() {
        Some((meta.to_string(), clean))
    } else {
        None
    }
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let head: String = text.chars().take(max_chars).collect();
    format!("{head}\n...(output truncated at {max_chars} chars)")
}
