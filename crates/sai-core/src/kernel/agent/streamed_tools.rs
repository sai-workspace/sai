//! 【内置内核】【前导只读流式预执行器】迁移自 `sai` 的零副作用流式优化：
//! 1. 在 LLM SSE 流仍在输出后续工具调用或文本期间，一旦前导工具调用参数拼装完成
//!    （`StreamDelta::ToolCallReady`），若为免审批纯只读并行工具则立即后台预执行（最多 8 个）；
//! 2. 一旦遇到任意写/执行/串行/元网关工具立刻 `sealed` 封口，严禁越过写操作投机预读；
//! 3. 若流报错、取消或因 `max_tokens` 截断，析构 `Drop` 自动 `abort` 全部未认领预执行任务，零副作用泄露。

use std::collections::HashMap;

use serde_json::Value;
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::kernel::goal::runtime::GoalRuntimeHandle;
use crate::kernel::tools::exposure::SessionToolVisibility;
use crate::kernel::tools::history::SessionHistoryHandle;
use crate::kernel::tools::router::{ResolvedToolCall, ToolRouter};
use crate::kernel::tools::{ToolOutput, UserSteerSignal};

use super::loop_runner::LoopRuntime;
use super::tool_events::build_tool_context;

/// 单轮流式响应允许前导预执行的最大只读工具数。
const MAX_STREAMED_PREFETCH_READS: usize = 8;

/// 单个正在后台运行的只读预执行任务（析构时自动 `abort` 未认领句柄）。
pub(super) struct PrefetchedRead {
    handle: Option<JoinHandle<ToolOutput>>,
    lifetime: Option<watch::Sender<bool>>,
}

impl PrefetchedRead {
    /// 【后台托管】【预读识别】返回当前预执行是否为支持独立移交的检索。
    pub(super) fn is_search(&self) -> bool {
        self.lifetime.is_some()
    }

    /// 等待预执行任务完成并返回结果（认领后解除析构自动中止）。
    pub(super) async fn await_output(mut self) -> Option<ToolOutput> {
        let result = self.handle.as_mut()?.await.ok();
        self.handle.take();
        result
    }
}

impl Drop for PrefetchedRead {
    fn drop(&mut self) {
        if let Some(handle) = self.handle.take() {
            handle.abort();
        }
    }
}

/// 绑定单次 LLM 流式调用生命周期的前导只读预执行缓存。
#[derive(Default)]
pub(super) struct StreamedReadPrefetcher {
    pending: HashMap<String, PrefetchedRead>,
    count: usize,
    sealed: bool,
}

impl StreamedReadPrefetcher {
    /// 当线协议流式解析完成一条工具调用时，判断是否满足前导纯只读条件并启动预执行。
    ///
    /// 参数:
    /// - `call_id`: 本条工具调用 ID
    /// - `wire_name`: 模型输出的工具名称
    /// - `arguments`: 已完整解析的参数 JSON
    /// - `runtime`: 共享内核运行时依赖
    /// - `router`: 当前回合不可变 `ToolRouter`
    /// - `visibility`: 流启动时的会话工具可见性快照
    /// - `session_id`: 当前会话 ID
    /// - `cwd`: 当前工作目录
    /// - `goal_runtime`: 可选 Goal 运行时句柄
    /// - `history_handle`: 可选无损历史检索句柄
    /// - `steer_signal`: 批次用户插话监听句柄
    /// - `cancel`: 回合取消监听端
    #[allow(clippy::too_many_arguments)]
    pub(super) fn on_tool_call_ready(
        &mut self,
        call_id: String,
        wire_name: String,
        arguments: Value,
        runtime: &LoopRuntime,
        router: &ToolRouter,
        visibility: &SessionToolVisibility,
        session_id: &str,
        cwd: &str,
        goal_runtime: Option<GoalRuntimeHandle>,
        history_handle: Option<SessionHistoryHandle>,
        steer_signal: Option<UserSteerSignal>,
        cancel: watch::Receiver<bool>,
    ) {
        if self.sealed
            || self.count >= MAX_STREAMED_PREFETCH_READS
            || *cancel.borrow()
            || self.pending.contains_key(&call_id)
        {
            return;
        }

        // 1. 仅放行通过路由校验、非可变且允许预读的纯只读并行工具；遇其余调用立刻封口
        let ResolvedToolCall::Ready { args, tool, .. } =
            router.resolve_call(&wire_name, &arguments, visibility)
        else {
            self.sealed = true;
            return;
        };
        if !tool.is_read_only_prefetch_safe() {
            self.sealed = true;
            return;
        }

        // 2. 启动后台预执行任务（不提前向外发 ToolCallUpdate，等待批执行器按原序统一收口）
        self.count += 1;
        let rt = runtime.clone();
        let sid = session_id.to_string();
        let cwd_s = cwd.to_string();
        let cid = call_id.clone();
        // 【后台托管】【预读检索】预读句柄拥有独立取消通道，认领后由前台或后台等待者负责中止
        let (lifetime, cancel) =
            if crate::kernel::tools::background::BackgroundTaskManager::supports_search(
                tool.name(),
                &cid,
            ) {
                let (tx, rx) = watch::channel(false);
                (Some(tx), rx)
            } else {
                (None, cancel)
            };
        let handle = tokio::spawn(async move {
            let ctx = build_tool_context(
                &rt,
                &sid,
                &cwd_s,
                &cid,
                goal_runtime,
                history_handle,
                None,
                steer_signal,
                cancel,
            );
            tool.execute(&cid, args, ctx).await
        });
        self.pending.insert(
            call_id,
            PrefetchedRead {
                handle: Some(handle),
                lifetime,
            },
        );
    }

    /// 认领已预执行的只读任务句柄（由 `execute_tool_batch` 按 `call_id` 取走，避免重复执行）。
    pub(super) fn take(&mut self, call_id: &str) -> Option<PrefetchedRead> {
        self.pending.remove(call_id)
    }
}
