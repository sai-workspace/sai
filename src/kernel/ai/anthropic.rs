//! 【内置内核】【Anthropic Messages 线协议】原生支持 Claude 流式正文、Extended Thinking
//!（含签名透传）、Prompt Caching 断点标记、工具调用合并与多模态图片块。

use std::collections::BTreeMap;

use serde_json::{Value, json};
use tokio::sync::{mpsc, watch};

use super::openai_chat::parse_tool_args_lenient;
use super::retry::{RetryPolicy, RetryResponse, send_with_retry};
use super::sse::{SseEvent, SseReadOutcome, read_sse_stream};
use super::{
    AssistantMessage, CacheRetention, ContentBlock, LlmContext, LlmMessage, LlmUsage, ModelSpec,
    StopReason, StreamDelta, StreamOptions, ThinkingLevel,
};

enum ActiveBlock {
    Text(String),
    Thinking {
        thinking: String,
        signature: String,
    },
    ToolUse {
        id: String,
        name: String,
        args_buf: String,
    },
}

/// Anthropic Messages SSE 流式累积器。
#[derive(Default)]
pub struct AnthropicAccumulator {
    blocks: BTreeMap<usize, ActiveBlock>,
    stop_reason: StopReason,
    usage: LlmUsage,
    error_message: Option<String>,
}

impl AnthropicAccumulator {
    /// 消费单条 Anthropic SSE 事件并实时转发增量片段。
    ///
    /// 参数:
    /// - `ev`: 解析出的 SSE 事件
    /// - `delta_tx`: 可选实时增量输出通道
    ///
    /// 返回:
    /// - 返回 `false` 表示收到终止或错误事件
    pub fn apply_event(
        &mut self,
        ev: &SseEvent,
        delta_tx: Option<&mpsc::UnboundedSender<StreamDelta>>,
    ) -> bool {
        let Ok(payload) = serde_json::from_str::<Value>(ev.data.trim()) else {
            return true;
        };
        let kind = payload["type"]
            .as_str()
            .or(ev.event.as_deref())
            .unwrap_or("");

        match kind {
            "message_start" => {
                if let Some(u) = payload.pointer("/message/usage") {
                    self.usage.input = u["input_tokens"].as_u64().unwrap_or(0);
                    self.usage.cache_read = u["cache_read_input_tokens"].as_u64().unwrap_or(0);
                    self.usage.cache_write = u["cache_creation_input_tokens"].as_u64().unwrap_or(0);
                }
            }
            "content_block_start" => {
                let idx = payload["index"].as_u64().unwrap_or(0) as usize;
                let cb = &payload["content_block"];
                match cb["type"].as_str().unwrap_or("") {
                    "text" => {
                        let initial = cb["text"].as_str().unwrap_or("").to_string();
                        if !initial.is_empty()
                            && let Some(tx) = delta_tx
                        {
                            let _ = tx.send(StreamDelta::Text(initial.clone()));
                        }
                        self.blocks.insert(idx, ActiveBlock::Text(initial));
                    }
                    "thinking" => {
                        let initial = cb["thinking"].as_str().unwrap_or("").to_string();
                        let signature = cb["signature"].as_str().unwrap_or("").to_string();
                        if !initial.is_empty()
                            && let Some(tx) = delta_tx
                        {
                            let _ = tx.send(StreamDelta::Thinking(initial.clone()));
                        }
                        self.blocks.insert(
                            idx,
                            ActiveBlock::Thinking {
                                thinking: initial,
                                signature,
                            },
                        );
                    }
                    "tool_use" => {
                        let id = cb["id"].as_str().unwrap_or("").to_string();
                        let name = cb["name"].as_str().unwrap_or("").to_string();
                        if !name.is_empty()
                            && let Some(tx) = delta_tx
                        {
                            let _ = tx.send(StreamDelta::ToolCallStart {
                                id: id.clone(),
                                name: name.clone(),
                            });
                        }
                        self.blocks.insert(
                            idx,
                            ActiveBlock::ToolUse {
                                id,
                                name,
                                args_buf: String::new(),
                            },
                        );
                    }
                    _ => {}
                }
            }
            "content_block_delta" => {
                let idx = payload["index"].as_u64().unwrap_or(0) as usize;
                let delta = &payload["delta"];
                match delta["type"].as_str().unwrap_or("") {
                    "text_delta" => {
                        let text = delta["text"].as_str().unwrap_or("");
                        if let Some(ActiveBlock::Text(buf)) = self.blocks.get_mut(&idx) {
                            buf.push_str(text);
                        }
                        if !text.is_empty()
                            && let Some(tx) = delta_tx
                        {
                            let _ = tx.send(StreamDelta::Text(text.to_string()));
                        }
                    }
                    "thinking_delta" => {
                        let text = delta["thinking"].as_str().unwrap_or("");
                        if let Some(ActiveBlock::Thinking { thinking, .. }) =
                            self.blocks.get_mut(&idx)
                        {
                            thinking.push_str(text);
                        }
                        if !text.is_empty()
                            && let Some(tx) = delta_tx
                        {
                            let _ = tx.send(StreamDelta::Thinking(text.to_string()));
                        }
                    }
                    "signature_delta" => {
                        let sig = delta["signature"].as_str().unwrap_or("");
                        if let Some(ActiveBlock::Thinking { signature, .. }) =
                            self.blocks.get_mut(&idx)
                        {
                            signature.push_str(sig);
                        }
                    }
                    "input_json_delta" => {
                        let partial = delta["partial_json"].as_str().unwrap_or("");
                        if let Some(ActiveBlock::ToolUse { args_buf, .. }) =
                            self.blocks.get_mut(&idx)
                        {
                            args_buf.push_str(partial);
                        }
                    }
                    _ => {}
                }
            }
            "message_delta" => {
                if let Some(reason) = payload.pointer("/delta/stop_reason").and_then(Value::as_str)
                {
                    self.stop_reason = match reason {
                        "max_tokens" => StopReason::Length,
                        "tool_use" => StopReason::ToolUse,
                        _ => StopReason::Stop,
                    };
                }
                if let Some(out) = payload
                    .pointer("/usage/output_tokens")
                    .and_then(Value::as_u64)
                {
                    self.usage.output = out;
                }
            }
            "message_stop" => return false,
            "error" => {
                let msg = payload
                    .pointer("/error/message")
                    .and_then(Value::as_str)
                    .unwrap_or("Anthropic 接口返回错误")
                    .to_string();
                self.error_message = Some(msg);
                self.stop_reason = StopReason::Error;
                return false;
            }
            _ => {}
        }
        true
    }

