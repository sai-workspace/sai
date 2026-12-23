//! 【内置内核】【Code Mode TypeScript 声明与 Pragma 解析】对标 Codex `code-mode-protocol`：
//! 1. 将工具的 JSON Schema 紧凑渲染为 TypeScript 函数签名供 `exec` 描述与 `ALL_TOOLS` 使用；
//! 2. 解析并严格校验首行 `// @exec: {"yield_time_ms": ..., "max_output_tokens": ...}` 指令；
//! 3. 构造 `exec` 与 `wait` 两个元工具的规范化说明文本。

use std::collections::BTreeMap;

use serde_json::Value;

use crate::kernel::ai::ToolSchema;

use super::input_blocks::extract_input_blocks;

/// Codex 风格的首行 Pragma 前缀。
pub const CODE_MODE_PRAGMA_PREFIX: &str = "// @exec:";
/// 默认 `exec` 首次等待时长（毫秒，30s 减少常规批处理/测试脚本的无谓 `wait` 轮次）。
pub const DEFAULT_EXEC_YIELD_TIME_MS: u64 = 30_000;
/// 默认 `wait` 单次等待时长（毫秒）。
pub const DEFAULT_WAIT_YIELD_TIME_MS: u64 = 30_000;
/// 默认单次 `exec` / `wait` 输出最大近似 Token 预算。
pub const DEFAULT_MAX_OUTPUT_TOKENS: usize = 10_000;

/// 解析后的 `exec` 脚本、Heredoc 只读输入块与执行选项。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedExecSource {
    pub code: String,
    pub inputs: BTreeMap<String, String>,
    pub yield_time_ms: Option<u64>,
    pub max_output_tokens: Option<usize>,
}

/// 将任意工具名归一化为合法的 JavaScript 标识符（对标 Codex `normalize_code_mode_identifier`）。
///
/// 参数:
/// - `name`: 原始工具名称
///
/// 返回:
/// - 合法 JS 属性标识符
pub fn normalize_js_identifier(name: &str) -> String {
    let mut out = String::with_capacity(name.len() + 1);
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '$' {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    if out.is_empty() || out.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        out.insert(0, '_');
    }
    out
}

/// 解析并校验 `exec` 源码及可选首行 `// @exec: {...}` Pragma（对标 Codex `parse_exec_source`）。
///
/// 参数:
/// - `input`: 模型传入的 JS 源码文本
///
/// 返回:
/// - 解析成功返回 `Ok(ParsedExecSource)`，语法或字段非法返回可读错误
pub fn parse_exec_source(input: &str) -> Result<ParsedExecSource, String> {
    if input.trim().is_empty() {
        return Err(
            "exec 需要非空 JavaScript 源码，可选首行附带 `// @exec: {\"yield_time_ms\": 10000, \"max_output_tokens\": 10000}`。"
                .into(),
        );
    }

    let mut parsed = ParsedExecSource {
        code: input.to_string(),
        inputs: BTreeMap::new(),
        yield_time_ms: None,
        max_output_tokens: None,
    };

    let mut lines = input.splitn(2, '\n');
    let first_line = lines.next().unwrap_or_default();
    let rest = lines.next().unwrap_or_default();
    let raw_body = if let Some(pragma_raw) = first_line
        .trim_start()
        .strip_prefix(CODE_MODE_PRAGMA_PREFIX)
    {
        if rest.trim().is_empty() {
            return Err("`// @exec:` 指令后必须紧跟 JavaScript 执行代码".into());
        }
        let directive = pragma_raw.trim();
        if directive.is_empty() {
            return Err(
                "`// @exec:` 指令必须为包含 `yield_time_ms` / `max_output_tokens` 的 JSON 对象"
                    .into(),
            );
        }

        let value: Value = serde_json::from_str(directive)
            .map_err(|e| format!("`// @exec:` JSON 解析失败: {e}"))?;
        let Some(obj) = value.as_object() else {
            return Err("`// @exec:` 必须是 JSON 对象".into());
        };
        for (k, v) in obj {
            match k.as_str() {
                "yield_time_ms" => {
                    let Some(ms) = v.as_u64() else {
                        return Err("`yield_time_ms` 必须为非负整数".into());
                    };
                    parsed.yield_time_ms = Some(ms.clamp(50, 600_000));
                }
                "max_output_tokens" => {
                    let Some(tok) = v.as_u64() else {
                        return Err("`max_output_tokens` 必须为正整数".into());
                    };
                    if tok == 0 {
                        return Err("`max_output_tokens` 必须大于 0".into());
                    }
                    parsed.max_output_tokens = Some((tok as usize).clamp(64, 100_000));
                }
                other => {
                    return Err(format!(
                        "`// @exec:` 仅支持 `yield_time_ms` 与 `max_output_tokens`，收到未知字段 `{other}`"
                    ));
                }
            }
        }
        rest
    } else {
        input
    };

    // 1. 剥离所有 `// @input: name <<'END'` Heredoc 输入块，保持剩余源码行号对齐
    let extracted = extract_input_blocks(raw_body)?;
    if extracted.code.trim().is_empty() {
        return Err("`exec` 脚本在剥离 `// @input:` 块后缺少可执行的 JavaScript 代码".into());
    }
    parsed.code = extracted.code;
    parsed.inputs = extracted.inputs;
    Ok(parsed)
}

