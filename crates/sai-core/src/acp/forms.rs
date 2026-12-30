//! 【共享服务】【表单核验】在认领请求前按原表单校验动作、字段类型和可选值，不从自由文本推导权限。
use super::{ElicitationField, ElicitationFieldKind as Kind, ElicitationRequest};
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::collections::HashSet;

impl ElicitationRequest {
    /// 【共享服务】【校验答复】核对 action 和可选答案 content，非法答复返回错误并保留原请求。
    pub fn validate_answer(&self, action: &str, content: Option<&Value>) -> Result<()> {
        // 1. 拒绝、取消与无字段的链接确认不能夹带答案
        if matches!(action, "cancel" | "decline") {
            ensure!(content.is_none(), "拒绝或取消时不能提交答案");
            return Ok(());
        }
        ensure!(action == "accept", "不支持的表单操作");
        if self.fields.is_empty() && content.is_none() {
            return Ok(());
        }
        let values = content
            .and_then(Value::as_object)
            .context("表单答案必须是对象")?;
        // 2. 仅允许原请求声明的字段和对应的补充输入
        let mut keys = HashSet::new();
        for field in &self.fields {
            keys.insert(&field.key);
            let other = field.other_key.as_ref().and_then(|key| {
                keys.insert(key);
                values.get(key)
            });
            ensure!(other.is_none_or(Value::is_string), "补充答案必须是文本");
            let custom = other
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty());
            ensure!(
                valid(field, values.get(&field.key), custom),
                "表单字段无效：{}",
                field.key
            );
        }
        ensure!(
            values.keys().all(|k| keys.contains(k)),
            "表单包含未声明字段"
        );
        Ok(())
    }
}

/// 【共享服务】【字段范围】核对 field 的答案 value 和补充文本标记 custom，返回类型及取值是否匹配。
fn valid(field: &ElicitationField, value: Option<&Value>, custom: bool) -> bool {
    let Some(value) = value else {
        return match &field.kind {
            Kind::SingleSelect(_) => !field.required || custom,
            Kind::MultiSelect { min_items, .. } => {
                min_items.unwrap_or(usize::from(field.required)) <= usize::from(custom)
            }
            _ => !field.required,
        };
    };
    match &field.kind {
        Kind::Boolean { .. } => value.is_boolean(),
        Kind::Number { integer, .. } => {
            value.is_number() && (!integer || value.is_i64() || value.is_u64())
        }
        Kind::Text { .. } => value
            .as_str()
            .is_some_and(|s| !field.required || !s.trim().is_empty()),
        Kind::SingleSelect(opts) => opts.iter().any(|o| value == &o.value),
        Kind::MultiSelect {
            options,
            min_items,
            max_items,
        } => {
            let Some(items) = value.as_array() else {
                return false;
            };
            let mut chosen = HashSet::new();
            for item in items {
                let Some(s) = item.as_str() else { return false };
                if !chosen.insert(s) || !options.iter().any(|o| o.value == s) {
                    return false;
                }
            }
            let extra = custom && !chosen.iter().any(|v| v.eq_ignore_ascii_case("other"));
            let count = chosen.len() + usize::from(extra);
            count >= min_items.unwrap_or(usize::from(field.required))
                && max_items.is_none_or(|max| count <= max)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::ElicitationOption;
    use serde_json::json;

    /// 【共享服务】【表单回归】无参数，确认错误类型、重复选项和额外字段不能代替合法答案。
    #[test]
    fn validates_declared_answers_only() {
        let req = ElicitationRequest {
            rpc_id: json!(1),
            session_id: "s".into(),
            elicitation_id: "q".into(),
            mode: "form".into(),
            url: None,
            message: String::new(),
            fields: vec![ElicitationField {
                key: "choice".into(),
                title: String::new(),
                description: String::new(),
                required: true,
                kind: Kind::MultiSelect {
                    options: vec![ElicitationOption {
                        value: "a".into(),
                        label: "A".into(),
                        description: String::new(),
                    }],
                    min_items: Some(1),
                    max_items: Some(1),
                },
                other_key: Some("extra".into()),
                other_title: String::new(),
            }],
        };
        for bad in [
            json!(null),
            json!({}),
            json!({"choice":true}),
            json!({"choice":["a","a"]}),
            json!({"choice":["b"]}),
            json!({"choice":["a"],"confirm_bot_tool":true}),
        ] {
            assert!(req.validate_answer("accept", Some(&bad)).is_err());
        }
        let answer = json!({"choice":["a"]});
        assert!(req.validate_answer("approve", Some(&answer)).is_err());
        assert!(req.validate_answer("decline", Some(&answer)).is_err());
        assert!(req.validate_answer("accept", Some(&answer)).is_ok());
        assert!(
            req.validate_answer("accept", Some(&json!({"extra":"other"})))
                .is_ok()
        );
        assert!(req.validate_answer("cancel", None).is_ok());
    }
}
