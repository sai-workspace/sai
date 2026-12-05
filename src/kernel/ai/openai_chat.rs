//! 【内置内核】【OpenAI Chat Completions 线协议】支持标准与兼容 OpenAI 接口的流式文本、
//! 推理片段（`reasoning_content`/`reasoning`）、增量工具调用与多模态图片输入。

use std::collections::BTreeMap;

use serde_json::{Value, json};
use tokio::sync::{mpsc, watch};

use super::retry::{RetryPolicy, RetryResponse, send_with_retry};
use super::sse::{SseEvent, SseReadOutcome, read_sse_stream};
use super::{
    AssistantMessage, ContentBlock, LlmContext, LlmMessage, LlmUsage, ModelSpec, StopReason,
    StreamDelta, StreamOptions,
};

#[derive(Default)]
struct PendingToolCall {
    id: String,
    name: String,
    args_buf: String,
    announced: bool,
}

/// OpenAI Chat Completions 流式 SSE 累积器（便于单元测试直接驱动分块解析）。
#[derive(Default)]
pub struct OpenAiChatAccumulator {
    text: String,
    thinking: String,
    tool_calls: BTreeMap<usize, PendingToolCall>,
    stop_reason: StopReason,
    usage: LlmUsage,
    error_message: Option<String>,
}

impl OpenAiChatAccumulator {
    /// 消费单条 SSE 事件并同步推送流式增量给监听通道。
    ///
    /// 参数:
    /// - `ev`: 解析后的单条 SSE 事件
    /// - `delta_tx`: 可选流式增量输出通道
    ///
    /// 返回:
    /// - 返回 `false` 表示收到 `[DONE]` 终止标记
    pub fn apply_event(
        &mut self,
        ev: &SseEvent,
        delta_tx: Option<&mpsc::UnboundedSender<StreamDelta>>,
    ) -> bool {
        let data = ev.data.trim();
        if data == "[DONE]" {
            return false;
        }
        let Ok(payload) = serde_json::from_str::<Value>(data) else {
            return true;
        };
        if let Some(err) = payload.get("error") {
            let msg = err["message"]
                .as_str()
                .unwrap_or("OpenAI 兼容接口返回错误")
                .to_string();
            self.error_message = Some(msg);
            self.stop_reason = StopReason::Error;
            return false;
        }
        // 1. 提取整轮汇总用量与缓存/推理细分 Token
        if let Some(u) = payload.get("usage").filter(|v| v.is_object()) {
            let prompt = u["prompt_tokens"].as_u64().unwrap_or(0);
            let completion = u["completion_tokens"].as_u64().unwrap_or(0);
            let cached = u
                .pointer("/prompt_tokens_details/cached_tokens")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let reasoning = u
                .pointer("/completion_tokens_details/reasoning_tokens")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            self.usage.input = prompt.saturating_sub(cached);
            self.usage.cache_read = cached;
            self.usage.output = completion;
            self.usage.thought = reasoning;
            self.usage.total_tokens = u["total_tokens"]
                .as_u64()
                .unwrap_or_else(|| prompt.saturating_add(completion));
        }

        let Some(choice) = payload
            .get("choices")
            .and_then(Value::as_array)
            .and_then(|arr| arr.first())
        else {
            return true;
        };
        if let Some(reason) = choice["finish_reason"].as_str() {
            self.stop_reason = map_finish_reason(reason);
        }
        let Some(delta) = choice.get("delta").filter(|v| v.is_object()) else {
            return true;
        };

        // 2. 兼容 DeepSeek / OpenRouter / vLLM / 中转站的思考增量字段
        let reasoning_chunk = delta
            .get("reasoning_content")
            .or_else(|| delta.get("reasoning"))
            .or_else(|| delta.get("thinking"))
            .and_then(Value::as_str);
        if let Some(chunk) = reasoning_chunk
            && !chunk.is_empty()
        {
            self.thinking.push_str(chunk);
            if let Some(tx) = delta_tx {
                let _ = tx.send(StreamDelta::Thinking(chunk.to_string()));
            }
        }

        // 3. 累积正文文本增量
        if let Some(chunk) = delta["content"].as_str()
            && !chunk.is_empty()
        {
            self.text.push_str(chunk);
            if let Some(tx) = delta_tx {
                let _ = tx.send(StreamDelta::Text(chunk.to_string()));
            }
        }

        // 4. 按 `index` 拼装增量函数调用参数片段
        if let Some(calls) = delta["tool_calls"].as_array() {
            for tc in calls {
                let idx = tc["index"].as_u64().unwrap_or(0) as usize;
                let entry = self.tool_calls.entry(idx).or_default();
                if let Some(id) = tc["id"].as_str()
                    && !id.is_empty()
                {
                    entry.id = id.to_string();
                }
                if let Some(name) = tc.pointer("/function/name").and_then(Value::as_str)
                    && !name.is_empty()
                {
                    entry.name.push_str(name);
                }
                if let Some(args) = tc.pointer("/function/arguments").and_then(Value::as_str) {
                    entry.args_buf.push_str(args);
                }
                if !entry.announced && !entry.name.is_empty() {
                    entry.announced = true;
                    let call_id = if entry.id.is_empty() {
                        format!("call_{idx}")
                    } else {
                        entry.id.clone()
                    };
                    if let Some(tx) = delta_tx {
                        let _ = tx.send(StreamDelta::ToolCallStart {
                            id: call_id,
                            name: entry.name.clone(),
                        });
                    }
                }
            }
        }
        true
    }

