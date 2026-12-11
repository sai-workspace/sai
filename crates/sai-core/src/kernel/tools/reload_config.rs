//! 【内置内核】【配置校验与热重载工具】提供延迟工具 `reload_config`，让模型在修改
//! `models.json`、`agent.json`、`acp.json`、`prefs.json`、`worker-roles.json`、自定义主题或指令文件后，
//! 无需重启 `sai` 即可校验 JSON 合法性并热重载内核与 TUI 宿主状态。

use serde_json::{Value, json};

use super::exposure::{ToolExposure, ToolSearchMeta};
use super::{BoxFuture, KernelTool, ToolContext, ToolExecutionMode, ToolOutput, ToolRisk};

pub const RELOAD_CONFIG_TOOL_NAME: &str = "reload_config";

/// 供模型修改配置文件后触发严格校验与无重启热重载的延迟工具。
pub struct ReloadConfigTool;

impl KernelTool for ReloadConfigTool {
    fn name(&self) -> &'static str {
        RELOAD_CONFIG_TOOL_NAME
    }

    fn description(&self) -> &'static str {
        "Validate sai configuration and reload models.json (providers and models), agent.json (instructions, Jev, tools, skills, title, memory, web), preferences and worker roles. ACP settings in acp.json are validated and apply when the backend next starts."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "target_model": {
                    "type": "string",
                    "description": "Optional provider/model key to switch the active session to after reloading models.json (for example `anthropic/claude-sonnet-4`). Omit to stay on the current model while refreshing its credentials, baseUrl, and contextLimit."
                },
                "switch_to_default_model": {
                    "type": "boolean",
                    "description": "When true (and `target_model` is omitted), switch the active session to the newly reloaded `defaultProvider`/`defaultModel` from models.json."
                },
                "validate_only": {
                    "type": "boolean",
                    "description": "When true, only validate config files for syntax/schema errors without mutating live runtime state."
                }
            },
            "additionalProperties": false
        })
    }

    fn risk(&self) -> ToolRisk {
        ToolRisk::Read
    }

    fn execution_mode(&self) -> ToolExecutionMode {
        // 串行屏障：确保同批次中先执行的 edit/write 落盘完成后再触发热重载
        ToolExecutionMode::Sequential
    }

    fn default_exposure(&self) -> ToolExposure {
        ToolExposure::Deferred
    }

    fn search_meta(&self) -> ToolSearchMeta {
        ToolSearchMeta {
            namespace: "config",
            keywords: &[
                "reload",
                "config",
                "configuration",
                "models.json",
                "agent.json",
                "acp.json",
                "prefs.json",
                "worker-roles",
                "theme",
                "settings",
                "jev",
                "codemode",
                "hot-reload",
                "重载配置",
                "热重载",
                "刷新配置",
            ],
        }
    }

    fn title_for_args(&self, args: &Value) -> String {
        if args["validate_only"].as_bool().unwrap_or(false) {
            "reload_config (validate)".into()
        } else if let Some(target) = args["target_model"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            format!("reload_config -> {target}")
        } else {
            "reload_config".into()
        }
    }

    fn execute<'a>(
        &'a self,
        _call_id: &'a str,
        args: Value,
        ctx: ToolContext,
    ) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            let Some(bridge) = &ctx.runtime_bridge else {
                return ToolOutput::err_text("当前运行环境未绑定会话配置热重载桥接");
            };
            bridge.reload_config(args).await
        })
    }
}
