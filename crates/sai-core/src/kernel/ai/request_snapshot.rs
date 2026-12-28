//! 【模型请求】【调试快照】仅在当前会话的主模型调用期间记录最后一次 HTTP 尝试。

mod export;

use std::future::Future;
use std::sync::{Arc, Mutex, OnceLock};

use reqwest::{Body, RequestBuilder, Response};

use super::{ModelSpec, WireApi};

/// 每个内置会话独占一个槽位，不把请求正文写入会话历史或调试日志。
#[derive(Clone, Default)]
pub(crate) struct LastRequest(Arc<Mutex<Option<Arc<Snapshot>>>>);

#[derive(Clone)]
struct Origin {
    session_id: String,
    turn_id: String,
    provider: String,
    model: String,
    api: WireApi,
}

tokio::task_local! {
    // 【模型请求】【主请求隔离】旁路追问、自动标题和摘要即使复用同一客户端，也不继承此作用域
    static ACTIVE: (LastRequest, Origin);
}

pub(crate) struct Snapshot {
    origin: Origin,
    sent_at: String,
    method: String,
    url: String,
    headers: std::collections::BTreeMap<String, Vec<String>>,
    timeout_ms: Option<u128>,
    attempt: usize,
    max_attempts: usize,
    status: OnceLock<Option<u16>>,
    body: Body,
}

impl LastRequest {
    /// 【模型请求】【限定采集】在 session_id、turn_id 和 model 对应的主请求内执行 task，原样返回结果。
    pub(crate) async fn scope<F: Future>(
        &self,
        session_id: &str,
        turn_id: &str,
        model: &ModelSpec,
        task: F,
    ) -> F::Output {
        let origin = Origin {
            session_id: session_id.to_owned(),
            turn_id: turn_id.to_owned(),
            provider: model.provider.clone(),
            model: model.id.clone(),
            api: model.api,
        };
        ACTIVE.scope((self.clone(), origin), task).await
    }

    /// 【模型请求】【读取快照】无参数，返回此刻的请求引用，导出时无需继续持有会话锁。
    pub(crate) fn latest(&self) -> Option<Arc<Snapshot>> {
        self.0.lock().ok()?.clone()
    }
}

/// 【模型请求】【实际发包】读取最终的 builder 和当前尝试序号 attempt、上限 max_attempts，返回本次状态记录句柄。
pub(super) fn record(
    builder: &RequestBuilder,
    attempt: usize,
    max_attempts: usize,
) -> Option<Arc<Snapshot>> {
    ACTIVE
        .try_with(|(last, origin)| {
            // 1. 仅共享已序列化的 JSON 字节，不保留带有鉴权头的请求或额外的 JSON 树
            let mut request = builder.try_clone()?.build().ok()?;
            let body = request.body_mut().take()?;
            body.as_bytes()?;
            let snapshot = Arc::new(Snapshot {
                origin: origin.clone(),
                sent_at: chrono::Utc::now().to_rfc3339(),
                method: request.method().to_string(),
                url: export::safe_url(request.url()),
                headers: export::safe_headers(request.headers()),
                timeout_ms: request.timeout().map(|timeout| timeout.as_millis()),
                attempt,
                max_attempts,
                status: OnceLock::new(),
                body,
            });
            // 2. 重试、兼容回退和工具循环都替换上一次请求，导出中的旧快照不受影响
            *last.0.lock().ok()? = Some(snapshot.clone());
            Some(snapshot)
        })
        .ok()
        .flatten()
}

impl Snapshot {
    /// 【模型请求】【记录状态】从 response 获取 HTTP 状态码，不保留含请求地址的错误详情，无返回值。
    pub(super) fn finish(&self, response: &reqwest::Result<Response>) {
        let _ = self
            .status
            .set(response.as_ref().ok().map(|r| r.status().as_u16()));
    }
}
