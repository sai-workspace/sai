//! 【子任务】【请求间回报】检查父模型实际收到的工具结果和子任务回报。

use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use tokio::sync::mpsc;

use super::ai::{ContentBlock, LlmMessage};
use super::tests_e2e_helpers::{ScriptedLlm, recv_event, temp_workspace};
use super::{BuiltinBackend, BuiltinLaunchConfig};
use crate::acp::{AcpCommand, AcpEvent};
use crate::worker::WorkerRpcRequest;
use crate::worker::runtime::tests::fake_backend_factory;
use crate::worker::runtime::{WorkerRuntimeConfig, WorkerRuntimeEvent, WorkerRuntimeHandle};

/// 【子任务】【请求时序】父模型等待工具期间完成子任务，验证下一次请求中工具结果在前且只有一条回报。
#[tokio::test]
async fn worker_reply_is_in_second_request_after_tool_result() {
    // 1. 用工具交互阻塞父回合，不依赖定时等待
    let ws = temp_workspace("worker-reply");
    let cwd = ws.to_string_lossy().into_owned();
    let llm = Arc::new(ScriptedLlm::new(vec![
        ScriptedLlm::tool_call_reply(
            "ask",
            "ask_user",
            json!({
                "questions": [{"question": "是否继续?", "options": ["继续", "暂停"]}]
            }),
        ),
        ScriptedLlm::text_reply("已收到工具结果和回报"),
    ]));
    let (done_tx, mut done_rx) = mpsc::unbounded_channel();
    let workers = WorkerRuntimeHandle::spawn(WorkerRuntimeConfig {
        runs_root: Some(ws.join("runs")),
        backend_factory: Some(fake_backend_factory(false)),
        on_event: Some(Arc::new(move |event| {
            if let WorkerRuntimeEvent::TurnFinished {
                parent_session_id, ..
            } = event
            {
                let _ = done_tx.send(parent_session_id);
            }
        })),
        ..Default::default()
    });
    let (tx, mut events) = mpsc::unbounded_channel();
    let backend = BuiltinBackend::spawn_with_client(
        cwd.clone(),
        Vec::new(),
        BuiltinLaunchConfig {
            ephemeral: true,
            worker_bridge: Some(Arc::new(workers.clone())),
            ..Default::default()
        },
        llm.clone(),
        tx,
    );
    backend.send(AcpCommand::NewSession { cwd: cwd.clone() });
    let sid = loop {
        if let AcpEvent::SessionReady { session_id, .. } = recv_event(&mut events).await {
            break session_id;
        }
    };
    backend.send(AcpCommand::Prompt {
        prompt_id: 1,
        session_id: sid.clone(),
        text: "检查进度".into(),
        images: Vec::new(),
    });
    let rpc_id = loop {
        match recv_event(&mut events).await {
            AcpEvent::ElicitationRequested(req) => break req.rpc_id,
            AcpEvent::PromptFinished { .. } => panic!("父回合提前结束"),
            _ => {}
        }
    };

    // 2. 等待共享运行时完成回报投递，再让父工具返回
    workers
        .dispatch_rpc(WorkerRpcRequest::Spawn {
            cwd,
            acp: Some("builtin".into()),
            model: None,
            effort: None,
            mode: None,
            name: Some("child".into()),
            role: None,
            group: None,
            prompt: Some("子任务结果标记".into()),
            permission: None,
            readonly: true,
            scope: None,
            timeout_secs: Some(5),
            worktree: false,
            oneshot: true,
            wait: false,
            parent_session_id: Some(sid.clone()),
            depth: 0,
        })
        .await;
    let parent = tokio::time::timeout(Duration::from_secs(5), done_rx.recv())
        .await
        .unwrap();
    assert_eq!(parent, Some(sid));
    assert_eq!(llm.seen_contexts.lock().unwrap().len(), 1);
    backend.send(AcpCommand::AnswerElicitation {
        rpc_id,
        action: "accept".into(),
        content: Some(json!({"q0": "继续"})),
    });
    loop {
        if let AcpEvent::PromptFinished { prompt_id, .. } = recv_event(&mut events).await {
            assert_eq!(prompt_id, 1);
            break;
        }
    }
    backend.shutdown().await;
    workers.shutdown_all();

    // 3. 验证同一回合的第二次请求同时含有两项结果，且不产生额外请求
    let seen = llm.seen_contexts.lock().unwrap();
    assert_eq!(seen.len(), 2);
    let messages = &seen[1].messages;
    let result = messages.iter().position(|message| matches!(message,
        LlmMessage::ToolResult { tool_call_id, content, .. } if tool_call_id == "ask" &&
        content.iter().any(|block| matches!(block, ContentBlock::Text { text } if text.contains("继续")))
    )).expect("父工具结果缺失");
    let mut replies = messages.iter().enumerate().filter(|(_, message)| matches!(message,
        LlmMessage::User { content, .. } if content.iter().any(|block| matches!(block,
            ContentBlock::Text { text } if text.contains("<worker-event") && text.contains("子任务结果标记")))
    ));
    assert!(replies.next().expect("第二次请求缺少子任务回报").0 > result);
    assert!(replies.next().is_none());
    let _ = std::fs::remove_dir_all(ws);
}
