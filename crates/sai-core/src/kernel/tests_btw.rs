//! 【内置内核】【/btw 旁路追问回归测试】验证：
//! 1. `/btw` 复用当前会话冻结系统提示词、工具前缀、消息上下文与 `session_id` 缓存键，且绝不写入主会话树；
//! 2. 主回合正在执行期间发起 `/btw` 可并发流式返回，且 `CancelBtw` 仅取消旁路请求而不干扰主回合；
//! 3. 若模型在 `/btw` 中试图发起工具调用且正文为空，内核禁止执行工具并自动无工具压平重试一次。

use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::json;
use tokio::sync::{Notify, mpsc, watch};

use crate::acp::{AcpCommand, AcpEvent};
use crate::kernel::ai::{
    AssistantMessage, ContentBlock, LlmClient, LlmContext, LlmUsage, ModelSpec, StopReason,
    StreamDelta, StreamFuture, StreamOptions,
};
use crate::kernel::tests_e2e_helpers::{ScriptedLlm, recv_event};
use crate::kernel::{BuiltinBackend, BuiltinLaunchConfig};

/// 测试辅助：等待内核握手并创建一个临时会话，返回会话 ID。
async fn start_ephemeral_session(
    llm: Arc<dyn LlmClient>,
    freehand: bool,
) -> (BuiltinBackend, mpsc::UnboundedReceiver<AcpEvent>, String) {
    let tmp = std::env::temp_dir().join(format!(
        "sai-btw-test-{}",
        crate::kernel::session::generate_entry_id()
    ));
    let _ = std::fs::create_dir_all(&tmp);
    let (tx, mut rx) = mpsc::unbounded_channel();
    let launch = BuiltinLaunchConfig {
        ephemeral: true,
        freehand: Some(super::session::freehand::ContextFreehandConfig {
            enabled: freehand,
            auto_compact: false,
        }),
        ..BuiltinLaunchConfig::default()
    };
    let backend = BuiltinBackend::spawn_with_client(
        tmp.to_string_lossy().into_owned(),
        Vec::new(),
        launch,
        llm,
        tx,
    );
    let _ = recv_event(&mut rx).await; // Initialized
    backend.send(AcpCommand::NewSession {
        cwd: tmp.to_string_lossy().into_owned(),
    });
    let sid = loop {
        match recv_event(&mut rx).await {
            AcpEvent::SessionReady { session_id, .. } => break session_id,
            _ => continue,
        }
    };
    (backend, rx, sid)
}

#[tokio::test]
async fn btw_reuses_cache_prefix_without_mutating_main_session_history() {
    let llm = Arc::new(ScriptedLlm::new(vec![
        ScriptedLlm::text_reply("主回合第 1 轮答复：核心入口在 adapter.rs"),
        ScriptedLlm::text_reply("旁路答复：因为 adapter.rs 负责非阻塞事件循环。"),
        ScriptedLlm::text_reply("主回合第 2 轮答复：收到。"),
    ]));
    let (backend, mut rx, sid) = start_ephemeral_session(llm.clone(), true).await;

    // 1. 先运行第 1 轮主对话，确立冻结系统提示词与历史上下文
    backend.send(AcpCommand::Prompt {
        prompt_id: 1,
        session_id: sid.clone(),
        text: "请先介绍核心入口".into(),
        images: Vec::new(),
    });
    loop {
        if matches!(
            recv_event(&mut rx).await,
            AcpEvent::PromptFinished { prompt_id: 1, .. }
        ) {
            break;
        }
    }

    // 2. 发起 /btw 旁路追问并收集流式增量与结束事件
    backend.send(AcpCommand::AskBtw {
        btw_id: 42,
        session_id: sid.clone(),
        question: "为什么放在 adapter.rs？".into(),
    });
    let mut btw_text = String::new();
    let btw_usage_present = loop {
        match recv_event(&mut rx).await {
            AcpEvent::BtwDelta {
                btw_id: 42,
                text,
                is_thought: false,
                ..
            } => btw_text.push_str(&text),
            AcpEvent::BtwFinished {
                btw_id: 42,
                usage,
                error,
                cancelled,
                ..
            } => {
                assert!(error.is_none(), "旁路追问不应失败: {error:?}");
                assert!(!cancelled);
                break usage.is_some();
            }
            _ => {}
        }
    };
    assert!(btw_text.contains("adapter.rs"));
    assert!(btw_usage_present);

    // 3. 发起第 2 轮主对话，校验主历史完全不包含 /btw 的问题与回答
    backend.send(AcpCommand::Prompt {
        prompt_id: 2,
        session_id: sid.clone(),
        text: "继续下一步".into(),
        images: Vec::new(),
    });
    loop {
        if matches!(
            recv_event(&mut rx).await,
            AcpEvent::PromptFinished { prompt_id: 2, .. }
        ) {
            break;
        }
    }

    {
        let contexts = llm.seen_contexts.lock().unwrap();
        let options = llm.seen_options.lock().unwrap();
        assert_eq!(
            contexts.len(),
            3,
            "应精确发起 3 次 LLM 调用（主1 + 旁路 + 主2）"
        );

        // 3.1 旁路调用与第 1 轮主调用共享相同冻结系统提示词、工具列表与 session_id 缓存键
        assert_eq!(contexts[0].system_prompt, contexts[1].system_prompt);
        assert_eq!(
            serde_json::to_value(&contexts[0].tools).unwrap(),
            serde_json::to_value(&contexts[1].tools).unwrap()
        );
        assert!(
            serde_json::to_string(&contexts[0].messages)
                .unwrap()
                .contains("[ctx:1]")
        );
        assert!(contexts[1].messages.starts_with(&contexts[0].messages));
        assert!(
            contexts[2]
                .messages
                .starts_with(&contexts[1].messages[..contexts[1].messages.len() - 1])
        );
        assert_eq!(options[0].session_id, options[1].session_id);

        // 3.2 第 2 轮主调用上下文中严禁混入旁路提问或旁路回复
        let turn2_serialized = serde_json::to_string(&contexts[2].messages).unwrap();
        assert!(
            !turn2_serialized.contains("btw-side-question")
                && !turn2_serialized.contains("为什么放在 adapter.rs")
                && !turn2_serialized.contains("旁路答复"),
            "/btw 内容不得污染主会话上下文: {turn2_serialized}"
        );
    }

    backend.shutdown().await;
}

