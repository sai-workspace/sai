//! 【ACP】【账号额度】在当前连接上请求额度并订阅更新，不向会话发送提示词。

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use serde::Deserialize;
use serde_json::Value;
use tokio::sync::{mpsc, oneshot, watch};

/// 后端返回的完整额度快照，不保留账号元数据。
#[derive(Clone, Debug, Deserialize)]
pub struct QuotaStatus {
    pub pools: Vec<QuotaPool>,
}

/// 一组共享额度及其独立计量项。
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuotaPool {
    pub pool_id: String,
    pub label: Option<String>,
    pub state: Option<String>,
    pub meters: Vec<QuotaMeter>,
}

/// 周期用量或按数量结算的余额，缺失数值不视为零。
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuotaMeter {
    pub meter_id: String,
    pub label: Option<String>,
    pub used_percent: Option<f64>,
    pub used: Option<f64>,
    pub limit: Option<f64>,
    pub remaining: Option<f64>,
    pub unit: Option<String>,
    pub window: Option<String>,
    pub resets_at: Option<String>,
}

/// 额度请求单独处理失败状态，不触发主会话的错误处理。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuotaError {
    Unsupported,
    AuthRequired,
    Unavailable,
    InvalidResponse,
    Failed,
    Disconnected,
    Timeout,
}

impl QuotaError {
    /// 【ACP】【归类错误】从 error 提取协议错误类型，不将原始服务端消息展示或复制给用户。
    pub(super) fn from_rpc(error: &Value) -> Self {
        match error["code"].as_i64() {
            Some(-32601) => Self::Unsupported,
            Some(-32000) => Self::AuthRequired,
            _ if error.pointer("/data/reason").and_then(Value::as_str)
                == Some("usageUnavailable") =>
            {
                Self::Unavailable
            }
            _ => Self::Failed,
        }
    }
}

pub(super) type QuotaReply = oneshot::Sender<Result<QuotaStatus, QuotaError>>;

#[derive(Default)]
struct Capabilities {
    codex: bool,
    quota: bool,
}

/// 与单个外部 ACP 进程绑定的额度句柄。
#[derive(Clone)]
pub struct QuotaClient {
    tx: mpsc::Sender<QuotaReply>,
    updates: watch::Receiver<Option<QuotaStatus>>,
    capabilities: Arc<OnceLock<Capabilities>>,
}

/// 由 ACP 事件循环持有的请求接收端和通知发送端。
pub(super) struct QuotaTransport {
    pub requests: mpsc::Receiver<QuotaReply>,
    updates: watch::Sender<Option<QuotaStatus>>,
    capabilities: Arc<OnceLock<Capabilities>>,
}

/// 【ACP】【创建额度通道】返回同一连接的查询句柄与传输端，更新通知只保留最近一份。
pub(super) fn channel() -> (QuotaClient, QuotaTransport) {
    let (tx, requests) = mpsc::channel(1);
    let (sender, updates) = watch::channel(None);
    let capabilities = Arc::new(OnceLock::new());
    (
        QuotaClient {
            tx,
            updates,
            capabilities: capabilities.clone(),
        },
        QuotaTransport {
            requests,
            updates: sender,
            capabilities,
        },
    )
}

impl QuotaTransport {
    /// 【ACP】【记录能力】从握手结果 result 读取适配器身份和额度查询能力。
    pub fn initialize(&self, result: &Value) {
        let info = &result["agentInfo"];
        let codex = [&info["name"], &info["title"]]
            .into_iter()
            .filter_map(Value::as_str)
            .any(|s| {
                matches!(
                    s.to_ascii_lowercase().as_str(),
                    "codex" | "codex-acp" | "@agentclientprotocol/codex-acp"
                )
            });
        let _ = self.capabilities.set(Capabilities {
            codex,
            quota: result["agentCapabilities"]["quota"].is_object(),
        });
    }

    /// 【ACP】【等待握手】返回是否已知后端能力，握手前排队的额度请求暂不发送。
    pub fn ready(&self) -> bool {
        self.capabilities.get().is_some()
    }

    /// 【ACP】【检查能力】返回后端是否声明支持额度查询。
    pub fn supported(&self) -> bool {
        self.capabilities.get().is_some_and(|c| c.quota)
    }

    /// 【ACP】【更新额度】解析最新通知 params，忽略无法识别的结构。
    pub fn publish(&self, params: &Value) {
        if let Ok(status) = QuotaStatus::deserialize(params) {
            self.updates.send_replace(Some(status));
        }
    }
}

