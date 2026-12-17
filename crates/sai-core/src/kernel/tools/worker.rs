//! 【内置内核】【原生 Worker 编排工具】通过 `WorkerHostBridge` 直连宿主 `WorkerRuntime`，
//! 支持在不依赖 `bash` / CLI 的前提下派发并行与异构（`builtin`/`codex`/`claude`/`agy`）Worker，
//! 并按动作与权限参数动态分级风险（允许在 `PLAN` 模式下安全派发只读调研 Worker）。

use serde_json::{Value, json};

use crate::worker::{WorkerPermissionPolicy, WorkerRpcRequest, WorkerRpcResponse};

use super::exposure::{ToolExposure, ToolSearchMeta};
use super::{BoxFuture, KernelTool, ToolContext, ToolOutput, ToolRisk};

/// 内置原生 Worker 编排工具唯一名称。
pub const WORKER_TOOL_NAME: &str = "worker";

/// 内置内核原生 Worker 编排工具（默认 `Deferred`，经 `tool_search` / Jev / Code Mode 按需调用）。
pub struct WorkerTool;

impl KernelTool for WorkerTool {
    fn name(&self) -> &'static str {
        WORKER_TOOL_NAME
    }

    fn description(&self) -> &'static str {
        "Orchestrate parallel or heterogeneous agent workers (builtin kernel, codex, claude, agy) and switch between live sessions and workers directly through the host WorkerRuntime without spawning shell CLI commands. Supports actions: backends, spawn, send, wait, status, list, sessions, attach, detach, merge, cancel, close. Workers inherit the calling session permissions. Use role presets (researcher, coder, reviewer, qa), optional Git worktree isolation (worktree: true), wait: false for non-blocking delegation, and sessions/attach/detach to adopt or release live interactive sessions."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ["backends", "spawn", "send", "wait", "status", "list", "sessions", "attach", "detach", "merge", "cancel", "close"],
                    "description": "Worker orchestration action to execute"
                },
                "session_id": {
                    "type": "string",
                    "description": "Target live session ID for attach (discovered via action='sessions')"
                },
                "acp": {
                    "type": "string",
                    "description": "Target backend for spawn: builtin, codex, claude, agy, or custom ACP command"
                },
                "role": {
                    "type": "string",
                    "description": "Role preset name for spawn (researcher, coder, reviewer, qa, or custom role from worker-roles.json)"
                },
                "name": {
                    "type": "string",
                    "description": "Human-readable worker name for spawn"
                },
                "group": {
                    "type": "string",
                    "description": "Logical group label for fan-in wait across multiple workers"
                },
                "cwd": {
                    "type": "string",
                    "description": "Working directory for spawn (defaults to current session cwd)"
                },
                "prompt": {
                    "type": "string",
                    "description": "Task prompt for spawn or send. Only send to a live worker. For WORKER_CLOSED, spawn a new worker."
                },
                "target": {
                    "type": "string",
                    "description": "Target worker ID (e.g. w-1) or name for send/status/merge/cancel/close/wait"
                },
                "targets": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "List of target worker IDs or names for wait"
                },
                "model": {
                    "type": "string",
                    "description": "Optional model override for spawn"
                },
                "effort": {
                    "type": "string",
                    "description": "Optional thinking effort override for spawn (low, medium, high, xhigh)"
                },
                "scope": {
                    "type": "string",
                    "description": "Optional writable directory allowlist guard for spawn"
                },
                "worktree": {
                    "type": "boolean",
                    "description": "Create an isolated Git worktree branch for spawn"
                },
                "oneshot": {
                    "type": "boolean",
                    "description": "Automatically shut down backend after completing the first turn"
                },
                "wait": {
                    "type": "boolean",
                    "description": "Block until the worker finishes its turn and return its reply/summary"
                },
                "timeout_secs": {
                    "type": "integer",
                    "description": "Timeout in seconds for spawn/send/wait"
                },
                "include_last": {
                    "type": "boolean",
                    "description": "Include last reply text for status (defaults to true)"
                },
                "squash": {
                    "type": "boolean",
                    "description": "Use git merge --squash for merge action"
                },
                "keep": {
                    "type": "boolean",
                    "description": "Keep worktree directory and branch after merge"
                },
                "all": {
                    "type": "boolean",
                    "description": "Close all workers when action is close"
                }
            },
            "required": ["action"]
        })
    }

    fn risk(&self) -> ToolRisk {
        ToolRisk::Interactive
    }

    fn effective_risk(&self, args: &Value) -> ToolRisk {
        classify_worker_action_risk(args)
    }

    fn default_exposure(&self) -> ToolExposure {
        ToolExposure::Deferred
    }

    fn search_meta(&self) -> ToolSearchMeta {
        ToolSearchMeta {
            namespace: "worker",
            keywords: &[
                "worker",
                "subagent",
                "parallel",
                "delegate",
                "spawn",
                "wait",
                "merge",
                "worktree",
                "codex",
                "claude",
                "agy",
                "builtin",
                "派发",
                "并行",
                "子代理",
                "委派",
                "分工",
                "多代理",
            ],
        }
    }

    fn title_for_args(&self, args: &Value) -> String {
        let action = args["action"].as_str().unwrap_or("worker").trim();
        let target = args["name"]
            .as_str()
            .or_else(|| args["target"].as_str())
            .or_else(|| args["group"].as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let acp = args["acp"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        match (target, acp) {
            (Some(t), Some(a)) => format!("worker {action} {t} ({a})"),
            (Some(t), None) => format!("worker {action} {t}"),
            (None, Some(a)) => format!("worker {action} ({a})"),
            (None, None) => format!("worker {action}"),
        }
    }

    fn execute<'a>(
        &'a self,
        _call_id: &'a str,
        args: Value,
        ctx: ToolContext,
    ) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            // 1. 检查宿主是否已挂载 WorkerHostBridge
            let Some(bridge) = ctx.worker_bridge.as_ref() else {
                return ToolOutput::err_text(
                    "当前宿主未启用 WorkerRuntime 桥接，无法使用原生 worker 工具。",
                );
            };

            // 2. 将结构化 JSON 入参转换为标准 WorkerRpcRequest
            let req = match build_worker_request(&args, &ctx) {
                Ok(r) => r,
                Err(msg) => return ToolOutput::err_text(msg),
            };

            // 3. 通过异步桥接派发请求并支持回合取消信号
            let mut cancel = ctx.cancel.clone();
            let resp = tokio::select! {
                biased;
                _ = wait_cancelled(&mut cancel) => {
                    return ToolOutput::err_text("Worker 工具调用已取消");
                }
                res = bridge.dispatch(req) => res,
            };

            // 4. 格式化结构化响应回传给模型
            match resp {
                WorkerRpcResponse::Ok { .. } | WorkerRpcResponse::Sessions { .. } => {
                    let text = serde_json::to_string_pretty(&resp)
                        .unwrap_or_else(|_| "Worker 操作已完成".into());
                    ToolOutput::ok_text(text)
                }
                WorkerRpcResponse::Err { message } if message.starts_with("WORKER_CLOSED") => {
                    ToolOutput::err_text(format!("{message}，请通过 spawn 重新派发任务"))
                }
                WorkerRpcResponse::Err { message } => ToolOutput::err_text(message),
            }
        })
    }
}