/// 将单个工具的 JSON Schema 渲染为紧凑 TypeScript 函数调用签名。
///
/// 参数:
/// - `js_name`: 归一化后的 JS 方法名
/// - `schema`: 原始工具 Schema
///
/// 返回:
/// - 形如 `tools.read(args: { path: string; offset?: number; limit?: number }): Promise<string>` 的签名
pub fn render_tool_ts_signature(js_name: &str, schema: &ToolSchema) -> String {
    let ts_arg = render_schema_type(&schema.parameters, 0);
    format!("tools.{js_name}(args?: {ts_arg}): Promise<any>")
}

/// 组装 `exec` 工具面向模型的静态不变说明（动态工具目录通过 `<runtime-context>` 的
/// `<code-mode-catalog>` / `<code-mode-catalog-delta>` 增量下发以保护前缀 KV Cache）。
///
/// 参数:
/// - `default_yield_ms`: 默认 yield 等待时长
/// - `code_mode_only`: 是否处于纯 Code Mode
/// - `has_tool_search`: 沙箱内是否提供 `tools.tool_search`
/// - `has_request_capability`: 沙箱内是否提供 `tools.request_capability`
///
/// 返回:
/// - 静态组装完成的 `exec` 描述文本
pub fn build_exec_tool_description(
    default_yield_ms: u64,
    code_mode_only: bool,
    has_tool_search: bool,
    has_request_capability: bool,
) -> String {
    let mut out = format!(
        "Run JavaScript code in a sandboxed async cell to orchestrate and compose tool calls.\n\
         - Enabled tools are listed in `<code-mode-catalog>` / `<code-mode-catalog-delta>` runtime instructions and exposed on `tools.<name>(args)` (and `tools.<namespace>.<name>(args)`).\n\
         - Batch independent calls in one script via `await Promise.all([...])` or `Promise.allSettled([...])`. Avoid busy-polling loops with `setTimeout`.\n\
         - No Node/FS/network APIs exist directly in JS; perform all side effects through `tools.*`.\n\
         - Put multi-line text, patches, or shell commands in a zero-escaping Heredoc input block and read via `inputs.<name>`:\n\
           // @input: readme <<'END'\n\
           Raw text with `backticks`, ${{vars}}, and C:\\paths\n\
           END\n\
           await tools.write({{ path: \"README.md\", content: inputs.readme }});\n\
         - Optional first-line pragma inside `code`: `// @exec: {{\"yield_time_ms\": {default_yield_ms}, \"max_output_tokens\": 10000}}` (or pass top-level `yield_time_ms` / `max_output_tokens`).\n\
         - If a script takes longer than `yield_time_ms` or calls `yield_control()`, `exec` returns `Script running with cell ID <id>` with buffered output; resume or terminate it with `wait`.\n\
         - Global helpers:\n\
           - `text(value)` / `image(dataUrlOrBlock)` / `notify(value)` / `yield_control()` / `exit()`\n\
           - Images returned by nested tools (such as `tools.read` on jpg/png/gif/webp/bmp files) are attached to the model automatically; `image(dataUrlOrBlock)` forwards additional image data URLs or `{{ type: \"image\", mimeType, data }}` blocks manually.\n\
           - `store(key, value)` / `load(key)`: persist JSON values across `exec` cells in this session.\n\
           - `inputs`: frozen object populated from `// @input:` Heredoc blocks.\n\
           - `tools.llm({{ prompt, system?, schema?, model?, max_tokens? }})`: fast zero-tool single-shot LLM call (supports JSON Schema validation and `Promise.all` parallelism; use `model: \"fast\"` for lightweight model).\n\
           - `ALL_TOOLS`: array of `{{ name, namespace, description, signature }}`; `describeTool(name)` returns full JSON parameters."
    );

    if code_mode_only {
        out.push_str(
            "\n- CodeModeOnly is active: call business tools via `tools.*` inside `exec` rather than directly.",
        );
    }
    if has_tool_search {
        out.push_str(
            "\n- Deferred tools discovery: call `await tools.tool_search({ query: \"...\", namespace?: \"...\", limit: 6 })` for weighted BM25 search, or inspect `ALL_TOOLS`.",
        );
    }
    if has_request_capability {
        out.push_str(
            "\n- Jev semantic discovery: call `await tools.request_capability({ need: \"...\" })` to surface relevant deferred tools, skills, and memories.",
        );
    }
    out
}

