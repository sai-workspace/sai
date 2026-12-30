//! 【远程网关】【桌面宿主桥接与协议投影】定义供 Winc 等嵌入式宿主接收手机端指令的通道契约，
//! 并提供 `sai-core` 原生结构与线协议 DTO 之间的无损转换工具。

use serde_json::Value;
use tokio::sync::mpsc;

use sai_core::acp::{
    AuditEscalation, ConfigOption, ElicitationField, ElicitationFieldKind, ElicitationRequest,
    ImagePayload, PermissionRequest, PlanItem, ToolDiff, TurnMetrics, TurnUsage,
};
use sai_core::transcript::{EntryKind, Transcript};

use crate::protocol::dto::{PlanItemDto, TimelineItemDto, ToolDiffDto};
use crate::protocol::stream::{
    AuditEscalationDto, ClientImagePayload, ConfigChoiceDto, ConfigOptionDto, ElicitationFieldDto,
    ElicitationFieldKindDto, ElicitationOptionDto, ElicitationRequestDto, PermissionOptionDto,
    PermissionRequestDto, TurnMetricsDto, TurnUsageDto,
};

/// 手机端通过嵌入式网关向桌面宿主（如 Winc `AgentHost`）下发的实时协同命令。
#[derive(Debug, Clone)]
pub enum HostBridgeCommand {
    /// 向桌面已挂载会话投递新提示词或运行中 Steer 插话
    Prompt {
        session_id: String,
        backend: String,
        text: String,
        images: Vec<ImagePayload>,
        steer: bool,
    },
    /// 中断桌面已挂载会话的当前生成回合
    Cancel { session_id: String, backend: String },
    /// 响应桌面已挂载会话的待审批权限请求
    AnswerPermission {
        session_id: String,
        backend: String,
        rpc_id: Value,
        option_id: Option<String>,
    },
    /// 响应桌面已挂载会话的待回答 `ask_user` / Elicitation 请求
    AnswerElicitation {
        session_id: String,
        backend: String,
        rpc_id: Value,
        action: String,
        content: Option<Value>,
    },
    /// 切换桌面已挂载会话的配置选项（模型 / 思考档位等）
    SetConfigOption {
        session_id: String,
        backend: String,
        config_id: String,
        value: String,
    },
    /// 切换桌面已挂载会话的执行模式
    SetMode {
        session_id: String,
        backend: String,
        mode_id: String,
    },
}

/// 嵌入式宿主接收远程协同命令的非阻塞发送端。
pub type HostBridgeSink = mpsc::UnboundedSender<HostBridgeCommand>;

/// 将 `rpc_id` 转为稳定、URL 安全的请求标识字符串，供手机端二次核对 `(hostId, sessionId, requestId)`。
///
/// 参数:
/// - `rpc_id`: ACP JSON-RPC 请求标识
/// - `fallback_id`: 当 `rpc_id` 为空时使用的备用唯一标识（如 `tool_call_id` 或 `elicitation_id`）
///
/// 返回:
/// - 稳定唯一的字符串请求 ID
pub fn stable_request_id(rpc_id: &Value, fallback_id: &str) -> String {
    match rpc_id {
        Value::String(s) if !s.trim().is_empty() => format!("rpc_{}", sanitize_id(s)),
        Value::Number(n) => format!("rpc_{n}"),
        _ if !fallback_id.trim().is_empty() => format!("req_{}", sanitize_id(fallback_id)),
        _ => "req_unknown".to_owned(),
    }
}

fn sanitize_id(raw: &str) -> String {
    raw.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .take(96)
        .collect()
}

/// 转换客户端上传的图片列表为 `sai-core` 的 `ImagePayload`。
pub fn convert_client_images(images: Vec<ClientImagePayload>) -> Vec<ImagePayload> {
    images
        .into_iter()
        .filter(|img| !img.base64_data.trim().is_empty())
        .map(|img| ImagePayload {
            mime_type: if img.mime_type.trim().is_empty() {
                "image/png".to_owned()
            } else {
                img.mime_type
            },
            base64_data: img.base64_data,
        })
        .collect()
}

