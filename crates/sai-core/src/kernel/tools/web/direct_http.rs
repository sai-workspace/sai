//! 【内置内核】【零凭据直连 HTTP 网页抓取适配器】作为 `web_fetch` 的内置免密钥后端与自动回退通道：
//! 1. 手动跟踪最多 5 跳 3xx 重定向，每一跳均强制校验 URL 合法性、域名黑名单与 DNS 公网 IP（防止 SSRF 与 DNS Rebinding）；
//! 2. 流式有界读取响应体（最大 2 MiB），拒绝二进制大文件，纯 Rust 将 HTML 清洗转换为简洁可读正文。

use std::time::Duration;

use reqwest::Url;
use reqwest::header::{ACCEPT, CONTENT_TYPE, LOCATION, USER_AGENT};
use reqwest::redirect::Policy;
use tokio::sync::watch;

use crate::kernel::tools::BoxFuture;

use super::config::DIRECT_HTTP_PROVIDER_ID;
use super::provider::{
    WebErrorKind, WebFetchProvider, WebFetchRequest, WebFetchResponse, WebProviderError,
};
use super::url_guard::{ensure_public_http_target, is_public_ip, validate_fetch_url};

/// 允许跟踪的最大 HTTP 重定向跳数。
const MAX_REDIRECT_HOPS: usize = 5;

/// 单次直连抓取读取原始响应体的最大字节上限（2 MiB）。
const MAX_RAW_BODY_BYTES: usize = 2 * 1024 * 1024;

/// 内置零凭据 SSRF 安全直连 HTTP 抓取供应商。
pub struct DirectHttpFetchProvider {
    id: String,
    timeout: Duration,
    enforce_ssrf_guard: bool,
    client: reqwest::Client,
}

impl DirectHttpFetchProvider {
    /// 构造带完整 SSRF 防护的直连 HTTP 抓取适配器。
    ///
    /// 参数:
    /// - `id`: 供应商注册 ID（默认 `"direct_http"`）
    /// - `timeout`: 单次请求超时时长
    ///
    /// 返回:
    /// - 初始化完成的 [`DirectHttpFetchProvider`]
    pub fn new(id: impl Into<String>, timeout: Duration) -> Self {
        Self::build(id.into(), timeout, true)
    }

    /// 仅限测试使用：允许连接本地回环测试服务器的构造器。
    #[cfg(test)]
    pub fn new_allow_loopback_for_test(id: impl Into<String>, timeout: Duration) -> Self {
        Self::build(id.into(), timeout, false)
    }

    fn build(id: String, timeout: Duration, enforce_ssrf_guard: bool) -> Self {
        let client = reqwest::Client::builder()
            .redirect(Policy::none())
            .timeout(timeout)
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            id,
            timeout,
            enforce_ssrf_guard,
            client,
        }
    }

    async fn check_hop_target(&self, url: &Url) -> Result<(), WebProviderError> {
        if !self.enforce_ssrf_guard {
            return Ok(());
        }
        ensure_public_http_target(url)
            .map_err(|msg| WebProviderError::new(&self.id, WebErrorKind::Forbidden, None, msg))?;
        // 1. 解析 DNS 并核验全部目标 IP 均位于公网路由段，防止 DNS Rebinding 指向内网
        let host = url.host_str().unwrap_or_default();
        let port = url.port_or_known_default().unwrap_or(80);
        let addrs = tokio::net::lookup_host((host, port)).await.map_err(|e| {
            WebProviderError::new(
                &self.id,
                WebErrorKind::Network,
                None,
                format!("DNS 解析主机 `{host}` 失败: {e}"),
            )
        })?;
        let mut saw_any = false;
        for addr in addrs {
            saw_any = true;
            if !is_public_ip(addr.ip()) {
                return Err(WebProviderError::new(
                    &self.id,
                    WebErrorKind::Forbidden,
                    None,
                    format!(
                        "域名 `{host}` 解析到非公网 IP `{}`，已拦截（SSRF 保护）",
                        addr.ip()
                    ),
                ));
            }
        }
        if !saw_any {
            return Err(WebProviderError::new(
                &self.id,
                WebErrorKind::Network,
                None,
                format!("域名 `{host}` 未解析到任何有效 IP 地址"),
            ));
        }
        Ok(())
    }
}

impl Default for DirectHttpFetchProvider {
    fn default() -> Self {
        Self::new(DIRECT_HTTP_PROVIDER_ID, Duration::from_secs(30))
    }
}

impl WebFetchProvider for DirectHttpFetchProvider {
    fn id(&self) -> &str {
        &self.id
    }

    fn display_name(&self) -> &str {
        "Direct HTTP Fetch"
    }

