//! 【内置内核】【OpenAI Responses 线协议】支持 `/responses` 流式文本、推理摘要、
//! 原生 `function_call` 项、`prompt_cache_key` 会话缓存路由与多模态图片输入。

use std::collections::HashMap;

use serde_json::{Value, json};
use tokio::sync::{mpsc, watch};

use super::openai_chat::parse_tool_args_lenient;
use super::retry::{RetryPolicy, RetryResponse, send_with_retry};
use super::sse::{SseEvent, SseReadOutcome, read_sse_stream};
use super::{
    AssistantMessage, CacheRetention, ContentBlock, LlmContext, LlmMessage, LlmUsage, ModelSpec,
    OPAQUE_REASONING_OPENAI_RESPONSES, StopReason, StreamDelta, StreamOptions, ThinkingLevel,
};

#[derive(Default)]
struct PendingFnCall {
    call_id: String,
    name: String,
    args_buf: String,
    ready_emitted: bool,
}

/// OpenAI Responses 流式 SSE 累积器（原生捕获 `reasoning.encrypted_content` 与原始函数参数）。
#[derive(Default)]
pub struct OpenAiResponsesAccumulator {
    text: String,
    thinking: String,
    /// 无 encrypted_content 时保留原始 reasoning 输出项，供后续 Responses 请求无损回放。
    reasoning_signature: Option<String>,
    reasoning_items: Vec<ContentBlock>,
    fn_order: Vec<String>,
    fn_calls: HashMap<String, PendingFnCall>,
    stop_reason: StopReason,
    usage: LlmUsage,
    error_message: Option<String>,
}

impl OpenAiResponsesAccumulator {
    /// 处理单条 Responses SSE 事件并同步发送实时增量。
    ///
    /// 参数:
    /// - `ev`: 单条 SSE 事件
    /// - `delta_tx`: 可选流式增量发送端
    ///
    /// 返回:
    /// - 返回 `false` 表示流结束或遇到错误终止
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
        let event_type = payload["type"]
            .as_str()
            .or(ev.event.as_deref())
            .unwrap_or("");

