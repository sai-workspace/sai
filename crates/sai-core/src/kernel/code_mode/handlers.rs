//! 【内置内核】【Code Mode `exec` / `wait` 工具封装】实现面向 LLM 的 `exec` 与 `wait`
//! 两个 `KernelTool`，并将实际执行委托给会话绑定的 `KernelRuntimeBridge` 与 `CodeModeService`。

use std::borrow::Cow;

use serde_json::{Value, json};

use crate::kernel::tools::exposure::{ToolExposure, ToolSearchMeta};
use crate::kernel::tools::{BoxFuture, KernelTool, ToolContext, ToolOutput, ToolRisk};

use super::input_blocks::extract_input_blocks;
use super::ts_schema::{
    DEFAULT_EXEC_YIELD_TIME_MS, DEFAULT_MAX_OUTPUT_TOKENS, DEFAULT_WAIT_YIELD_TIME_MS,
    build_wait_tool_description,
};
use super::{PUBLIC_TOOL_NAME, WAIT_TOOL_NAME};

/// 对标 Codex `CodeModeExecuteHandler` 的 JS 沙箱编排执行工具（`exec`）。
pub struct CodeModeExecTool {
    description: String,
}

impl CodeModeExecTool {
    /// 使用预先渲染的 TypeScript 工具声明描述构造 `exec` 工具实例。
    pub fn new(description: String) -> Self {
        Self { description }
    }
}

impl KernelTool for CodeModeExecTool {
    fn name(&self) -> &'static str {
        PUBLIC_TOOL_NAME
    }

    fn description(&self) -> &'static str {
        "Run JavaScript code in a sandboxed async cell to orchestrate tool calls."
    }

    fn resolved_description(&self) -> Cow<'_, str> {
        Cow::Borrowed(&self.description)
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "code": {
                    "type": "string",
                    "description": "JavaScript async module source to execute inside the Code Mode sandbox. Optionally begins with `// @exec: {\"yield_time_ms\": 30000, \"max_output_tokens\": 10000}` and supports `// @input: <name> <<'END'` Heredoc blocks."
                },
                "yield_time_ms": {
                    "type": "integer",
                    "description": format!("Maximum milliseconds to wait before yielding a running cell (default {DEFAULT_EXEC_YIELD_TIME_MS}).")
                },
                "max_output_tokens": {
                    "type": "integer",
                    "description": format!("Approximate token budget for returned output (default {DEFAULT_MAX_OUTPUT_TOKENS}).")
                }
            },
            "required": ["code"]
        })
    }

    fn risk(&self) -> ToolRisk {
        ToolRisk::Interactive
    }

    fn acp_kind(&self) -> &'static str {
        "code_mode"
    }

    fn default_exposure(&self) -> ToolExposure {
        ToolExposure::DirectModelOnly
    }

    fn search_meta(&self) -> ToolSearchMeta {
        ToolSearchMeta {
            namespace: "code_mode",
            keywords: &["exec", "javascript", "sandbox", "code_mode", "脚本编排"],
        }
    }

    fn title_for_args(&self, args: &Value) -> String {
        let stripped = args["code"]
            .as_str()
            .map(|raw| {
                extract_input_blocks(raw)
                    .map(|p| p.code)
                    .unwrap_or_else(|_| raw.to_string())
            })
            .unwrap_or_default();
        let first = stripped
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty() && !l.starts_with("// @exec:") && !l.starts_with("// @input:"))
            .unwrap_or("exec");
        let brief: String = first.chars().take(48).collect();
        format!("exec: {brief}")
    }

    fn execute<'a>(
        &'a self,
        call_id: &'a str,
        args: Value,
        ctx: ToolContext,
    ) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            let Some(bridge) = ctx.runtime_bridge.clone() else {
                return ToolOutput::err_text("Code Mode 运行时未绑定到当前会话");
            };
            bridge.execute_code_mode_exec(call_id, args, ctx).await
        })
    }
}

/// 对标 Codex `CodeModeWaitHandler` 的持久 Cell 续等与终止控制工具（`wait`）。
pub struct CodeModeWaitTool {
    description: String,
}

impl Default for CodeModeWaitTool {
    fn default() -> Self {
        Self {
            description: build_wait_tool_description(),
        }
    }
}

impl KernelTool for CodeModeWaitTool {
    fn name(&self) -> &'static str {
        WAIT_TOOL_NAME
    }

    fn description(&self) -> &'static str {
        "Wait on or terminate a yielded Code Mode exec cell."
    }

    fn resolved_description(&self) -> Cow<'_, str> {
        Cow::Borrowed(&self.description)
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "cell_id": {
                    "type": "string",
                    "description": "Identifier of the running exec cell (e.g. `cell-1`)."
                },
                "yield_time_ms": {
                    "type": "integer",
                    "description": format!("Wait duration in milliseconds before yielding again (default {DEFAULT_WAIT_YIELD_TIME_MS}).")
                },
                "max_tokens": {
                    "type": "integer",
                    "description": format!("Approximate output token budget for this wait call (default {DEFAULT_MAX_OUTPUT_TOKENS}).")
                },
                "terminate": {
                    "type": "boolean",
                    "description": "Set true to immediately terminate and close the running cell."
                }
            },
            "required": ["cell_id"]
        })
    }

    fn risk(&self) -> ToolRisk {
        ToolRisk::Interactive
    }

    fn acp_kind(&self) -> &'static str {
        "code_mode"
    }

    fn default_exposure(&self) -> ToolExposure {
        ToolExposure::DirectModelOnly
    }

    fn search_meta(&self) -> ToolSearchMeta {
        ToolSearchMeta {
            namespace: "code_mode",
            keywords: &["wait", "cell", "terminate", "code_mode"],
        }
    }

    fn title_for_args(&self, args: &Value) -> String {
        let cid = args["cell_id"].as_str().unwrap_or("cell");
        if args["terminate"].as_bool() == Some(true) {
            format!("wait(terminate {cid})")
        } else {
            format!("wait({cid})")
        }
    }

    fn execute<'a>(
        &'a self,
        call_id: &'a str,
        args: Value,
        ctx: ToolContext,
    ) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            let Some(bridge) = ctx.runtime_bridge.clone() else {
                return ToolOutput::err_text("Code Mode 运行时未绑定到当前会话");
            };
            bridge.execute_code_mode_wait(call_id, args, ctx).await
        })
    }
}
