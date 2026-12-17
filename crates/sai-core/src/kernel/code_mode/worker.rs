//! 【内置内核】【Code Mode 隔离 QuickJS 工作线程】为每个持久 `exec` Cell 运行独立
//! `rquickjs` 运行时实例（128 MiB 内存限额、1 MiB 栈限额、原子硬中断标志与 `setTimeout` 事件循环），
//! 保证同步死循环也能在 `terminate: true` 或会话取消时毫秒级安全终止。

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc as std_mpsc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use rquickjs::{CaughtError, Context as JsContext, Function, Object, Promise, Runtime};
use tokio::sync::mpsc as tokio_mpsc;

use super::protocol::{CellLaunchPayload, HostToolReply, WorkerEvent};

const MAX_JS_MEMORY_BYTES: usize = 128 * 1024 * 1024;
const MAX_JS_STACK_BYTES: usize = 1024 * 1024;
const MAX_SOURCE_BYTES: usize = 512 * 1024;
const INTERRUPT_POLL_SLICE: Duration = Duration::from_millis(25);
const PRELUDE_JS: &str = include_str!("prelude.js");

/// 在独立 OS 线程上启动单个 QuickJS Cell 工作循环，通过有界中断与双通道与 Tokio 宿主通信。
///
/// 参数:
/// - `payload`: 脚本源码、嵌套工具目录与初始会话 `store` 快照
/// - `interrupt`: 宿主终止/取消原子标志（置 `true` 时 QuickJS 中断钩子立刻停止执行）
/// - `event_tx`: 向 Tokio 监护任务回传 `WorkerEvent` 的异步发送端
/// - `reply_rx`: 接收宿主嵌套工具执行结果 `HostToolReply` 的同步接收端
pub fn spawn_cell_worker(
    payload: CellLaunchPayload,
    interrupt: Arc<AtomicBool>,
    event_tx: tokio_mpsc::UnboundedSender<WorkerEvent>,
    reply_rx: std_mpsc::Receiver<HostToolReply>,
) -> Result<()> {
    std::thread::Builder::new()
        .name("sai-code-cell".into())
        .spawn(move || {
            if let Err(err) = run_worker_vm(payload, &interrupt, &event_tx, &reply_rx) {
                let msg = if interrupt.load(Ordering::Relaxed) {
                    "Script terminated".to_string()
                } else {
                    err.to_string()
                };
                let _ = event_tx.send(WorkerEvent::Done {
                    error: Some(msg),
                    writes: BTreeMap::new(),
                });
            }
        })
        .context("启动 Code Mode 工作线程失败")?;
    Ok(())
}

