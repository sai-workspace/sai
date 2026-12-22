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
                FREEHAND_TOOL_NAME,
                json!({"ops":[{"op":"drop","ids":["1"]}]}),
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
