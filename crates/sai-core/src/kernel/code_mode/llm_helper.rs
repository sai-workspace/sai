//! 【内置内核】【Code Mode 轻量结构化 LLM 编排助手】在 JS 沙箱内提供 `await tools.llm(...)`：
//! 1. 以空工具集、关闭思考与 `CacheRetention::None` 执行零污染单轮补全，不影响主会话 KV Cache；
//! 2. 支持可选 `model` 指定（含 `"fast"` 快捷路由至轻量标题模型）与并发/次数限额保护；
//! 3. 传入 JSON `schema` 时自动强制 JSON 输出、剥离围栏解析、执行轻量 Schema 校验并在失败时自动纠错重试一次。

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::sync::{Semaphore, watch};

use crate::kernel::ai::{
    CacheRetention, ContentBlock, LlmClient, LlmContext, LlmMessage, ModelSpec, StopReason,
    StreamOptions, ThinkingLevel,
};
use crate::kernel::config::ModelRegistry;

/// 沙箱内暴露的轻量 LLM 助手工具名。
pub const CODE_MODE_LLM_TOOL_NAME: &str = "llm";

/// 单个 Cell 允许调用 `tools.llm` 的最高次数（防脚本失控刷爆配额）。
pub const CODE_MODE_LLM_MAX_CALLS_PER_CELL: usize = 16;

/// 单个 Cell 内并发在途 `tools.llm` 请求上限。
pub const CODE_MODE_LLM_MAX_CONCURRENCY: usize = 4;

/// 单次 `tools.llm` 请求的硬超时上限。
const CODE_MODE_LLM_TIMEOUT: Duration = Duration::from_secs(45);

/// 单次 `tools.llm` 允许传入的最大 prompt 字符数。
const MAX_LLM_PROMPT_CHARS: usize = 120_000;

/// 单次 `tools.llm` 允许设置的默认输出 Token 上限。
const DEFAULT_LLM_MAX_TOKENS: u32 = 2_048;

/// 绑定到单个 Code Mode Cell 的 `tools.llm` 并发与配额守卫。
pub struct CodeModeLlmBudget {
    calls: AtomicUsize,
    semaphore: Arc<Semaphore>,
}

impl Default for CodeModeLlmBudget {
    fn default() -> Self {
        Self::new()
    }
}

impl CodeModeLlmBudget {
    /// 创建默认配额守卫（每 Cell 最多 16 次调用、最多 4 路并发）。
    pub fn new() -> Self {
        Self {
            calls: AtomicUsize::new(0),
            semaphore: Arc::new(Semaphore::new(CODE_MODE_LLM_MAX_CONCURRENCY)),
        }
    }
}

/// 构造 `tools.llm` 的标准 JSON Schema 定义（用于注入 `WorkerCatalogEntry` 与 `describeTool`）。
pub fn code_mode_llm_parameters() -> Value {
    json!({
        "type": "object",
        "properties": {
            "prompt": {
                "type": "string",
                "description": "User prompt for the single-shot tool-less LLM call."
            },
            "system": {
                "type": "string",
                "description": "Optional system instruction."
            },
            "schema": {
                "type": "object",
                "description": "Optional JSON Schema for structured JSON output (parsed and validated automatically with 1 retry)."
            },
            "model": {
                "type": "string",
                "description": "Optional model key (`provider/model`), or `fast` to prefer the configured lightweight title model."
            },
            "max_tokens": {
                "type": "integer",
                "description": "Optional max output tokens (default 2048, clamped to 64..16384)."
            }
        },
        "required": ["prompt"]
    })
}

/// 构造 `tools.llm` 的简明说明文本。
pub const CODE_MODE_LLM_DESCRIPTION: &str = "Run a fast zero-tool single-shot LLM call for summarization, extraction, or classification (supports optional JSON `schema` validation and `Promise.all` parallelism).";

