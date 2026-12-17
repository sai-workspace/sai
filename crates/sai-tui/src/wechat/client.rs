//! 【微信接入】【iLink 客户端】封装长轮询拉取、生命周期保活（notifyStart/notifyStop）、
//! 文本/媒体消息发送、上传签名获取与过期上下文重试，并隔离长轮询与业务请求的 HTTP 连接池。

use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use base64::Engine;
use rand::RngCore;
use serde_json::{Value, json};

use super::store::{WechatAccount, recipient_context_token};

pub const SESSION_EXPIRED_ERRCODE: i64 = -14;
pub const DEFAULT_LONG_POLL_TIMEOUT_MS: u64 = 40_000;

pub(crate) const ILINK_APP_ID: &str = "bot";
pub(crate) const ILINK_APP_CLIENT_VERSION: &str = "196609";

const ILINK_CHANNEL_VERSION: &str = concat!("3.0.1/agy-tui-", env!("CARGO_PKG_VERSION"));
const DEFAULT_BOT_AGENT: &str = concat!("agy-tui/", env!("CARGO_PKG_VERSION"));
const MIN_LONG_POLL_TIMEOUT_MS: u64 = 15_000;
const MAX_LONG_POLL_TIMEOUT_MS: u64 = 120_000;
const LONG_POLL_GRACE_MS: u64 = 5_000;
const API_TIMEOUT: Duration = Duration::from_secs(15);
const LIFECYCLE_START_TIMEOUT: Duration = Duration::from_secs(10);
const LIFECYCLE_STOP_TIMEOUT: Duration = Duration::from_secs(5);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const TCP_KEEPALIVE: Duration = Duration::from_secs(15);
const POLL_POOL_IDLE: Duration = Duration::from_secs(45);
const API_POOL_IDLE: Duration = Duration::from_secs(60);
const CONTEXT_REFRESH_WAIT: Duration = Duration::from_secs(8);
const MAX_TEXT_CHUNK_CHARS: usize = 3500;

/// `ilink/bot/getupdates` 单次长轮询调用结果。
#[derive(Debug)]
pub enum GetUpdatesOutcome {
    /// 服务端正常返回 JSON 响应（可能包含消息、空列表或业务错误码）
    Response(Value),
    /// 客户端长轮询超时到期（服务端在窗口内无新消息，属正常空闲结束，保留原游标续询）
    PollTimeout,
}

/// 微信官方机器人 iLink HTTP 客户端（长轮询与常规 API/CDN 分离独立连接池，防止互相阻塞）。
#[derive(Debug, Clone)]
pub struct WechatClient {
    poll_http: reqwest::Client,
    api_http: reqwest::Client,
    base_url: String,
    cdn_base_url: String,
    token: String,
    state_dir: Option<PathBuf>,
}

impl WechatClient {
    /// 【微信接入】【构造客户端】根据已保存账号创建带保活与隔离连接池的 iLink HTTP 客户端。
    ///
    /// 参数:
    /// - `account`: 已登录的微信账号凭证
    /// - `state_dir`: 可选微信状态目录（用于发送前读取最新 `context_token` 与失败刷新重试）
    ///
    /// 返回:
    /// - 初始化后的 `WechatClient`
    pub fn from_account(account: &WechatAccount, state_dir: Option<PathBuf>) -> Self {
        Self {
            poll_http: build_resilient_http_client(POLL_POOL_IDLE, 2),
            api_http: build_resilient_http_client(API_POOL_IDLE, 4),
            base_url: account.base_url.trim_end_matches('/').to_string(),
            cdn_base_url: account.cdn_base_url.trim_end_matches('/').to_string(),
            token: account.token.clone(),
            state_dir,
        }
    }

    /// 【微信接入】【重建连接池】丢弃现有 TCP/TLS 连接池并创建全新客户端实例，
    /// 用于网络切换、系统休眠唤醒或连续传输异常后的彻底自愈。
    ///
    /// 返回:
    /// - 保留凭证配置但拥有全新连接池的 `WechatClient`
    pub fn with_fresh_http(&self) -> Self {
        Self {
            poll_http: build_resilient_http_client(POLL_POOL_IDLE, 2),
            api_http: build_resilient_http_client(API_POOL_IDLE, 4),
            base_url: self.base_url.clone(),
            cdn_base_url: self.cdn_base_url.clone(),
            token: self.token.clone(),
            state_dir: self.state_dir.clone(),
        }
    }

