//! 【上下文自管理】【末段回归】通过真实会话循环检查错误纠正、静默结算和带正文的交接。

use super::*;
use crate::kernel::session::{
    SessionEntryKind as Kind, freehand::ops::usage_totals, jsonl_store::JsonlSessionStore,
};

/// 【上下文自管理】【错误纠正】无参数，检查失败后能重试、成功后无额外请求，静默写入和普通答复各计费一次，无返回值。
#[tokio::test]
async fn retry_then_silent_drop_and_spoken_handoff_are_accounted_once() {
    let ws = temp_ws("final-write");
    let sessions = ws.join("sessions");
    let llm = Arc::new(ScriptedLlm::new(vec![
        ScriptedLlm::text("obsolete answer".repeat(200)),
        ScriptedLlm::tool(
            "invalid",
            FREEHAND_TOOL_NAME,
            json!({"ops":[{"op":"drop","ids":["999"]}]}),
        ),
        Box::new(|model, ctx| {
            assert!(matches!(ctx.messages.last(), Some(LlmMessage::ToolResult {
                tool_call_id, is_error: true, ..
            }) if tool_call_id == "invalid"));
            let wire = serde_json::to_string(&ctx.messages).unwrap();
            assert!(wire.contains("obsolete answer"));
            ScriptedLlm::tool(
                "manage",
                "invoke_tool",
                json!({"tool_name": FREEHAND_TOOL_NAME, "arguments": {"ops":[{"op":"drop","ids":["1"]}]}}),
            )(model, ctx)
        }),
        Box::new(|model, ctx| {
            // 1. 【上下文自管理】【下次请求】静默调用不消费可寻址编号，失败调用及结果仍满足协议配对
            let wire = serde_json::to_string(&ctx.messages).unwrap();
            assert!(wire.contains("[ctx:6]") && wire.contains("start handoff"));
            assert!(wire.contains("invalid") && !wire.contains("obsolete answer"));
            assert!(!wire.contains("\"manage\"") && !wire.contains("queued:"));
            let mut msg = ScriptedLlm::tool(
                "c_ho",
                FREEHAND_TOOL_NAME,
                json!({"ops":[{"op":"handoff","text":"finished review"}]}),
            )(model, ctx);
            msg.content.insert(
                0,
                ContentBlock::Text {
                    text: "verification complete".into(),
                },
            );
            msg.content.insert(
                0,
                ContentBlock::Thinking {
                    thinking: "signed".into(),
                    signature: Some("preserve-signature".into()),
                },
            );
            msg
        }),
    ]));
    let (tx, mut rx) = mpsc::unbounded_channel();
    let backend = BuiltinBackend::spawn_with_client(
        ws.display().to_string(),
        Vec::new(),
        BuiltinLaunchConfig {
            default_mode: Some(ExecutionMode::Yolo),
            models_path: Some(ws.join("models.json")),
            sessions_dir: Some(sessions.clone()),
            memories_dir: Some(ws.join("memories")),
            freehand: Some(ContextFreehandConfig {
                enabled: true,
                auto_compact: false,
            }),
            ..Default::default()
        },
        llm.clone(),
        tx,
    );
    backend.send(AcpCommand::NewSession {
        cwd: ws.display().to_string(),
    });
    let sid = wait_session_ready(&mut rx).await;
    run_prompt(&backend, &mut rx, &sid, 1, "obsolete question").await;
    assert!(
        run_prompt(&backend, &mut rx, &sid, 2, "remove old exchange")
            .await
            .is_empty()
    );
    assert_eq!(llm.steps.lock().unwrap().len(), 1);
    // 2. 【上下文自管理】【静默用量】失败和成功调用各算一次，缓存比例和总费用与原始模型用量一致
    let store = JsonlSessionStore::new(sessions);
    let (path, before) = store.load(&sid, None).unwrap();
    let totals = usage_totals(&before);
    assert_eq!(
        (totals.input, totals.cache_read, totals.output),
        (1800, 400, 140)
    );
    assert!((before.build_context().total_cost_usd - 0.008).abs() < 1e-8);
    assert!(before.stats_summary(None).contains("22.2%"));
    let bytes = std::fs::read(&path).unwrap();
    let before_text = std::str::from_utf8(&bytes).unwrap();
    assert!(!before_text.contains("\"manage\"") && !before_text.contains("queued:"));
    assert_eq!(
        run_prompt(&backend, &mut rx, &sid, 3, "start handoff").await,
        "verification complete"
    );
    assert!(llm.steps.lock().unwrap().is_empty());
    // 3. 【上下文自管理】【带正文交接】已落盘前缀不变，完整交接后保留工具前答复，签名和用量不重复
    let after_bytes = std::fs::read(&path).unwrap();
    assert!(after_bytes.starts_with(&bytes));
    let after = JsonlSessionStore::load_file(&path).unwrap();
    assert_eq!(usage_totals(&after).output, 190);
    assert!((after.build_context().total_cost_usd - 0.011).abs() < 1e-8);
    let model = serde_json::to_string(&after.model_messages()).unwrap();
    assert!(model.contains("finished review") && model.contains("preserve-signature"));
    assert!(model.contains("verification complete") && !model.contains("invalid"));
    assert!(!model.contains("c_ho") && !model.contains("handoff applied"));
    let replay = format!("{:?}", after.replay_updates());
    assert!(replay.contains("obsolete answer") && replay.contains("verification complete"));
    assert!(!replay.contains("c_ho") && !replay.contains("queued:"));
    assert_eq!(
        after.entries.iter().filter(|e| e.batch.is_some()).count(),
        2
    );
    assert!(after.entries.iter().any(|entry| matches!(&entry.kind,
        Kind::Message { message: LlmMessage::Assistant(msg) }
            if msg.stop_reason == StopReason::Stop && msg.joined_text() == "verification complete")));
    backend.send(AcpCommand::Shutdown);
    std::fs::remove_dir_all(ws).unwrap();
}

