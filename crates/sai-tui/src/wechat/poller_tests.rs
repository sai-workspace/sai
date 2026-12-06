//! 【微信接入】【长轮询稳定性集成测试】通过本地模拟 iLink HTTP 服务端验证：
//! 启动 `notifyStart`、动态 `longpolling_timeout_ms` 适配、游标持久化、
//! 瞬时 `-14` 静默自愈、凭证热重载即时恢复与退出 `notifyStop`。

use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::{Notify, mpsc, watch};

use super::client::WechatClient;
use super::daemon::BrokerState;
use super::diag::load_daemon_health;
use super::ipc::BrokerToClient;
use super::poller::run_poll_loop;
use super::store::{
    DEFAULT_CDN_BASE_URL, WechatAccount, load_sync_buf, save_account,
};

#[derive(Debug, Clone)]
struct RecordedReq {
    path: String,
    auth: String,
    client_version: String,
    body: Value,
}

async fn read_http_request(stream: &mut tokio::net::TcpStream) -> Option<RecordedReq> {
    let mut buf = Vec::with_capacity(2048);
    let mut chunk = [0u8; 1024];
    let header_end = loop {
        let n = stream.read(&mut chunk).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
    };
    let head = String::from_utf8_lossy(&buf[..header_end]).to_string();
    let mut lines = head.lines();
    let req_line = lines.next()?;
    let path = req_line.split_whitespace().nth(1)?.to_string();
    let mut content_len = 0usize;
    let mut auth = String::new();
    let mut client_version = String::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim();
            match key.as_str() {
                "content-length" => content_len = val.parse().unwrap_or(0),
                "authorization" => auth = val.to_string(),
                "ilink-app-clientversion" => client_version = val.to_string(),
                _ => {}
            }
        }
    }
    while buf.len() < header_end + content_len {
        let n = stream.read(&mut chunk).await.ok()?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    let body_bytes = &buf[header_end..(header_end + content_len).min(buf.len())];
    let body = serde_json::from_slice(body_bytes).unwrap_or(Value::Null);
    Some(RecordedReq {
        path,
        auth,
        client_version,
        body,
    })
}

async fn write_json_response(stream: &mut tokio::net::TcpStream, body: &Value) {
    let payload = serde_json::to_string(body).unwrap();
    let resp = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        payload.len(),
        payload
    );
    let _ = stream.write_all(resp.as_bytes()).await;
    let _ = stream.flush().await;
}

