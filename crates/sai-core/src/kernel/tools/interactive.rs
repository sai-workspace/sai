//! 【内置内核】【交互式桥接工具】提供 `ask_user`（直连 TUI/微信 Elicitation 提问表单）
//! 与 `update_plan`（直连底部 Todo 任务停靠栏），复用前端既有高质量交互组件。

use serde_json::{Value, json};

use crate::acp::{
    ElicitationField, ElicitationFieldKind, ElicitationOption, ElicitationRequest, PlanItem,
};

use super::exposure::{ToolExposure, ToolSearchMeta};
use super::{BoxFuture, KernelTool, ToolContext, ToolExecutionMode, ToolOutput, ToolRisk};

/// 内置结构化用户提问工具（触发前端 `ElicitationRequested` 表单卡片）。
pub struct AskUserTool;

impl KernelTool for AskUserTool {
    fn name(&self) -> &'static str {
        "ask_user"
    }

    fn description(&self) -> &'static str {
        "Ask the user one or more structured questions (single choice, multi choice, or free text) and wait for their answers via the interactive TUI/WeChat form."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "message": {
                    "type": "string",
                    "description": "Overall prompt or context shown above the questions"
                },
                "questions": {
                    "type": "array",
                    "description": "Ordered list of questions to present to the user",
                    "items": {
                        "type": "object",
                        "properties": {
                            "question": {
                                "type": "string",
                                "description": "Question prompt"
                            },
                            "options": {
                                "type": "array",
                                "items": { "type": "string" },
                                "description": "Optional list of choices; omit for free text input"
                            },
                            "multiSelect": {
                                "type": "boolean",
                                "description": "Allow selecting multiple options (default: false)"
                            }
                        },
                        "required": ["question"]
                    }
                }
            },
            "required": ["questions"]
        })
    }

    fn risk(&self) -> ToolRisk {
        ToolRisk::Interactive
    }

    fn acp_kind(&self) -> &'static str {
        "question"
    }

    fn execution_mode(&self) -> ToolExecutionMode {
        ToolExecutionMode::Sequential
    }

    fn default_exposure(&self) -> ToolExposure {
        ToolExposure::DirectModelOnly
    }

    fn search_meta(&self) -> ToolSearchMeta {
        ToolSearchMeta {
            namespace: "interactive",
            keywords: &["ask", "question", "user", "confirm", "提问", "确认"],
        }
    }

    fn title_for_args(&self, args: &Value) -> String {
        let count = args["questions"].as_array().map_or(0, Vec::len);
        if count > 0 {
            format!("向用户提问 ({count} 题)")
        } else {
            "ask_user".into()
        }
    }

    fn execute<'a>(
        &'a self,
        call_id: &'a str,
        args: Value,
        ctx: ToolContext,
    ) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            let Some(questions) = args["questions"].as_array().filter(|a| !a.is_empty()) else {
                return ToolOutput::err_text("ask_user 参数缺失: questions 不能为空");
            };
            let message = args["message"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("代理需要您的确认以继续")
                .to_string();

            let mut fields = Vec::with_capacity(questions.len());
            for (idx, q) in questions.iter().enumerate() {
                let title = q["question"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("请确认")
                    .to_string();
                let key = format!("q{idx}");
                let opts: Vec<ElicitationOption> = q["options"]
                    .as_array()
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(|label| ElicitationOption {
                                value: label.to_string(),
                                label: label.to_string(),
                                description: String::new(),
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                let multi = q["multiSelect"].as_bool().unwrap_or(false);
                let (kind, other_key) = if opts.is_empty() {
                    (
                        ElicitationFieldKind::Text {
                            default: String::new(),
                        },
                        None,
                    )
                } else if multi {
                    (
                        ElicitationFieldKind::MultiSelect {
                            options: opts,
                            min_items: None,
                            max_items: None,
                        },
                        Some(format!("{key}_other")),
                    )
                } else {
                    (
                        ElicitationFieldKind::SingleSelect(opts),
                        Some(format!("{key}_other")),
                    )
                };
                fields.push(ElicitationField {
                    key,
                    title,
                    description: String::new(),
                    required: true,
                    kind,
                    other_key,
                    other_title: "其他补充".into(),
                });
            }

            let req = ElicitationRequest {
                rpc_id: Value::String(format!("elicit_{call_id}")),
                session_id: ctx.session_id.clone(),
                elicitation_id: call_id.to_string(),
                mode: "form".into(),
                message,
                url: None,
                fields,
            };

            match ctx.host.request_elicitation(req).await {
                Some(ans) if ans.action == "accept" => {
                    let body = ans
                        .content
                        .map(|v| serde_json::to_string_pretty(&v).unwrap_or_else(|_| v.to_string()))
                        .unwrap_or_else(|| "{}".into());
                    ToolOutput::ok_text(format!("User answered:\n{body}"))
                }
                Some(ans) => {
                    ToolOutput::err_text(format!("用户取消或拒绝了提问（action={}）", ans.action))
                }
                None => ToolOutput::err_text("提问已中断，未收到用户回复"),
            }
        })
    }
}

/// 内置任务清单更新工具（直接驱动前端底部 Todo 停靠栏）。
pub struct UpdatePlanTool;

impl KernelTool for UpdatePlanTool {
    fn name(&self) -> &'static str {
        "update_plan"
    }

    fn description(&self) -> &'static str {
        "Update the visible step-by-step checklist for multi-step tasks. Send the full ordered list each time with status: pending, in_progress, done, skipped, or failed."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "steps": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "title": { "type": "string" },
                            "status": {
                                "type": "string",
                                "enum": ["pending", "in_progress", "done", "skipped", "failed"]
                            }
                        },
                        "required": ["title", "status"]
                    }
                }
            },
            "required": ["steps"]
        })
    }

    fn risk(&self) -> ToolRisk {
        ToolRisk::Interactive
    }

    fn title_for_args(&self, args: &Value) -> String {
        let count = args["steps"].as_array().map_or(0, Vec::len);
        format!("更新任务清单 ({count} 项)")
    }

    fn execute<'a>(
        &'a self,
        _call_id: &'a str,
        args: Value,
        ctx: ToolContext,
    ) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            let Some(steps) = args["steps"].as_array() else {
                return ToolOutput::err_text("update_plan 参数缺失: steps 必须为数组");
            };
            let items: Vec<PlanItem> = steps
                .iter()
                .filter_map(|s| {
                    let content = s["title"]
                        .as_str()
                        .or_else(|| s["content"].as_str())
                        .map(str::trim)
                        .filter(|v| !v.is_empty())?
                        .to_string();
                    let status = s["status"]
                        .as_str()
                        .map(str::trim)
                        .filter(|v| !v.is_empty())
                        .unwrap_or("pending")
                        .to_string();
                    Some(PlanItem { content, status })
                })
                .collect();
            let count = items.len();
            ctx.host.update_plan(&ctx.session_id, items);
            ToolOutput::ok_text(format!("Plan updated ({count} steps)."))
        })
    }
}