/// 转换 `PermissionRequest` 为可序列化线协议 DTO。
pub fn convert_permission(request_id: String, req: &PermissionRequest) -> PermissionRequestDto {
    PermissionRequestDto {
        request_id,
        rpc_id: req.rpc_id.clone(),
        session_id: req.session_id.clone(),
        tool_call_id: req.tool_call_id.clone(),
        title: req.title.clone(),
        kind: req.kind.clone(),
        raw_input: req.raw_input.clone(),
        options: req
            .options
            .iter()
            .map(|o| PermissionOptionDto {
                option_id: o.option_id.clone(),
                name: o.name.clone(),
                kind: o.kind.clone(),
            })
            .collect(),
        audit_escalation: req.audit_escalation.as_ref().map(convert_escalation),
    }
}

fn convert_escalation(esc: &AuditEscalation) -> AuditEscalationDto {
    AuditEscalationDto {
        kind: format!("{:?}", esc.kind).to_ascii_lowercase(),
        badge: esc.kind.drawer_badge().to_owned(),
        summary: esc.summary.clone(),
    }
}

/// 转换 `ElicitationRequest` 为可序列化线协议 DTO。
pub fn convert_elicitation(request_id: String, req: &ElicitationRequest) -> ElicitationRequestDto {
    ElicitationRequestDto {
        request_id,
        rpc_id: req.rpc_id.clone(),
        session_id: req.session_id.clone(),
        elicitation_id: req.elicitation_id.clone(),
        mode: req.mode.clone(),
        message: req.message.clone(),
        url: req.url.clone(),
        fields: req.fields.iter().map(convert_elicitation_field).collect(),
    }
}

fn convert_elicitation_field(field: &ElicitationField) -> ElicitationFieldDto {
    let kind = match &field.kind {
        ElicitationFieldKind::SingleSelect(opts) => ElicitationFieldKindDto::SingleSelect {
            options: opts
                .iter()
                .map(|o| ElicitationOptionDto {
                    value: o.value.clone(),
                    label: o.label.clone(),
                    description: o.description.clone(),
                })
                .collect(),
        },
        ElicitationFieldKind::MultiSelect {
            options,
            min_items,
            max_items,
        } => ElicitationFieldKindDto::MultiSelect {
            options: options
                .iter()
                .map(|o| ElicitationOptionDto {
                    value: o.value.clone(),
                    label: o.label.clone(),
                    description: o.description.clone(),
                })
                .collect(),
            min_items: *min_items,
            max_items: *max_items,
        },
        ElicitationFieldKind::Text { default } => ElicitationFieldKindDto::Text {
            default: default.clone(),
        },
        ElicitationFieldKind::Boolean { default } => {
            ElicitationFieldKindDto::Boolean { default: *default }
        }
        ElicitationFieldKind::Number { integer, default } => ElicitationFieldKindDto::Number {
            integer: *integer,
            default: default.clone(),
        },
    };
    ElicitationFieldDto {
        key: field.key.clone(),
        title: field.title.clone(),
        description: field.description.clone(),
        required: field.required,
        kind,
        other_key: field.other_key.clone(),
        other_title: field.other_title.clone(),
    }
}

/// 转换配置项切片。
pub fn convert_config_options(options: &[ConfigOption]) -> Vec<ConfigOptionDto> {
    options
        .iter()
        .map(|opt| ConfigOptionDto {
            id: opt.id.clone(),
            name: opt.name.clone(),
            category: opt.category.clone(),
            current_value: opt.current_value.clone(),
            options: opt
                .options
                .iter()
                .map(|c| ConfigChoiceDto {
                    value: c.value.clone(),
                    name: c.name.clone(),
                    description: c.description.clone(),
                })
                .collect(),
        })
        .collect()
}

/// 转换待办计划列表。
pub fn convert_plan_items(items: &[PlanItem]) -> Vec<PlanItemDto> {
    items
        .iter()
        .map(|i| PlanItemDto {
            content: i.content.clone(),
            status: i.status.clone(),
        })
        .collect()
}

