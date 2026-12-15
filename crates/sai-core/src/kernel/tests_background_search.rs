use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use tokio::sync::{mpsc, oneshot, watch};

use super::agent::hooks::ExecutionMode;
use super::ai::{ContentBlock, LlmMessage};
use super::tests_e2e_helpers::{ScriptedLlm, recv_event, temp_workspace};
use super::tools::BoxFuture;
use super::tools::web::{
    WebConfig, WebProviderError, WebProviderRegistry, WebRuntime, WebSearchItem, WebSearchProvider,
    WebSearchRequest, WebSearchResponse,
};
use super::{BuiltinBackend, BuiltinLaunchConfig};
use crate::acp::{AcpCommand, AcpEvent, SessionUpdate};

struct BlockingSearch(mpsc::UnboundedSender<oneshot::Sender<String>>);

impl WebSearchProvider for BlockingSearch {
    /// 返回测试供应商标识
    fn id(&self) -> &str {
        "mock"
    }

    /// 返回供应商显示名称
    fn display_name(&self) -> &str {
        self.id()
    }

    /// 每个请求独立等待测试端提供标题，再返回与原查询对应的结果
    fn search<'a>(
        &'a self,
        req: &'a WebSearchRequest,
        _cancel: watch::Receiver<bool>,
    ) -> BoxFuture<'a, Result<WebSearchResponse, WebProviderError>> {
        Box::pin(async move {
            let (reply, result) = oneshot::channel();
            self.0.send(reply).unwrap();
            Ok(WebSearchResponse {
                provider: self.id().into(),
                query: req.query.clone(),
                results: vec![WebSearchItem {
                    title: result.await.unwrap(),
                    url: "https://example.org/search".into(),
                    snippet: req.query.clone(),
                    summary: None,
                    content: None,
                    site_name: None,
                    published_at: None,
                    score: None,
                    authority: None,
                }],
            })
        })
    }
}

/// 验证手动转后台沿用原搜索请求，前台先结束，结果再唤醒模型
#[tokio::test]
async fn background_running_web_search_resumes_once_and_wakes_session() {
    const CALL: &str = "call_search";
    const RESULT: &str = "BG_SEARCH_HIT_42";
    let (tx, mut requests) = mpsc::unbounded_channel();
    let mut registry =
        WebProviderRegistry::from_config(WebConfig::default(), None, Default::default());
    registry.register_search_provider(Arc::new(BlockingSearch(tx)));
    let launch = BuiltinLaunchConfig {
        ephemeral: true,
        default_mode: Some(ExecutionMode::Yolo),
        web_runtime: Some(Arc::new(WebRuntime::from_registry(registry))),
        ..Default::default()
    };
    let mut args = json!({"query": "tokio select", "count": 3, "provider": "mock"});
    let llm = Arc::new(ScriptedLlm::new(vec![
        ScriptedLlm::tool_call_reply(CALL, "web_search", args.clone()),
        ScriptedLlm::text_reply("搜索已转入后台"),
        ScriptedLlm::text_reply("已收到搜索结果"),
    ]));
    let ws = temp_workspace("background-search");
    let cwd = ws.to_string_lossy().into_owned();
    let (events, mut rx) = mpsc::unbounded_channel();
    let backend =
        BuiltinBackend::spawn_with_client(cwd.clone(), vec![], launch, llm.clone(), events);
    backend.send(AcpCommand::NewSession { cwd });
    let session_id = loop {
        if let AcpEvent::SessionReady { session_id, .. } = recv_event(&mut rx).await {
            break session_id;
        }
    };
    backend.send(AcpCommand::Prompt {
        prompt_id: 1,
        session_id: session_id.clone(),
        text: "搜索 tokio select".into(),
        images: vec![],
    });

    // 1. 供应商已收到请求，保留响应通道直到前台回合结束
    let reply = tokio::time::timeout(Duration::from_secs(5), requests.recv())
        .await
        .expect("供应商未收到搜索请求")
        .unwrap();
    backend.send(AcpCommand::SetConfigOption {
        session_id,
        config_id: "__background_tool__".into(),
        value: String::new(),
    });

    // 2. 原卡片先更新后台标记，模型随后回复，搜索仍未完成
    args["background"] = json!(true);
    let mut background = false;
    let mut text = String::new();
    loop {
        match recv_event(&mut rx).await {
            AcpEvent::Update {
                update:
                    SessionUpdate::ToolCallUpdate {
                        call_id,
                        status: Some(status),
                        raw_input,
                        ..
                    },
                ..
            } if call_id == CALL => {
                assert_eq!(status, "in_progress");
                background |= raw_input.as_ref() == Some(&args);
            }
            AcpEvent::Update {
                update: SessionUpdate::AgentMessageChunk(chunk),
                ..
            } => {
                assert!(background, "前台回复前应更新原工具卡及完整参数");
                text.push_str(&chunk);
            }
            AcpEvent::PromptFinished {
                prompt_id: 1,
                stop_reason,
                ..
            } => {
                assert_eq!(stop_reason, "end_turn");
                break;
            }
            _ => {}
        }
    }
    assert_eq!(text, "搜索已转入后台");
    assert_eq!(llm.seen_contexts.lock().unwrap().len(), 2);

    // 3. 仅释放原请求，核对完成事件和自动唤醒时模型实际收到的内容
    reply.send(RESULT.into()).expect("原搜索请求已取消");
    let mut completed = false;
    text.clear();
    while !completed || text != "已收到搜索结果" {
        match recv_event(&mut rx).await {
            AcpEvent::Update {
                update:
                    SessionUpdate::ToolCallUpdate {
                        call_id,
                        status: Some(status),
                        output,
                        ..
                    },
                ..
            } if call_id == CALL && status == "completed" => {
                assert!(output.unwrap().contains(RESULT));
                completed = true;
            }
            AcpEvent::Update {
                update: SessionUpdate::AgentMessageChunk(chunk),
                ..
            } => text.push_str(&chunk),
            _ => {}
        }
    }
    backend.shutdown().await;
    let _ = std::fs::remove_dir_all(ws);
    assert!(requests.try_recv().is_err(), "转后台不应再次发起搜索");
    let contexts = llm.seen_contexts.lock().unwrap();
    assert_eq!(contexts.len(), 3);
    assert!(
        contexts[2].messages.iter().any(|message| matches!(
            message, LlmMessage::User { content, .. } if content.iter().any(|block|
                matches!(block, ContentBlock::Text { text } if text.contains(RESULT)))
        )),
        "自动唤醒消息应包含搜索结果"
    );
}
