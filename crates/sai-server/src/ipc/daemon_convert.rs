//! 【远程网关】【Daemon 线协议 DTO -> ACP 转换器】将 `sai-server` WebSocket 协议 DTO
//! 无损还原为 `sai-core` 原生 `AcpEvent` 所需的配置项、权限请求、提问表单、Diff 与 Token 用量结构。

use std::sync::Arc;

use serde_json::Value;

use sai_core::acp::{
    AuditEscalation, AuditEscalationKind, ConfigChoice, ConfigOption, ElicitationField,
    ElicitationFieldKind, ElicitationOption, ElicitationRequest, ModeInfo, PermissionOption,
    PermissionRequest, PlanItem, ToolDiff, TurnUsage,
};
use sai_core::transcript::{ImageChip, Transcript};
use sai_core::worker::runtime::{WorkerDetailSnapshot, build_worker_recent_lines};

use crate::protocol::dto::{TimelineItemDto, ToolDiffDto, WorkerDetailDto};
use crate::protocol::stream::{
    ConfigOptionDto, ElicitationFieldDto, ElicitationFieldKindDto, ElicitationRequestDto,
    PermissionRequestDto, TurnUsageDto,
};

/// 将 JSON-RPC `rpc_id` 归一化为稳定字符串键，供审批响应回查 `(session_id, request_id)`。
pub(super) fn rpc_id_key(val: &Value) -> String {
    serde_json::to_string(val).unwrap_or_default()
}

/// 返回常驻 `sai daemon` 会话支持的默认执行模式清单。
pub(super) fn default_daemon_modes() -> Vec<ModeInfo> {
    vec![
        ModeInfo {
            id: "default".into(),
            name: "Default".into(),
            description: "常规询问模式".into(),
        },
        ModeInfo {
            id: "accept-edits".into(),
            name: "Accept Edits".into(),
            description: "自动放行文件编辑".into(),
        },
        ModeInfo {
            id: "yolo".into(),
            name: "Full Access".into(),
            description: "工作区自动放行".into(),
        },
        ModeInfo {
            id: "plan".into(),
            name: "Plan".into(),
            description: "只读规划模式".into(),
        },
    ]
}

/// 转换工具文件改动 Diff DTO 列表。
pub(super) fn convert_diffs_from_dto(diffs: Vec<ToolDiffDto>) -> Vec<ToolDiff> {
    diffs
        .into_iter()
        .map(|d| ToolDiff {
            path: d.path,
            old_text: d.old_text,
            new_text: d.new_text,
        })
        .collect()
}

/// 转换会话配置项（模型 / 思考等级 / 模式）DTO 列表。
pub(super) fn convert_config_options_from_dto(options: Vec<ConfigOptionDto>) -> Vec<ConfigOption> {
    options
        .into_iter()
        .map(|opt| ConfigOption {
            id: opt.id,
            name: opt.name,
            category: opt.category,
            current_value: opt.current_value,
            options: opt
                .options
                .into_iter()
                .map(|c| ConfigChoice {
                    value: c.value,
                    name: c.name,
                    description: c.description,
                })
                .collect(),
        })
        .collect()
}

/// 转换单回合 Token 用量统计 DTO。
pub(super) fn convert_usage_from_dto(u: TurnUsageDto) -> TurnUsage {
    TurnUsage {
        input_tokens: u.input_tokens,
        output_tokens: u.output_tokens,
        cached_read_tokens: u.cached_read_tokens,
        thought_tokens: u.thought_tokens,
        total_tokens: u.total_tokens,
    }
}

/// 转换挂起权限审批请求 DTO。
pub(super) fn convert_permission_from_dto(dto: PermissionRequestDto) -> PermissionRequest {
    PermissionRequest {
        rpc_id: dto.rpc_id,
        session_id: dto.session_id,
        tool_call_id: dto.tool_call_id,
        title: dto.title,
        kind: dto.kind,
        raw_input: dto.raw_input,
        options: dto
            .options
            .into_iter()
            .map(|o| PermissionOption {
                option_id: o.option_id,
                name: o.name,
                kind: o.kind,
            })
            .collect(),
        audit_escalation: dto.audit_escalation.map(|e| AuditEscalation {
            kind: match e.kind.as_str() {
                "timeout" => AuditEscalationKind::Timeout,
                "abstain" => AuditEscalationKind::Abstain,
                _ => AuditEscalationKind::Error,
            },
            summary: e.summary,
        }),
    }
}

