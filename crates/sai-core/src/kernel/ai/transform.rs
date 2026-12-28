//! 【内置内核】【跨模型消息清洗】在发送给目标 LLM 协议之前，规范化跨供应商思考签名、
//! 工具调用 ID 约束以及被中断遗留的孤立工具调用，确保中途切换模型不触发 400 协议错误。

use std::collections::HashSet;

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
    transform_owned(messages.to_vec(), target_provider, target_api)
}

/// 【内置内核】【请求消息】消费本轮独占的 messages，按 target_provider 与 target_api 清洗，返回可发送的消息。
pub(super) fn transform_owned(
    mut messages: Vec<LlmMessage>,
    target_provider: &str,
    target_api: WireApi,
) -> Vec<LlmMessage> {
    // 1. 【内置内核】【原地清洗】保留文本、图片和工具参数的缓冲区，只替换需要跨协议转换的块
    messages.retain_mut(|message| match message {
        LlmMessage::User { .. } => true,
        LlmMessage::Assistant(asst) => {
            if matches!(asst.stop_reason, StopReason::Error | StopReason::Aborted)
                && asst.content.iter().all(|block| match block {
                    ContentBlock::Text { text } => text.trim().is_empty(),
                    ContentBlock::Thinking { thinking, .. } => thinking.trim().is_empty(),
                    ContentBlock::OpaqueReasoning { data, .. } => data.trim().is_empty(),
                    _ => false,
                })
            {
                return false;
            }
            let same_backend = asst.provider == target_provider && asst.api == target_api;
            asst.content.retain_mut(|block| {
                match block {
                    ContentBlock::Thinking { thinking, .. } if !same_backend => {
                        if thinking.trim().is_empty() {
                            return false;
                        }
                        *block = ContentBlock::Text {
                            text: format!("<thinking>\n{thinking}\n</thinking>"),
                        };
                    }
                    ContentBlock::OpaqueReasoning { summary, .. } if !same_backend => {
                        let Some(text) = summary.as_deref().filter(|s| !s.trim().is_empty()) else {
                            return false;
                        };
                        *block = ContentBlock::Text {
                            text: format!("<thinking>\n{text}\n</thinking>"),
                        };
                    }
                    ContentBlock::ToolCall {
                        id, raw_arguments, ..
                    } => {
                        sanitize_tool_call_id(id, target_api);
                        if !same_backend {
                            *raw_arguments = None;
                        }
                    }
                    _ => {}
                }
                true
            });
            !asst.content.is_empty()
        }
        LlmMessage::ToolResult { tool_call_id, .. } => {
            // 2. 【内置内核】【调用配对】调用和结果使用相同的确定性规则，无需另存原始编号映射
            sanitize_tool_call_id(tool_call_id, target_api);
            true
        }
    });

    // 3. 【内置内核】【孤立调用】按原有消息边界补齐中断的工具调用，移动消息而不复制正文
    let mut repaired = Vec::with_capacity(messages.len());
    let mut pending_calls: Vec<(String, String)> = Vec::new();
    let mut satisfied_ids: HashSet<String> = HashSet::new();

    for msg in messages {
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

/// 【内置内核】【调用编号】按 api 的字符集与长度上限原地规整 id，无返回值。
fn sanitize_tool_call_id(id: &mut String, api: WireApi) {
    let max_len = match api {
        WireApi::OpenAiCompletions | WireApi::OpenAiResponses => 40,
        WireApi::AnthropicMessages | WireApi::GoogleGenerativeAi => 64,
    };
    if id.is_empty() {
        id.push_str("call_0");
    } else if id.len() > max_len
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        *id = id
            .chars()
            .take(max_len)
            .map(|ch| {
                if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-') {
                    ch
                } else {
                    '_'
                }
            })
            .collect();
    }
}