        match event_type {
            "response.output_text.delta" => {
                if let Some(delta) = payload["delta"].as_str()
                    && !delta.is_empty()
                {
                    self.text.push_str(delta);
                    if let Some(tx) = delta_tx {
                        let _ = tx.send(StreamDelta::Text(delta.to_string()));
                    }
                }
            }
            "response.reasoning_text.delta"
            | "response.reasoning_summary_text.delta"
            | "response.reasoning.delta" => {
                if let Some(delta) = payload["delta"].as_str()
                    && !delta.is_empty()
                {
                    self.thinking.push_str(delta);
                    if let Some(tx) = delta_tx {
                        let _ = tx.send(StreamDelta::Thinking(delta.to_string()));
                    }
                }
            }
            "response.reasoning_text.done"
            | "response.reasoning_summary_text.done"
            | "response.reasoning.done" => {
                if let Some(text) = payload["text"].as_str() {
                    self.absorb_reasoning_done(text, delta_tx);
                }
            }
            "response.output_item.added" => {
                let item = &payload["item"];
                if item["type"].as_str() == Some("function_call") {
                    let item_id = item["id"]
                        .as_str()
                        .or_else(|| item["call_id"].as_str())
                        .unwrap_or("")
                        .to_string();
                    let call_id = item["call_id"].as_str().unwrap_or(&item_id).to_string();
                    let name = item["name"].as_str().unwrap_or("").to_string();
                    if !item_id.is_empty() && !self.fn_calls.contains_key(&item_id) {
                        self.fn_order.push(item_id.clone());
                        self.fn_calls.insert(
                            item_id,
                            PendingFnCall {
                                call_id: call_id.clone(),
                                name: name.clone(),
                                args_buf: item["arguments"].as_str().unwrap_or("").to_string(),
                                ready_emitted: false,
                            },
                        );
                        if !name.is_empty()
                            && let Some(tx) = delta_tx
                        {
                            let _ = tx.send(StreamDelta::ToolCallStart { id: call_id, name });
                        }
                    }
                }
            }
            "response.function_call_arguments.delta" => {
                let item_id = payload["item_id"].as_str().unwrap_or("");
                let delta = payload["delta"].as_str().unwrap_or("");
                if let Some(entry) = self.fn_calls.get_mut(item_id) {
                    entry.args_buf.push_str(delta);
                    if let Some(tx) = delta_tx
                        && !delta.is_empty()
                    {
                        let _ = tx.send(StreamDelta::ToolCallArguments {
                            id: entry.call_id.clone(),
                            chunk: delta.to_string(),
                        });
                    }
                }
            }
            "response.function_call_arguments.done" => {
                let item_id = payload["item_id"].as_str().unwrap_or("");
                let args = payload["arguments"].as_str().unwrap_or("");
                if let Some(entry) = self.fn_calls.get_mut(item_id) {
                    if !args.is_empty() {
                        entry.args_buf = args.to_string();
                    }
                    if !entry.ready_emitted
                        && !entry.name.is_empty()
                        && let Some(tx) = delta_tx
                    {
                        let parsed = if entry.args_buf.trim().is_empty() {
                            Some(json!({}))
                        } else {
                            serde_json::from_str::<Value>(&entry.args_buf).ok()
                        };
                        if let Some(arguments) = parsed {
                            entry.ready_emitted = true;
                            let _ = tx.send(StreamDelta::ToolCallReady {
                                id: entry.call_id.clone(),
                                name: entry.name.clone(),
                                arguments,
                            });
                        }
                    }
                }
            }
            "response.output_item.done" => {
                let item = &payload["item"];
                match item["type"].as_str().unwrap_or("") {
                    "reasoning" => {
                        let summary = extract_reasoning_summary_text(item);
                        if let Some(text) = summary.as_deref() {
                            self.absorb_reasoning_done(text, delta_tx);
                        }
                        if let Some(enc) =
                            item["encrypted_content"].as_str().filter(|s| !s.is_empty())
                        {
                            let id = item["id"]
                                .as_str()
                                .filter(|s| !s.is_empty())
                                .map(str::to_string);
                            let summary = summary.or_else(|| {
                                (!self.thinking.is_empty()).then(|| self.thinking.clone())
                            });
                            self.reasoning_items.push(ContentBlock::OpaqueReasoning {
                                kind: OPAQUE_REASONING_OPENAI_RESPONSES.into(),
                                id,
                                data: enc.to_string(),
                                summary,
                            });
                        } else if !self.thinking.is_empty() {
                            self.reasoning_signature = serde_json::to_string(item).ok();
                        }
                    }
                    "function_call" => {
                        let item_id = item["id"]
                            .as_str()
                            .or_else(|| item["call_id"].as_str())
                            .unwrap_or("")
                            .to_string();
                        let call_id = item["call_id"].as_str().unwrap_or(&item_id).to_string();
                        let name = item["name"].as_str().unwrap_or("").to_string();
                        let args = item["arguments"].as_str().unwrap_or("").to_string();
                        if let Some(entry) = self.fn_calls.get_mut(&item_id) {
                            if !call_id.is_empty() {
                                entry.call_id = call_id;
                            }
                            if !name.is_empty() {
                                entry.name = name;
                            }
                            if !args.is_empty() {
                                entry.args_buf = args;
                            }
                        } else if !item_id.is_empty() {
                            self.fn_order.push(item_id.clone());
                            self.fn_calls.insert(
                                item_id.clone(),
                                PendingFnCall {
                                    call_id,
                                    name,
                                    args_buf: args,
                                    ready_emitted: false,
                                },
                            );
                        }
                        if let Some(entry) = self.fn_calls.get_mut(&item_id)
                            && !entry.ready_emitted
                            && !entry.name.is_empty()
                            && let Some(tx) = delta_tx
                        {
                            let parsed = if entry.args_buf.trim().is_empty() {
                                Some(json!({}))
                            } else {
                                serde_json::from_str::<Value>(&entry.args_buf).ok()
                            };
                            if let Some(arguments) = parsed {
                                entry.ready_emitted = true;
                                let _ = tx.send(StreamDelta::ToolCallReady {
                                    id: entry.call_id.clone(),
                                    name: entry.name.clone(),
                                    arguments,
                                });
                            }
                        }
                    }
                    _ => {}
                }
            }
            "response.completed" | "response.incomplete" => {
                let resp = &payload["response"];
                if let Some(u) = resp.get("usage").filter(|v| v.is_object()) {
                    let input = u["input_tokens"].as_u64().unwrap_or(0);
                    let output = u["output_tokens"].as_u64().unwrap_or(0);
                    let cached = u
                        .pointer("/input_tokens_details/cached_tokens")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    let reasoning = u
                        .pointer("/output_tokens_details/reasoning_tokens")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    self.usage.input = input.saturating_sub(cached);
                    self.usage.cache_read = cached;
                    self.usage.output = output;
                    self.usage.thought = reasoning;
                    self.usage.total_tokens = u["total_tokens"]
                        .as_u64()
                        .unwrap_or_else(|| input.saturating_add(output));
                }
                if let Some(output) = resp["output"].as_array() {
                    for item in output {
                        if item["type"].as_str() != Some("reasoning") {
                            continue;
                        }
                        if self.thinking.is_empty()
                            && let Some(text) = extract_reasoning_summary_text(item)
                        {
                            self.absorb_reasoning_done(&text, delta_tx);
                        }
                        if self.reasoning_signature.is_none()
                            && item["encrypted_content"].as_str().is_none_or(str::is_empty)
                            && !self.thinking.is_empty()
                        {
                            self.reasoning_signature = serde_json::to_string(item).ok();
                        }
                    }
                }
                let status = resp["status"].as_str().unwrap_or("completed");
                if status == "incomplete" {
                    self.stop_reason = StopReason::Length;
                } else if !self.fn_order.is_empty() {
                    self.stop_reason = StopReason::ToolUse;
                } else {
                    self.stop_reason = StopReason::Stop;
                }
                return false;
            }
            "response.failed" | "error" => {
                let msg = payload
                    .pointer("/response/error/message")
                    .or_else(|| payload.pointer("/error/message"))
                    .or_else(|| payload.get("message"))
                    .and_then(Value::as_str)
                    .unwrap_or("OpenAI Responses 返回错误")
                    .to_string();
                self.error_message = Some(msg);
                self.stop_reason = StopReason::Error;
                return false;
            }
            _ => {}
        }
        true
    }

    /// 以终态推理文本补齐未流式收到的思考内容，避免重复发送已经到达的增量。
    fn absorb_reasoning_done(
        &mut self,
        text: &str,
        delta_tx: Option<&mpsc::UnboundedSender<StreamDelta>>,
    ) {
        if text.is_empty() || self.thinking == text {
            return;
        }
        if self.thinking.is_empty() {
            self.thinking.push_str(text);
            if let Some(tx) = delta_tx {
                let _ = tx.send(StreamDelta::Thinking(text.to_string()));
            }
        } else if let Some(tail) = text.strip_prefix(self.thinking.as_str())
            && !tail.is_empty()
        {
            self.thinking.push_str(tail);
            if let Some(tx) = delta_tx {
                let _ = tx.send(StreamDelta::Thinking(tail.to_string()));
            }
        }
    }

    /// 将累积内容收口为标准 `AssistantMessage`。
    pub fn finish(mut self, model: &ModelSpec) -> AssistantMessage {
        let mut content = Vec::new();
        if !self.reasoning_items.is_empty() {
            content.extend(self.reasoning_items);
        } else if !self.thinking.is_empty() {
            content.push(ContentBlock::Thinking {
                thinking: self.thinking,
                signature: self.reasoning_signature,
            });
        }
        if !self.text.is_empty() {
            content.push(ContentBlock::Text { text: self.text });
        }
        for key in self.fn_order {
            if let Some(fc) = self.fn_calls.remove(&key) {
                let raw_arguments = (!fc.args_buf.is_empty()).then_some(fc.args_buf);
                let arguments = parse_tool_args_lenient(raw_arguments.as_deref().unwrap_or(""));
                content.push(ContentBlock::ToolCall {
                    id: fc.call_id,
                    name: fc.name,
                    arguments,
                    raw_arguments,
                });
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

/// 组装 OpenAI Responses API JSON 请求报文。
pub fn build_request_body(
    model: &ModelSpec,
    context: &LlmContext,
    options: &StreamOptions,
) -> Value {
    let mut input_items: Vec<Value> = Vec::new();
    let mut idx = 0usize;
    while idx < context.messages.len() {
        match &context.messages[idx] {
            LlmMessage::User { content, .. } => {
                if let Some(wakeup) = super::background::Wakeup::parse(content) {
                    input_items.extend(wakeup.response_items());
                    idx += 1;
                    continue;
                }
                let mut parts = Vec::new();
                for block in content {
                    match block {
                        ContentBlock::Text { text } => {
                            parts.push(json!({ "type": "input_text", "text": text }));
                        }
                        ContentBlock::Image { mime_type, data } if model.supports_images => {
                            parts.push(json!({
                                "type": "input_image",
                                "image_url": format!("data:{mime_type};base64,{data}"),
                            }));
                        }
                        _ => {}
                    }
                }
                input_items.push(json!({
                    "role": "user",
                    "content": parts,
                }));
                idx += 1;
            }
            LlmMessage::Assistant(asst) => {
                let mut text_parts = Vec::new();
                for block in &asst.content {
                    match block {
                        ContentBlock::OpaqueReasoning {
                            kind,
                            id,
                            data,
                            summary,
                        } if kind == OPAQUE_REASONING_OPENAI_RESPONSES && !data.is_empty() => {
                            if !text_parts.is_empty() {
                                input_items.push(json!({
                                    "role": "assistant",
                                    "content": std::mem::take(&mut text_parts),
                                }));
                            }
                            let summary_arr: Vec<Value> = summary
                                .as_deref()
                                .filter(|s| !s.is_empty())
                                .map(|s| vec![json!({ "type": "summary_text", "text": s })])
                                .unwrap_or_default();
                            let mut obj = serde_json::Map::new();
                            obj.insert("type".into(), json!("reasoning"));
                            if let Some(item_id) = id.as_deref().filter(|s| !s.is_empty()) {
                                obj.insert("id".into(), json!(item_id));
                            }
                            obj.insert("summary".into(), Value::Array(summary_arr));
                            obj.insert("encrypted_content".into(), json!(data));
                            input_items.push(Value::Object(obj));
                        }
                        ContentBlock::Thinking {
                            signature: Some(signature),
                            ..
                        } => {
                            if let Some(item) =
                                serde_json::from_str::<Value>(signature).ok().filter(|v| {
                                    v.get("type").and_then(Value::as_str) == Some("reasoning")
                                })
                            {
                                if !text_parts.is_empty() {
                                    input_items.push(json!({
                                        "role": "assistant",
                                        "content": std::mem::take(&mut text_parts),
                                    }));
                                }
                                input_items.push(item);
                            }
                        }
                        ContentBlock::Text { text } => {
                            text_parts.push(json!({ "type": "output_text", "text": text }));
                        }
                        ContentBlock::ToolCall {
                            id,
                            name,
                            arguments,
                            raw_arguments,
                        } => {
                            if !text_parts.is_empty() {
                                input_items.push(json!({
                                    "role": "assistant",
                                    "content": std::mem::take(&mut text_parts),
                                }));
                            }
                            let args_str = raw_arguments.clone().unwrap_or_else(|| {
                                serde_json::to_string(arguments)
                                    .unwrap_or_else(|_| "{}".to_string())
                            });
                            input_items.push(json!({
                                "type": "function_call",
                                "call_id": id,
                                "name": name,
                                "arguments": args_str,
                            }));
                        }
                        _ => {}
                    }
                }
                if !text_parts.is_empty() {
                    input_items.push(json!({
                        "role": "assistant",
                        "content": text_parts,
                    }));
                }
                idx += 1;
            }
            LlmMessage::ToolResult { .. } => {
                // OpenAI Responses 要求全部 function_call_output 紧跟对应的 function_call；
                // 为兼容仅接受字符串 output 的网关，先输出全部 function_call_output，
                // 再在同批末尾追加一条携带 input_image 的 user 消息。
                let mut pending_images = Vec::new();
                while idx < context.messages.len() {
                    let LlmMessage::ToolResult {
                        tool_call_id,
                        content,
                        ..
                    } = &context.messages[idx]
                    else {
                        break;
                    };
                    let mut text_parts: Vec<String> = Vec::new();
                    let mut has_image = false;
                    for block in content {
                        match block {
                            ContentBlock::Text { text } => text_parts.push(text.clone()),
                            ContentBlock::Image { mime_type, .. }
                            | ContentBlock::ToolImage { mime_type, .. } => {
                                has_image = true;
                                if model.supports_images {
                                    pending_images.extend(
                                        super::tool_images::ToolImage::from_block(
                                            block,
                                            tool_call_id,
                                        ),
                                    );
                                } else {
                                    text_parts.push(format!("[image: {mime_type}]"));
                                }
                            }
                            _ => {}
                        }
                    }
                    let output_text = if text_parts.is_empty() && has_image && model.supports_images
                    {
                        "[image attached below]".to_string()
                    } else {
                        text_parts.join("\n")
                    };
                    input_items.push(json!({
                        "type": "function_call_output",
                        "call_id": tool_call_id,
                        "output": output_text,
                    }));
                    idx += 1;
                }
                if let Some(group) = super::tool_images::openai_images(pending_images, true) {
                    input_items.push(group);
                }
            }
        }
    }

    let max_tokens = options.max_tokens.unwrap_or(model.max_tokens);
    let mut body = json!({
        "model": model.id,
        "input": input_items,
        "stream": true,
        "store": false,
        "max_output_tokens": max_tokens,
    });
    if !context.system_prompt.trim().is_empty() {
        body["instructions"] = json!(context.system_prompt);
    }
    if let Some(effort) = model.resolve_openai_effort(options.thinking_level) {
        if effort == "none" {
            body["reasoning"] = json!({
                "effort": effort,
            });
        } else {
            body["reasoning"] = json!({
                "effort": effort,
                "summary": "auto",
            });
        }
    }
    if model.reasoning && options.thinking_level != ThinkingLevel::Off {
        body["include"] = json!(["reasoning.encrypted_content"]);
    }
    if options.cache_retention != CacheRetention::None {
        if let Some(sid) = &options.session_id {
            body["prompt_cache_key"] = json!(sid);
        }
        if options.cache_retention == CacheRetention::Long
            && super::is_official_openai_endpoint(model)
        {
            body["prompt_cache_retention"] = json!("24h");
        }
    }
    if !context.tools.is_empty() {
        let tools: Vec<Value> = context
            .tools
            .iter()
            .map(|t| {
                json!({
                    "type": "function",
                    "name": t.name,
                    "description": t.description,
                    "parameters": t.parameters,
                })
            })
            .collect();
        body["tools"] = Value::Array(tools);
    }
    body
}

/// 【内置内核】【发起 OpenAI Responses 流式请求】发送请求并消费事件流。
#[allow(clippy::too_many_arguments)]
pub async fn stream_openai_responses(
    http: &reqwest::Client,
    retry: RetryPolicy,
    model: &ModelSpec,
    context: &LlmContext,
    options: &StreamOptions,
    api_key: &str,
    delta_tx: Option<mpsc::UnboundedSender<StreamDelta>>,
    mut cancel: watch::Receiver<bool>,
) -> AssistantMessage {
    let url = format!("{}/responses", model.base_url.trim_end_matches('/'));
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

    let mut acc = OpenAiResponsesAccumulator::default();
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

/// 从 OpenAI Responses `reasoning` 输出项的 `summary` 或 `content` 提取可读推理文本。
fn extract_reasoning_summary_text(item: &Value) -> Option<String> {
    for key in ["summary", "content"] {
        let Some(arr) = item[key].as_array() else {
            continue;
        };
        let joined: String = arr
            .iter()
            .filter_map(|part| part["text"].as_str())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n");
        if !joined.is_empty() {
            return Some(joined);
        }
    }
    None
}
