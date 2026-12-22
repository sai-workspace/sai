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
        "Manage [ctx:N] history. Inspect, recall originals or preview before writing. Finish other tools and answer first. A single write-only call must be the final block. Success ends the turn without further text."
    }

    fn parameters(&self) -> Value {
        json!({
            "type":"object", "required":["ops"],"additionalProperties":false,
            "properties":{
                "preview":{"type":"boolean","description":"Validate and estimate without committing edits (default false)."},
                "ops":{"type":"array","minItems":1,"items":{
                    "type":"object","required":["op"],"additionalProperties":false,
                    "properties":{
                        "op":{"type":"string","enum":["inspect","shorten","drop","recall","handoff"]},
                        "ids":{"type":"array","minItems":1,"items":{"type":"string","minLength":1},"description":"Required for shorten (one ID or one inclusive range), drop and recall. Examples: [\"3..7\"], [\"9\",\"12..15\",\"s1\"]. Recall ranges require original endpoints. Drop a user or assistant to remove its exchange or complete tool group."},
                        "text":{"type":"string","minLength":1,"maxLength":SUMMARY_LIMIT,"description":"Shorten to facts and evidence. For handoff preserve requests, corrections, constraints, decisions, paths, fixes, verification, unfinished work, the next action and recall IDs."},
                        "keep_from":{"type":"string","description":"Handoff alone: preserve this user or assistant onward. Omit for full handoff."},
                        "offset":{"type":"integer","minimum":0,"description":"Inspect entry index or single recall character offset."},
                        "archived":{"type":"boolean","description":"Inspect archived originals rather than active entries."}
                    }
                }}
            }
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
        // 【上下文自管理】【执行顺序】需要完整助手消息和回合收集器，禁止流式预执行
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
        if let Some(ops) = args["ops"].as_array() {
            let kind = if args["preview"].as_bool() == Some(true) {
                "预览"
            } else {
                "管理"
            };
            return format!("{kind}上下文 ({} 项)", ops.len());
        }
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
