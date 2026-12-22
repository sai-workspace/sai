//! 【上下文自管理】【批次解析】一次性校验顶层字段和每个操作，保留旧调用的原始节点寻址规则。

use super::SUMMARY_LIMIT;
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "op", rename_all = "lowercase", deny_unknown_fields)]
pub(super) enum Op {
    Shorten {
        ids: Vec<String>,
        text: String,
    },
    Drop {
        ids: Vec<String>,
    },
    Handoff {
        text: String,
        #[serde(default)]
        keep_from: Option<String>,
    },
    Recall {
        ids: Vec<String>,
        #[serde(default)]
        offset: usize,
    },
    Inspect {
        #[serde(default)]
        offset: usize,
        #[serde(default)]
        archived: bool,
    },
}

pub(super) struct Request {
    pub ops: Vec<Op>,
    pub preview: bool,
    pub legacy: bool,
}

impl Request {
    /// 【上下文自管理】【操作分类】无参数，返回请求中是否包含改写历史的操作。
    pub fn writes(&self) -> bool {
        self.ops.iter().any(|op| {
            matches!(
                op,
                Op::Shorten { .. } | Op::Drop { .. } | Op::Handoff { .. }
            )
        })
    }

    /// 【上下文自管理】【末段调用】无参数，返回是否只提交编辑且无需模型读取结果。
    pub fn terminal(&self) -> bool {
        !self.preview
            && self
                .ops
                .iter()
                .all(|op| !matches!(op, Op::Inspect { .. } | Op::Recall { .. }))
    }
}

/// 【上下文自管理】【旧参数】只转换 args 中明确允许的字段，返回单条操作或错误。
fn legacy_op(args: &Value) -> Result<Value, String> {
    let action = args["action"].as_str().ok_or("invalid_action")?;
    let mut op = json!({"op":action});
    for (key, val) in args.as_object().ok_or("invalid_object")? {
        match key.as_str() {
            "action" => {}
            "id" if action == "handoff" => op["keep_from"] = val.clone(),
            "id" => op["ids"] = json!([val]),
            "summary" => op["text"] = val.clone(),
            "offset" | "archived" => op[key] = val.clone(),
            _ => return Err(format!("mixed_or_unknown_field: {key}")),
        }
    }
    Ok(op)
}

/// 【上下文自管理】【解析请求】将 args 归一化为非空操作数组，失败返回含操作下标的错误。
pub(super) fn parse(args: &Value) -> Result<Request, String> {
    let object = args.as_object().ok_or("invalid_object")?;
    let legacy = object.contains_key("action");
    let preview = match object.get("preview") {
        None => false,
        Some(v) => v.as_bool().ok_or("invalid_preview")?,
    };
    let one;
    let raw = if legacy {
        one = [legacy_op(args)?];
        &one[..]
    } else {
        if object.keys().any(|k| k != "ops" && k != "preview") {
            return Err("mixed_or_unknown_field".into());
        }
        args["ops"]
            .as_array()
            .filter(|a| !a.is_empty())
            .ok_or("invalid_ops: expected non-empty array")?
            .as_slice()
    };
    let mut ops = Vec::with_capacity(raw.len());
    for (index, item) in raw.iter().enumerate() {
        if item.get("keep_from").is_some_and(|v| !v.is_string()) {
            return Err(format!("ops[{index}] invalid_keep_from"));
        }
        let op = serde_json::from_value::<Op>(item.clone())
            .map_err(|err| format!("ops[{index}] invalid_operation: {err}"))?;
        validate(&op, legacy).map_err(|err| format!("ops[{index}] {err}"))?;
        if matches!(op, Op::Handoff { .. }) && raw.len() != 1 {
            return Err(format!(
                "ops[{index}] handoff_exclusive: Call handoff alone"
            ));
        }
        ops.push(op);
    }
    Ok(Request {
        ops,
        preview,
        legacy,
    })
}

/// 【上下文自管理】【参数约束】检查 op 的 ID、偏移及摘要，legacy 禁用范围语法，返回校验结果。
fn validate(op: &Op, legacy: bool) -> Result<(), &'static str> {
    if let Op::Shorten { text, .. } | Op::Handoff { text, .. } = op
        && (text.trim().is_empty() || text.chars().count() > SUMMARY_LIMIT)
    {
        return Err("invalid_text: expected 1..20000 characters");
    }
    match op {
        Op::Shorten { ids, .. } | Op::Drop { ids } | Op::Recall { ids, .. } => {
            if ids.is_empty()
                || ids
                    .iter()
                    .any(|s| s.trim().is_empty() || s.trim() != s || legacy && s.contains(".."))
            {
                return Err("invalid_ids");
            }
            if matches!(op, Op::Shorten { .. }) && ids.len() != 1 {
                return Err("shorten_requires_one_target_or_range");
            }
            if matches!(op,Op::Recall{offset,..} if *offset>0)
                && (ids.len() != 1 || ids[0].contains(".."))
            {
                return Err("offset_requires_one_original");
            }
        }
        Op::Handoff {
            keep_from: Some(k), ..
        } if k.trim().is_empty() || k.contains("..") => return Err("invalid_keep_from"),
        _ => {}
    }
    Ok(())
}
