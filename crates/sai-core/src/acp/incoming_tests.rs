//! 【ACP 协议】【错误响应回归测试】覆盖外部后端未实现辅助方法时的兼容降级行为。

use std::collections::HashMap;
use std::process::Stdio;

use serde_json::json;
use tokio::process::Command;
use tokio::sync::mpsc;

use super::PendingKind;
use super::incoming::handle_incoming;
use super::quota;
use super::AcpEvent;

/// 【ACP 协议】【session/list 兼容】后端返回 Method not found 时降级为空会话列表且不抛出连接错误。
#[tokio::test]
async fn list_sessions_method_not_found_degrades_to_empty_list() {
    // 1. 构造一个仅提供 stdin 的占位子进程，用于满足写入句柄参数
    let mut child = Command::new("cat")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .expect("spawn cat for stdin placeholder");
    let mut writer = child.stdin.take().expect("capture child stdin");

    // 2. 准备挂起中的 session/list 请求与事件通道
    let (event_tx, mut event_rx) = mpsc::unbounded_channel();
    let (_quota_client, quota_transport) = quota::channel();
    let mut pending = HashMap::from([(2u64, PendingKind::ListSessions)]);
    let mut legacy_model_option = None;
    let mut next_id = 3u64;
    let msg = json!({
        "jsonrpc": "2.0",
        "id": 2,
        "error": {
            "code": -32603,
            "message": "Internal error",
            "data": { "details": "Method not found: session/list" }
        }
    });

    // 3. 分发错误响应，断言仅产生空历史列表事件
    handle_incoming(
        &msg,
        &mut pending,
        &mut legacy_model_option,
        &mut writer,
        &event_tx,
        &quota_transport,
        &mut next_id,
        true,
    )
    .await;

    let event = event_rx
        .try_recv()
        .expect("expected SessionsListed event");
    assert!(matches!(event, AcpEvent::SessionsListed(ref list) if list.is_empty()));
    assert!(
        event_rx.try_recv().is_err(),
        "unexpected extra ACP event"
    );
    assert!(pending.is_empty(), "pending request should be cleared");
}