fn run_worker_vm(
    payload: CellLaunchPayload,
    interrupt: &Arc<AtomicBool>,
    event_tx: &tokio_mpsc::UnboundedSender<WorkerEvent>,
    reply_rx: &std_mpsc::Receiver<HostToolReply>,
) -> Result<()> {
    if payload.code.len() > MAX_SOURCE_BYTES {
        bail!("Code Mode 脚本长度超出 {} 字节安全上限", MAX_SOURCE_BYTES);
    }

    // 1. 初始化受限 QuickJS Runtime（内存、调用栈与原子硬中断钩子）
    let runtime = Runtime::new().context("初始化 QuickJS 运行时失败")?;
    runtime.set_memory_limit(MAX_JS_MEMORY_BYTES);
    runtime.set_max_stack_size(MAX_JS_STACK_BYTES);
    let irq_flag = Arc::clone(interrupt);
    runtime.set_interrupt_handler(Some(Box::new(move || irq_flag.load(Ordering::Relaxed))));

    let js_ctx = JsContext::full(&runtime).context("创建 QuickJS 上下文失败")?;
    let timers: Rc<RefCell<BTreeMap<u64, Instant>>> = Rc::new(RefCell::new(BTreeMap::new()));

    js_ctx.with(|ctx| -> Result<()> {
        // 2. 注入宿主桥接函数：事件发射、定时器调度与取消
        let tx_emit = event_tx.clone();
        let emit_fn = Function::new(ctx.clone(), move |json: String| -> rquickjs::Result<()> {
            let event: WorkerEvent =
                serde_json::from_str(&json).map_err(|_| rquickjs::Error::Unknown)?;
            tx_emit.send(event).map_err(|_| rquickjs::Error::Unknown)
        })?;

        let timers_sched = Rc::clone(&timers);
        let sched_timer_fn = Function::new(ctx.clone(), move |id: u64, delay_ms: u64| {
            let deadline = Instant::now() + Duration::from_millis(delay_ms.min(600_000));
            timers_sched.borrow_mut().insert(id, deadline);
        })?;

        let timers_clear = Rc::clone(&timers);
        let clear_timer_fn = Function::new(ctx.clone(), move |id: u64| {
            timers_clear.borrow_mut().remove(&id);
        })?;

        // 3. 装载深度冻结的 prelude 沙箱环境并启动顶层 async 脚本
        let factory: Function = ctx.eval(PRELUDE_JS).map_err(|e| {
            anyhow::anyhow!(
                "加载 Code Mode prelude 失败: {}",
                CaughtError::from_error(&ctx, e)
            )
        })?;
        let seed_json = serde_json::to_string(&payload)?;
        let controller: Object = factory
            .call((emit_fn, sched_timer_fn, clear_timer_fn, seed_json))
            .map_err(|e| anyhow::anyhow!("{}", CaughtError::from_error(&ctx, e)))?;

        let run_fn: Function = controller.get("run")?;
        let resolve_fn: Function = controller.get("resolveTool")?;
        let fire_timer_fn: Function = controller.get("fireTimer")?;
        let pending_fn: Function = controller.get("pendingWorkCount")?;

        let promise: Promise = run_fn
            .call((payload.code,))
            .map_err(|e| anyhow::anyhow!("{}", CaughtError::from_error(&ctx, e)))?;

        // 4. 驱动微任务、到期定时器与宿主嵌套工具回复的协同事件循环
        loop {
            if interrupt.load(Ordering::Relaxed) {
                let _ = event_tx.send(WorkerEvent::Done {
                    error: Some("Script terminated".into()),
                    writes: BTreeMap::new(),
                });
                return Ok(());
            }

            if let Some(settled) = promise.result::<String>() {
                let completion_json =
                    settled.map_err(|e| anyhow::anyhow!("{}", CaughtError::from_error(&ctx, e)))?;
                let done_val: serde_json::Value = serde_json::from_str(&completion_json)?;
                let error = done_val["error"].as_str().map(String::from);
                let writes = serde_json::from_value(done_val["writes"].clone()).unwrap_or_default();
                let _ = event_tx.send(WorkerEvent::Done { error, writes });
                return Ok(());
            }

            // 4.1 触发全部已到期的 setTimeout 回调
            let now = Instant::now();
            let due_ids: Vec<u64> = timers
                .borrow()
                .iter()
                .filter_map(|(&id, &dl)| (dl <= now).then_some(id))
                .collect();
            if !due_ids.is_empty() {
                for id in due_ids {
                    timers.borrow_mut().remove(&id);
                    fire_timer_fn
                        .call::<_, ()>((id,))
                        .map_err(|e| anyhow::anyhow!("{}", CaughtError::from_error(&ctx, e)))?;
                }
                continue;
            }

            // 4.2 排空待执行 Promise 微任务
            if ctx.execute_pending_job() {
                continue;
            }

            // 4.3 检查是否还有在途工具调用或定时器；若无则判定顶层 Promise 悬挂停滞
            let pending: usize = pending_fn.call(())?;
            if pending == 0 {
                let _ = event_tx.send(WorkerEvent::Done {
                    error: Some(
                        "Script stalled: unresolved Promise with no pending tool calls or timers"
                            .into(),
                    ),
                    writes: BTreeMap::new(),
                });
                return Ok(());
            }

            // 4.4 阻塞等待下一个宿主工具回复或最近定时器到期（每 25ms 复检中断标志）
            let next_timer_wait = timers
                .borrow()
                .values()
                .min()
                .map(|&dl| dl.saturating_duration_since(Instant::now()))
                .unwrap_or(INTERRUPT_POLL_SLICE);
            let wait_for = next_timer_wait.min(INTERRUPT_POLL_SLICE);
            match reply_rx.recv_timeout(wait_for) {
                Ok(reply) => {
                    let reply_json = serde_json::to_string(&reply)?;
                    resolve_fn
                        .call::<_, ()>((reply_json,))
                        .map_err(|e| anyhow::anyhow!("{}", CaughtError::from_error(&ctx, e)))?;
                }
                Err(std_mpsc::RecvTimeoutError::Timeout) => {}
                Err(std_mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
            }
        }
    })
}
