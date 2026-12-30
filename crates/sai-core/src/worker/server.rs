//! 【Worker 编排】【本地控制服务】在运行中的 `agy-tui` 进程内绑定 `127.0.0.1:0` JSON-lines 控制端口，
//! 校验随机令牌并将子命令请求转发到主循环事件队列。

use std::time::Duration;

use anyhow::{Context, Result};
use rand::Rng;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, oneshot};

use super::{
    ENV_CALLER_SESSION, ENV_CTL_ADDR, ENV_CTL_TOKEN, ENV_WORKER_DEPTH, WorkerControlCall,
    WorkerRpcEnvelope, WorkerRpcResponse,
};

const READ_TIMEOUT: Duration = Duration::from_secs(10);

/// 随 `agy-tui` 主进程同生共死的本地 Worker 控制服务句柄。
pub struct WorkerControlServer {
    pub addr: String,
    pub token: String,
    shutdown_tx: Option<oneshot::Sender<()>>,
}

impl WorkerControlServer {
    /// 【Worker 编排】【启动控制服务】绑定本机回环随机端口并异步监听 `agy-tui worker` 子命令请求。
    ///
    /// 参数:
    /// - `call_tx`: 转发给 TUI 主循环的请求发送端
    ///
    /// 返回:
    /// - 成功时返回包含监听地址与随机鉴权令牌的 `WorkerControlServer`
    pub async fn start(call_tx: mpsc::UnboundedSender<WorkerControlCall>) -> Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .context("无法绑定本地 Worker 控制端口")?;
        let addr = listener
            .local_addr()
            .context("无法读取本地 Worker 控制端口地址")?
            .to_string();
        let mut bytes = [0u8; 16];
        rand::thread_rng().fill(&mut bytes);
        let token = hex::encode(bytes);

        let (shutdown_tx, mut shutdown_rx) = oneshot::channel::<()>();
        let expected_token = token.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = &mut shutdown_rx => break,
                    accepted = listener.accept() => {
                        let Ok((stream, _)) = accepted else { break; };
                        let tok = expected_token.clone();
                        let tx = call_tx.clone();
                        tokio::spawn(async move {
                            handle_connection(stream, tok, tx).await;
                        });
                    }
                }
            }
        });

        Ok(Self {
            addr,
            token,
            shutdown_tx: Some(shutdown_tx),
        })
    }

    /// 构造需要注入给 ACP 后端子进程的环境变量列表。
    ///
    /// 参数:
    /// - `caller_session`: 独立 Worker 进程绑定的精确会话键（主后端传 `None`）
    /// - `depth`: 当前嵌套派生深度（主后端为 `0`）
    ///
    /// 返回:
    /// - `(环境变量名, 值)` 列表
    pub fn env_vars(&self, caller_session: Option<&str>, depth: usize) -> Vec<(String, String)> {
        let mut env = vec![
            (ENV_CTL_ADDR.to_string(), self.addr.clone()),
            (ENV_CTL_TOKEN.to_string(), self.token.clone()),
            (ENV_WORKER_DEPTH.to_string(), depth.to_string()),
        ];
        if let Some(sid) = caller_session {
            env.push((ENV_CALLER_SESSION.to_string(), sid.to_string()));
        }
        env
    }

    /// 停止本地控制端口监听循环。
    pub fn shutdown(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
    }
}

impl Drop for WorkerControlServer {
    fn drop(&mut self) {
        self.shutdown();
    }
}

async fn handle_connection(
    stream: TcpStream,
    expected_token: String,
    call_tx: mpsc::UnboundedSender<WorkerControlCall>,
) {
    let (read_half, mut write_half) = stream.into_split();
    let mut reader = BufReader::new(read_half);
    let mut line = String::new();

    // 1. 限时读取单行 JSON 控制请求
    let read_res = tokio::time::timeout(READ_TIMEOUT, reader.read_line(&mut line)).await;
    let resp = match read_res {
        Ok(Ok(n)) if n > 0 => match serde_json::from_str::<WorkerRpcEnvelope>(line.trim()) {
            Ok(env) if env.token == expected_token => {
                // 2. 令牌校验通过，投递给 TUI 主循环并等待响应（--wait 场景下可长时挂起直至 Turn 完成）
                let (reply_tx, reply_rx) = oneshot::channel();
                if call_tx
                    .send(WorkerControlCall {
                        guard: None,
                        request: env.request,
                        reply: reply_tx,
                    })
                    .is_err()
                {
                    WorkerRpcResponse::Err {
                        message: "agy-tui 主进程已关闭".into(),
                    }
                } else {
                    reply_rx.await.unwrap_or_else(|_| WorkerRpcResponse::Err {
                        message: "agy-tui 主进程未返回响应（可能已退出）".into(),
                    })
                }
            }
            Ok(_) => WorkerRpcResponse::Err {
                message: "Worker 控制令牌校验失败".into(),
            },
            Err(err) => WorkerRpcResponse::Err {
                message: format!("控制请求 JSON 解析失败: {err}"),
            },
        },
        _ => WorkerRpcResponse::Err {
            message: "读取控制请求超时或连接已关闭".into(),
        },
    };

    if let Ok(mut encoded) = serde_json::to_vec(&resp) {
        encoded.push(b'\n');
        let _ = write_half.write_all(&encoded).await;
        let _ = write_half.flush().await;
    }
}