/// 组装 `wait` 工具面向模型的说明（对标 Codex `WAIT_DESCRIPTION_TEMPLATE`）。
pub fn build_wait_tool_description() -> String {
    format!(
        "Waits on a yielded `exec` cell and returns incremental new output or final completion.\n\
         - Use `wait` only after `exec` returns `Script running with cell ID ...`.\n\
         - `cell_id`: running cell identifier returned by `exec`.\n\
         - `yield_time_ms`: wait duration before yielding again (default {DEFAULT_WAIT_YIELD_TIME_MS} ms).\n\
         - `max_tokens`: approximate output token budget for this wait call (default {DEFAULT_MAX_OUTPUT_TOKENS}).\n\
         - `terminate: true`: immediately interrupt and close the running cell."
    )
}

fn render_schema_type(schema: &Value, depth: usize) -> String {
    if depth >= 3 {
        return "any".into();
    }
    if let Some(enum_vals) = schema.get("enum").and_then(Value::as_array) {
        let parts: Vec<String> = enum_vals
            .iter()
            .filter_map(|v| serde_json::to_string(v).ok())
            .collect();
        if !parts.is_empty() {
            return parts.join(" | ");
        }
    }
    match schema.get("type").and_then(Value::as_str) {
        Some("string") => "string".into(),
        Some("integer" | "number") => "number".into(),
        Some("boolean") => "boolean".into(),
        Some("null") => "null".into(),
        Some("array") => {
            let item_ty = schema
                .get("items")
                .map(|it| render_schema_type(it, depth + 1))
                .unwrap_or_else(|| "any".into());
            format!("Array<{item_ty}>")
        }
        Some("object") | None => {
            let Some(props) = schema.get("properties").and_then(Value::as_object) else {
                return "Record<string, any>".into();
            };
            if props.is_empty() {
                return "{}".into();
            }
            let required: Vec<&str> = schema
                .get("required")
                .and_then(Value::as_array)
                .map(|arr| arr.iter().filter_map(Value::as_str).collect())
                .unwrap_or_default();
            let mut keys: Vec<&String> = props.keys().collect();
            keys.sort();
            let fields: Vec<String> = keys
                .into_iter()
                .map(|k| {
                    let opt = if required.contains(&k.as_str()) {
                        ""
                    } else {
                        "?"
                    };
                    let ty = render_schema_type(&props[k], depth + 1);
                    format!("{k}{opt}: {ty}")
                })
                .collect();
            format!("{{ {} }}", fields.join("; "))
        }
        _ => "any".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_codex_exec_pragma_and_rejects_unknown_keys() {
        let src = "// @exec: {\"yield_time_ms\": 2500, \"max_output_tokens\": 500}\ntext(\"hi\");";
        let parsed = parse_exec_source(src).unwrap();
        assert_eq!(parsed.yield_time_ms, Some(2500));
        assert_eq!(parsed.max_output_tokens, Some(500));
        assert_eq!(parsed.code, "text(\"hi\");");

        assert!(parse_exec_source("// @exec: {\"bogus\": 1}\ntext(1);").is_err());
        assert!(parse_exec_source("// @exec: {\"yield_time_ms\": 100}\n").is_err());
    }

    #[test]
    fn renders_compact_typescript_signature() {
        let schema = ToolSchema {
            name: "read".into(),
            description: "Read file".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "limit": { "type": "integer" }
                },
                "required": ["path"]
            }),
        };
        let sig = render_tool_ts_signature("read", &schema);
        assert_eq!(
            sig,
            "tools.read(args?: { limit?: number; path: string }): Promise<any>"
        );
    }
}
