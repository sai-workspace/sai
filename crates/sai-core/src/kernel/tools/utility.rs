//! 【内置内核】【上下文预算与时钟辅助工具】迁移自 Codex `get_context_remaining` 与
//! `clock.curr_time`，按需向模型回报精确上下文余量与实时时间戳，不污染冻结系统提示词。

use serde_json::{Value, json};

use super::exposure::{ToolExposure, ToolSearchMeta};
use super::{BoxFuture, KernelTool, ToolContext, ToolOutput, ToolRisk};

/// 查询当前模型上下文窗口余量与自动压缩水位的延迟工具（对标 Codex `get_context_remaining`）。
pub struct GetContextRemainingTool;

impl KernelTool for GetContextRemainingTool {
    fn name(&self) -> &'static str {
        "get_context_remaining"
    }

    fn description(&self) -> &'static str {
        "Return exact active context window capacity, estimated used tokens, remaining tokens, and auto-compaction threshold for the current session."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {},
            "additionalProperties": false
        })
    }

    fn risk(&self) -> ToolRisk {
        ToolRisk::Read
    }

    fn default_exposure(&self) -> ToolExposure {
        ToolExposure::Deferred
    }

    fn search_meta(&self) -> ToolSearchMeta {
        ToolSearchMeta {
            namespace: "utility",
            keywords: &[
                "context",
                "tokens",
                "budget",
                "remaining",
                "compaction",
                "上下文余量",
                "预算",
            ],
        }
    }

    fn execute<'a>(
        &'a self,
        _call_id: &'a str,
        _args: Value,
        ctx: ToolContext,
    ) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            let Some(bridge) = &ctx.runtime_bridge else {
                return ToolOutput::err_text("当前运行环境未绑定会话上下文统计桥接");
            };
            let snap = bridge.context_remaining().await;
            let used_pct = if snap.effective_limit > 0 {
                (snap.estimated_used as f64 / snap.effective_limit as f64) * 100.0
            } else {
                0.0
            };
            ToolOutput::ok_text(
                serde_json::to_string_pretty(&json!({
                    "model": snap.model,
                    "context_window": snap.context_window,
                    "effective_limit": snap.effective_limit,
                    "estimated_used_tokens": snap.estimated_used,
                    "remaining_tokens": snap.remaining_tokens,
                    "used_percent": (used_pct * 10.0).round() / 10.0,
                    "auto_compact_threshold": snap.auto_compact_threshold,
                    "auto_compact_enabled": snap.auto_compact_enabled,
                }))
                .unwrap_or_default(),
            )
        })
    }
}

/// 按需获取当前精确本地/UTC 时间与时区偏移的延迟工具（对标 Codex `clock.curr_time`）。
pub struct ClockNowTool;

impl KernelTool for ClockNowTool {
    fn name(&self) -> &'static str {
        "clock_now"
    }

    fn description(&self) -> &'static str {
        "Return the exact current local time, UTC timestamp, timezone offset, and Unix epoch seconds."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {},
            "additionalProperties": false
        })
    }

    fn risk(&self) -> ToolRisk {
        ToolRisk::Read
    }

    fn default_exposure(&self) -> ToolExposure {
        ToolExposure::Deferred
    }

    fn search_meta(&self) -> ToolSearchMeta {
        ToolSearchMeta {
            namespace: "utility",
            keywords: &[
                "clock",
                "time",
                "date",
                "timestamp",
                "timezone",
                "当前时间",
                "日期",
            ],
        }
    }

    fn execute<'a>(
        &'a self,
        _call_id: &'a str,
        _args: Value,
        _ctx: ToolContext,
    ) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            let local = chrono::Local::now();
            let utc = chrono::Utc::now();
            ToolOutput::ok_text(
                serde_json::to_string_pretty(&json!({
                    "local_rfc3339": local.to_rfc3339(),
                    "utc_rfc3339": utc.to_rfc3339(),
                    "local_date": local.format("%Y-%m-%d").to_string(),
                    "local_time": local.format("%H:%M:%S").to_string(),
                    "timezone_offset": local.format("%:z").to_string(),
                    "unix_seconds": utc.timestamp(),
                }))
                .unwrap_or_default(),
            )
        })
    }
}