    /// 将累积内容块收口为标准 `AssistantMessage`。
    pub fn finish(mut self, model: &ModelSpec) -> AssistantMessage {
        let mut content = Vec::with_capacity(self.blocks.len());
        for (_, block) in self.blocks {
            match block {
                ActiveBlock::Text(text) => {
                    if !text.is_empty() {
                        content.push(ContentBlock::Text { text });
                    }
                }
                ActiveBlock::Thinking {
                    thinking,
                    signature,
                } => {
                    content.push(ContentBlock::Thinking {
                        thinking,
                        signature: (!signature.is_empty()).then_some(signature),
                    });
                }
                ActiveBlock::ToolUse { id, name, args_buf } => {
                    content.push(ContentBlock::ToolCall {
                        id,
                        name,
                        arguments: parse_tool_args_lenient(&args_buf),
                    });
                }
            }
        }
        if content
            .iter()
            .any(|b| matches!(b, ContentBlock::ToolCall { .. }))
            && self.stop_reason == StopReason::Stop
        {
            self.stop_reason = StopReason::ToolUse;
        }
        self.usage.finalize_with_cost(&model.cost);
        AssistantMessage {
            content,
            api: model.api,
            provider: model.provider.clone(),
            model: model.id.clone(),
            usage: self.usage,
            stop_reason: self.stop_reason,
            error_message: self.error_message,
            timestamp: chrono::Utc::now().timestamp_millis(),
        }
    }
}

