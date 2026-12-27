//! 【模型请求】【两级配置】供应商和单模型共用同一组可选字段，未设置的字段不写入配置文件。

use std::collections::HashMap;
use std::time::Duration;

use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::retry::RetryPolicy;

/// 【模型请求】【存储】保留原始环境变量引用，只有组装实际请求时才展开请求头。
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RequestConfig {
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub headers: HashMap<String, String>,
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub extra_body: Map<String, Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_seconds: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_retries: Option<u8>,
}

impl std::fmt::Debug for RequestConfig {
    /// 【模型请求】【日志脱敏】仅向 f 输出配置规模和时限，返回格式化结果。
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RequestConfig")
            .field("headers", &self.headers.len())
            .field("extra_body", &self.extra_body.len())
            .field("timeout_seconds", &self.timeout_seconds)
            .field("max_retries", &self.max_retries)
            .finish()
    }
}

impl RequestConfig {
    /// 【模型请求】【覆盖默认值】在当前配置上叠加 overrides，返回独立副本，不修改相邻模型。
    pub fn merged(&self, overrides: &Self) -> Self {
        // 1. 请求头忽略大小写，保留覆盖方的原始拼写
        let mut result = self.clone();
        for (name, value) in &overrides.headers {
            result.headers.retain(|k, _| !k.eq_ignore_ascii_case(name));
            result.headers.insert(name.clone(), value.clone());
        }
        // 2. JSON 对象逐层合并，数值零和布尔假均为有效覆盖
        merge_object(&mut result.extra_body, &overrides.extra_body);
        result.timeout_seconds = overrides.timeout_seconds.or(self.timeout_seconds);
        result.max_retries = overrides.max_retries.or(self.max_retries);
        result
    }

    /// 【模型请求】【展开配置】返回解析了 $VAR 和 $env:VAR 的运行时副本，原值仍供编辑和保存使用。
    pub fn resolved(&self) -> Self {
        let mut config = self.clone();
        for value in config.headers.values_mut() {
            if let Some(var) = value.trim().strip_prefix('$')
                && let Ok(expanded) = std::env::var(var.strip_prefix("env:").unwrap_or(var))
            {
                *value = expanded;
            }
        }
        config
    }

    /// 【模型请求】【请求头】校验头名和值，返回可覆盖协议默认头的映射或不含凭据的错误。
    pub(crate) fn header_map(&self) -> Result<HeaderMap, &'static str> {
        let mut headers = HeaderMap::new();
        for (name, value) in &self.headers {
            let name = HeaderName::from_bytes(name.as_bytes()).map_err(|_| "请求头名称无效")?;
            let mut value = HeaderValue::from_str(value).map_err(|_| "请求头值无效")?;
            value.set_sensitive(true);
            if headers
                .try_insert(name, value)
                .map_err(|_| "请求头过多")?
                .is_some()
            {
                return Err("请求头名称重复，名称不区分大小写");
            }
        }
        Ok(headers)
    }

    /// 【模型请求】【参数校验】检查请求配置，返回错误所在字段及不含输入值的说明。
    pub fn validate(&self) -> Result<(), RequestError> {
        self.header_map()
            .map_err(|reason| RequestError(RequestField::Headers, reason))?;
        if self.extra_body.keys().any(|key| {
            matches!(
                key.as_str(),
                "model"
                    | "stream"
                    | "messages"
                    | "input"
                    | "contents"
                    | "tools"
                    | "system"
                    | "instructions"
                    | "systemInstruction"
            )
        }) {
            return Err(RequestError(
                RequestField::Body,
                "请求体不能覆盖模型、流式开关、会话内容或工具定义",
            ));
        }
        if self.timeout_seconds == Some(0) {
            return Err(RequestError::TIMEOUT);
        }
        Ok(())
    }

    /// 【模型请求】【请求体】把自定义参数合入协议生成的 body，返回保留嵌套默认值的完整请求体。
    pub(crate) fn apply_body(&self, mut body: Value) -> Value {
        if let Some(object) = body.as_object_mut() {
            merge_object(object, &self.extra_body);
        }
        body
    }

    /// 【模型请求】【重定向】返回适合本次请求的客户端构造器，带自定义参数时只跟随同源地址。
    pub(crate) fn http_builder(&self) -> reqwest::ClientBuilder {
        let client = reqwest::Client::builder();
        if !self.has_custom_payload() {
            return client;
        }
        // 【模型请求】【凭据隔离】默认重定向只移除部分标准认证头，私有头和 JSON 参数也需留在原站点
        client.redirect(reqwest::redirect::Policy::custom(|attempt| {
            if attempt
                .previous()
                .first()
                .is_some_and(|original| original.origin() != attempt.url().origin())
            {
                attempt.stop()
            } else {
                reqwest::redirect::Policy::default().redirect(attempt)
            }
        }))
    }

    /// 【模型请求】【连接池选择】返回本次请求是否包含用户提供的请求头或请求体参数。
    pub(crate) fn has_custom_payload(&self) -> bool {
        !self.headers.is_empty() || !self.extra_body.is_empty()
    }

    /// 【模型请求】【请求时限】为 req 设置单次尝试的总超时，未填写时返回原构造器。
    pub(crate) fn apply_timeout(&self, req: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        match self.timeout_seconds {
            Some(seconds) => req.timeout(Duration::from_secs(u64::from(seconds))),
            None => req,
        }
    }

    /// 【模型请求】【重试次数】根据默认策略 policy 返回尝试次数，首次请求不计入重试。
    pub(crate) fn retry_policy(&self, mut policy: RetryPolicy) -> RetryPolicy {
        if let Some(retries) = self.max_retries {
            policy.max_attempts = usize::from(retries) + 1;
        }
        policy
    }
}