    /// 将累积状态收口为标准 `AssistantMessage`。
    ///
    /// 参数:
    /// - `model`: 当前调用的模型规格
    ///
    /// 返回:
    /// - 收口后的 `AssistantMessage`
    pub fn finish(mut self, model: &ModelSpec) -> AssistantMessage {
        let mut content = Vec::new();
        if !self.thinking.is_empty() {
            content.push(ContentBlock::Thinking {
                thinking: self.thinking,
                signature: None,
            });
        }
        if !self.text.is_empty() {
            content.push(ContentBlock::Text { text: self.text });
        }
        for (idx, tc) in self.tool_calls {
            let id = if tc.id.is_empty() {
                format!("call_{idx}")
            } else {
                tc.id
            };
            let arguments = parse_tool_args_lenient(&tc.args_buf);
            content.push(ContentBlock::ToolCall {
                id,
                name: tc.name,
                arguments,
            });
        }
        let has_tools = content
            .iter()
            .any(|b| matches!(b, ContentBlock::ToolCall { .. }));
        if has_tools && self.stop_reason == StopReason::Stop {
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

/// 组装 OpenAI Chat Completions JSON 请求体。
///
/// 参数:
/// - `model`: 目标模型规格
/// - `context`: 已清洗的对话上下文与工具定义
/// - `options`: 流式运行参数
///
/// 返回:
/// - JSON 请求报文
pub fn build_request_body(
    model: &ModelSpec,
    context: &LlmContext,
    options: &StreamOptions,
) -> Value {
    let mut messages: Vec<Value> = Vec::with_capacity(context.messages.len() + 1);
    if !context.system_prompt.trim().is_empty() {
        let sys_role = if model.reasoning && model.provider == "openai" {
            "developer"
        } else {
            "system"
        };
        messages.push(json!({
            "role": sys_role,
            "content": context.system_prompt,
        }));
    }

    let mut idx = 0usize;
    while idx < context.messages.len() {
        match &context.messages[idx] {
            LlmMessage::User { content, .. } => {
                messages.push(json!({
                    "role": "user",
                    "content": serialize_user_content(content, model.supports_images),
                }));
                idx += 1;
            }
            LlmMessage::Assistant(asst) => {
                let mut text_parts = Vec::new();
                let mut thinking_parts = Vec::new();
                let mut tool_calls = Vec::new();
                for block in &asst.content {
                    match block {
                        ContentBlock::Text { text } => text_parts.push(text.as_str()),
                        ContentBlock::Thinking { thinking, .. } => {
                            if !thinking.is_empty() {
                                thinking_parts.push(thinking.as_str());
                            }
                        }
                        ContentBlock::ToolCall {
                            id,
                            name,
                            arguments,
                        } => {
                            let args_str = serde_json::to_string(arguments)
                                .unwrap_or_else(|_| "{}".to_string());
                            tool_calls.push(json!({
                                "id": id,
                                "type": "function",
                                "function": {
                                    "name": name,
                                    "arguments": args_str,
                                }
                            }));
                        }
                        ContentBlock::Image { .. } => {}
                    }
                }
                let joined = text_parts.join("");
                let mut obj = serde_json::Map::new();
                obj.insert("role".into(), json!("assistant"));
                if joined.is_empty() && !tool_calls.is_empty() {
                    obj.insert("content".into(), Value::Null);
                } else {
                    obj.insert("content".into(), json!(joined));
                }
                // 多轮工具调用保留同源推理内容，避免 DeepSeek / Qwen / Kimi / Hy4 等思考模型退化
                if !thinking_parts.is_empty() && !tool_calls.is_empty() {
                    obj.insert("reasoning_content".into(), json!(thinking_parts.join("")));
                }
                if !tool_calls.is_empty() {
                    obj.insert("tool_calls".into(), Value::Array(tool_calls));
                }
                messages.push(Value::Object(obj));
                idx += 1;
            }
            LlmMessage::ToolResult { .. } => {
                // OpenAI Chat Completions 要求连续 tool_calls 的全部 role="tool" 紧随其后；
                // 若结果含图片且模型支持视觉，先输出本批全部 tool 消息，再追加一条 user 消息附带图片。
                let mut pending_images: Vec<(&str, &str)> = Vec::new();
                while idx < context.messages.len() {
                    let LlmMessage::ToolResult {
                        tool_call_id,
                        content,
                        ..
                    } = &context.messages[idx]
                    else {
                        break;
                    };
                    let text = flatten_blocks_to_text(content);
                    messages.push(json!({
                        "role": "tool",
                        "tool_call_id": tool_call_id,
                        "content": text,
                    }));
                    if model.supports_images {
                        for block in content {
                            if let ContentBlock::Image { mime_type, data } = block {
                                pending_images.push((mime_type.as_str(), data.as_str()));
                            }
                        }
                    }
                    idx += 1;
                }
                if !pending_images.is_empty() {
                    let mut parts = Vec::with_capacity(pending_images.len() + 1);
                    parts.push(json!({
                        "type": "text",
                        "text": "Attached image(s) from the tool result above:",
                    }));
                    for (mime_type, data) in pending_images {
                        parts.push(json!({
                            "type": "image_url",
                            "image_url": { "url": format!("data:{mime_type};base64,{data}") },
                        }));
                    }
                    messages.push(json!({
                        "role": "user",
                        "content": parts,
                    }));
                }
            }
        }
    }

    let max_tokens = options.max_tokens.unwrap_or(model.max_tokens);
    let mut body = json!({
        "model": model.id,
        "messages": messages,
        "stream": true,
        "stream_options": { "include_usage": true },
    });
    if model.reasoning && model.provider == "openai" {
        body["max_completion_tokens"] = json!(max_tokens);
    } else {
        body["max_tokens"] = json!(max_tokens);
    }
    if let Some(temp) = options.temperature
        && !model.reasoning
    {
        body["temperature"] = json!(temp);
    }
    if let Some(effort) = model.resolve_openai_effort(options.thinking_level) {
        body["reasoning_effort"] = json!(effort);
    }
    if !context.tools.is_empty() {
        let tools: Vec<Value> = context
            .tools
            .iter()
            .map(|t| {
                json!({
                    "type": "function",
                    "function": {
                        "name": t.name,
                        "description": t.description,
                        "parameters": t.parameters,
                    }
                })
            })
            .collect();
        body["tools"] = Value::Array(tools);
    }
    body
}

/// 【内置内核】【发起 OpenAI Chat 流式请求】发送请求并实时推送 SSE 增量。
#[allow(clippy::too_many_arguments)]
pub async fn stream_openai_chat(
    http: &reqwest::Client,
    retry: RetryPolicy,
    model: &ModelSpec,
    context: &LlmContext,
    options: &StreamOptions,
    api_key: &str,
    delta_tx: Option<mpsc::UnboundedSender<StreamDelta>>,
    mut cancel: watch::Receiver<bool>,
) -> AssistantMessage {
    let url = format!("{}/chat/completions", model.base_url.trim_end_matches('/'));
    let body = build_request_body(model, context, options);

    let resp = match send_with_retry(retry, &mut cancel, || {
        let mut req = http
            .post(&url)
            .header("content-type", "application/json")
            .header("accept", "text/event-stream");
        if !api_key.is_empty() {
            req = req.bearer_auth(api_key);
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

    let mut acc = OpenAiChatAccumulator::default();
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

fn serialize_user_content(content: &[ContentBlock], supports_images: bool) -> Value {
    let has_images =
        supports_images && content.iter().any(|b| matches!(b, ContentBlock::Image { .. }));
    if !has_images {
        return Value::String(flatten_blocks_to_text(content));
    }
    let mut parts = Vec::with_capacity(content.len());
    for block in content {
        match block {
            ContentBlock::Text { text } => {
                parts.push(json!({ "type": "text", "text": text }));
            }
            ContentBlock::Image { mime_type, data } => {
                parts.push(json!({
                    "type": "image_url",
                    "image_url": { "url": format!("data:{mime_type};base64,{data}") }
                }));
            }
            _ => {}
        }
    }
    Value::Array(parts)
}

fn flatten_blocks_to_text(content: &[ContentBlock]) -> String {
    let mut out = String::new();
    for block in content {
        match block {
            ContentBlock::Text { text } => {
                if !out.is_empty() {
                    out.push('\n');
                }
                out.push_str(text);
            }
            ContentBlock::Image { mime_type, .. } => {
                if !out.is_empty() {
                    out.push('\n');
                }
                out.push_str(&format!("[image: {mime_type}]"));
            }
            _ => {}
        }
    }
    out
}

fn map_finish_reason(raw: &str) -> StopReason {
    match raw {
        "length" => StopReason::Length,
        "tool_calls" | "function_call" => StopReason::ToolUse,
        "content_filter" => StopReason::Error,
        _ => StopReason::Stop,
    }
}

pub(super) fn parse_tool_args_lenient(raw: &str) -> Value {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return json!({});
    }
    serde_json::from_str::<Value>(trimmed).unwrap_or_else(|_| json!({ "_raw": trimmed }))
}
