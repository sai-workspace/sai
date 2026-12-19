//! 【上下文自管理】【`context_freehand` 内置工具】仅在 FreeHand 实验性开关开启时作为
//! `DirectModelOnly` 顶层工具暴露给模型，串行执行 `inspect` / `shorten` / `drop` / `recall` / `handoff`。

use serde_json::{Value, json};

use crate::kernel::session::freehand::{FREEHAND_TOOL_NAME, SUMMARY_LIMIT};

use super::exposure::{ToolExposure, ToolSearchMeta};
use super::{BoxFuture, KernelTool, ToolContext, ToolExecutionMode, ToolOutput, ToolRisk};

/// 模型自主管理上下文的工具实现（零审批直行、串行顺序校验、禁止流式预执行）。
pub struct ContextFreehandTool;

impl KernelTool for ContextFreehandTool {
    fn name(&self) -> &'static str {
        FREEHAND_TOOL_NAME
    }

    fn description(&self) -> &'static str {
        "Manage your own context: inspect usage and active entries in chronological order, \
         shorten or drop earlier entries, recall an original user, assistant, or tool-result \
         entry (including images), or hand off to a fresh or partially kept context starting \
         from your summary."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ["inspect", "shorten", "drop", "recall", "handoff"],
                    "description": "Operation to perform on your active or archived session context."
                },
                "id": {
                    "type": "string",
                    "description": "Session entry ID from inspect. Required for shorten, drop, and recall. Optional for handoff: keep this user or assistant entry (not the first message in context unless preceded by a read-only summary) and everything after it verbatim; omit to start fresh from the summary alone."
                },
                "summary": {
                    "type": "string",
                    "minLength": 1,
                    "maxLength": SUMMARY_LIMIT,
                    "description": format!("Replacement text for shorten or handoff, up to {SUMMARY_LIMIT} characters.")
                },
                "offset": {
                    "type": "integer",
                    "minimum": 0,
                    "description": "Page offset for inspect (entry index) or recall (character offset). Use the next offset returned by the previous page."
                },
                "archived": {
                    "type": "boolean",
                    "description": "For inspect: list entries no longer in context (dropped, or behind a handoff or compaction) so you can recall them."
                }
            },
            "required": ["action"]
        })
    }

    fn risk(&self) -> ToolRisk {
        ToolRisk::Read
    }

    fn execution_mode(&self) -> ToolExecutionMode {
        // 串行执行保障同批次多条 shorten/drop 按严格顺序校验与累积，杜绝并发竞态
        ToolExecutionMode::Sequential
    }

    fn is_read_only_prefetch_safe(&self) -> bool {
        // 依赖落盘后的当前助手消息 ID 与回合收集器，禁止流式提前预执行
        false
    }

    fn default_exposure(&self) -> ToolExposure {
        // 由 DynamicToolGates.freehand_enabled 动态门控：关闭时完全隐藏，开启时提升为 DirectModelOnly
        ToolExposure::Hidden
    }

    fn search_meta(&self) -> ToolSearchMeta {
        ToolSearchMeta {
            namespace: "context",
            keywords: &[
                "context",
                "freehand",
                "inspect",
                "shorten",
                "drop",
                "handoff",
                "recall",
                "compact",
                "上下文",
                "压缩",
                "自管理",
            ],
        }
    }

    fn acp_kind(&self) -> &'static str {
        "other"
    }

    fn title_for_args(&self, args: &Value) -> String {
        match args["action"].as_str() {
            Some(action) if !action.trim().is_empty() => format!("管理上下文 ({action})"),
            _ => "管理上下文".into(),
        }
    }

    fn execute<'a>(
        &'a self,
        _call_id: &'a str,
        args: Value,
        ctx: ToolContext,
    ) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            let Some(bridge) = ctx.runtime_bridge else {
                return ToolOutput::err_text(
                    "context_freehand 缺少会话运行时桥接，当前环境无法执行",
                );
            };
            bridge.execute_context_freehand(args).await
        })
    }
}