/// 【子代理】【只读派发】根据角色参数 args 返回是否强制只读，禁止通过自报权限降低风险等级
fn readonly_role(args: &Value) -> bool {
    matches!(
        opt_str(args, "role")
            .map(|s| s.to_ascii_lowercase())
            .as_deref(),
        Some("researcher" | "reviewer" | "qa")
    )
}

/// 【子代理】【动作分级】根据工具参数 args 返回派发风险，创建工作树始终需要写权限
fn classify_worker_action_risk(args: &Value) -> ToolRisk {
    let action = args["action"]
        .as_str()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    match action.as_str() {
        "merge" => ToolRisk::Write,
        "attach"
            if args["permission"]
                .as_str()
                .is_some_and(|p| p.trim().eq_ignore_ascii_case("auto")) =>
        {
            ToolRisk::Execute
        }
        "attach" | "send" | "cancel" | "close" | "detach" => ToolRisk::Interactive,
        "spawn" if readonly_role(args) && args["worktree"] != true => ToolRisk::Read,
        "spawn" => ToolRisk::Execute,
        _ => ToolRisk::Read,
    }
}

/// 将工具入参 JSON 转换为标准 `WorkerRpcRequest`。
fn build_worker_request(args: &Value, ctx: &ToolContext) -> Result<WorkerRpcRequest, String> {
    let action = args["action"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "缺少必填参数 `action`".to_string())?
        .to_ascii_lowercase();

    match action.as_str() {
        "backends" => Ok(WorkerRpcRequest::Backends),
        "list" => Ok(WorkerRpcRequest::List),
        "sessions" => Ok(WorkerRpcRequest::Sessions),
        "detach" => Ok(WorkerRpcRequest::Detach {
            target: opt_str(args, "target"),
        }),
        "attach" => {
            let session_id = opt_str(args, "session_id")
                .or_else(|| opt_str(args, "target"))
                .ok_or_else(|| "缺少必填参数 `session_id`".to_string())?;
            Ok(WorkerRpcRequest::Attach {
                session_id,
                parent_session_id: Some(ctx.session_id.clone()),
                name: opt_str(args, "name"),
                role: opt_str(args, "role"),
                group: opt_str(args, "group"),
                prompt: opt_str(args, "prompt"),
                permission: Some(WorkerPermissionPolicy::Ask),
                readonly: false,
                scope: opt_str(args, "scope"),
                timeout_secs: args["timeout_secs"].as_u64(),
                oneshot: args["oneshot"].as_bool().unwrap_or(false),
                wait: args["wait"].as_bool().unwrap_or(false),
                depth: ctx.worker_depth,
            })
        }
        "status" => {
            let target = req_str(args, "target")?;
            let include_last = args["include_last"].as_bool().unwrap_or(true);
            Ok(WorkerRpcRequest::Status {
                target,
                include_last,
            })
        }
        "cancel" => Ok(WorkerRpcRequest::Cancel {
            target: req_str(args, "target")?,
        }),
        "close" => {
            let all = args["all"].as_bool().unwrap_or(false);
            let target = opt_str(args, "target");
            if !all && target.is_none() {
                return Err("`close` 动作需提供 `target` 或设置 `all: true`".into());
            }
            Ok(WorkerRpcRequest::Close { target, all })
        }
        "merge" => Ok(WorkerRpcRequest::Merge {
            target: req_str(args, "target")?,
            squash: args["squash"].as_bool().unwrap_or(false),
            keep: args["keep"].as_bool().unwrap_or(false),
        }),
        "send" => Ok(WorkerRpcRequest::Send {
            target: req_str(args, "target")?,
            prompt: req_str(args, "prompt")?,
            timeout_secs: args["timeout_secs"].as_u64(),
            wait: args["wait"].as_bool().unwrap_or(false),
        }),
        "wait" => {
            let mut targets: Vec<String> = args["targets"]
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(str::trim))
                        .filter(|s| !s.is_empty())
                        .map(ToOwned::to_owned)
                        .collect()
                })
                .unwrap_or_default();
            if let Some(single) = opt_str(args, "target")
                && !targets.contains(&single)
            {
                targets.push(single);
            }
            let group = opt_str(args, "group");
            if targets.is_empty() && group.is_none() {
                return Err("`wait` 动作需提供 `target`、`targets` 或 `group`".into());
            }
            Ok(WorkerRpcRequest::Wait {
                targets,
                group,
                timeout_secs: args["timeout_secs"].as_u64(),
            })
        }
        "spawn" => {
            let cwd =
                opt_str(args, "cwd").unwrap_or_else(|| ctx.cwd.to_string_lossy().into_owned());
            Ok(WorkerRpcRequest::Spawn {
                cwd,
                acp: opt_str(args, "acp"),
                model: opt_str(args, "model"),
                effort: opt_str(args, "effort"),
                mode: None,
                name: opt_str(args, "name"),
                role: opt_str(args, "role"),
                group: opt_str(args, "group"),
                prompt: opt_str(args, "prompt"),
                permission: None,
                readonly: readonly_role(args),
                scope: opt_str(args, "scope"),
                timeout_secs: args["timeout_secs"].as_u64(),
                worktree: args["worktree"].as_bool().unwrap_or(false),
                oneshot: args["oneshot"].as_bool().unwrap_or(false),
                wait: args["wait"].as_bool().unwrap_or(false),
                parent_session_id: Some(ctx.session_id.clone()),
                depth: ctx.worker_depth,
            })
        }
        other => Err(format!(
            "不支持的 worker action `{other}`（可选: backends / spawn / send / wait / status / list / sessions / attach / detach / merge / cancel / close）"
        )),
    }
}

fn opt_str(args: &Value, key: &str) -> Option<String> {
    args[key]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

fn req_str(args: &Value, key: &str) -> Result<String, String> {
    opt_str(args, key).ok_or_else(|| format!("缺少必填参数 `{key}`"))
}

async fn wait_cancelled(rx: &mut tokio::sync::watch::Receiver<bool>) {
    if *rx.borrow() {
        return;
    }
    while rx.changed().await.is_ok() {
        if *rx.borrow() {
            return;
        }
    }
    std::future::pending::<()>().await
}