#[tokio::test]
async fn btw_falls_back_to_tool_free_plain_reply_when_model_tries_tool_call() {
    let llm = Arc::new(ScriptedLlm::new(vec![
        ScriptedLlm::text_reply("主回合已记录背景信息。"),
        ScriptedLlm::tool_call_reply("call-btw-1", "read", json!({ "path": "Cargo.toml" })),
        ScriptedLlm::text_reply("无工具兜底答复：直接根据已有上下文回答完成。"),
    ]));
    let (backend, mut rx, sid) = start_ephemeral_session(llm.clone(), false).await;

    backend.send(AcpCommand::Prompt {
        prompt_id: 1,
        session_id: sid.clone(),
        text: "记录一下上下文".into(),
        images: Vec::new(),
    });
    loop {
        if matches!(
            recv_event(&mut rx).await,
            AcpEvent::PromptFinished { prompt_id: 1, .. }
        ) {
            break;
        }
    }

    backend.send(AcpCommand::AskBtw {
        btw_id: 7,
        session_id: sid.clone(),
        question: "请仅用已有信息总结".into(),
    });
    let mut answer = String::new();
    loop {
        match recv_event(&mut rx).await {
            AcpEvent::BtwDelta {
                btw_id: 7,
                text,
                is_thought: false,
                ..
            } => answer.push_str(&text),
            AcpEvent::BtwFinished {
                btw_id: 7, error, ..
            } => {
                assert!(error.is_none(), "无工具兜底重试应成功: {error:?}");
                break;
            }
            _ => {}
        }
    }
    assert!(answer.contains("无工具兜底答复"));

    {
        let contexts = llm.seen_contexts.lock().unwrap();
        assert_eq!(contexts.len(), 3);
        assert!(
            contexts[2].tools.is_empty(),
            "模型首次尝试调用工具后，兜底重试必须清空工具暴露面"
        );
    }

    backend.shutdown().await;
}

/// 并发测试专用客户端：阻塞主回合直至手动放行，同时允许 `/btw` 并发完成或独立取消。
struct ConcurrentBtwLlm {
    main_started: Arc<Notify>,
    release_main: Arc<Notify>,
    btw_started: Arc<Notify>,
    hold_btw_until_cancel: bool,
    calls: Mutex<Vec<String>>,
}

