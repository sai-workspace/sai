//! 【内置内核】【Code Mode Cell 通信协议】定义持久 QuickJS Cell 线程与异步宿主调度器之间
//! 的初始化载荷、增量事件、嵌套工具调用回复以及对标 Codex 的结构化 Cell 响应状态。

use std::collections::BTreeMap;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::acp::ToolDiff;

use super::diagnostics::NestedCallRecord;

/// 注入到 QuickJS `prelude.js` 的单条工具目录元数据。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkerCatalogEntry {
    pub js_name: String,
    pub tool_name: String,
    #[serde(default)]
    pub namespace: String,
    pub description: String,
    pub signature: String,
    pub parameters: Value,
}

/// 启动单个 QuickJS Cell 所需的初始化参数包。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CellLaunchPayload {
    pub code: String,
    pub catalog: Vec<WorkerCatalogEntry>,
    pub store: BTreeMap<String, Value>,
    #[serde(default)]
    pub inputs: BTreeMap<String, String>,
}

/// QuickJS Cell 线程向 Tokio 宿主监护任务发送的事件流。
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WorkerEvent {
    /// 文本或图片输出项，已随嵌套工具发送的图片只需继续传给模型
    Output {
        kind: String,
        value: String,
        #[serde(default)]
        previewed: bool,
    },
    /// 立即透传给前端的实时通知片段
    Notify { value: String },
    /// 脚本主动调用 `yield_control()` 请求立刻向模型回传已缓冲输出
    YieldControl,
    /// 脚本发起一次异步嵌套工具调用（支持 `Promise.all` 并发发出多条）
    ToolCall {
        id: u64,
        tool_name: String,
        #[serde(default)]
        arguments: Value,
    },
    /// 脚本执行彻底结束（成功、异常或被中断）
    Done {
        #[serde(default)]
        error: Option<String>,
        #[serde(default)]
        writes: BTreeMap<String, Option<StoreSetWrapper>>,
    },
}

/// 包装写入值以区分“删除键 (`null`)”与“写入 `null` 值 (`{ "value": null }`)”。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoreSetWrapper {
    pub value: Value,
}

/// 宿主完成嵌套工具调用后回传给 QuickJS Cell 线程的回复帧。
#[derive(Debug, Clone, Serialize)]
pub struct HostToolReply {
    pub id: u64,
    pub ok: bool,
    pub value: Value,
    pub error: Option<String>,
}

/// Cell 产生的单条结构化输出内容项（对标 Codex `FunctionCallOutputContentItem`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CellOutputItem {
    Text(String),
    ImageDataUrl { url: String, previewed: bool },
}

/// 对标 Codex `RuntimeResponse` 的单次 `exec` / `wait` 观测响应。
#[derive(Debug, Clone)]
pub enum CellObservation {
    /// Cell 仍在后台运行，携带 `cell_id` 与本次新增输出片段
    Yielded {
        cell_id: String,
        items: Vec<CellOutputItem>,
        wall_time: Duration,
    },
    /// Cell 已被显式 `terminate: true` 或取消信号终止
    Terminated {
        cell_id: String,
        items: Vec<CellOutputItem>,
        diffs: Vec<ToolDiff>,
        wall_time: Duration,
    },
    /// Cell 已完整运行结束（`error = None` 为成功，`Some` 为脚本报错）
    Completed {
        #[allow(dead_code)]
        cell_id: String,
        items: Vec<CellOutputItem>,
        error: Option<String>,
        call_traces: Vec<NestedCallRecord>,
        diffs: Vec<ToolDiff>,
        wall_time: Duration,
    },
}