/// 组装 Anthropic Messages 请求报文（自动合并连续 `toolResult` 至同一 `user` 消息，按需注入缓存断点）。
pub fn build_request_body(
    model: &ModelSpec,
    context: &LlmContext,
    options: &StreamOptions,
) -> Value {
    let mut api_messages: Vec<Value> = Vec::new();
    let mut idx = 0usize;
    while idx < context.messages.len() {
        match &context.messages[idx] {
            LlmMessage::User { content, .. } => {
                let blocks = serialize_anthropic_user_blocks(content, model.supports_images);
                if !blocks.is_empty() {
                    if let Some(last) = api_messages.last_mut()
                        && last["role"].as_str() == Some("user")
                        && let Some(arr) = last["content"].as_array_mut()
                    {
                        arr.extend(blocks);
                    } else {
                        api_messages.push(json!({ "role": "user", "content": blocks }));
                    }
                }
                idx += 1;
            }
            LlmMessage::Assistant(asst) => {
                let mut blocks = Vec::new();
                for block in &asst.content {
                    match block {
                        ContentBlock::Thinking {
                            thinking,
                            signature: Some(sig),
                        } => {
                            blocks.push(json!({
                                "type": "thinking",
                                "thinking": thinking,
                                "signature": sig,
                            }));
                        }
                        ContentBlock::Text { text } if !text.is_empty() => {
                            blocks.push(json!({ "type": "text", "text": text }));
                        }
                        ContentBlock::ToolCall {
                            id,
                            name,
                            arguments,
                        } => {
                            blocks.push(json!({
                                "type": "tool_use",
                                "id": id,
                                "name": name,
                                "input": arguments,
                            }));
                        }
                        _ => {}
                    }
                }
                if !blocks.is_empty() {
                    api_messages.push(json!({ "role": "assistant", "content": blocks }));
                }
                idx += 1;
            }
            LlmMessage::ToolResult { .. } => {
                // Anthropic 要求紧邻的多条 tool_result 归并到同一条 `user` 消息的 content 数组中
                let mut results = Vec::new();
                while idx < context.messages.len() {
                    let LlmMessage::ToolResult {
                        tool_call_id,
                        content,
                        is_error,
                        ..
                    } = &context.messages[idx]
                    else {
                        break;
                    };
                    let inner = serialize_anthropic_user_blocks(content, model.supports_images);
                    results.push(json!({
                        "type": "tool_result",
                        "tool_use_id": tool_call_id,
                        "content": inner,
                        "is_error": is_error,
                    }));
                    idx += 1;
                }
                if !results.is_empty() {
                    if let Some(last) = api_messages.last_mut()
                        && last["role"].as_str() == Some("user")
                        && let Some(arr) = last["content"].as_array_mut()
                    {
                        arr.extend(results);
                    } else {
                        api_messages.push(json!({ "role": "user", "content": results }));
                    }
                }
            }
        }
    }

    // 为最后一条用户消息块附加 ephemeral cache_control 断点，提升多轮缓存命中率
    let enable_cache = options.cache_retention != CacheRetention::None;
    if enable_cache
        && let Some(last_user) = api_messages
            .iter_mut()
            .rev()
            .find(|m| m["role"].as_str() == Some("user"))
        && let Some(arr) = last_user["content"].as_array_mut()
        && let Some(last_block) = arr.last_mut()
        && last_block.is_object()
    {
        last_block["cache_control"] = cache_control_value(options.cache_retention);
    }

    let mut max_tokens = options.max_tokens.unwrap_or(model.max_tokens);
    let thinking_budget = if model.reasoning && options.thinking_level != ThinkingLevel::Off {
        options.thinking_level.budget_tokens()
    } else {
        None
    };
    if let Some(budget) = thinking_budget
        && max_tokens <= budget
    {
        max_tokens = budget.saturating_add(4096);
    }

    let mut body = json!({
        "model": model.id,
        "max_tokens": max_tokens,
        "messages": api_messages,
        "stream": true,
    });
    if !context.system_prompt.trim().is_empty() {
        let mut sys_block = json!({
            "type": "text",
            "text": context.system_prompt,
        });
        if enable_cache {
            sys_block["cache_control"] = cache_control_value(options.cache_retention);
        }
        body["system"] = json!([sys_block]);
    }
    if let Some(budget) = thinking_budget {
        body["thinking"] = json!({
            "type": "enabled",
            "budget_tokens": budget,
        });
    } else if let Some(temp) = options.temperature {
        body["temperature"] = json!(temp);
    }
    if !context.tools.is_empty() {
        let mut tools: Vec<Value> = context
            .tools
            .iter()
            .map(|t| {
                json!({
                    "name": t.name,
                    "description": t.description,
                    "input_schema": t.parameters,
                })
            })
            .collect();
        if enable_cache && let Some(last_tool) = tools.last_mut() {
            last_tool["cache_control"] = cache_control_value(options.cache_retention);
        }
        body["tools"] = Value::Array(tools);
    }
    body
}

