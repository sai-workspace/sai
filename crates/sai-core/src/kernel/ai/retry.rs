//! 【内置内核】【HTTP 请求重试】针对 429 限流、5xx 服务端抖动与瞬时网络错误提供可中断指数退避重试。

use std::time::Duration;

use tokio::sync::watch;

/// 模型流式请求的重试策略配置。
#[derive(Debug, Clone, Copy)]
pub struct RetryPolicy {
    /// 最大尝试次数（含首次请求）
    pub max_attempts: usize,
    /// 首次重试基础等待时长（毫秒）
    pub base_delay_ms: u64,
    /// 单次退避等待上限（毫秒）
    pub max_delay_ms: u64,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max_attempts: 3,
            base_delay_ms: 800,
            max_delay_ms: 10_000,
        }
    }
}

/// 判断 HTTP 状态码是否属于可安全重试的瞬时故障。
///
/// 参数:
/// - `status`: HTTP 响应状态码
///
/// 返回:
/// - 可重试返回 `true`
pub fn is_retryable_status(status: u16) -> bool {
    matches!(status, 408 | 429 | 500 | 502 | 503 | 504 | 529)
}

/// 解析响应头中的 `retry-after` 秒数并转为毫秒等待时长。
///
/// 参数:
/// - `headers`: HTTP 响应头集合
///
/// 返回:
/// - 解析成功返回对应毫秒数
pub fn parse_retry_after_ms(headers: &reqwest::header::HeaderMap) -> Option<u64> {
    let raw = headers.get("retry-after")?.to_str().ok()?.trim();
    let secs = raw.parse::<f64>().ok()?;
    if secs.is_finite() && secs >= 0.0 {
        Some((secs * 1000.0).round() as u64)
    } else {
        None
    }
}

/// 带重试与实时取消能力的 HTTP 请求执行结果。
pub enum RetryResponse {
    /// 已取得 HTTP 响应，探测入口保留最终状态码
    Ok(reqwest::Response),
    /// 执行期间被取消信号中止
    Aborted,
    /// 重试耗尽或遭遇不可重试错误
    Err(String),
}

/// 【模型请求】【处理响应】按 policy 尝试发送 req，监听 cancel，返回流式响应或取消与失败信息。
pub async fn send_with_retry(
    policy: RetryPolicy,
    cancel: &mut watch::Receiver<bool>,
    req: reqwest::RequestBuilder,
) -> RetryResponse {
    match send_raw(policy, cancel, req).await {
        RetryResponse::Ok(resp) if !resp.status().is_success() => {
            let code = resp.status().as_u16();
            let body = tokio::select! {
                () = super::sse::wait_for_cancel(cancel) => return RetryResponse::Aborted,
                body = resp.text() => body.unwrap_or_default(),
            };
            RetryResponse::Err(format!("HTTP {code}: {}", compact_error_body(&body)))
        }
        other => other,
    }
}

/// 【模型请求】【发送与退避】按 policy 重发可复制的 req，监听 cancel，保留最后的状态码供探测分类。
pub(crate) async fn send_raw(
    policy: RetryPolicy,
    cancel: &mut watch::Receiver<bool>,
    req: reqwest::RequestBuilder,
) -> RetryResponse {
    let attempts = policy.max_attempts.max(1);
    let mut current = req;
    for attempt in 1..=attempts {
        if *cancel.borrow() {
            return RetryResponse::Aborted;
        }
        let next = (attempt < attempts).then(|| current.try_clone()).flatten();
        let snapshot = super::request_snapshot::record(&current, attempt, attempts);
        let response = tokio::select! {
            biased;
            () = super::sse::wait_for_cancel(cancel) => return RetryResponse::Aborted,
            res = current.send() => res,
        };
        if let Some(snapshot) = snapshot {
            snapshot.finish(&response);
        }
        let after = match response {
            Ok(resp) => {
                if next.is_none() || !is_retryable_status(resp.status().as_u16()) {
                    return RetryResponse::Ok(resp);
                }
                parse_retry_after_ms(resp.headers())
            }
            Err(err) => {
                if *cancel.borrow() {
                    return RetryResponse::Aborted;
                }
                if next.is_none() || !(err.is_timeout() || err.is_connect() || err.is_request()) {
                    return RetryResponse::Err(format!("网络请求失败: {err}"));
                }
                None
            }
        };
        let Some(next) = next else { break };
        if !sleep_abortable(compute_backoff_ms(policy, attempt, after), cancel).await {
            return RetryResponse::Aborted;
        }
        current = next;
    }
    RetryResponse::Err("模型请求重试次数耗尽".into())
}

fn compute_backoff_ms(policy: RetryPolicy, attempt: usize, retry_after_ms: Option<u64>) -> u64 {
    let exp = policy
        .base_delay_ms
        .saturating_mul(1u64 << (attempt.saturating_sub(1).min(6)));
    let base = retry_after_ms.unwrap_or(exp);
    base.min(policy.max_delay_ms)
}

async fn sleep_abortable(ms: u64, cancel: &mut watch::Receiver<bool>) -> bool {
    if *cancel.borrow() {
        return false;
    }
    tokio::select! {
        biased;
        () = super::sse::wait_for_cancel(cancel) => false,
        () = tokio::time::sleep(Duration::from_millis(ms)) => !*cancel.borrow(),
    }
}

fn compact_error_body(body: &str) -> String {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return "空错误响应".into();
    }
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(trimmed)
        && let Some(msg) = v
            .pointer("/error/message")
            .or_else(|| v.get("message"))
            .and_then(serde_json::Value::as_str)
    {
        return msg.trim().to_string();
    }
    let mut out: String = trimmed.chars().take(400).collect();
    if trimmed.chars().count() > 400 {
        out.push_str("...");
    }
    out
}
