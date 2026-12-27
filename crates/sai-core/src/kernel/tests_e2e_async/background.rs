//! 【后台任务】【端到端测试】验证异步命令的实时状态、模型唤醒与历史回放。

use super::*;

/// 【后台任务】【命令完成】验证后台命令在实时与重载会话中均更新工具卡，无参数和返回值。
#[tokio::test]
async fn auto_background_long_bash_notifies_ui_and_wakes_idle_session_on_completion() {
    use crate::kernel::agent::hooks::ExecutionMode;

    let ws = temp_workspace("auto-bg-e2e");
    let sessions_dir = temp_workspace("auto-bg-sessions");
    let long_cmd = if cfg!(windows) {
        "Write-Output 'STEP_1'; Start-Sleep -Milliseconds 700; Write-Output 'BG_AUTO_DONE_42'"
    } else {
        "echo STEP_1; sleep 0.7; echo BG_AUTO_DONE_42"
    };

    let llm = Arc::new(ScriptedLlm::new(vec![
        // 1. 首轮调用 bash 并设置较短的 wait_seconds，触发自动转后台（不强杀）
        ScriptedLlm::tool_call_reply(
            "call_auto_bg",
            "bash",
            json!({
                "command": long_cmd,
                "wait_seconds": 0.1
            }),
        ),
        // 2. 拿到 task_id 后先正常回复用户并结束主回合
        ScriptedLlm::text_reply("长任务已转入后台，完成后会自动汇报。"),
        // 3. 后台任务结束后被内核自动唤醒，生成最终异步汇报
        ScriptedLlm::text_reply("后台任务已完成，捕获到 BG_AUTO_DONE_42。"),
    ]));

    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
    let launch = BuiltinLaunchConfig {
        default_mode: Some(ExecutionMode::Yolo),
        sessions_dir: Some(sessions_dir.clone()),
        ..BuiltinLaunchConfig::default()
    };
    let backend = BuiltinBackend::spawn_with_client(
        ws.to_string_lossy().into_owned(),
        Vec::new(),
        launch,
        llm.clone(),
        ev_tx,
    );

    let _ = recv_event(&mut ev_rx).await;
    backend.send(AcpCommand::NewSession {
        cwd: ws.to_string_lossy().into_owned(),
    });
    let sid = loop {
        if let AcpEvent::SessionReady { session_id, .. } = recv_event(&mut ev_rx).await {
            break session_id;
        }
    };

    backend.send(AcpCommand::Prompt {
        prompt_id: 301,
        session_id: sid.clone(),
        text: "帮我运行一个耗时构建任务".into(),
        images: Vec::new(),
    });

    // 等待主回合结束，确认期间 call_auto_bg 保持 in_progress 而未被过早标记 completed
    let mut ended_early = false;
    loop {
        match recv_event(&mut ev_rx).await {
            AcpEvent::Update {
                update:
                    SessionUpdate::ToolCallUpdate {
                        call_id,
                        status: Some(st),
                        ..
                    },
                ..
            } if call_id == "call_auto_bg" && st == "completed" => {
                ended_early = true;
            }
            AcpEvent::PromptFinished { prompt_id: 301, .. } => break,
            _ => {}
        }
    }
    assert!(
        !ended_early,
        "转入后台的 bash 在主回合结束前不应被提前标记为 completed"
    );

    // 继续等待后台命令自然完成：应先后收到终态 ToolCallUpdate 与异步唤醒回复，且不发出 PromptFinished(0)
    let mut live_output = None;
    let mut wakeup_reply = String::new();
    let mut saw_zero_prompt_finished = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
    while tokio::time::Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_millis(500), ev_rx.recv()).await {
            Ok(Some(AcpEvent::Update {
                update:
                    SessionUpdate::ToolCallUpdate {
                        call_id,
                        status: Some(st),
                        output,
                        ..
                    },
                ..
            })) if call_id == "call_auto_bg" && st == "completed" => {
                assert!(
                    output.as_deref().unwrap_or("").contains("BG_AUTO_DONE_42"),
                    "终态更新应包含后台任务最终输出: {output:?}"
                );
                live_output = output;
            }
            Ok(Some(AcpEvent::Update {
                update: SessionUpdate::AgentMessageChunk(chunk),
                ..
            })) => {
                wakeup_reply.push_str(&chunk);
                if live_output.is_some() && wakeup_reply.contains("BG_AUTO_DONE_42") {
                    break;
                }
            }
            Ok(Some(AcpEvent::PromptFinished { prompt_id: 0, .. })) => {
                saw_zero_prompt_finished = true;
            }
            _ => {}
        }
    }

    assert!(
        live_output.is_some(),
        "后台任务结束后必须向前端推送终态 ToolCallUpdate"
    );
    assert!(
        wakeup_reply.contains("BG_AUTO_DONE_42"),
        "空闲会话应被自动唤醒并回复结果，实际收到: {wakeup_reply}"
    );
    assert!(
        !saw_zero_prompt_finished,
        "内部异步唤醒回合不应发送 prompt_id=0 的 PromptFinished"
    );

    {
        let contexts = llm.seen_contexts.lock().unwrap();
        assert_eq!(
            contexts.len(),
            3,
            "应包含初始、转后台后回复、完成后唤醒共 3 次 LLM 调用"
        );
        let last_ctx = contexts.last().unwrap();
        // 3. 【后台任务】【模型请求】真实唤醒沿用任务来源，通知进入系统角色，输出仅作为工具结果
        assert_wakeup_body(last_ctx);
    }

    backend.shutdown().await;
    // 4. 【后台任务】【历史回放】从磁盘恢复同一会话，通知仅用于唤醒模型，结果归入原命令
    let store = crate::kernel::session::jsonl_store::JsonlSessionStore::new(sessions_dir.clone());
    let (_, tree) = store.load(&sid, None).unwrap();
    use crate::kernel::session::PromptSource;
    let sources: Vec<_> = tree
        .entries
        .iter()
        .filter_map(|entry| entry.prompt_source.as_ref())
        .collect();
    assert!(
        matches!(sources.as_slice(), [PromptSource::User, PromptSource::Background { call_id, name }] if call_id == "call_auto_bg" && name == "bash")
    );
    assert_wakeup_body(&crate::kernel::ai::LlmContext {
        system_prompt: String::new(),
        messages: tree.model_messages(),
        tools: vec![],
    });
    let replay = tree.replay_updates();
    let users: Vec<_> = replay
        .iter()
        .filter_map(|update| match update {
            SessionUpdate::UserMessageChunk { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        users,
        ["帮我运行一个耗时构建任务"],
        "后台通知不能以用户消息回放"
    );
    let cards: Vec<_> = replay
        .iter()
        .filter_map(|update| match update {
            SessionUpdate::ToolCall {
                call_id,
                status,
                output,
                ..
            } if call_id == "call_auto_bg" => Some((status.as_str(), output.as_deref())),
            _ => None,
        })
        .collect();
    assert_eq!(
        cards,
        [("completed", live_output.as_deref())],
        "重载后应仅保留一张与实时终态一致的命令卡"
    );
    let _ = std::fs::remove_dir_all(&ws);
    let _ = std::fs::remove_dir_all(&sessions_dir);
}

/// 【后台任务】【请求断言】验证上下文 context 中的真实完成通知与输出分开传送，无返回值。
fn assert_wakeup_body(context: &crate::kernel::ai::LlmContext) {
    use crate::kernel::ai::{WireApi, openai_chat};
    use crate::kernel::tests_unit_helpers::sample_model;

    let model = sample_model("relay", "test", WireApi::OpenAiCompletions);
    let body = openai_chat::build_request_body(&model, context, &Default::default());
    let messages = body["messages"].as_array().unwrap();
    let notices: Vec<_> = messages
        .iter()
        .filter(|item| {
            item["content"]
                .as_str()
                .is_some_and(|s| s.starts_with("[后台任务完成通知]"))
        })
        .collect();
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0]["role"], "system");
    assert!(
        !notices[0]["content"]
            .as_str()
            .unwrap()
            .contains("BG_AUTO_DONE_42")
    );
    assert!(messages.iter().any(|item| {
        item["role"] == "tool"
            && item["content"]
                .as_str()
                .is_some_and(|s| s.contains("BG_AUTO_DONE_42"))
    }));
}