impl QuotaClient {
    /// 【ACP】【识别适配器】返回已连接后端是否自报为 Codex，兼容自定义命令和别名。
    pub fn is_codex(&self) -> bool {
        self.capabilities.get().is_some_and(|c| c.codex)
    }

    /// 【ACP】【订阅额度】返回仅接收订阅后新快照的通知通道。
    pub fn subscribe(&self) -> watch::Receiver<Option<QuotaStatus>> {
        let mut updates = self.updates.clone();
        updates.mark_unchanged();
        updates
    }

    /// 【ACP】【查询额度】按 timeout 限制排队与响应总耗时，返回当前连接的额度快照或分类错误。
    pub async fn read(&self, timeout: Duration) -> Result<QuotaStatus, QuotaError> {
        tokio::time::timeout(timeout, async {
            let (tx, rx) = oneshot::channel();
            self.tx
                .send(tx)
                .await
                .map_err(|_| QuotaError::Disconnected)?;
            rx.await.map_err(|_| QuotaError::Disconnected)?
        })
        .await
        .unwrap_or(Err(QuotaError::Timeout))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// 【ACP】【通知隔离】仅通知当前连接的新订阅者，旧快照和错误消息不能覆盖新数据。
    #[test]
    fn quota_updates_are_scoped_to_one_connection() {
        let (client, link) = channel();
        let (other, _other_link) = channel();
        link.initialize(&json!({
            "agentInfo": {"name": "@agentclientprotocol/codex-acp"},
            "agentCapabilities": {"quota": {}}
        }));
        assert!(client.is_codex() && link.supported());
        assert!(!other.is_codex());
        link.publish(&json!({"pools":[]}));
        let mut current = client.subscribe();
        assert!(!current.has_changed().unwrap());
        link.publish(&json!({"pools":[{"poolId":"codex","meters":[]}]}));
        link.publish(&json!({"pools":false}));
        assert!(current.has_changed().unwrap());
        assert_eq!(
            current.borrow_and_update().as_ref().unwrap().pools[0].pool_id,
            "codex"
        );
        assert!(other.subscribe().borrow().is_none());
        drop(link);
        assert!(current.has_changed().is_err());
    }

    /// 【ACP】【超时保护】请求和等待响应共享超时上限，连接关闭后无需等待超时。
    #[tokio::test]
    async fn bounded_read_reports_timeout_and_disconnection() {
        let (client, mut link) = channel();
        let result = client.read(Duration::from_millis(10)).await;
        assert_eq!(result.unwrap_err(), QuotaError::Timeout);
        assert!(link.requests.try_recv().unwrap().is_closed());
        drop(link);
        assert_eq!(
            client.read(Duration::from_secs(1)).await.unwrap_err(),
            QuotaError::Disconnected
        );
    }

    /// 【ACP】【协议回归】模拟握手、额度查询、登录失效和会话响应，确认额度异常不干扰对话。
    #[cfg(unix)]
    #[tokio::test]
    async fn quota_requests_use_the_live_protocol_without_session_errors() {
        use crate::acp::{AcpClient, AcpCommand, AcpEvent};
        let script = r#"
            read -r init
            printf '%s\n' '{"id":1,"result":{"agentInfo":{"name":"codex-acp"},"agentCapabilities":{"quota":{}}}}'
            read -r first
            case "$first" in *quota/status*) ;; *) exit 1 ;; esac
            printf '%s\n' '{"id":2,"result":{"pools":[{"poolId":"codex","meters":[{"meterId":"primary","usedPercent":45}]}]}}'
            read -r second
            printf '%s\n' '{"id":3,"error":{"code":-32000,"message":"authentication required"}}'
            read -r third
            printf '%s\n' '{"id":4,"result":{"sessions":[]}}'
            read -r stop
        "#;
        let (tx, mut rx) = mpsc::unbounded_channel();
        let client = AcpClient::spawn(
            "/bin/sh".into(),
            vec!["-c".into(), script.into()],
            ".".into(),
            tx,
        )
        .unwrap();
        let wait = Duration::from_secs(3);
        let status = client.quota.read(wait).await.unwrap();
        assert_eq!(status.pools[0].meters[0].used_percent, Some(45.0));
        assert_eq!(
            client.quota.read(wait).await.unwrap_err(),
            QuotaError::AuthRequired
        );
        client.send(AcpCommand::ListSessions { cwd: None });
        assert!(matches!(
            rx.recv().await,
            Some(AcpEvent::Initialized { .. })
        ));
        assert!(matches!(
            tokio::time::timeout(wait, rx.recv()).await.unwrap(),
            Some(AcpEvent::SessionsListed(_))
        ));
        client.shutdown().await;
    }
}
