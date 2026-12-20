//! 【内置内核】【Google Gemini 线协议】支持 `streamGenerateContent?alt=sse` 流式正文、
//! 思考片段（`thought: true` 与 `thoughtSignature`）、函数调用与多模态图片输入。

use serde_json::{Value, json};
use tokio::sync::{mpsc, watch};

use super::retry::{RetryPolicy, RetryResponse, send_with_retry};
use super::sse::{SseEvent, SseReadOutcome, read_sse_stream};
use super::{
    AssistantMessage, ContentBlock, LlmContext, LlmMessage, LlmUsage, ModelSpec, StopReason,
    StreamDelta, StreamOptions, ThinkingLevel,
};

/// Google Gemini 流式 SSE 累积器。
#[derive(Default)]
pub struct GeminiAccumulator {
    text: String,
    thinking: String,
    thinking_signature: Option<String>,
    tool_calls: Vec<(String, String, Value)>,
    call_seq: usize,
    stop_reason: StopReason,
    usage: LlmUsage,
    error_message: Option<String>,
}

impl GeminiAccumulator {
    /// 消费单条 Gemini SSE 候选块并同步推送流式增量。
    ///
    /// 参数:
    /// - `ev`: 单条 SSE 事件
    /// - `delta_tx`: 可选实时增量通道
    ///
    /// 返回:
    /// - 返回 `false` 表示遇到错误终止
    pub fn apply_event(
        &mut self,
        ev: &SseEvent,
        delta_tx: Option<&mpsc::UnboundedSender<StreamDelta>>,
    ) -> bool {
        let Ok(payload) = serde_json::from_str::<Value>(ev.data.trim()) else {
            return true;
        };
        if let Some(err) = payload.get("error") {
            let msg = err["message"]
                .as_str()
                .unwrap_or("Gemini 接口返回错误")
                .to_string();
            self.error_message = Some(msg);
            self.stop_reason = StopReason::Error;
            return false;
        }
        if let Some(u) = payload.get("usageMetadata") {
            let prompt = u["promptTokenCount"].as_u64().unwrap_or(0);
            let cached = u["cachedContentTokenCount"].as_u64().unwrap_or(0);
            let candidates = u["candidatesTokenCount"].as_u64().unwrap_or(0);
            let thought = u["thoughtsTokenCount"].as_u64().unwrap_or(0);
            self.usage.input = prompt.saturating_sub(cached);
            self.usage.cache_read = cached;
            self.usage.output = candidates.saturating_add(thought);
            self.usage.thought = thought;
            self.usage.total_tokens = u["totalTokenCount"]
                .as_u64()
                .unwrap_or_else(|| prompt.saturating_add(candidates).saturating_add(thought));
        }

        let Some(candidate) = payload
            .get("candidates")
            .and_then(Value::as_array)
            .and_then(|arr| arr.first())
        else {
            return true;
        };

        if let Some(reason) = candidate["finishReason"].as_str() {
            self.stop_reason = match reason {
                "MAX_TOKENS" => StopReason::Length,
                "SAFETY" | "RECITATION" | "PROHIBITED_CONTENT" => StopReason::Error,
                _ => StopReason::Stop,
            };
        }

        if let Some(parts) = candidate
            .pointer("/content/parts")
            .and_then(Value::as_array)
        {
            for part in parts {
                if let Some(sig) = part["thoughtSignature"].as_str()
                    && !sig.is_empty()
                {
                    self.thinking_signature = Some(sig.to_string());
                }
                let is_thought = part["thought"].as_bool().unwrap_or(false);
                if let Some(text) = part["text"].as_str()
                    && !text.is_empty()
                {
                    if is_thought {
                        self.thinking.push_str(text);
                        if let Some(tx) = delta_tx {
                            let _ = tx.send(StreamDelta::Thinking(text.to_string()));
                        }
                    } else {
                        self.text.push_str(text);
                        if let Some(tx) = delta_tx {
                            let _ = tx.send(StreamDelta::Text(text.to_string()));
                        }
                    }
                }
                if let Some(fc) = part.get("functionCall")
                    && let Some(name) = fc["name"].as_str()
                {
                    self.call_seq += 1;
                    let id = fc["id"]
                        .as_str()
                        .map(String::from)
                        .unwrap_or_else(|| format!("gemini_call_{}", self.call_seq));
                    let args = fc.get("args").cloned().unwrap_or_else(|| json!({}));
                    if let Some(tx) = delta_tx {
                        let _ = tx.send(StreamDelta::ToolCallStart {
                            id: id.clone(),
                            name: name.to_string(),
                        });
                        let _ = tx.send(StreamDelta::ToolCallArguments {
                            id: id.clone(),
                            chunk: serde_json::to_string(&args).unwrap_or_default(),
                        });
                        let _ = tx.send(StreamDelta::ToolCallReady {
                            id: id.clone(),
                            name: name.to_string(),
                            arguments: args.clone(),
                        });
                    }
                    self.tool_calls.push((id, name.to_string(), args));
                }
            }
        }
        true
    }