/// 【上下文自管理】【并发写入】无参数，验证磁盘分支前进后拒绝旧批次，回合指标仍上报但不沿旧分支落盘，无返回值。
#[tokio::test]
async fn stale_commit_does_not_rewind_disk_when_the_turn_reports_metrics() {
    use crate::kernel::tests_freehand::user_msg;
    let ws = temp_ws("concurrent-commit");
    let sessions = ws.join("sessions");
    let other = JsonlSessionStore::new(sessions.clone());
    let llm = Arc::new(ScriptedLlm::new(vec![
        ScriptedLlm::text("first result".repeat(100)),
        Box::new(move |model, ctx| {
            // 1. 【上下文自管理】【并发写入】模型生成请求期间，另一写入者先追加消息
            let sid = &other.list(None)[0].session_id;
            let (path, mut disk) = other.load(sid, None).unwrap();
            let newer = disk.append_model_message(user_msg("external update"), true, None);
            other.append(&path, &newer).unwrap();
            ScriptedLlm::tool(
                "manage",
                FREEHAND_TOOL_NAME,
                json!({"ops":[{"op":"drop","ids":["1"]}]}),
            )(model, ctx)
        }),
    ]));
    let (tx, mut rx) = mpsc::unbounded_channel();
    let backend = BuiltinBackend::spawn_with_client(
        ws.display().to_string(),
        Vec::new(),
        BuiltinLaunchConfig {
            default_mode: Some(ExecutionMode::Yolo),
            models_path: Some(ws.join("models.json")),
            sessions_dir: Some(sessions.clone()),
            memories_dir: Some(ws.join("memories")),
            freehand: Some(ContextFreehandConfig {
                enabled: true,
                auto_compact: false,
            }),
            ..Default::default()
        },
        llm,
        tx,
    );
    backend.send(AcpCommand::NewSession {
        cwd: ws.display().to_string(),
    });
    let sid = wait_session_ready(&mut rx).await;
    run_prompt(&backend, &mut rx, &sid, 1, "first").await;
    backend.send(AcpCommand::Prompt {
        prompt_id: 2,
        session_id: sid.clone(),
        text: "drop first".into(),
        images: vec![],
    });
    // 2. 【上下文自管理】【错误结算】批次失败需要明确报告，不能继续生成或写入已经失效的父链
    let mut conflict = false;
    let mut metrics = false;
    loop {
        match tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .unwrap()
            .unwrap()
        {
            AcpEvent::Error(e) => conflict |= e.contains("persistence_error"),
            AcpEvent::Update {
                update: SessionUpdate::TurnMetrics(m),
                ..
            } => metrics |= m.stop_reason == "error",
            AcpEvent::PromptFinished {
                prompt_id: 2,
                stop_reason,
                ..
            } => {
                assert_eq!(stop_reason, "error");
                break;
            }
            _ => {}
        }
    }
    assert!(conflict && metrics);
    let (_, disk) = JsonlSessionStore::new(sessions).load(&sid, None).unwrap();
    assert_eq!(
        disk.build_context().messages.last(),
        Some(&user_msg("external update"))
    );
    assert!(disk.entries.iter().all(|e| e.batch.is_none()));
    backend.send(AcpCommand::Shutdown);
    std::fs::remove_dir_all(ws).unwrap();
}