    /// 返回当前 CDN 基础地址。
    ///
    /// 返回:
    /// - 去除尾斜杠的 CDN URL
    pub fn cdn_base_url(&self) -> &str {
        &self.cdn_base_url
    }

    /// 返回底层业务 HTTP 客户端引用（供 CDN 下载/上传复用，与长轮询通道隔离）。
    ///
    /// 返回:
    /// - `&reqwest::Client`
    pub fn http(&self) -> &reqwest::Client {
        &self.api_http
    }

    /// 【微信接入】【通知启动】调用 `ilink/bot/msg/notifystart` 声明渠道客户端上线或重建服务端会话。
    ///
    /// 返回:
    /// - 服务端响应 JSON
    pub async fn notify_start(&self) -> Result<Value> {
        self.post_json(
            &self.api_http,
            "ilink/bot/msg/notifystart",
            json!({ "base_info": self.base_info() }),
            LIFECYCLE_START_TIMEOUT,
            true,
        )
        .await
    }

    /// 【微信接入】【通知停止】调用 `ilink/bot/msg/notifystop` 在守护优雅退出时告知服务端下线。
    ///
    /// 返回:
    /// - 服务端响应 JSON
    pub async fn notify_stop(&self) -> Result<Value> {
        self.post_json(
            &self.api_http,
            "ilink/bot/msg/notifystop",
            json!({ "base_info": self.base_info() }),
            LIFECYCLE_STOP_TIMEOUT,
            false,
        )
        .await
    }

    /// 【微信接入】【长轮询拉取】调用 `ilink/bot/getupdates` 拉取新消息批次。
    /// 客户端超时按长轮询正常空闲结束返回 `PollTimeout`，其余网络或协议错误如实上抛。
    ///
    /// 参数:
    /// - `updates_buf`: 上一次响应返回的同步游标
    /// - `timeout`: 本次长轮询客户端等待超时时长
    ///
    /// 返回:
    /// - `GetUpdatesOutcome::Response` 或 `GetUpdatesOutcome::PollTimeout`
    pub async fn get_updates(
        &self,
        updates_buf: Option<&str>,
        timeout: Duration,
    ) -> Result<GetUpdatesOutcome> {
        let payload = json!({
            "get_updates_buf": updates_buf.unwrap_or_default(),
            "base_info": self.base_info(),
        });
        match self
            .post_json_raw(
                &self.poll_http,
                "ilink/bot/getupdates",
                payload,
                timeout,
                true,
            )
            .await
        {
            Ok(resp) => Ok(GetUpdatesOutcome::Response(resp)),
            Err(PostJsonError::Timeout) => Ok(GetUpdatesOutcome::PollTimeout),
            Err(PostJsonError::Other(err)) => Err(err),
        }
    }

    /// 【微信接入】【上传签名】向 iLink 请求媒体 CDN 上传参数。
    ///
    /// 参数:
    /// - `payload`: 上传参数 JSON（会自动注入 `base_info`）
    ///
    /// 返回:
    /// - `getuploadurl` 响应 JSON
    pub async fn get_upload_url(&self, mut payload: Value) -> Result<Value> {
        if let Some(obj) = payload.as_object_mut() {
            obj.insert("base_info".to_string(), self.base_info());
        }
        self.post_json(
            &self.api_http,
            "ilink/bot/getuploadurl",
            payload,
            API_TIMEOUT,
            true,
        )
        .await
    }

    /// 【微信接入】【发送文本】向指定接收人发送文本消息，超长内容自动按换行边界安全分段。
    ///
    /// 参数:
    /// - `to_user_id`: 接收方微信用户 ID
    /// - `text`: 待发送正文
    /// - `context_token`: 可选上下文 token
    ///
    /// 返回:
    /// - 全部段落发送成功返回 `Ok(())`
    pub async fn send_text(
        &self,
        to_user_id: &str,
        text: &str,
        context_token: Option<&str>,
    ) -> Result<()> {
        let chunks = split_text_chunks(text, MAX_TEXT_CHUNK_CHARS);
        for chunk in chunks {
            let item = json!({ "type": 1, "text_item": { "text": chunk } });
            let _ = self
                .send_message_item(to_user_id, item, context_token)
                .await?;
        }
        Ok(())
    }

