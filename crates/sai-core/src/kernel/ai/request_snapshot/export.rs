//! 【模型请求】【调试导出】过滤传输凭据，按需将快照写入仅供本机调试的 JSON 文件。

use std::collections::BTreeMap;
use std::fs::{DirBuilder, OpenOptions};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};

use reqwest::{Url, header::HeaderMap};
use serde_json::Value;

use super::Snapshot;

const REDACTED: &str = "[REDACTED]";

/// 【模型请求】【地址脱敏】从 url 移除用户信息和片段，只保留已知的协议参数值，返回安全地址。
pub(super) fn safe_url(url: &Url) -> String {
    let mut clean = url.clone();
    let _ = clean.set_password(None);
    let _ = clean.set_username("");
    clean.set_fragment(None);
    if url.query().is_some() {
        let mut query = clean.query_pairs_mut();
        query.clear();
        for (name, value) in url.query_pairs() {
            let visible = matches!(name.as_ref(), "alt" | "api-version");
            query.append_pair(&name, if visible { &value } else { REDACTED });
        }
    }
    clean.into()
}

/// 【模型请求】【请求头脱敏】从 headers 提取协议头，多值按原顺序保留，未识别的头只记录名称。
pub(super) fn safe_headers(headers: &HeaderMap) -> BTreeMap<String, Vec<String>> {
    let mut result = BTreeMap::<String, Vec<String>>::new();
    for (name, value) in headers {
        let public = matches!(
            name.as_str(),
            "accept"
                | "content-type"
                | "user-agent"
                | "anthropic-version"
                | "anthropic-beta"
                | "x-opencode-session"
                | "x-session-id"
                | "session_id"
                | "x-client-request-id"
                | "x-session-affinity"
        );
        let text = if public && !value.is_sensitive() {
            value.to_str().unwrap_or(REDACTED)
        } else {
            REDACTED
        };
        result
            .entry(name.to_string())
            .or_default()
            .push(text.to_owned());
    }
    result
}

/// 【模型请求】【参数脱敏】从 body 的配置参数中遮蔽常见凭据，不修改消息正文、图片或工具定义，无返回值。
fn redact_parameters(body: &mut Value) {
    if let Value::Object(params) = body {
        for (name, field) in params {
            if !matches!(
                name.as_str(),
                "messages"
                    | "input"
                    | "contents"
                    | "system"
                    | "instructions"
                    | "systemInstruction"
                    | "tools"
            ) {
                redact_field(name, field);
            }
        }
    }
}

/// 【模型请求】【凭据过滤】按 name 递归处理配置字段 value，保留非敏感参数和数组顺序，无返回值。
fn redact_field(name: &str, value: &mut Value) {
    let key = name.to_ascii_lowercase().replace(['-', '_'], "");
    if matches!(
        key.as_str(),
        "authorization"
            | "proxyauthorization"
            | "cookie"
            | "token"
            | "key"
            | "auth"
            | "credentials"
    ) || [
        "apikey",
        "accesstoken",
        "authtoken",
        "refreshtoken",
        "bearertoken",
        "idtoken",
        "secret",
        "password",
        "privatekey",
    ]
    .iter()
    .any(|suffix| key.ends_with(suffix))
    {
        *value = Value::String(REDACTED.into());
        return;
    }
    match value {
        Value::Object(map) => {
            for (name, field) in map {
                redact_field(name, field);
            }
        }
        Value::Array(items) => items.iter_mut().for_each(|item| redact_field("", item)),
        _ => {}
    }
}

/// 【模型请求】【导出路径】以 cwd 解析可选的 path，无指定路径时返回用户专属目录内的唯一文件名。
fn destination(cwd: &Path, path: Option<PathBuf>) -> io::Result<PathBuf> {
    if let Some(path) = path {
        if let Ok(relative) = path.strip_prefix("~") {
            return crate::paths::home_dir()
                .map(|home| home.join(relative))
                .ok_or_else(|| io::Error::other("HOME unavailable"));
        }
        return Ok(cwd.join(path));
    }
    let dir = crate::paths::kernel_sessions_dir().with_file_name("exports");
    let mut builder = DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.recursive(true).create(&dir)?;
    let timestamp = chrono::Utc::now().format("%Y%m%d-%H%M%S");
    Ok(dir.join(format!(
        "request-{timestamp}-{:08x}.json",
        rand::random::<u32>()
    )))
}

impl Snapshot {
    /// 【模型请求】【写入快照】以工作目录 cwd 和可选文件 path 导出请求，返回保存路径或文件错误。
    pub(crate) fn export(&self, cwd: &Path, path: Option<PathBuf>) -> io::Result<PathBuf> {
        // 1. 只在主动导出时展开请求体；协议消息和工具定义中可能有同名属性，不能将其误作配置凭据
        let bytes = self
            .body
            .as_bytes()
            .ok_or_else(|| io::Error::other("missing JSON body"))?;
        let mut body: Value = serde_json::from_slice(bytes)?;
        redact_parameters(&mut body);
        // 2. 独占创建，避免覆盖现有文件或跟随目标符号链接
        let path = destination(cwd, path)?;
        let mut options = OpenOptions::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = options.write(true).create_new(true).open(&path)?;
        let mut writer = BufWriter::new(file);
        let status = self.status.get().copied();
        let mut doc = serde_json::json!({
            "session_id": self.origin.session_id,
            "turn_id": self.origin.turn_id,
            "sent_at": self.sent_at,
            "provider": self.origin.provider,
            "model": self.origin.model,
            "api": self.origin.api,
            "method": self.method,
            "url": self.url,
            "headers": self.headers,
            "timeout_ms": self.timeout_ms,
            "attempt": self.attempt,
            "max_attempts": self.max_attempts,
            "http_status": status.flatten(),
            "body_bytes": bytes.len(),
        });
        doc["body"] = body;
        // 3. 写入或刷新失败时清理本次创建的不完整文件
        if let Err(err) = serde_json::to_writer_pretty(&mut writer, &doc)
            .map_err(io::Error::from)
            .and_then(|_| writer.write_all(b"\n"))
            .and_then(|_| writer.flush())
        {
            drop(writer);
            let _ = std::fs::remove_file(&path);
            return Err(err);
        }
        Ok(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// 【模型请求】【导出凭据】校验路径与公开参数可见，URL 私有字段和嵌套认证参数不可见。
    #[test]
    fn export_request_masks_transport_secrets_without_altering_tools_or_messages() {
        let url = Url::parse("https://test:private-user@host.invalid/v1/chat?key=private-query&alt=sse#private-fragment").unwrap();
        let clean = safe_url(&url);
        assert!(clean.starts_with("https://host.invalid/v1/chat?"));
        assert!(clean.contains("alt=sse") && !clean.contains("private-"));
        let mut body = json!({
            "messages": [{"role":"user", "content":"original"}],
            "tools": [{"parameters":{"properties":{"api_key":{"type":"string"}}}}],
            "max_tokens": 512, "prompt_cache_key": "cache", "authToken": "private-token",
            "options": [{"Api_Key": "private-key", "client-secret":"private-secret", "top_p":0.5}]
        });
        let original = body.clone();
        redact_parameters(&mut body);
        assert!(!body.to_string().contains("private-"));
        assert_eq!(body["messages"], original["messages"]);
        assert_eq!(body["tools"], original["tools"]);
        assert_eq!(body["prompt_cache_key"], "cache");
        assert_eq!(body["max_tokens"], 512);
        assert_eq!(body["options"][0]["top_p"], 0.5);
    }
}
