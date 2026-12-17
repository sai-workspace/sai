//! 【ACP 适配】【Elicitation 表单解析】解析服务端 `elicitation/create` JSON Schema 请求并合并伴随 `_other` 字段。

use serde_json::Value;

use super::types::{ElicitationField, ElicitationFieldKind, ElicitationOption, ElicitationRequest};

/// 解析服务端发起的 `elicitation/create` 请求及 JSON Schema 字段定义。
///
/// 参数:
/// - `req_id`: JSON-RPC 请求 ID
/// - `params`: `elicitation/create` 参数对象
///
/// 返回:
/// - 规范化后的 `ElicitationRequest`
pub(super) fn parse_elicitation_request(req_id: &Value, params: &Value) -> ElicitationRequest {
    let session_id = params["sessionId"]
        .as_str()
        .or_else(|| params["session_id"].as_str())
        .unwrap_or("")
        .to_string();
    let elicitation_id = params["elicitationId"]
        .as_str()
        .or_else(|| params["elicitation_id"].as_str())
        .unwrap_or("")
        .to_string();
    let url = params["url"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from);
    let mode = params["mode"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(
            if url.is_some() && params.get("requestedSchema").is_none() {
                "url"
            } else {
                "form"
            },
        )
        .to_string();
    let message = params["message"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("代理需要您的回复以继续")
        .to_string();

    let fields = parse_elicitation_fields(&params["requestedSchema"]);
    ElicitationRequest {
        rpc_id: req_id.clone(),
        session_id,
        elicitation_id,
        mode,
        message,
        url,
        fields,
    }
}

/// 将 `requestedSchema.properties` 转为有序字段列表，并自动合并 `agy` 伴随生成的 `q{i}_other` 字段。
fn parse_elicitation_fields(schema: &Value) -> Vec<ElicitationField> {
    let Some(props) = schema["properties"].as_object() else {
        return Vec::new();
    };
    let required_set: std::collections::HashSet<&str> = schema["required"]
        .as_array()
        .map(|arr| arr.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();

    let mut keys: Vec<&String> = props.keys().collect();
    keys.sort_by(|a, b| question_key_order(a).cmp(&question_key_order(b)));

    let mut fields: Vec<ElicitationField> = Vec::new();
    let mut consumed_other: std::collections::HashSet<String> = std::collections::HashSet::new();

    for key in &keys {
        if consumed_other.contains(key.as_str()) {
            continue;
        }
        let Some(prop) = props.get(key.as_str()) else {
            continue;
        };
        let required = required_set.contains(key.as_str());
        let mut field = parse_single_elicitation_field(key, prop, required);

        // 1. 若存在伴随自由输入字段 `<key>_other`（如 `q0` + `q0_other`），合入当前选项字段
        if matches!(
            field.kind,
            ElicitationFieldKind::SingleSelect(_) | ElicitationFieldKind::MultiSelect { .. }
        ) {
            let other_name = format!("{key}_other");
            if let Some(other_prop) = props.get(&other_name)
                && other_prop["type"].as_str() == Some("string")
            {
                field.other_title = other_prop["title"]
                    .as_str()
                    .or_else(|| other_prop["description"].as_str())
                    .unwrap_or("自定义输入")
                    .to_string();
                field.other_key = Some(other_name.clone());
                consumed_other.insert(other_name);
            }
        }
        fields.push(field);
    }
    fields
}

fn question_key_order(key: &str) -> (u8, usize, u8, &str) {
    if let Some(rest) = key.strip_prefix('q') {
        if let Some(num_str) = rest.strip_suffix("_other")
            && let Ok(n) = num_str.parse::<usize>()
        {
            return (0, n, 1, key);
        }
        if let Ok(n) = rest.parse::<usize>() {
            return (0, n, 0, key);
        }
    }
    (1, 0, 0, key)
}

fn parse_single_elicitation_field(key: &str, prop: &Value, required: bool) -> ElicitationField {
    let title = prop["title"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(key)
        .to_string();
    let description = prop["description"]
        .as_str()
        .map(str::trim)
        .unwrap_or("")
        .to_string();
    let kind_str = prop["type"].as_str().unwrap_or("string");

    let kind = match kind_str {
        "boolean" => ElicitationFieldKind::Boolean {
            default: prop["default"].as_bool().unwrap_or(true),
        },
        "integer" | "number" => ElicitationFieldKind::Number {
            integer: kind_str == "integer",
            default: prop
                .get("default")
                .and_then(|v| {
                    v.as_i64()
                        .map(|n| n.to_string())
                        .or_else(|| v.as_f64().map(|n| n.to_string()))
                        .or_else(|| v.as_str().map(String::from))
                })
                .unwrap_or_default(),
        },
        "array" => {
            let items = &prop["items"];
            let options = extract_schema_options(items);
            let min_items = prop["minItems"].as_u64().map(|v| v as usize);
            let max_items = prop["maxItems"].as_u64().map(|v| v as usize);
            ElicitationFieldKind::MultiSelect {
                options,
                min_items,
                max_items,
            }
        }
        _ => {
            let options = extract_schema_options(prop);
            if options.is_empty() {
                ElicitationFieldKind::Text {
                    default: prop["default"].as_str().unwrap_or("").to_string(),
                }
            } else {
                ElicitationFieldKind::SingleSelect(options)
            }
        }
    };

    ElicitationField {
        key: key.to_string(),
        title,
        description,
        required,
        kind,
        other_key: None,
        other_title: String::new(),
    }
}

/// 从 JSON Schema 属性或 `items` 中提取单选/多选候选项（兼容 `oneOf`、`anyOf` 及 `enum`+`enumNames`）。
fn extract_schema_options(node: &Value) -> Vec<ElicitationOption> {
    if let Some(arr) = node["oneOf"]
        .as_array()
        .or_else(|| node["anyOf"].as_array())
    {
        let mut out = Vec::new();
        for item in arr {
            let Some(val) = item["const"].as_str() else {
                continue;
            };
            let label = item["title"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(val)
                .to_string();
            let description = item["description"]
                .as_str()
                .map(str::trim)
                .unwrap_or("")
                .to_string();
            out.push(ElicitationOption {
                value: val.to_string(),
                label,
                description,
            });
        }
        if !out.is_empty() {
            return out;
        }
    }

    if let Some(arr) = node["enum"].as_array() {
        let names = node["enumNames"].as_array();
        return arr
            .iter()
            .enumerate()
            .filter_map(|(i, v)| {
                let val = v.as_str()?.to_string();
                let label = names
                    .and_then(|ns| ns.get(i))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&val)
                    .to_string();
                Some(ElicitationOption {
                    value: val,
                    label,
                    description: String::new(),
                })
            })
            .collect();
    }

    Vec::new()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{ElicitationFieldKind, parse_elicitation_request};

    #[test]
    fn parses_agy_question_elicitation_schema_with_other_and_numerical_order() {
        let params = json!({
            "mode": "form",
            "message": "The agent has 2 questions.",
            "requestedSchema": {
                "type": "object",
                "properties": {
                    "q10": {
                        "type": "array",
                        "title": "Select targets",
                        "items": {
                            "anyOf": [
                                { "const": "linux", "title": "Linux" },
                                { "const": "macos", "title": "macOS" }
                            ]
                        }
                    },
                    "q0": {
                        "type": "string",
                        "title": "Which mode?",
                        "oneOf": [
                            { "const": "fast", "title": "Fast mode" },
                            { "const": "Other", "title": "Other" }
                        ]
                    },
                    "q0_other": {
                        "type": "string",
                        "title": "Optional free-form answer to: Which mode?"
                    }
                },
                "required": ["q0"]
            }
        });
        let req = parse_elicitation_request(&json!(7), &params);
        assert_eq!(req.mode, "form");
        assert_eq!(req.fields.len(), 2);
        assert_eq!(req.fields[0].key, "q0");
        assert!(req.fields[0].required);
        assert_eq!(req.fields[0].other_key.as_deref(), Some("q0_other"));
        assert!(matches!(
            req.fields[0].kind,
            ElicitationFieldKind::SingleSelect(ref opts) if opts.len() == 2
        ));
        assert_eq!(req.fields[1].key, "q10");
        assert!(matches!(
            req.fields[1].kind,
            ElicitationFieldKind::MultiSelect { ref options, .. } if options.len() == 2
        ));
    }
}
