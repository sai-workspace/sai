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
    /// 成功建立 2xx 响应流
    Ok(reqwest::Response),
    /// 执行期间被取消信号中止
    Aborted,
    /// 重试耗尽或遭遇不可重试错误
    Err(String),
}

/// 【内置内核】【执行可重试 HTTP 请求】支持 429/5xx 退避重试，并在等待窗口内即时响应取消信号。
///
/// 参数:
/// - `policy`: 重试策略
/// - `cancel`: 取消监听通道
/// - `make_request`: 构造单次 `reqwest::RequestBuilder` 的工厂闭包
///
/// 返回:
/// - 最终响应状态 `RetryResponse`
pub async fn send_with_retry<F>(
    policy: RetryPolicy,
    cancel: &mut watch::Receiver<bool>,
    mut make_request: F,
) -> RetryResponse
where
    F: FnMut() -> reqwest::RequestBuilder,
{
    let attempts = policy.max_attempts.max(1);
    for attempt in 1..=attempts {
        if *cancel.borrow() {
            return RetryResponse::Aborted;
        }
        let req = make_request();
        let send_res = tokio::select! {
            biased;
            () = super::sse::wait_for_cancel(cancel) => {
                return RetryResponse::Aborted;
            }
            res = req.send() => res,
        };

        match send_res {
            Ok(resp) => {
                let status = resp.status();
                if status.is_success() {
                    return RetryResponse::Ok(resp);
                }
                let code = status.as_u16();
                let retry_after = parse_retry_after_ms(resp.headers());
                let body = resp.text().await.unwrap_or_default();
                let snippet = compact_error_body(&body);
                if attempt < attempts && is_retryable_status(code) {
                    let delay = compute_backoff_ms(policy, attempt, retry_after);
                    if !sleep_abortable(delay, cancel).await {
                        return RetryResponse::Aborted;
                    }
                    continue;
                }
                return RetryResponse::Err(format!("HTTP {code}: {snippet}"));
            }
            Err(err) => {
                if *cancel.borrow() {
                    return RetryResponse::Aborted;
                }
                if attempt < attempts && (err.is_timeout() || err.is_connect() || err.is_request())
                {
                    let delay = compute_backoff_ms(policy, attempt, None);
                    if !sleep_abortable(delay, cancel).await {
                        return RetryResponse::Aborted;
                    }
                    continue;
                }
                return RetryResponse::Err(format!("网络请求失败: {err}"));
            }
        }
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