/// 转换工具文件 Diff 列表。
pub fn convert_diffs(diffs: &[ToolDiff]) -> Vec<ToolDiffDto> {
    diffs
        .iter()
        .map(|d| ToolDiffDto {
            path: d.path.clone(),
            old_text: d.old_text.clone(),
            new_text: d.new_text.clone(),
        })
        .collect()
}

/// 转换回合 Token 用量。
pub fn convert_usage(usage: &TurnUsage) -> TurnUsageDto {
    TurnUsageDto {
        input_tokens: usage.input_tokens,
        output_tokens: usage.output_tokens,
        cached_read_tokens: usage.cached_read_tokens,
        thought_tokens: usage.thought_tokens,
        total_tokens: usage.total_tokens,
    }
}

/// 转换回合展示统计，供移动端和 Winc 宿主保持同一份数据。
pub fn convert_turn_metrics(metrics: &TurnMetrics) -> TurnMetricsDto {
    TurnMetricsDto {
        finished_at_ms: metrics.finished_at_ms,
        elapsed_ms: metrics.elapsed_ms,
        ttft_ms: metrics.ttft_ms,
        tokens_per_second: metrics.tokens_per_second,
        output_tokens: metrics.output_tokens,
        context_tokens: metrics.context_tokens,
        cache_hit_percent: metrics.cache_hit_percent,
        model_label: metrics.model_label.clone(),
        stop_reason: metrics.stop_reason.clone(),
    }
}

/// 【远程网关】【历史投影】接收会话 transcript，返回带原始发送时间的时间线条目。
pub fn project_transcript_timeline(transcript: &Transcript) -> Vec<TimelineItemDto> {
    transcript
        .entries
        .iter()
        .map(|e| match &e.kind {
            EntryKind::User { images, .. } => TimelineItemDto::User {
                sent_at_ms: transcript.user_sent_at(e.id),
                id: e.id,
                text: e.text.clone(),
                image_labels: images.iter().map(|i| i.label.clone()).collect(),
            },
            EntryKind::Thought { elapsed, .. } => TimelineItemDto::Thought {
                id: e.id,
                text: e.text.clone(),
                elapsed_ms: elapsed.map(|d| d.as_millis() as u64),
            },
            EntryKind::Tool {
                call_id,
                name,
                title,
                kind,
                status,
                raw_input,
                output,
                diffs,
                ..
            } => TimelineItemDto::Tool {
                id: e.id,
                call_id: call_id.clone(),
                name: name.clone(),
                title: title.clone(),
                tool_kind: kind.clone(),
                status: status.clone(),
                raw_input: raw_input.clone(),
                output: output.clone(),
                diffs: convert_diffs(diffs),
            },
            EntryKind::Assistant { done_line } => TimelineItemDto::Assistant {
                id: e.id,
                text: e.text.clone(),
                done_line: done_line.clone(),
                metrics: transcript.turn_metrics.get(&e.id).cloned(),
            },
            EntryKind::Plan { items, .. } => TimelineItemDto::Plan {
                id: e.id,
                items: convert_plan_items(items),
            },
            EntryKind::ContextCompacted => TimelineItemDto::Notice {
                id: e.id,
                text: String::new(),
                is_error: false,
                context_compacted: true,
            },
            EntryKind::Notice { is_error } => TimelineItemDto::Notice {
                id: e.id,
                text: e.text.clone(),
                is_error: *is_error,
                context_compacted: false,
            },
            EntryKind::GoalTurn {
                round,
                tokens_used,
                token_budget,
                time_used_seconds,
            } => {
                let budget = token_budget.map(|b| format!("/{b}")).unwrap_or_default();
                let label = if e.text.trim().is_empty() {
                    format!("Goal 第 {round} 轮 · {tokens_used}{budget} tok · {time_used_seconds}s")
                } else {
                    e.text.clone()
                };
                TimelineItemDto::Notice {
                    id: e.id,
                    text: label,
                    is_error: false,
                    context_compacted: false,
                }
            }
        })
        .collect()
}