    /// 将累积内容收口为标准 `AssistantMessage`。
    pub fn finish(mut self, model: &ModelSpec) -> AssistantMessage {
        let mut content = Vec::new();
        if !self.thinking.is_empty() || self.thinking_signature.is_some() {
            content.push(ContentBlock::Thinking {
                thinking: self.thinking,
                signature: self.thinking_signature,
            });
        }
        if !self.text.is_empty() {
            content.push(ContentBlock::Text { text: self.text });
        }
        for (id, name, arguments) in self.tool_calls {
            content.push(ContentBlock::ToolCall {
                id,
                name,
                arguments,
                raw_arguments: None,
            });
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

/// 组装 Google Gemini `generateContent` 请求报文。
pub fn build_request_body(
    model: &ModelSpec,
    context: &LlmContext,
    options: &StreamOptions,
) -> Value {
    let mut contents: Vec<Value> = Vec::new();
    let mut idx = 0usize;
    while idx < context.messages.len() {
        match &context.messages[idx] {
            LlmMessage::User { content, .. } => {
                let mut parts = Vec::new();
                for block in content {
                    match block {
                        ContentBlock::Text { text } => parts.push(json!({ "text": text })),
                        ContentBlock::Image { mime_type, data } if model.supports_images => {
                            parts.push(json!({
                                "inlineData": {
                                    "mimeType": mime_type,
                                    "data": data,
                                }
                            }));
                        }
                        _ => {}
                    }
                }
                if !parts.is_empty() {
                    push_gemini_user_parts(&mut contents, parts);
                }
                idx += 1;
            }
            LlmMessage::Assistant(asst) => {
                let mut parts = Vec::new();
                let mut pending_sig: Option<&str> = None;
                let has_tool_call = asst
                    .content
                    .iter()
                    .any(|b| matches!(b, ContentBlock::ToolCall { .. }));
                for block in &asst.content {
                    match block {
                        ContentBlock::Thinking {
                            thinking,
                            signature,
                        } => {
                            if let Some(sig) = signature.as_deref() {
                                pending_sig = Some(sig);
                            }
                            if !thinking.is_empty() {
                                let mut obj = json!({ "thought": true, "text": thinking });
                                if let Some(sig) = signature.as_deref() {
                                    obj["thoughtSignature"] = json!(sig);
                                }
                                parts.push(obj);
                            }
                        }
                        ContentBlock::Text { text } if !text.is_empty() => {
                            let mut obj = json!({ "text": text });
                            // 纯文本推理回合若无 thought 块与 ToolCall，保留 thoughtSignature 附着在正文块上防静默丢失
                            let sig_not_attached =
                                parts.iter().all(|p| p.get("thoughtSignature").is_none());
                            if !has_tool_call
                                && sig_not_attached
                                && let Some(sig) = pending_sig.take()
                            {
                                obj["thoughtSignature"] = json!(sig);
                            }
                            parts.push(obj);
                        }
                        ContentBlock::ToolCall {
                            id,
                            name,
                            arguments,
                            ..
                        } => {
                            let mut obj = json!({
                                "functionCall": {
                                    "id": id,
                                    "name": name,
                                    "args": arguments,
                                }
                            });
                            if let Some(sig) = pending_sig.take() {
                                obj["thoughtSignature"] = json!(sig);
                            }
                            parts.push(obj);
                        }
                        _ => {}
                    }
                }
                if !parts.is_empty() {
                    contents.push(json!({ "role": "model", "parts": parts }));
                }
                idx += 1;
            }
            LlmMessage::ToolResult { .. } => {
                let mut parts = Vec::new();
                let mut pending_images = Vec::new();
                while idx < context.messages.len() {
                    let LlmMessage::ToolResult {
                        tool_call_id,
                        tool_name,
                        content,
                        is_error,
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
                    let text = if text_parts.is_empty() && has_image && model.supports_images {
                        "[image attached in parts]".to_string()
                    } else {
                        text_parts.join("\n")
                    };
                    let resp_obj = if *is_error {
                        json!({ "error": text })
                    } else {
                        json!({ "output": text })
                    };
                    parts.push(json!({
                        "functionResponse": {
                            "id": tool_call_id,
                            "name": tool_name,
                            "response": resp_obj,
                        }
                    }));
                    idx += 1;
                }
                for image in pending_images {
                    if let Some(text) = image.caption() {
                        parts.push(json!({"text":text}));
                    }
                    parts.push(json!({
                        "inlineData": { "mimeType": image.mime_type, "data": image.data }
                    }));
                }
                if !parts.is_empty() {
                    push_gemini_user_parts(&mut contents, parts);
                }
            }
        }
    }

    let max_tokens = options.max_tokens.unwrap_or(model.max_tokens);
    let mut gen_cfg = json!({ "maxOutputTokens": max_tokens });
    if let Some(temp) = options.temperature {
        gen_cfg["temperature"] = json!(temp);
    }
    if model.reasoning
        && options.thinking_level != ThinkingLevel::Off
        && let Some(budget) = options.thinking_level.budget_tokens()
    {
        gen_cfg["thinkingConfig"] = json!({
            "includeThoughts": true,
            "thinkingBudget": budget,
        });
    }

    let mut body = json!({
        "contents": contents,
        "generationConfig": gen_cfg,
    });
    if !context.system_prompt.trim().is_empty() {
        body["systemInstruction"] = json!({
            "parts": [{ "text": context.system_prompt }]
        });
    }
    if !context.tools.is_empty() {
        let decls: Vec<Value> = context
            .tools
            .iter()
            .map(|t| {
                json!({
                    "name": t.name,
                    "description": t.description,
                    "parameters": t.parameters,
                })
            })
            .collect();
        body["tools"] = json!([{ "functionDeclarations": decls }]);
    }
    body
}

/// 将紧邻的多条 `role: "user"` 归并到同一轮 `parts` 数组中（防止压缩摘要与保留首条用户消息连续触发 Gemini 严格交替校验失败）。
fn push_gemini_user_parts(contents: &mut Vec<Value>, parts: Vec<Value>) {
    if let Some(last) = contents.last_mut()
        && last["role"].as_str() == Some("user")
        && let Some(arr) = last["parts"].as_array_mut()
    {
        arr.extend(parts);
        return;
    }
    contents.push(json!({ "role": "user", "parts": parts }));
}

/// 根据 `base_url` 与模型 ID 构造 Gemini SSE 端点 URL（避免尾部已含 `/v1beta` 或 `/v1` 时重复拼接）。
pub fn resolve_stream_url(base_url: &str, model_id: &str) -> String {
    let base = base_url.trim_end_matches('/');
    if base.ends_with("/v1beta") || base.ends_with("/v1") {
        format!("{base}/models/{model_id}:streamGenerateContent?alt=sse")
    } else {
        format!("{base}/v1beta/models/{model_id}:streamGenerateContent?alt=sse")
    }
}

/// 【内置内核】【发起 Gemini 流式请求】发送请求并消费 SSE 事件流。
#[allow(clippy::too_many_arguments)]
pub async fn stream_gemini(
    http: &reqwest::Client,
    retry: RetryPolicy,
    model: &ModelSpec,
    context: &LlmContext,
    options: &StreamOptions,
    api_key: &str,
    delta_tx: Option<mpsc::UnboundedSender<StreamDelta>>,
    mut cancel: watch::Receiver<bool>,
) -> AssistantMessage {
    let url = resolve_stream_url(&model.base_url, &model.id);
    let body = build_request_body(model, context, options);

    let resp = match send_with_retry(retry, &mut cancel, || {
        let mut req = http
            .post(&url)
            .header("content-type", "application/json")
            .header("accept", "text/event-stream");
        if !api_key.is_empty() {
            req = req.header("x-goog-api-key", api_key);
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

    let mut acc = GeminiAccumulator::default();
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