/// 【模型请求】【嵌套参数】将 patch 递归写入 target，对象内同名数组或标量整体替换，无返回值。
fn merge_object(target: &mut Map<String, Value>, patch: &Map<String, Value>) {
    for (key, value) in patch {
        if let (Some(Value::Object(base)), Value::Object(extra)) = (target.get_mut(key), value) {
            merge_object(base, extra);
        } else {
            target.insert(key.clone(), value.clone());
        }
    }
}

/// 两端编辑器共用的请求配置字段与焦点顺序。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RequestField {
    Headers,
    Body,
    Timeout,
    Retries,
}

/// 请求配置输入错误，不回显原始请求头和请求体。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RequestError(pub RequestField, pub &'static str);

impl RequestError {
    const TIMEOUT: Self = Self(RequestField::Timeout, "超时秒数必须为正整数");
}

impl RequestConfig {
    /// 【模型请求】【回填】按表单顺序返回本级原始值，空字段对应继承状态。
    pub fn fields(&self) -> [String; 4] {
        [
            if self.headers.is_empty() {
                String::new()
            } else {
                let sorted: std::collections::BTreeMap<_, _> = self.headers.iter().collect();
                serde_json::to_string(&sorted).unwrap_or_default()
            },
            if self.extra_body.is_empty() {
                String::new()
            } else {
                serde_json::to_string(&self.extra_body).unwrap_or_default()
            },
            self.timeout_seconds
                .map(|v| v.to_string())
                .unwrap_or_default(),
            self.max_retries.map(|v| v.to_string()).unwrap_or_default(),
        ]
    }

    /// 【模型请求】【读取表单】解析请求头、正文参数、超时秒数和重试次数，返回配置或首个错误字段。
    pub fn from_fields([headers, body, timeout, retries]: [&str; 4]) -> Result<Self, RequestError> {
        let mut config = Self::default();
        if !headers.trim().is_empty() {
            config.headers = serde_json::from_str(headers).map_err(|_| {
                RequestError(
                    RequestField::Headers,
                    "请求头必须是键和值均为字符串的 JSON 对象",
                )
            })?;
        }
        if !body.trim().is_empty() {
            config.extra_body = serde_json::from_str(body)
                .map_err(|_| RequestError(RequestField::Body, "请求体参数必须是 JSON 对象"))?;
        }
        if !timeout.trim().is_empty() {
            config.timeout_seconds =
                Some(timeout.trim().parse().map_err(|_| RequestError::TIMEOUT)?);
        }
        if !retries.trim().is_empty() {
            config.max_retries = Some(retries.trim().parse().map_err(|_| {
                RequestError(RequestField::Retries, "重试次数必须为 0 至 255 的整数")
            })?);
        }
        config.validate()?;
        Ok(config)
    }
}