    /// 【微信接入】【发送消息项】发送单条结构化消息项，遇 `prepare failed` 时等待上下文刷新并单次重试。
    ///
    /// 参数:
    /// - `to_user_id`: 接收方微信用户 ID
    /// - `item`: iLink `MessageItem` JSON
    /// - `context_token`: 可选上下文 token
    ///
    /// 返回:
    /// - 本次消息的 `client_id`
    pub async fn send_message_item(
        &self,
        to_user_id: &str,
        item: Value,
        context_token: Option<&str>,
    ) -> Result<String> {
        let client_id = new_client_id();
        // 1. 若本地存在同一接收人的最新 context_token 则优先使用
        let mut effective_token = context_token
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(ToOwned::to_owned);
        if let Some(dir) = &self.state_dir
            && let Ok(Some(fresh)) = recipient_context_token(dir, to_user_id)
        {
            effective_token = Some(fresh);
        }

        let mut payload = json!({
            "msg": {
                "from_user_id": "",
                "to_user_id": to_user_id,
                "client_id": client_id,
                "message_type": 2,
                "message_state": 2,
                "item_list": [item],
                "context_token": effective_token,
            },
            "base_info": self.base_info(),
        });

        let response = self
            .post_json(
                &self.api_http,
                "ilink/bot/sendmessage",
                payload.clone(),
                API_TIMEOUT,
                true,
            )
            .await?;
        if extract_api_error_code(&response).is_none() {
            return Ok(client_id);
        }

        // 2. 若服务端明确返回 prepare failed，等待短时间内刷新出的新 context_token 后单次重试
        if !is_prepare_failed(&response) || self.state_dir.is_none() {
            bail!("微信发送消息失败：{response}");
        }
        let dir = self.state_dir.as_ref().unwrap();
        let rejected = payload["msg"]["context_token"].as_str().map(str::to_string);
        let refreshed = tokio::time::timeout(CONTEXT_REFRESH_WAIT, async {
            loop {
                if let Ok(Some(token)) = recipient_context_token(dir, to_user_id)
                    && Some(token.as_str()) != rejected.as_deref()
                {
                    return token;
                }
                tokio::time::sleep(Duration::from_millis(120)).await;
            }
        })
        .await;

        let Ok(fresh_token) = refreshed else {
            bail!(
                "微信推送被拒绝（上下文可能已过期，请在微信中给机器人发一条消息后重试）：{response}"
            );
        };
        payload["msg"]["context_token"] = Value::String(fresh_token);
        let retry_resp = self
            .post_json(
                &self.api_http,
                "ilink/bot/sendmessage",
                payload,
                API_TIMEOUT,
                true,
            )
            .await?;
        if extract_api_error_code(&retry_resp).is_some() {
            bail!("微信重试发送仍失败：{retry_resp}");
        }
        Ok(client_id)
    }

    async fn post_json(
        &self,
        http: &reqwest::Client,
        endpoint: &str,
        payload: Value,
        timeout: Duration,
        retry_stale: bool,
    ) -> Result<Value> {
        match self
            .post_json_raw(http, endpoint, payload, timeout, retry_stale)
            .await
        {
            Ok(v) => Ok(v),
            Err(PostJsonError::Timeout) => {
                bail!(
                    "调用微信 iLink 接口超时（{}s）：{endpoint}",
                    timeout.as_secs()
                )
            }
            Err(PostJsonError::Other(err)) => Err(err),
        }
    }