    fn fetch<'a>(
        &'a self,
        req: &'a WebFetchRequest,
        mut cancel: watch::Receiver<bool>,
    ) -> BoxFuture<'a, Result<WebFetchResponse, WebProviderError>> {
        Box::pin(async move {
            let mut current = validate_fetch_url(&req.url).map_err(|msg| {
                WebProviderError::new(&self.id, WebErrorKind::InvalidRequest, None, msg)
            })?;

            // 1. 逐跳发起 GET 请求，每一跳重定向均重新通过 URL 与 SSRF 公网校验
            for hop in 0..=MAX_REDIRECT_HOPS {
                if *cancel.borrow() {
                    return Err(WebProviderError::new(
                        &self.id,
                        WebErrorKind::Cancelled,
                        None,
                        "网页抓取已取消",
                    ));
                }
                self.check_hop_target(&current).await?;

                let send_fut = self
                    .client
                    .get(current.clone())
                    .timeout(self.timeout)
                    .header(
                        USER_AGENT,
                        "Mozilla/5.0 (compatible; sai-kernel/0.3; +https://github.com/sai-workspace/sai)",
                    )
                    .header(
                        ACCEPT,
                        "text/markdown, text/plain;q=0.9, text/html;q=0.8, application/json;q=0.7",
                    )
                    .send();

                let resp = tokio::select! {
                    biased;
                    _ = wait_cancelled(&mut cancel) => {
                        return Err(WebProviderError::new(
                            &self.id,
                            WebErrorKind::Cancelled,
                            None,
                            "网页抓取已取消",
                        ));
                    }
                    res = send_fut => res.map_err(|e| {
                        let kind = if e.is_timeout() {
                            WebErrorKind::Timeout
                        } else {
                            WebErrorKind::Network
                        };
                        WebProviderError::new(
                            &self.id,
                            kind,
                            None,
                            format!("直连抓取失败: {e}"),
                        )
                    })?,
                };

                let status = resp.status();
                if status.is_redirection() {
                    if hop >= MAX_REDIRECT_HOPS {
                        return Err(WebProviderError::new(
                            &self.id,
                            WebErrorKind::Network,
                            Some(status.as_u16()),
                            format!("重定向次数超过上限 ({MAX_REDIRECT_HOPS} 跳)"),
                        ));
                    }
                    let Some(loc) = resp.headers().get(LOCATION).and_then(|v| v.to_str().ok())
                    else {
                        return Err(WebProviderError::new(
                            &self.id,
                            WebErrorKind::Network,
                            Some(status.as_u16()),
                            "收到重定向响应但缺少 Location 头",
                        ));
                    };
                    let joined = current.join(loc).map_err(|e| {
                        WebProviderError::new(
                            &self.id,
                            WebErrorKind::InvalidRequest,
                            Some(status.as_u16()),
                            format!("解析重定向目标 `{loc}` 失败: {e}"),
                        )
                    })?;
                    current = validate_fetch_url(joined.as_str()).map_err(|msg| {
                        WebProviderError::new(
                            &self.id,
                            WebErrorKind::Forbidden,
                            Some(status.as_u16()),
                            msg,
                        )
                    })?;
                    continue;
                }

                if !status.is_success() {
                    let code = status.as_u16();
                    let kind = match code {
                        401 => WebErrorKind::Auth,
                        403 => WebErrorKind::Forbidden,
                        404 | 410 => WebErrorKind::NotFound,
                        429 => WebErrorKind::RateLimited,
                        500..=599 => WebErrorKind::Upstream,
                        _ => WebErrorKind::Network,
                    };
                    return Err(WebProviderError::new(
                        &self.id,
                        kind,
                        Some(code),
                        format!("目标站点返回 HTTP {code}"),
                    ));
                }

                // 2. 校验 Content-Type 拒绝二进制媒体流，并按 2 MiB 上限有界读取响应正文
                let content_type = resp
                    .headers()
                    .get(CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .map(|s| {
                        s.split(';')
                            .next()
                            .unwrap_or("")
                            .trim()
                            .to_ascii_lowercase()
                    });
                if let Some(ct) = content_type.as_deref()
                    && !is_supported_text_content_type(ct)
                {
                    return Err(WebProviderError::new(
                        &self.id,
                        WebErrorKind::NotFound,
                        Some(status.as_u16()),
                        format!("不支持抓取的二进制或非文本内容类型: `{ct}`"),
                    ));
                }

                let (raw_bytes, hit_byte_cap) = read_bounded_body(resp, &mut cancel).await?;
                let raw_text = String::from_utf8_lossy(&raw_bytes).into_owned();
                let is_html = content_type
                    .as_deref()
                    .is_some_and(|ct| ct.contains("html") || ct.contains("xhtml"))
                    || looks_like_html(&raw_text);

                let (title, rendered) = if is_html {
                    let title = extract_html_title(&raw_text).unwrap_or_default();
                    let text = html_to_readable_text(&raw_text);
                    (title, text)
                } else {
                    (String::new(), raw_text)
                };

                let char_truncated = rendered.chars().count() > req.max_chars;
                let content = if char_truncated {
                    rendered.chars().take(req.max_chars).collect()
                } else {
                    rendered
                };

                return Ok(WebFetchResponse {
                    provider: self.id.clone(),
                    url: current.to_string(),
                    title,
                    content,
                    content_type,
                    truncated: char_truncated || hit_byte_cap,
                });
            }

            Err(WebProviderError::new(
                &self.id,
                WebErrorKind::Network,
                None,
                "直连网页抓取未获得最终响应",
            ))
        })
    }
}