#[tokio::test]
async fn poller_self_heals_transient_minus14_hot_reloads_account_and_notifies_stop() {
    let state_dir = std::env::temp_dir().join(format!(
        "agy_tui_wechat_poller_e2e_{}_{}",
        std::process::id(),
        rand::random::<u32>()
    ));
    let _ = std::fs::remove_dir_all(&state_dir);
    std::fs::create_dir_all(&state_dir).unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base_url = format!("http://{addr}");

    let initial_account = WechatAccount {
        account_id: "bot-old@im.bot".into(),
        token: "tok-old".into(),
        base_url: base_url.clone(),
        cdn_base_url: DEFAULT_CDN_BASE_URL.into(),
        user_id: Some("u1".into()),
        saved_at: "2026-12-04T00:00:00Z".into(),
    };
    save_account(&state_dir, &initial_account).unwrap();

    let recorded = Arc::new(Mutex::new(Vec::<RecordedReq>::new()));
    let poll_step = Arc::new(Mutex::new(0u32));
    let hot_reloaded_gate = Arc::new(Notify::new());

    let srv_recorded = recorded.clone();
    let srv_step = poll_step.clone();
    let srv_gate = hot_reloaded_gate.clone();
    let server_task = tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let srv_recorded = srv_recorded.clone();
            let srv_step = srv_step.clone();
            let srv_gate = srv_gate.clone();
            tokio::spawn(async move {
                let Some(req) = read_http_request(&mut stream).await else {
                    return;
                };
                srv_recorded.lock().unwrap().push(req.clone());
                match req.path.as_str() {
                    "/ilink/bot/msg/notifystart" => {
                        write_json_response(&mut stream, &json!({ "ret": 0 })).await;
                    }
                    "/ilink/bot/msg/notifystop" => {
                        write_json_response(&mut stream, &json!({ "ret": 0 })).await;
                    }
                    "/ilink/bot/getupdates" => {
                        if req.auth == "Bearer tok-new" {
                            write_json_response(
                                &mut stream,
                                &json!({
                                    "ret": 0,
                                    "msgs": [],
                                    "get_updates_buf": "cursor-new-1",
                                    "longpolling_timeout_ms": 35000
                                }),
                            )
                            .await;
                            srv_gate.notify_one();
                            return;
                        }
                        let step = {
                            let mut s = srv_step.lock().unwrap();
                            *s += 1;
                            *s
                        };
                        match step {
                            1 => {
                                write_json_response(
                                    &mut stream,
                                    &json!({
                                        "ret": 0,
                                        "msgs": [],
                                        "get_updates_buf": "cursor-1",
                                        "longpolling_timeout_ms": 45000
                                    }),
                                )
                                .await;
                            }
                            2 => {
                                // 模拟服务端单次瞬时 -14 会话超时
                                write_json_response(
                                    &mut stream,
                                    &json!({
                                        "ret": -14,
                                        "errcode": -14,
                                        "errmsg": "session timeout"
                                    }),
                                )
                                .await;
                            }
                            3 => {
                                write_json_response(
                                    &mut stream,
                                    &json!({
                                        "ret": 0,
                                        "msgs": [],
                                        "get_updates_buf": "cursor-2"
                                    }),
                                )
                                .await;
                            }
                            _ => {
                                // 第 4 轮收到回传的 cursor-2 后唤醒主测试并挂起长轮询，等待热切凭证打断
                                srv_gate.notify_one();
                                tokio::time::sleep(Duration::from_secs(10)).await;
                            }
                        }
                    }
                    _ => {
                        write_json_response(&mut stream, &json!({ "ret": 0 })).await;
                    }
                }
            });
        }
    });

    let state = Arc::new(Mutex::new(BrokerState::new(
        initial_account.account_id.clone(),
        initial_account.saved_at.clone(),
        None,
    )));
    let (client_tx, mut client_rx) = mpsc::unbounded_channel::<BrokerToClient>();
    state.lock().unwrap().clients.insert(1, client_tx);

    let shared_client = Arc::new(RwLock::new(WechatClient::from_account(
        &initial_account,
        Some(state_dir.clone()),
    )));
    let (outbound_tx, _outbound_rx) = mpsc::unbounded_channel();
    let idle_notify = Arc::new(Notify::new());
    let reload_notify = Arc::new(Notify::new());
    let (shutdown_tx, shutdown_rx) = watch::channel(false);

    let poller_task = tokio::spawn(run_poll_loop(
        state_dir.clone(),
        initial_account,
        shared_client,
        state.clone(),
        outbound_tx,
        idle_notify,
        reload_notify.clone(),
        shutdown_rx,
    ));

    // 1. 等待完成首轮轮询 + 瞬时 -14 自愈 + 恢复成功（约 3 秒静默自愈窗口）
    tokio::time::timeout(Duration::from_secs(8), hot_reloaded_gate.notified())
        .await
        .expect("poller should self-heal transient -14 and reach poll step 3");

    // 瞬时 -14 经由 notifyStart 自愈期间不得向客户端误报 SessionExpired
    assert!(
        client_rx.try_recv().is_err(),
        "transient -14 should self-heal silently without broadcasting SessionExpired"
    );
    assert_eq!(
        load_sync_buf(&state_dir, "bot-old@im.bot")
            .unwrap()
            .as_deref(),
        Some("cursor-2")
    );
    let health_mid = load_daemon_health(&state_dir).unwrap().unwrap();
    assert_eq!(health_mid.status, "running");
    assert_eq!(health_mid.poll_timeout_ms, 50_000);

    // 2. 模拟用户重新扫码写入新凭证并触发热重载，验证立即切换到新 token 并广播恢复状态
    let new_account = WechatAccount {
        account_id: "bot-new@im.bot".into(),
        token: "tok-new".into(),
        base_url: base_url.clone(),
        cdn_base_url: DEFAULT_CDN_BASE_URL.into(),
        user_id: Some("u1".into()),
        saved_at: "2026-12-04T01:00:00Z".into(),
    };
    save_account(&state_dir, &new_account).unwrap();
    reload_notify.notify_one();

    tokio::time::timeout(Duration::from_secs(5), hot_reloaded_gate.notified())
        .await
        .expect("poller should hot-reload new account and poll with tok-new");

    let status_frame = tokio::time::timeout(Duration::from_secs(1), client_rx.recv())
        .await
        .unwrap()
        .unwrap();
    match status_frame {
        BrokerToClient::DaemonStatus {
            healthy,
            expired,
            account_id,
            ..
        } => {
            assert!(healthy);
            assert!(!expired);
            assert_eq!(account_id.as_deref(), Some("bot-new@im.bot"));
        }
        other => panic!("expected healthy DaemonStatus after hot reload, got {other:?}"),
    }

    // 3. 发送停机信号并验证调用了 notifyStop 以及协议版本头/channel_version 正确
    let _ = shutdown_tx.send(true);
    tokio::time::timeout(Duration::from_secs(5), poller_task)
        .await
        .expect("poller should exit cleanly on shutdown")
        .unwrap();
    server_task.abort();

    let reqs = recorded.lock().unwrap();
    assert!(
        reqs.iter()
            .filter(|r| r.path == "/ilink/bot/msg/notifystart")
            .count()
            >= 3,
        "expected notifyStart on startup, -14 self-heal, and hot reload"
    );
    assert!(
        reqs.iter().any(|r| r.path == "/ilink/bot/msg/notifystop"),
        "expected notifyStop on graceful shutdown"
    );
    let first_poll = reqs
        .iter()
        .find(|r| r.path == "/ilink/bot/getupdates")
        .unwrap();
    assert_eq!(first_poll.client_version, "196609");
    assert!(
        first_poll.body["base_info"]["channel_version"]
            .as_str()
            .unwrap()
            .starts_with("3.0.1/agy-tui-")
    );

    let _ = std::fs::remove_dir_all(&state_dir);
}