/// 【上下文自管理】【回合队列】无参数，校验压缩完成后仅处理已有后续输入，取消到达时不会留下孤立调用，无返回值。
#[tokio::test]
async fn completion_drains_followups_and_cancellation_discards_pending_writes() {
    use crate::kernel::agent::{
        BuiltinSession, QueuedPromptEntry, TurnQueues, loop_runner::run_agent_turn,
    };
    use crate::kernel::ai::{ThinkingLevel, WireApi};
    use crate::kernel::tests_freehand::user_msg;
    use crate::kernel::tests_freehand_compaction::test_runtime;
    use crate::kernel::tests_freehand_ranges::history;
    use crate::kernel::tests_prefix_cache_helpers::make_model;
    for cancelled in [false, true] {
        let ws = temp_ws("settlement");
        let (cancel_tx, cancel) = watch::channel(false);
        let mut runtime = test_runtime(&ws);
        let queues = Arc::new(TurnQueues::default());
        let (tx, mut rx) = mpsc::unbounded_channel();
        runtime.event_tx = tx;
        let mut steps: Vec<StepFn> = vec![Box::new(move |model, ctx| {
            if cancelled {
                cancel_tx.send(true).unwrap();
            }
            ScriptedLlm::tool(
                "manage",
                FREEHAND_TOOL_NAME,
                json!({"ops":[{"op":"shorten","ids":["2"],"text":"done"}]}),
            )(model, ctx)
        })];
        if !cancelled {
            queues.push_follow_up(QueuedPromptEntry {
                prompt_id: 2,
                message: user_msg("queued work"),
            });
            steps.push(Box::new(|model, ctx| {
                let wire = serde_json::to_string(&ctx.messages).unwrap();
                assert!(wire.contains("queued work") && !wire.contains("one_response"));
                assert!(!wire.contains("queued:") && !wire.contains("\"manage\""));
                ScriptedLlm::text("followup answer")(model, ctx)
            }));
        }
        // 1. 【上下文自管理】【结算入口】直接驱动主循环，避免依靠延时猜测取消时机
        let llm = Arc::new(ScriptedLlm::new(steps));
        runtime.llm = llm.clone();
        let model = make_model(
            "anthropic",
            "claude",
            WireApi::AnthropicMessages,
            "https://example.invalid",
        );
        let mut session = BuiltinSession::with_mode(
            history(),
            None,
            ws.display().to_string(),
            model,
            ThinkingLevel::Off,
            ExecutionMode::Yolo,
        );
        session.set_freehand(
            ContextFreehandConfig {
                enabled: true,
                auto_compact: false,
            },
            &runtime.tools,
        );
        let session = Arc::new(tokio::sync::Mutex::new(session));
        run_agent_turn(
            runtime,
            session.clone(),
            QueuedPromptEntry {
                prompt_id: 1,
                message: user_msg("edit history"),
            },
            queues,
            cancel,
        )
        .await;
        // 2. 【上下文自管理】【配对检查】两个分支都不保留管理调用，只有正常提交产生编辑
        let guard = session.lock().await;
        let tree = &guard.tree;
        let wire = serde_json::to_string(&tree.model_messages()).unwrap();
        assert!(!wire.contains("\"manage\"") && !wire.contains("queued:"));
        assert_eq!(
            tree.entries.iter().any(|entry| entry.batch.is_some()),
            !cancelled
        );
        assert!(llm.steps.lock().unwrap().is_empty());
        let mut finished = Vec::new();
        while let Ok(event) = rx.try_recv() {
            if let AcpEvent::PromptFinished {
                prompt_id,
                stop_reason,
                ..
            } = event
            {
                assert_eq!(
                    stop_reason,
                    if cancelled { "cancelled" } else { "end_turn" }
                );
                finished.push(prompt_id);
            }
        }
        assert_eq!(finished, if cancelled { vec![1] } else { vec![1, 2] });
        std::fs::remove_dir_all(ws).unwrap();
    }
}