fn is_supported_text_content_type(ct: &str) -> bool {
    ct.is_empty()
        || ct.starts_with("text/")
        || ct == "application/json"
        || ct == "application/xml"
        || ct == "application/xhtml+xml"
        || ct == "application/javascript"
        || ct.ends_with("+json")
        || ct.ends_with("+xml")
}

fn looks_like_html(text: &str) -> bool {
    let head: String = text
        .chars()
        .take(256)
        .collect::<String>()
        .to_ascii_lowercase();
    head.contains("<!doctype html") || head.contains("<html") || head.contains("<body")
}

async fn read_bounded_body(
    mut resp: reqwest::Response,
    cancel: &mut watch::Receiver<bool>,
) -> Result<(Vec<u8>, bool), WebProviderError> {
    let mut buf: Vec<u8> = Vec::new();
    let mut hit_cap = false;
    loop {
        let next_chunk = tokio::select! {
            biased;
            _ = wait_cancelled(cancel) => {
                return Err(WebProviderError::new(
                    DIRECT_HTTP_PROVIDER_ID,
                    WebErrorKind::Cancelled,
                    None,
                    "网页抓取已取消",
                ));
            }
            chunk = resp.chunk() => chunk.map_err(|e| {
                WebProviderError::new(
                    DIRECT_HTTP_PROVIDER_ID,
                    WebErrorKind::Network,
                    None,
                    format!("读取响应正文失败: {e}"),
                )
            })?,
        };
        let Some(chunk) = next_chunk else {
            break;
        };
        let remaining = MAX_RAW_BODY_BYTES.saturating_sub(buf.len());
        if remaining == 0 {
            hit_cap = true;
            break;
        }
        if chunk.len() > remaining {
            buf.extend_from_slice(&chunk[..remaining]);
            hit_cap = true;
            break;
        }
        buf.extend_from_slice(&chunk);
    }
    Ok((buf, hit_cap))
}

/// 从 HTML 源码提取 `<title>` 标题并解码基础实体。
fn extract_html_title(html: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let start = lower.find("<title")?;
    let after_open = html[start..].find('>')? + start + 1;
    let end = lower[after_open..].find("</title>")? + after_open;
    let raw = html[after_open..end].trim();
    let cleaned = decode_html_entities(raw)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    (!cleaned.is_empty()).then_some(cleaned)
}

