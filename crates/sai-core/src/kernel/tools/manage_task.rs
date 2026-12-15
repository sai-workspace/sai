//! 【内置内核】【后台任务管理工具】提供 `manage_task`（`list` / `status` / `wait` / `stop`）工具接口，
//! 支持用户实时插话（`Ctrl+S`）提前结束 `wait` 阻塞而不杀死运行中的后台任务。

use serde_json::{Value, json};

use super::{BoxFuture, KernelTool, ToolContext, ToolOutput, ToolRisk};

/// 内置后台任务管理工具（`list` / `status` / `wait` / `stop`）。
pub struct ManageTaskTool;

impl KernelTool for ManageTaskTool {
    fn name(&self) -> &'static str {
        "manage_task"
    }

    fn description(&self) -> &'static str {
        "Inspect, wait for, or stop background searches, web fetches and shell commands in the current session. \
         Actions: 'list' (list all tasks), 'status' (show task status, log path, and recent tail output), \
         'wait' (wait up to wait_seconds for completion), 'stop' (cancel a search or terminate a command process tree; pass task_id='all' to stop all running tasks). \
         Prefer waiting for automatic completion notifications instead of polling in a tight loop."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ["list", "status", "wait", "stop"],
                    "description": "Operation to perform on background tasks"
                },
                "task_id": {
                    "type": "string",
                    "description": "Target task ID (e.g. 'bg-1'; for 'stop' also accepts 'all'). Required for status, wait, and stop."
                },
                "tail_lines": {
                    "type": "integer",
                    "description": "Optional number of trailing output lines to return for status/wait (default 100, max 2000)"
                },
                "wait_seconds": {
                    "type": "number",
                    "description": "Optional max seconds to wait when action='wait' (default 30, max 300)"
                }
            },
            "required": ["action"]
        })
    }

    fn risk(&self) -> ToolRisk {
        ToolRisk::Read
    }

    fn title_for_args(&self, args: &Value) -> String {
        let action = args["action"].as_str().unwrap_or("list").trim();
        let tid = args["task_id"].as_str().unwrap_or("").trim();
        if tid.is_empty() {
            format!("manage_task {action}")
        } else {
            format!("manage_task {action} {tid}")
        }
    }

    fn execute<'a>(
        &'a self,
        _call_id: &'a str,
        args: Value,
        ctx: ToolContext,
    ) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            let Some(mgr) = ctx.background_tasks.as_ref() else {
                return ToolOutput::err_text("当前运行环境未启用后台任务托管器。");
            };
            let action = args["action"].as_str().unwrap_or("").trim();
            let tail_lines = args["tail_lines"]
                .as_u64()
                .map(|n| n as usize)
                .unwrap_or(100);
            match action {
                "list" => ToolOutput::ok_text(mgr.list_for_session(&ctx.session_id)),
                "status" => {
                    let Some(tid) = args["task_id"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    else {
                        return ToolOutput::err_text("manage_task(status) 缺少必填参数: task_id");
                    };
                    match mgr.status_and_output(&ctx.session_id, tid, tail_lines) {
                        Ok(text) => ToolOutput::ok_text(text),
                        Err(err) => ToolOutput::err_text(err),
                    }
                }
                "wait" => {
                    let Some(tid) = args["task_id"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    else {
                        return ToolOutput::err_text("manage_task(wait) 缺少必填参数: task_id");
                    };
                    let wait_secs = args["wait_seconds"].as_f64().unwrap_or(30.0);
                    if !wait_secs.is_finite() || wait_secs <= 0.0 || wait_secs > 300.0 {
                        return ToolOutput::err_text(
                            "manage_task(wait) 参数无效: wait_seconds 必须为 (0, 300] 范围内的正数",
                        );
                    }
                    match mgr
                        .wait_task(
                            &ctx.session_id,
                            tid,
                            wait_secs,
                            tail_lines,
                            ctx.cancel,
                            ctx.user_steer,
                        )
                        .await
                    {
                        Ok(text) => ToolOutput::ok_text(text),
                        Err(err) => ToolOutput::err_text(err),
                    }
                }
                "stop" => {
                    let Some(tid) = args["task_id"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    else {
                        return ToolOutput::err_text("manage_task(stop) 缺少必填参数: task_id");
                    };
                    match mgr.stop_task(&ctx.session_id, tid).await {
                        Ok(text) => ToolOutput::ok_text(text),
                        Err(err) => ToolOutput::err_text(err),
                    }
                }
                other => ToolOutput::err_text(format!(
                    "manage_task 无效 action `{other}`（可选: list / status / wait / stop）"
                )),
            }
        })
    }
}