/// 【内置内核】【执行沙箱 `tools.llm` 调用】校验配额、解析目标模型并执行无工具单轮补全（含可选 JSON Schema 校验与单次纠错重试）。
///
/// 参数:
/// - `llm`: 内核共享 LLM 客户端
/// - `session_model`: 当前会话激活模型规格
/// - `fast_model`: 可选轻量模型（如已配置的标题模型）
/// - `registry_lookup`: 按模型标识查找或派生模型的回调
/// - `budget`: 当前 Cell 的调用次数与并发信号量守卫
/// - `arguments`: 来自 JS 的 `tools.llm(args)` 参数 JSON
/// - `cancel`: Cell 取消监听端
///
/// 返回:
/// - 传入 `schema` 时返回校验通过的 JSON `Value`，否则返回 `Value::String(text)`
pub async fn execute_code_mode_llm<F>(
    llm: Arc<dyn LlmClient>,
    session_model: &ModelSpec,
    fast_model: Option<&ModelSpec>,
    registry_lookup: F,
    budget: &CodeModeLlmBudget,
    arguments: &Value,
    cancel: watch::Receiver<bool>,
) -> Result<Value, String>
where
    F: FnOnce(&str) -> Option<ModelSpec>,
{
    // 1. 校验必填参数、长度上限与 Cell 配额
    let prompt = arguments["prompt"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "tools.llm 参数缺失: prompt 不能为空".to_string())?;
    if prompt.chars().count() > MAX_LLM_PROMPT_CHARS {
        return Err(format!(
            "tools.llm prompt 超出最大字符数上限 ({MAX_LLM_PROMPT_CHARS})"
        ));
    }
    let used = budget.calls.fetch_add(1, Ordering::Relaxed) + 1;
    if used > CODE_MODE_LLM_MAX_CALLS_PER_CELL {
        return Err(format!(
            "单次 exec Cell 最多允许调用 {CODE_MODE_LLM_MAX_CALLS_PER_CELL} 次 tools.llm"
        ));
    }

    let system_base = arguments["system"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("You are a concise, precise assistant inside a script runtime.");
    let schema = arguments.get("schema").filter(|v| v.is_object());
    let max_tokens = arguments["max_tokens"]
        .as_u64()
        .map(|v| v.clamp(64, 16_384) as u32)
        .unwrap_or(DEFAULT_LLM_MAX_TOKENS);

    // 2. 解析目标模型（支持 `"fast"` / `"title"` 别名及显式模型键）
    let target_model = match arguments["model"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        None => session_model.clone(),
        Some("fast" | "title") => fast_model.cloned().unwrap_or_else(|| session_model.clone()),
        Some(key) => {
            registry_lookup(key).ok_or_else(|| format!("tools.llm 未找到目标模型: `{key}`"))?
        }
    };

    let _permit = budget
        .semaphore
        .acquire()
        .await
        .map_err(|_| "tools.llm 并发调度通道已关闭".to_string())?;

    let system_prompt = match schema {
        Some(sc) => {
            let schema_text = serde_json::to_string(sc).unwrap_or_else(|_| "{}".into());
            format!(
                "{system_base}\n\nRespond ONLY with a valid JSON value matching this JSON Schema (no markdown fences, no commentary):\n{schema_text}"
            )
        }
        None => system_base.to_string(),
    };

    // 3. 发起零工具单轮补全；若指定了 schema 且首次输出解析/校验失败则自动附带错误反馈重试一次
    let mut messages = vec![LlmMessage::User {
        content: vec![ContentBlock::Text {
            text: prompt.to_string(),
        }],
        timestamp: chrono::Utc::now().timestamp_millis(),
    }];

    for attempt in 0..2 {
        if *cancel.borrow() {
            return Err("tools.llm 调用已取消".into());
        }
        let reply_text = run_single_shot_llm(
            &llm,
            &target_model,
            &system_prompt,
            &messages,
            max_tokens,
            cancel.clone(),
        )
        .await?;

        let Some(expected_schema) = schema else {
            return Ok(Value::String(reply_text));
        };

        match parse_and_validate_json(&reply_text, expected_schema) {
            Ok(valid) => return Ok(valid),
            Err(validation_err) if attempt == 0 => {
                messages.push(LlmMessage::User {
                    content: vec![ContentBlock::Text {
                        text: format!(
                            "Your previous output did not satisfy the required JSON Schema ({validation_err}). Return ONLY valid JSON matching the schema."
                        ),
                    }],
                    timestamp: chrono::Utc::now().timestamp_millis(),
                });
            }
            Err(validation_err) => {
                return Err(format!("tools.llm 结构化输出校验失败: {validation_err}"));
            }
        }
    }

    Err("tools.llm 未返回有效结果".into())
}

/// 便捷桥接函数：在 `ModelRegistry` 上解析可选模型键。
pub fn lookup_model_in_registry(registry: &ModelRegistry, key: &str) -> Option<ModelSpec> {
    registry.find_or_derive(key)
}

/// 执行单次零工具、无缓存污染的旁路 LLM 调用。
async fn run_single_shot_llm(
    llm: &Arc<dyn LlmClient>,
    model: &ModelSpec,
    system_prompt: &str,
    messages: &[LlmMessage],
    max_tokens: u32,
    cancel: watch::Receiver<bool>,
) -> Result<String, String> {
    let ctx = LlmContext {
        system_prompt: system_prompt.to_string(),
        messages: messages.to_vec(),
        tools: Vec::new(),
    };
    let opts = StreamOptions {
        thinking_level: model.clamp_thinking(ThinkingLevel::Off),
        max_tokens: Some(max_tokens.min(model.max_tokens.max(64))),
        temperature: Some(0.2),
        session_id: None,
        cache_retention: CacheRetention::None,
        api_key: None,
    };

    let msg = tokio::time::timeout(
        CODE_MODE_LLM_TIMEOUT,
        llm.stream(model, &ctx, &opts, None, cancel),
    )
    .await
    .map_err(|_| {
        format!(
            "tools.llm 请求超时（超过 {} 秒）",
            CODE_MODE_LLM_TIMEOUT.as_secs()
        )
    })?;

    if matches!(msg.stop_reason, StopReason::Error | StopReason::Aborted) {
        return Err(msg
            .error_message
            .unwrap_or_else(|| "tools.llm 模型请求失败".into()));
    }
    let text = msg.joined_text().trim().to_string();
    if text.is_empty() {
        return Err("tools.llm 返回空文本".into());
    }
    Ok(text)
}

/// 从模型输出中剥离可选 Markdown 围栏并解析、校验 JSON Schema。
pub(crate) fn parse_and_validate_json(raw: &str, schema: &Value) -> Result<Value, String> {
    let candidate = strip_json_fence(raw.trim());
    let parsed: Value = serde_json::from_str(candidate)
        .or_else(|_| {
            extract_outer_json_slice(candidate)
                .ok_or_else(|| "not json".to_string())
                .and_then(|slice| serde_json::from_str(slice).map_err(|e| e.to_string()))
        })
        .map_err(|e| format!("JSON 解析失败: {e}"))?;
    validate_json_schema(&parsed, schema, "$")?;
    Ok(parsed)
}

/// 剥离首尾 ```json ... ``` 代码块围栏。
fn strip_json_fence(text: &str) -> &str {
    let trimmed = text.trim();
    if let Some(rest) = trimmed.strip_prefix("```") {
        let after_lang = rest.find('\n').map(|idx| &rest[idx + 1..]).unwrap_or(rest);
        if let Some(body) = after_lang.strip_suffix("```") {
            return body.trim();
        }
    }
    trimmed
}

/// 在带前后解释文本的回复中尽力定位最外层 `{...}` 或 `[...]` 片段。
fn extract_outer_json_slice(text: &str) -> Option<&str> {
    let obj = text
        .find('{')
        .and_then(|s| text.rfind('}').filter(|&e| e > s).map(|e| (s, e)));
    let arr = text
        .find('[')
        .and_then(|s| text.rfind(']').filter(|&e| e > s).map(|e| (s, e)));
    let (start, end) = match (obj, arr) {
        (Some(o), Some(a)) => {
            if o.0 <= a.0 {
                o
            } else {
                a
            }
        }
        (Some(o), None) => o,
        (None, Some(a)) => a,
        (None, None) => return None,
    };
    Some(&text[start..=end])
}

/// 轻量纯 Rust JSON Schema 子集校验（覆盖 `type`/`enum`/`required`/`properties`/`items`）。
fn validate_json_schema(value: &Value, schema: &Value, path: &str) -> Result<(), String> {
    if let Some(enum_vals) = schema.get("enum").and_then(Value::as_array)
        && !enum_vals.iter().any(|v| v == value)
    {
        return Err(format!("{path} 不在允许的 enum 集合内"));
    }

    if let Some(ty) = schema.get("type").and_then(Value::as_str) {
        let ok = match ty {
            "object" => value.is_object(),
            "array" => value.is_array(),
            "string" => value.is_string(),
            "number" => value.is_number(),
            "integer" => value.is_i64() || value.is_u64(),
            "boolean" => value.is_boolean(),
            "null" => value.is_null(),
            _ => true,
        };
        if !ok {
            return Err(format!("{path} 期望类型 `{ty}`"));
        }
    }

    if let Some(obj) = value.as_object() {
        if let Some(req) = schema.get("required").and_then(Value::as_array) {
            for key in req.iter().filter_map(Value::as_str) {
                if !obj.contains_key(key) {
                    return Err(format!("{path} 缺少必填字段 `{key}`"));
                }
            }
        }
        if let Some(props) = schema.get("properties").and_then(Value::as_object) {
            for (k, prop_schema) in props {
                if let Some(child) = obj.get(k) {
                    validate_json_schema(child, prop_schema, &format!("{path}.{k}"))?;
                }
            }
        }
    }

    if let Some(arr) = value.as_array()
        && let Some(item_schema) = schema.get("items")
    {
        for (i, item) in arr.iter().enumerate() {
            validate_json_schema(item, item_schema, &format!("{path}[{i}]"))?;
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_fenced_json_and_validates_schema() {
        let schema = json!({
            "type": "object",
            "required": ["label", "score"],
            "properties": {
                "label": { "type": "string", "enum": ["bug", "feature"] },
                "score": { "type": "integer" }
            }
        });
        let raw = "```json\n{\"label\": \"bug\", \"score\": 9}\n```";
        let ok = parse_and_validate_json(raw, &schema).unwrap();
        assert_eq!(ok["label"], "bug");
        assert_eq!(ok["score"], 9);

        let missing = r#"{"label": "bug"}"#;
        assert!(parse_and_validate_json(missing, &schema).is_err());

        let bad_enum = r#"{"label": "other", "score": 1}"#;
        assert!(parse_and_validate_json(bad_enum, &schema).is_err());
    }
}