/// 根据 `base_url` 构造 Anthropic Messages 端点 URL（避免尾部已含 `/v1` 时重复拼接）。
pub fn resolve_messages_url(base_url: &str) -> String {
    let base = base_url.trim_end_matches('/');
    if base.ends_with("/v1") {
        format!("{base}/messages")
    } else {
        format!("{base}/v1/messages")
    }
}

/// 【内置内核】【发起 Anthropic Messages 流式请求】发送请求并消费事件流。
#[allow(clippy::too_many_arguments)]
pub async fn stream_anthropic_messages(
    http: &reqwest::Client,
    retry: RetryPolicy,
    model: &ModelSpec,
    context: &LlmContext,
    options: &StreamOptions,
    api_key: &str,
    delta_tx: Option<mpsc::UnboundedSender<StreamDelta>>,
    mut cancel: watch::Receiver<bool>,
) -> AssistantMessage {
    let url = resolve_messages_url(&model.base_url);
    let body = build_request_body(model, context, options);

    let resp = match send_with_retry(retry, &mut cancel, || {
        let mut req = http
            .post(&url)
            .header("content-type", "application/json")
            .header("accept", "text/event-stream")
            .header("anthropic-version", "2023-06-01");
        if !api_key.is_empty() {
            req = req.header("x-api-key", api_key);
        }
        req = super::apply_common_headers(req, model, options);
        req.json(&body)
    })
    .await
    {
        RetryResponse::Ok(r) => r,
        RetryResponse::Aborted => return AssistantMessage::failure(model, "已取消".into(), true),
        RetryResponse::Err(msg) => return AssistantMessage::failure(model, msg, false),
    };

    let mut acc = AnthropicAccumulator::default();
    let outcome = read_sse_stream(resp, &mut cancel, |ev| {
        acc.apply_event(&ev, delta_tx.as_ref())
    })
    .await;

    match outcome {
        SseReadOutcome::Completed => acc.finish(model),
        SseReadOutcome::Aborted => {
            let mut msg = acc.finish(model);
            msg.stop_reason = StopReason::Aborted;
            msg
        }
        SseReadOutcome::Error(err) => AssistantMessage::failure(model, err, false),
    }
}

fn cache_control_value(retention: CacheRetention) -> Value {
    match retention {
        CacheRetention::Long => json!({ "type": "ephemeral", "ttl": "1h" }),
        CacheRetention::Short | CacheRetention::None => json!({ "type": "ephemeral" }),
    }
}

fn serialize_anthropic_user_blocks(content: &[ContentBlock], supports_images: bool) -> Vec<Value> {
    let mut blocks = Vec::with_capacity(content.len());
    for block in content {
        match block {
            ContentBlock::Text { text } => {
                blocks.push(json!({ "type": "text", "text": text }));
            }
            ContentBlock::Image { mime_type, data } if supports_images => {
                blocks.push(json!({
                    "type": "image",
                    "source": {
                        "type": "base64",
                        "media_type": mime_type,
                        "data": data,
                    }
                }));
            }
            _ => {}
        }
    }
    blocks
}
