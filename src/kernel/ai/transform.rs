//! 【内置内核】【跨模型消息清洗】在发送给目标 LLM 协议之前，规范化跨供应商思考签名、
//! 工具调用 ID 约束以及被中断遗留的孤立工具调用，确保中途切换模型不触发 400 协议错误。

use std::collections::{HashMap, HashSet};

use super::{ContentBlock, LlmMessage, StopReason, WireApi};

/// 【内置内核】【清洗对话消息】按目标供应商与协议规范转换历史消息并补齐孤立工具结果。
///
/// 参数:
/// - `messages`: 原始会话消息列表
/// - `target_provider`: 本次请求目标供应商标识
/// - `target_api`: 本次请求目标线协议类型
///
/// 返回:
/// - 可安全发送给目标协议的 `Vec<LlmMessage>`
pub fn transform_messages(
    messages: &[LlmMessage],
    target_provider: &str,
    target_api: WireApi,
) -> Vec<LlmMessage> {
    // 1. 清洗每条消息内容并记录需要改写的 tool_call_id 映射表
    let mut id_remap: HashMap<String, String> = HashMap::new();
    let mut normalized: Vec<LlmMessage> = Vec::with_capacity(messages.len());

    for msg in messages {
        match msg {
            LlmMessage::User { .. } => normalized.push(msg.clone()),
            LlmMessage::Assistant(asst) => {
                // 跳过因报错或中断产出的无效助手消息，避免污染模型上下文
                if matches!(asst.stop_reason, StopReason::Error | StopReason::Aborted)
                    && asst.content.iter().all(|b| match b {
                        ContentBlock::Text { text } => text.trim().is_empty(),
                        ContentBlock::Thinking { thinking, .. } => thinking.trim().is_empty(),
                        ContentBlock::OpaqueReasoning { data, .. } => data.trim().is_empty(),
                        _ => false,
                    })
                {
                    continue;
                }
                let same_backend = asst.provider == target_provider && asst.api == target_api;
                let mut new_blocks = Vec::with_capacity(asst.content.len());
                for block in &asst.content {
                    match block {
                        ContentBlock::Thinking {
                            thinking,
                            signature,
                        } => {
                            if same_backend {
                                new_blocks.push(ContentBlock::Thinking {
                                    thinking: thinking.clone(),
                                    signature: signature.clone(),
                                });
                            } else if !thinking.trim().is_empty() {
                                // 跨供应商切换时剥离原厂不透明签名，转为普通文本保留推理上下文
                                new_blocks.push(ContentBlock::Text {
                                    text: format!("<thinking>\n{thinking}\n</thinking>"),
                                });
                            }
                        }
                        ContentBlock::OpaqueReasoning {
                            kind,
                            id,
                            data,
                            summary,
                        } => {
                            if same_backend {
                                new_blocks.push(ContentBlock::OpaqueReasoning {
                                    kind: kind.clone(),
                                    id: id.clone(),
                                    data: data.clone(),
                                    summary: summary.clone(),
                                });
                            } else if let Some(sum) = summary.as_deref()
                                && !sum.trim().is_empty()
                            {
                                // 跨供应商切换时丢弃加密不透明负载，仅回退可见推理摘要文本
                                new_blocks.push(ContentBlock::Text {
                                    text: format!("<thinking>\n{sum}\n</thinking>"),
                                });
                            }
                        }
                        ContentBlock::ToolCall {
                            id,
                            name,
                            arguments,
                            raw_arguments,
                        } => {
                            let clean_id = sanitize_tool_call_id(id, target_api);
                            if clean_id != *id {
                                id_remap.insert(id.clone(), clean_id.clone());
                            }
                            new_blocks.push(ContentBlock::ToolCall {
                                id: clean_id,
                                name: name.clone(),
                                arguments: arguments.clone(),
                                raw_arguments: if same_backend {
                                    raw_arguments.clone()
                                } else {
                                    None
                                },
                            });
                        }
                        other => new_blocks.push(other.clone()),
                    }
                }
                if !new_blocks.is_empty() {
                    let mut cloned = asst.clone();
                    cloned.content = new_blocks;
                    normalized.push(LlmMessage::Assistant(cloned));
                }
            }
            LlmMessage::ToolResult {
                tool_call_id,
                tool_name,
                content,
                is_error,
                timestamp,
            } => {
                let mapped_id = id_remap
                    .get(tool_call_id)
                    .cloned()
                    .unwrap_or_else(|| sanitize_tool_call_id(tool_call_id, target_api));
                normalized.push(LlmMessage::ToolResult {
                    tool_call_id: mapped_id,
                    tool_name: tool_name.clone(),
                    content: content.clone(),
                    is_error: *is_error,
                    timestamp: *timestamp,
                });
            }
        }
    }

    // 2. 二次扫描：为任何缺失对应 ToolResult 的孤立 ToolCall 注入合成错误结果，防止协议报 400
    let mut repaired: Vec<LlmMessage> = Vec::with_capacity(normalized.len());
    let mut pending_calls: Vec<(String, String)> = Vec::new();
    let mut satisfied_ids: HashSet<String> = HashSet::new();

    for msg in normalized {
        match msg {
            LlmMessage::Assistant(asst) => {
                flush_orphan_tool_calls(&mut repaired, &mut pending_calls, &mut satisfied_ids);
                for block in &asst.content {
                    if let ContentBlock::ToolCall { id, name, .. } = block {
                        pending_calls.push((id.clone(), name.clone()));
                    }
                }
                repaired.push(LlmMessage::Assistant(asst));
            }
            LlmMessage::ToolResult {
                ref tool_call_id, ..
            } => {
                satisfied_ids.insert(tool_call_id.clone());
                repaired.push(msg);
            }
            LlmMessage::User { .. } => {
                flush_orphan_tool_calls(&mut repaired, &mut pending_calls, &mut satisfied_ids);
                repaired.push(msg);
            }
        }
    }
    flush_orphan_tool_calls(&mut repaired, &mut pending_calls, &mut satisfied_ids);
    repaired
}

fn flush_orphan_tool_calls(
    out: &mut Vec<LlmMessage>,
    pending: &mut Vec<(String, String)>,
    satisfied: &mut HashSet<String>,
) {
    if pending.is_empty() {
        return;
    }
    let now = chrono::Utc::now().timestamp_millis();
    for (id, name) in pending.drain(..) {
        if !satisfied.contains(&id) {
            out.push(LlmMessage::ToolResult {
                tool_call_id: id,
                tool_name: name,
                content: vec![ContentBlock::Text {
                    text: "No result provided (tool execution was aborted or interrupted).".into(),
                }],
                is_error: true,
                timestamp: now,
            });
        }
    }
    satisfied.clear();
}

/// 将工具调用 ID 规整为目标线协议接受的字符集与长度上限。
fn sanitize_tool_call_id(raw: &str, api: WireApi) -> String {
    let max_len = match api {
        WireApi::OpenAiCompletions | WireApi::OpenAiResponses => 40,
        WireApi::AnthropicMessages | WireApi::GoogleGenerativeAi => 64,
    };
    let mut out = String::with_capacity(raw.len().min(max_len));
    for ch in raw.chars() {
        if out.len() >= max_len {
            break;
        }
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    if out.is_empty() {
        "call_0".into()
    } else {
        out
    }
}
