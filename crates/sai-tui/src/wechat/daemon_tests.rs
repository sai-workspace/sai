//! 【微信接入】【守护进程测试】仅使用本地套接字和模拟消息验证路由。

use super::*;
use crate::wechat::ipc::{InstanceActivity, OutboundKind};

/// 连接本地端口 `port`，用测试凭据 `token` 和项目名 `project` 注册，返回读写端和实例编号。
async fn connect_and_register(
    port: u16,
    token: &str,
    project: &str,
) -> (
    tokio::io::Lines<BufReader<tokio::net::tcp::OwnedReadHalf>>,
    tokio::net::tcp::OwnedWriteHalf,
    u32,
) {
    let stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let (r, mut w) = stream.into_split();
    let mut lines = BufReader::new(r).lines();
    let reg = ClientToBroker::Register {
        token: token.into(),
        cwd: format!("/tmp/{project}"),
        project_name: project.into(),
        session_id: None,
        title: None,
        model: None,
        activity: InstanceActivity::Idle,
    };
    let mut payload = serde_json::to_string(&reg).unwrap();
    payload.push('\n');
    w.write_all(payload.as_bytes()).await.unwrap();
    w.flush().await.unwrap();

    let resp_line = lines.next_line().await.unwrap().unwrap();
    let resp: BrokerToClient = serde_json::from_str(&resp_line).unwrap();
    match resp {
        BrokerToClient::Registered { instance_id, .. } => (lines, w, instance_id),
        other => panic!("expected Registered, got {other:?}"),
    }
}

/// 验证多客户端心跳、出站任务路由和空闲退出。
#[tokio::test]
async fn multi_client_ipc_routing_heartbeat_and_idle_auto_exit() {
    let state_dir = std::env::temp_dir().join(format!(
        "agy_tui_wechat_daemon_{}_{}",
        std::process::id(),
        rand::random::<u32>()
    ));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let token = "test-secret-token".to_string();
    let peer = WechatContext {
        to_user_id: "wx_user@im.wechat".into(),
        context_token: Some("ctx-1".into()),
        updated_at: "2026-12-02T00:00:00Z".into(),
    };
    let state = Arc::new(Mutex::new(BrokerState::new(
        "bot@im.bot".into(),
        "2026-12-02T00:00:00Z".into(),
        Some(peer),
    )));
    let (outbound_tx, mut outbound_rx) = mpsc::unbounded_channel();
    let idle_notify = Arc::new(Notify::new());
    let reload_notify = Arc::new(Notify::new());
    let (_shutdown_tx, shutdown_rx) = watch::channel(false);

    let broker_state = state.clone();
    let broker_task = tokio::spawn(serve_broker(
        state_dir.clone(),
        listener,
        token.clone(),
        broker_state,
        outbound_tx,
        idle_notify,
        reload_notify,
        shutdown_rx,
        Duration::from_secs(2),
        Duration::from_millis(80),
    ));

    // 1. 两个 agy-tui 实例先后连接并注册，校验 Ping/Pong 本地心跳应答
    let (mut r1, mut w1, id1) = connect_and_register(port, &token, "agy-tui").await;
    let (_r2, mut w2, id2) = connect_and_register(port, &token, "sai").await;
    assert_eq!((id1, id2), (1, 2));

    let mut ping = serde_json::to_string(&ClientToBroker::Ping).unwrap();
    ping.push('\n');
    w1.write_all(ping.as_bytes()).await.unwrap();
    w1.flush().await.unwrap();
    let pong_line = tokio::time::timeout(Duration::from_secs(1), r1.next_line())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(matches!(
        serde_json::from_str::<BrokerToClient>(&pong_line).unwrap(),
        BrokerToClient::Pong
    ));

    // 2. #2 推送回合回复，校验出站文本带上 [#2 sai] 标识并切换默认焦点为 #2
    let send = ClientToBroker::SendOutbound {
        kind: OutboundKind::TurnReply,
        text: "编译通过".into(),
    };
    let mut line = serde_json::to_string(&send).unwrap();
    line.push('\n');
    w2.write_all(line.as_bytes()).await.unwrap();
    w2.flush().await.unwrap();

    let task = tokio::time::timeout(Duration::from_secs(1), outbound_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(task.to_user_id, "wx_user@im.wechat");
    assert!(matches!(task.payload, OutboundPayload::Text(text) if text == "[#2 sai]\n编译通过"));

    // 3. 【微信接入】【文件路由测试】文件帧按指定对象投递，不能沿用文本任务的最近联系人
    let path = state_dir.join("clip.mp4");
    let file = ClientToBroker::SendFileDirect {
        to_user_id: "file-peer".into(),
        context_token: Some("file-context".into()),
        path: path.clone(),
        caption: Some("视频".into()),
        kind: ImFileKind::Video,
    };
    let line = format!("{}\n", serde_json::to_string(&file).unwrap());
    w1.write_all(line.as_bytes()).await.unwrap();
    let task = tokio::time::timeout(Duration::from_secs(1), outbound_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(task.source_instance, Some(id1));
    assert_eq!(task.to_user_id, "file-peer");
    assert_eq!(task.context_token.as_deref(), Some("file-context"));
    assert!(matches!(task.payload, OutboundPayload::File(file)
        if file.path == path && file.kind == ImFileKind::Video && file.caption.as_deref() == Some("视频")));

    // 4. 两个客户端全部断开后，Broker 在短暂空闲宽限期后自动退出
    let mut bye = serde_json::to_string(&ClientToBroker::Unregister).unwrap();
    bye.push('\n');
    w1.write_all(bye.as_bytes()).await.unwrap();
    w2.write_all(bye.as_bytes()).await.unwrap();
    drop(w1);
    drop(w2);

    tokio::time::timeout(Duration::from_secs(2), broker_task)
        .await
        .expect("broker should auto-exit after all clients disconnect")
        .unwrap();
    assert!(state.lock().unwrap().router.is_empty());
    let _ = std::fs::remove_dir_all(&state_dir);
}

/// 【微信接入】【模拟上传】从本地监听器 `listener` 接收请求并返回 `response`，返回路径及请求体字节。
async fn local_exchange(listener: &TcpListener, response: &str) -> (String, Vec<u8>) {
    use tokio::io::AsyncReadExt;

    // 1. 【微信接入】【模拟上传】按请求头长度读取二进制正文
    let (socket, _) = listener.accept().await.unwrap();
    let mut stream = BufReader::new(socket);
    let mut line = String::new();
    stream.read_line(&mut line).await.unwrap();
    let path = line.split_whitespace().nth(1).unwrap().to_owned();
    let mut size = 0;
    loop {
        line.clear();
        assert!(stream.read_line(&mut line).await.unwrap() > 0);
        if line.trim().is_empty() {
            break;
        }
        if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
            size = value.trim().parse().unwrap();
        }
    }
    let mut body = vec![0; size];
    stream.read_exact(&mut body).await.unwrap();

    // 2. 【微信接入】【模拟上传】模拟上传回执和接口响应
    let reply = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\nx-encrypted-param: test\r\n\r\n{response}",
        response.len()
    );
    stream.get_mut().write_all(reply.as_bytes()).await.unwrap();
    (path, body)
}