    /// 【微信接入】【底层 POST】发送带 iLink 认证头的 JSON 请求，建连或陈旧复用连接中断时短退避重试一次。
    ///
    /// 参数:
    /// - `http`: 本次请求使用的 HTTP 客户端实例
    /// - `endpoint`: 相对路径（如 `ilink/bot/getupdates`）
    /// - `payload`: 请求体 JSON
    /// - `timeout`: 请求总超时时长
    /// - `retry_stale`: 是否在连接或陈旧 Keep-Alive 中断时重试一次
    ///
    /// 返回:
    /// - 成功返回解析后的 JSON；超时返回 `PostJsonError::Timeout`，其余返回 `PostJsonError::Other`
    async fn post_json_raw(
        &self,
        http: &reqwest::Client,
        endpoint: &str,
        payload: Value,
        timeout: Duration,
        retry_stale: bool,
    ) -> std::result::Result<Value, PostJsonError> {
        let url = format!("{}/{}", self.base_url, endpoint);
        let max_attempts = if retry_stale { 2 } else { 1 };
        let mut last_err: Option<reqwest::Error> = None;
        let mut response = None;

        // 1. 建连/TLS 握手或复用陈旧 Keep-Alive 连接被对端重置时短退避重试一次
        for attempt in 0..max_attempts {
            let headers = self.headers().map_err(PostJsonError::Other)?;
            match http
                .post(&url)
                .headers(headers)
                .json(&payload)
                .timeout(timeout)
                .send()
                .await
            {
                Ok(resp) => {
                    response = Some(resp);
                    break;
                }
                Err(err) if err.is_timeout() => {
                    return Err(PostJsonError::Timeout);
                }
                Err(err) if attempt + 1 < max_attempts && is_retryable_transport_error(&err) => {
                    last_err = Some(err);
                    tokio::time::sleep(Duration::from_millis(300)).await;
                }
                Err(err) => {
                    last_err = Some(err);
                    break;
                }
            }
        }

        let response = match response {
            Some(resp) => resp,
            None => {
                let err = last_err.unwrap();
                return Err(PostJsonError::Other(
                    anyhow::Error::new(err).context(format!("调用微信 iLink 接口失败：{endpoint}")),
                ));
            }
        };

        // 2. 读取完整响应体并区分读体超时与网络断开，禁止吞错成空字符串
        let status = response.status();
        let body = match response.text().await {
            Ok(text) => text,
            Err(err) if err.is_timeout() => return Err(PostJsonError::Timeout),
            Err(err) => {
                return Err(PostJsonError::Other(
                    anyhow::Error::new(err).context(format!("读取微信接口 {endpoint} 响应体失败")),
                ));
            }
        };
        if !status.is_success() {
            return Err(PostJsonError::Other(anyhow::anyhow!(
                "微信接口 {endpoint} 返回 HTTP {status}: {body}"
            )));
        }
        serde_json::from_str::<Value>(&body)
            .with_context(|| format!("解析微信接口 {endpoint} 响应失败：{body}"))
            .map_err(PostJsonError::Other)
    }

    fn headers(&self) -> Result<reqwest::header::HeaderMap> {
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert("Content-Type", "application/json".parse()?);
        headers.insert("AuthorizationType", "ilink_bot_token".parse()?);
        headers.insert(
            reqwest::header::AUTHORIZATION,
            format!("Bearer {}", self.token.trim()).parse()?,
        );
        headers.insert("X-WECHAT-UIN", random_wechat_uin().parse()?);
        headers.insert("iLink-App-Id", ILINK_APP_ID.parse()?);
        headers.insert("iLink-App-ClientVersion", ILINK_APP_CLIENT_VERSION.parse()?);
        Ok(headers)
    }

    fn base_info(&self) -> Value {
        json!({
            "channel_version": ILINK_CHANNEL_VERSION,
            "bot_agent": DEFAULT_BOT_AGENT,
        })
    }
}

enum PostJsonError {
    Timeout,
    Other(anyhow::Error),
}

/// 【微信接入】【构造保活 HTTP 客户端】统一启用 TCP Keep-Alive、建连超时与空闲连接回收。
///
/// 参数:
/// - `pool_idle`: 连接池最大空闲保留时长
/// - `max_idle_per_host`: 单主机最大空闲连接数
///
/// 返回:
/// - 配置完毕的 `reqwest::Client`
pub(crate) fn build_resilient_http_client(
    pool_idle: Duration,
    max_idle_per_host: usize,
) -> reqwest::Client {
    reqwest::Client::builder()
        .connect_timeout(CONNECT_TIMEOUT)
        .tcp_keepalive(TCP_KEEPALIVE)
        .tcp_nodelay(true)
        .pool_idle_timeout(pool_idle)
        .pool_max_idle_per_host(max_idle_per_host)
        .build()
        .unwrap_or_else(|_| reqwest::Client::new())
}

/// 【微信接入】【计算动态长轮询超时】根据服务端返回的 `longpolling_timeout_ms` 附加安全宽限缓冲并限幅。
///
/// 参数:
/// - `server_timeout_ms`: 服务端建议的长轮询超时（毫秒）
///
/// 返回:
/// - 客户端应使用的长轮询等待时长（毫秒，限定在 15s~120s 之间）
pub fn compute_next_poll_timeout_ms(server_timeout_ms: i64) -> Option<u64> {
    if server_timeout_ms <= 0 {
        return None;
    }
    let adjusted = (server_timeout_ms as u64).saturating_add(LONG_POLL_GRACE_MS);
    Some(adjusted.clamp(MIN_LONG_POLL_TIMEOUT_MS, MAX_LONG_POLL_TIMEOUT_MS))
}

