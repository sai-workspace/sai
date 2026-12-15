//! 【后台托管】【移交测试】覆盖请求范围、停止和失败通知。

use super::*;
use crate::acp::SessionUpdate;
use crate::kernel::tools::{ToolOutput, search::GrepTool};
use tokio::sync::oneshot;

/// 【后台托管】【请求范围】验证按编号移交、会话隔离，以及重复请求不会传给后续调用。
#[tokio::test]
async fn handoff_only_affects_current_calls_in_selected_session() {
    let manager =
        BackgroundTaskManager::new(mpsc::unbounded_channel().0, mpsc::unbounded_channel().0);
    let mut first = manager.foreground_call("session", "a");
    let mut second = manager.foreground_call("session", "b");
    let mut other = manager.foreground_call("other", "a");
    manager.request_handoff("session", "a");
    tokio::time::timeout(Duration::from_secs(1), first.requested())
        .await
        .unwrap();
    tokio::select! {
        biased;
        () = second.requested() => panic!("指定编号的请求不能影响其他调用"),
        () = std::future::ready(()) => {},
    }
    manager.request_handoff("session", "");
    tokio::time::timeout(Duration::from_secs(1), second.requested())
        .await
        .unwrap();
    drop(first);
    let mut next = manager.foreground_call("session", "a");
    tokio::select! {
        biased;
        () = next.requested() => panic!("新调用不能继承旧请求"),
        () = other.requested() => panic!("其他会话不能收到移交请求"),
        () = std::future::ready(()) => {},
    }
    drop((next, second, other));
    assert!(manager.inner.lock().unwrap().foreground.is_empty());
}

/// 【后台托管】【检索终态】验证主动停止释放检索且不唤醒会话，失败时仅通知原会话一次。
#[tokio::test]
async fn handoff_keeps_search_until_stopped_or_failed() {
    for stop in [true, false] {
        let (events, mut updates) = mpsc::unbounded_channel();
        let (completion, mut notices) = mpsc::unbounded_channel();
        let manager = BackgroundTaskManager::new(events, completion);
        let (release, blocked) = oneshot::channel::<()>();
        let (cancel, cancel_rx) = watch::channel(false);
        let (_steer, steer_rx) = watch::channel(0);
        let request = manager.clone();
        let search = Box::pin(async move {
            request.request_handoff("s", "call");
            let _ = blocked.await;
            ToolOutput::err_text("模拟检索失败")
        });
        let output = manager
            .wait_search(
                "s",
                "call",
                &GrepTool,
                serde_json::json!({"pattern":"abc"}),
                PathBuf::new(),
                cancel_rx,
                UserSteerSignal::new(steer_rx, false),
                search,
            )
            .await;
        assert!(output.keep_open && output.display_output.contains("bg-1"));
        cancel.send_replace(true);
        assert!(manager.stop_task("other", "bg-1").await.is_err());
        let expected = if stop {
            assert!(
                manager
                    .stop_task("s", "bg-1")
                    .await
                    .unwrap()
                    .contains("stopped")
            );
            assert!(release.is_closed());
            "cancelled"
        } else {
            release.send(()).unwrap();
            let notice = tokio::time::timeout(Duration::from_secs(1), notices.recv())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(notice.session_id, "s");
            assert!(notice.status.is_failure() && notice.tail_output.contains("模拟检索失败"));
            "failed"
        };
        for expected in ["in_progress", expected] {
            assert!(matches!(updates.try_recv(), Ok(AcpEvent::Update {
                session_id, update: SessionUpdate::ToolCallUpdate { call_id, status: Some(status), .. }
            }) if session_id == "s" && call_id == "call" && status == expected));
        }
        assert!(notices.try_recv().is_err() && updates.try_recv().is_err());
    }
}