/// 【微信接入】【文件投递测试】验证无效任务回传错误，后续有效任务按上传、说明、文件的顺序投递。
#[tokio::test]
async fn send_file_outbound_loop_uploads_to_local_stub_and_reports_invalid_media() {
    use crate::wechat::store::WechatAccount;
    use serde_json::Value;

    // 1. 【微信接入】【文件投递测试】将接口和上传地址限定在同一本地监听器
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let account = WechatAccount {
        account_id: "local".into(),
        token: "local".into(),
        base_url: url.clone(),
        cdn_base_url: url.clone(),
        user_id: None,
        saved_at: String::new(),
    };
    let client = WechatClient::from_account(&account, None);
    let dir = std::env::temp_dir().join(format!("sai-media-{}", rand::random::<u64>()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("report.pdf");
    std::fs::write(&path, b"sample").unwrap();
    let mut state = BrokerState::new("local".into(), String::new(), None);
    let (errors, mut error_rx) = mpsc::unbounded_channel();
    state.clients.insert(7, errors);
    let (tx, rx) = mpsc::unbounded_channel();
    let (_shutdown, shutdown_rx) = watch::channel(false);
    let task = tokio::spawn(run_outbound_loop(
        dir.clone(),
        Arc::new(RwLock::new(client)),
        Arc::new(Mutex::new(state)),
        rx,
        shutdown_rx,
    ));

    // 2. 【微信接入】【文件投递测试】先指定不匹配的图片类型，再自动推断普通文件
    for kind in [ImFileKind::Image, ImFileKind::Auto] {
        tx.send(BrokerOutboundTask {
            to_user_id: "peer".into(),
            context_token: Some("test-context".into()),
            payload: OutboundPayload::File(ImFileRequest {
                path: path.clone(),
                caption: Some("报告".into()),
                kind,
            }),
            source_instance: Some(7),
        })
        .unwrap();
    }
    drop(tx);
    tokio::time::timeout(Duration::from_secs(5), async {
        assert!(matches!(error_rx.recv().await, Some(BrokerToClient::OutboundError {error}) if error.contains("文件失败")));
        let response = serde_json::json!({"upload_full_url": format!("{url}/upload")}).to_string();
        let (endpoint, body) = local_exchange(&listener, &response).await;
        assert_eq!(endpoint, "/ilink/bot/getuploadurl");
        let params: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(params["to_user_id"], "peer");
        assert_eq!(params["media_type"], 3);
        let (endpoint, encrypted) = local_exchange(&listener, "{}").await;
        assert_eq!(endpoint, "/upload");
        assert_eq!(encrypted.len(), 16);
        assert!(!encrypted.windows(6).any(|chunk| chunk == b"sample"));

        // 3. 【微信接入】【文件投递测试】核对说明和文件属于同一接收人和会话
        for item_type in [1, 4] {
            let (endpoint, body) = local_exchange(&listener, "{}").await;
            assert_eq!(endpoint, "/ilink/bot/sendmessage");
            let payload: Value = serde_json::from_slice(&body).unwrap();
            let message = &payload["msg"];
            assert_eq!(message["to_user_id"], "peer");
            assert_eq!(message["context_token"], "test-context");
            let item = &message["item_list"][0];
            assert_eq!(item["type"], item_type);
            if item_type == 1 {
                assert_eq!(item["text_item"]["text"], "报告");
            } else {
                assert_eq!(item["file_item"]["file_name"], "report.pdf");
            }
        }
        task.await.unwrap();
        assert!(error_rx.try_recv().is_err());
    }).await.unwrap();
    std::fs::remove_dir_all(dir).unwrap();
}