impl LlmClient for ConcurrentBtwLlm {
    fn stream<'a>(
        &'a self,
        model: &'a ModelSpec,
        context: &'a LlmContext,
        _options: &'a StreamOptions,
        delta_tx: Option<mpsc::UnboundedSender<StreamDelta>>,
        mut cancel: watch::Receiver<bool>,
    ) -> StreamFuture<'a> {
        let is_btw = context.messages.last().is_some_and(|m| {
            serde_json::to_string(m)
                .map(|s| s.contains("btw-side-question"))
                .unwrap_or(false)
        });
        self.calls
            .lock()
            .unwrap()
            .push(if is_btw { "btw" } else { "main" }.into());
        let model_c = model.clone();
        let main_started = Arc::clone(&self.main_started);
        let release_main = Arc::clone(&self.release_main);
        let btw_started = Arc::clone(&self.btw_started);
        let hold_btw = self.hold_btw_until_cancel;

        Box::pin(async move {
            if is_btw {
                btw_started.notify_one();
                if hold_btw {
                    let _ = cancel.wait_for(|v| *v).await;
                    return AssistantMessage::failure(&model_c, "cancelled".into(), true);
                }
                if let Some(tx) = delta_tx {
                    let _ = tx.send(StreamDelta::Text("并发旁路即时答复".into()));
                }
                return AssistantMessage {
                    content: vec![ContentBlock::Text {
                        text: "并发旁路即时答复".into(),
                    }],
                    api: model_c.api,
                    provider: model_c.provider.clone(),
                    model: model_c.id.clone(),
                    usage: LlmUsage::default(),
                    stop_reason: StopReason::Stop,
                    error_message: None,
                    timestamp: 2,
                };
            }

            main_started.notify_one();
            tokio::select! {
                _ = release_main.notified() => {
                    if let Some(tx) = delta_tx {
                        let _ = tx.send(StreamDelta::Text("主回合完成".into()));
                    }
                    AssistantMessage {
                        content: vec![ContentBlock::Text { text: "主回合完成".into() }],
                        api: model_c.api,
                        provider: model_c.provider.clone(),
                        model: model_c.id.clone(),
                        usage: LlmUsage::default(),
                        stop_reason: StopReason::Stop,
                        error_message: None,
                        timestamp: 3,
                    }
                }
                _ = cancel.wait_for(|v| *v) => {
                    AssistantMessage::failure(&model_c, "main cancelled".into(), true)
                }
            }
        })
    }
}

#[tokio::test]
async fn btw_runs_concurrently_during_busy_main_turn_and_cancels_independently() {
    let main_started = Arc::new(Notify::new());
    let release_main = Arc::new(Notify::new());
    let btw_started = Arc::new(Notify::new());
    let llm = Arc::new(ConcurrentBtwLlm {
        main_started: Arc::clone(&main_started),
        release_main: Arc::clone(&release_main),
        btw_started: Arc::clone(&btw_started),
        hold_btw_until_cancel: true,
        calls: Mutex::new(Vec::new()),
    });
    let (backend, mut rx, sid) = start_ephemeral_session(llm, false).await;

    // 1. 启动长耗时主回合并等待其进入流式请求
    backend.send(AcpCommand::Prompt {
        prompt_id: 1,
        session_id: sid.clone(),
        text: "执行耗时任务".into(),
        images: Vec::new(),
    });
    tokio::time::timeout(Duration::from_secs(3), main_started.notified())
        .await
        .expect("主回合应进入流式阶段");

    // 2. 主回合运行中并发发起 /btw，随后独立取消 /btw
    backend.send(AcpCommand::AskBtw {
        btw_id: 99,
        session_id: sid.clone(),
        question: "现在在做什么？".into(),
    });
    tokio::time::timeout(Duration::from_secs(3), btw_started.notified())
        .await
        .expect("/btw 应在主回合忙碌时立即并发启动");

    backend.send(AcpCommand::CancelBtw {
        btw_id: 99,
        session_id: sid.clone(),
    });

    let btw_cancelled = loop {
        if let AcpEvent::BtwFinished {
            btw_id: 99,
            cancelled,
            ..
        } = recv_event(&mut rx).await
        {
            break cancelled;
        }
    };
    assert!(btw_cancelled, "CancelBtw 应仅取消旁路请求");

    // 3. 放行主回合，确认主回合未被 CancelBtw 误伤且正常完成
    release_main.notify_one();
    loop {
        if let AcpEvent::PromptFinished {
            prompt_id: 1,
            stop_reason,
            ..
        } = recv_event(&mut rx).await
        {
            assert_eq!(stop_reason, "end_turn", "主回合应完整正常结束");
            break;
        }
    }

    backend.shutdown().await;
}
