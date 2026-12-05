//! 【内置内核】【Code Mode 模块入口】全面对标 Codex `code-mode` 体系，提供基于嵌入式
//! QuickJS 的隔离持久 Cell 运行时、`exec`/`wait` 元工具、TypeScript 声明生成与并发嵌套工具桥接。

pub mod handlers;
pub mod protocol;
pub mod service;
pub mod ts_schema;
mod worker;

pub use handlers::{CodeModeExecTool, CodeModeWaitTool};
pub use protocol::WorkerCatalogEntry;
pub use service::{CodeModeService, NestedToolDispatcher, format_cell_observation};
pub use ts_schema::{
    CodeModeToolEntry, DEFAULT_MAX_OUTPUT_TOKENS, DEFAULT_WAIT_YIELD_TIME_MS,
    build_exec_tool_description, normalize_js_identifier, parse_exec_source,
    render_tool_ts_signature,
};

/// 对标 Codex 的主脚本执行工具名。
pub const PUBLIC_TOOL_NAME: &str = "exec";
/// 对标 Codex 的持久 Cell 续等/终止工具名。
pub const WAIT_TOOL_NAME: &str = "wait";