/// 纯 Rust 轻量 HTML 正文清洗：移除脚本/样式/注释，保留标题、段落、列表换行并解码常见 HTML 实体。
pub(crate) fn html_to_readable_text(html: &str) -> String {
    let without_noise = strip_html_noise_blocks(html);
    let mut out = String::with_capacity(without_noise.len() / 2);
    let bytes = without_noise.as_bytes();
    let mut i = 0usize;

    // 1. 顺序扫描标签与文本节点，将块级标签转换为结构化换行或 Markdown 前缀
    while i < bytes.len() {
        if bytes[i] == b'<' {
            let Some(rel_end) = without_noise[i..].find('>') else {
                break;
            };
            let tag_raw = without_noise[i + 1..i + rel_end].trim();
            let tag_name = tag_raw
                .trim_start_matches('/')
                .split(|c: char| c.is_whitespace() || c == '/')
                .next()
                .unwrap_or("")
                .to_ascii_lowercase();
            let is_closing = tag_raw.starts_with('/');

            if !is_closing {
                match tag_name.as_str() {
                    "h1" => push_block_prefix(&mut out, "# "),
                    "h2" => push_block_prefix(&mut out, "## "),
                    "h3" => push_block_prefix(&mut out, "### "),
                    "h4" | "h5" | "h6" => push_block_prefix(&mut out, "#### "),
                    "li" => push_block_prefix(&mut out, "- "),
                    "br" | "hr" => out.push('\n'),
                    "p" | "div" | "section" | "article" | "main" | "tr" | "pre" | "blockquote" => {
                        push_newline_if_needed(&mut out);
                    }
                    _ => {}
                }
            } else if matches!(
                tag_name.as_str(),
                "p" | "div"
                    | "section"
                    | "article"
                    | "h1"
                    | "h2"
                    | "h3"
                    | "h4"
                    | "h5"
                    | "h6"
                    | "li"
                    | "tr"
                    | "pre"
                    | "blockquote"
            ) {
                push_newline_if_needed(&mut out);
            }
            i += rel_end + 1;
            continue;
        }

        let next_tag = without_noise[i..]
            .find('<')
            .map(|rel| i + rel)
            .unwrap_or(bytes.len());
        let decoded = decode_html_entities(&without_noise[i..next_tag]);
        let collapsed = collapse_inline_whitespace(&decoded);
        if !collapsed.is_empty() {
            if !out.is_empty() && !out.ends_with(['\n', ' ']) && !collapsed.starts_with(' ') {
                out.push(' ');
            }
            out.push_str(collapsed.trim());
        }
        i = next_tag;
    }

    // 2. 折叠多余空行，输出紧凑干净的 Markdown/纯文本
    let mut lines: Vec<String> = Vec::new();
    let mut empty_run = 0usize;
    for raw_line in out.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            empty_run += 1;
            if empty_run <= 1 && !lines.is_empty() {
                lines.push(String::new());
            }
        } else {
            empty_run = 0;
            lines.push(trimmed.to_string());
        }
    }
    while lines.last().is_some_and(|l| l.is_empty()) {
        lines.pop();
    }
    lines.join("\n")
}

fn strip_html_noise_blocks(html: &str) -> String {
    let mut current = strip_tag_block(html, "<!--", "-->");
    for tag in ["script", "style", "noscript", "svg", "iframe"] {
        let open = format!("<{tag}");
        let close = format!("</{tag}>");
        current = strip_tag_block(&current, &open, &close);
    }
    current
}

fn strip_tag_block(input: &str, open_marker: &str, close_marker: &str) -> String {
    let lower = input.to_ascii_lowercase();
    let mut out = String::with_capacity(input.len());
    let mut cursor = 0usize;
    while let Some(rel_start) = lower[cursor..].find(open_marker) {
        let start = cursor + rel_start;
        out.push_str(&input[cursor..start]);
        let search_from = start + open_marker.len();
        if let Some(rel_end) = lower[search_from..].find(close_marker) {
            cursor = search_from + rel_end + close_marker.len();
        } else {
            return out;
        }
    }
    out.push_str(&input[cursor..]);
    out
}

fn push_newline_if_needed(out: &mut String) {
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
}

fn push_block_prefix(out: &mut String, prefix: &str) {
    if !out.is_empty() && !out.ends_with("\n\n") {
        if !out.ends_with('\n') {
            out.push('\n');
        }
        out.push('\n');
    }
    out.push_str(prefix);
}

fn collapse_inline_whitespace(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut prev_ws = false;
    for ch in text.chars() {
        if ch.is_whitespace() {
            if !prev_ws {
                out.push(' ');
                prev_ws = true;
            }
        } else {
            out.push(ch);
            prev_ws = false;
        }
    }
    out
}

fn decode_html_entities(text: &str) -> String {
    text.replace("&nbsp;", " ")
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
}

async fn wait_cancelled(cancel: &mut watch::Receiver<bool>) {
    if *cancel.borrow() {
        return;
    }
    loop {
        if cancel.changed().await.is_err() {
            std::future::pending::<()>().await;
        }
        if *cancel.borrow() {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_html_to_clean_readable_markdown_text() {
        let html = r#"<!doctype html>
        <html>
          <head><title>DeepSeek &amp; Search</title><style>body{color:red}</style></head>
          <body>
            <script>console.log("hidden")</script>
            <h1>Search API</h1>
            <p>Supports &lt;query&gt; operators.</p>
            <ul><li>site:example.com</li><li>lang:zh</li></ul>
          </body>
        </html>"#;
        assert_eq!(
            extract_html_title(html).as_deref(),
            Some("DeepSeek & Search")
        );
        let md = html_to_readable_text(html);
        assert!(md.contains("# Search API"));
        assert!(md.contains("Supports <query> operators."));
        assert!(md.contains("- site:example.com"));
        assert!(!md.contains("hidden"));
        assert!(!md.contains("color:red"));
    }
}