/// 转换挂起 `ask_user` / Elicitation 提问表单 DTO。
pub(super) fn convert_elicitation_from_dto(dto: ElicitationRequestDto) -> ElicitationRequest {
    ElicitationRequest {
        rpc_id: dto.rpc_id,
        session_id: dto.session_id,
        elicitation_id: dto.elicitation_id,
        mode: dto.mode,
        message: dto.message,
        url: dto.url,
        fields: dto.fields.into_iter().map(convert_field_from_dto).collect(),
    }
}

fn convert_field_from_dto(dto: ElicitationFieldDto) -> ElicitationField {
    let kind = match dto.kind {
        ElicitationFieldKindDto::SingleSelect { options } => ElicitationFieldKind::SingleSelect(
            options
                .into_iter()
                .map(|o| ElicitationOption {
                    value: o.value,
                    label: o.label,
                    description: o.description,
                })
                .collect(),
        ),
        ElicitationFieldKindDto::MultiSelect {
            options,
            min_items,
            max_items,
        } => ElicitationFieldKind::MultiSelect {
            options: options
                .into_iter()
                .map(|o| ElicitationOption {
                    value: o.value,
                    label: o.label,
                    description: o.description,
                })
                .collect(),
            min_items,
            max_items,
        },
        ElicitationFieldKindDto::Text { default } => ElicitationFieldKind::Text { default },
        ElicitationFieldKindDto::Boolean { default } => ElicitationFieldKind::Boolean { default },
        ElicitationFieldKindDto::Number { integer, default } => {
            ElicitationFieldKind::Number { integer, default }
        }
    };
    ElicitationField {
        key: dto.key,
        title: dto.title,
        description: dto.description,
        required: dto.required,
        kind,
        other_key: dto.other_key,
        other_title: dto.other_title,
    }
}

/// 将服务端返回的 [`WorkerDetailDto`] 无损还原为前端可渲染的 [`WorkerDetailSnapshot`]（含完整 `Transcript`）。
///
/// 参数:
/// - `dto`: 经 HTTP 控制面返回的 Worker 详情载荷
///
/// 返回:
/// - 可直接挂载至 GUI `managed_workers` 与子 Agent 视图渲染的 [`WorkerDetailSnapshot`]
pub fn convert_worker_detail_from_dto(dto: WorkerDetailDto) -> WorkerDetailSnapshot {
    let mut transcript = Transcript::new();
    transcript.session_id = dto.summary.session_id.clone();
    transcript.title = Some(dto.summary.name.clone());
    // 1. 逐条还原时间线条目（用户、思考、工具卡、助手正文、计划、提示）
    for item in dto.timeline {
        match item {
            TimelineItemDto::User {
                text,
                image_labels,
                sent_at_ms,
                ..
            } => {
                transcript.begin_turn();
                let chips = image_labels
                    .into_iter()
                    .map(|label| ImageChip {
                        label,
                        path: None,
                        mime_type: None,
                        base64_data: None,
                        expanded: false,
                    })
                    .collect();
                transcript.push_user_at(text, chips, sent_at_ms);
            }
            TimelineItemDto::Thought { text, .. } => {
                transcript.append_thought(&text);
            }
            TimelineItemDto::Tool {
                call_id,
                name,
                title,
                tool_kind,
                status,
                raw_input,
                output,
                diffs,
                ..
            } => {
                transcript.upsert_tool(
                    call_id,
                    Some(name),
                    Some(title),
                    Some(tool_kind),
                    Some(status),
                    raw_input,
                    (!output.is_empty()).then_some(output),
                    convert_diffs_from_dto(diffs),
                );
            }
            TimelineItemDto::Assistant { text, metrics, .. } => {
                transcript.append_assistant(&text);
                if let Some(metrics) = metrics {
                    transcript.apply_turn_metrics(metrics);
                }
            }
            TimelineItemDto::Plan { items, .. } => {
                let core_items: Vec<PlanItem> = items
                    .into_iter()
                    .map(|i| PlanItem {
                        content: i.content,
                        status: i.status,
                    })
                    .collect();
                transcript.update_plan(core_items);
            }
            TimelineItemDto::Notice { text, is_error, .. } => {
                if !text.trim().is_empty() {
                    transcript.push_notice(text, is_error);
                }
            }
        }
    }
    // 2. 若该 Worker 已完成回合，封口全部已加载回合以便折叠与统计正确展示
    if !dto.busy {
        transcript.mark_loaded_turns_finished();
    }
    let recent_lines = build_worker_recent_lines(&transcript);
    let pending_permission = dto.pending_permission.map(convert_permission_from_dto);
    WorkerDetailSnapshot {
        config_options: convert_config_options_from_dto(dto.config_options),
        summary: dto.summary,
        busy: dto.busy,
        pending_permission,
        recent_lines,
        transcript: Arc::new(transcript),
    }
}