/// 判断一次底层 `reqwest` 传输错误是否属于建连瞬断或陈旧 Keep-Alive 连接被对端关闭，可安全短退避重试。
fn is_retryable_transport_error(err: &reqwest::Error) -> bool {
    if err.is_timeout() {
        return false;
    }
    if err.is_connect() {
        return true;
    }
    if err.is_request() {
        let lower = format!("{err:#}").to_ascii_lowercase();
        return lower.contains("connection closed")
            || lower.contains("reset by peer")
            || lower.contains("broken pipe")
            || lower.contains("incomplete message")
            || lower.contains("unexpected eof")
            || lower.contains("channel closed");
    }
    false
}

/// 【微信接入】【错误码提取】检查 iLink 响应中的 `ret` 与 `errcode`，识别非零业务错误（含 -14 会话过期）。
///
/// 参数:
/// - `response`: iLink 响应 JSON
///
/// 返回:
/// - 首个非零错误码；成功时返回 `None`
pub fn extract_api_error_code(response: &Value) -> Option<i64> {
    let ret = response.get("ret").and_then(Value::as_i64).unwrap_or(0);
    if ret != 0 {
        return Some(ret);
    }
    let errcode = response.get("errcode").and_then(Value::as_i64).unwrap_or(0);
    if errcode != 0 {
        return Some(errcode);
    }
    None
}

/// 判断响应是否为可刷新重试的 `prepare failed` 拒绝。
fn is_prepare_failed(response: &Value) -> bool {
    response["ret"].as_i64() == Some(-2)
        && response["errmsg"]
            .as_str()
            .is_some_and(|m| m.trim().eq_ignore_ascii_case("prepare failed"))
}

/// 生成随机 `X-WECHAT-UIN` 请求头（base64 编码的随机 u32 十进制串）。
pub fn random_wechat_uin() -> String {
    let value = rand::thread_rng().next_u32().to_string();
    base64::engine::general_purpose::STANDARD.encode(value)
}

fn new_client_id() -> String {
    format!(
        "agy-tui-{}-{}",
        chrono::Utc::now().timestamp_millis(),
        rand::random::<u16>()
    )
}

/// 将超长正文按字符上限尽量在换行边界切分为多段，避免触发单条微信文本长度上限。
///
/// 参数:
/// - `text`: 原始正文
/// - `max_chars`: 单段最大字符数
///
/// 返回:
/// - 切分后的非空段落列表
pub fn split_text_chunks(text: &str, max_chars: usize) -> Vec<String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let limit = max_chars.max(64);
    let mut chunks = Vec::new();
    let mut rest = trimmed;
    while rest.chars().count() > limit {
        // 1. 优先在限制字符数内的最后一个换行符处断开，保持代码块与段落完整
        let cut_byte = rest
            .char_indices()
            .nth(limit)
            .map_or(rest.len(), |(idx, _)| idx);
        let slice = &rest[..cut_byte];
        let split_at = slice
            .rfind('\n')
            .filter(|&pos| pos >= cut_byte / 2)
            .unwrap_or(cut_byte);
        let head = rest[..split_at].trim_end();
        if !head.is_empty() {
            chunks.push(head.to_string());
        }
        rest = rest[split_at..].trim_start_matches('\n');
    }
    if !rest.trim().is_empty() {
        chunks.push(rest.trim().to_string());
    }
    chunks
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_nonzero_ret_or_errcode() {
        assert_eq!(
            extract_api_error_code(&json!({"ret": 0, "errcode": 0})),
            None
        );
        assert_eq!(extract_api_error_code(&json!({"ret": -2})), Some(-2));
        assert_eq!(extract_api_error_code(&json!({"errcode": -14})), Some(-14));
    }

    #[test]
    fn adapts_and_clamps_server_longpolling_timeout() {
        assert_eq!(compute_next_poll_timeout_ms(0), None);
        assert_eq!(compute_next_poll_timeout_ms(-1), None);
        assert_eq!(compute_next_poll_timeout_ms(35_000), Some(40_000));
        assert_eq!(compute_next_poll_timeout_ms(5_000), Some(15_000));
        assert_eq!(compute_next_poll_timeout_ms(300_000), Some(120_000));
    }

    #[test]
    fn splits_long_text_preferring_newline_boundaries() {
        let block = format!("{}\n{}", "a".repeat(80), "b".repeat(80));
        let chunks = split_text_chunks(&block, 100);
        assert_eq!(chunks.len(), 2);
        assert_eq!(chunks[0], "a".repeat(80));
        assert_eq!(chunks[1], "b".repeat(80));
    }
}
