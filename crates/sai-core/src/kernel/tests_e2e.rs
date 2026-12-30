#![allow(unused_imports)]
use super::tests_e2e_helpers::*;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::json;
use tokio::sync::{mpsc, watch};

use crate::acp::{AcpCommand, AcpEvent, SessionUpdate, resolve_acp_spec};
use crate::kernel::ai::{
    AssistantMessage, ContentBlock, LlmClient, LlmContext, LlmUsage, ModelSpec, StopReason,
    StreamDelta, StreamFuture, StreamOptions,
};
use crate::kernel::{BuiltinBackend, BuiltinLaunchConfig};

#[tokio::test]
async fn builtin_kernel_tool_loop_permissions_always_allow_and_steer_work() {
    let ws = temp_workspace("loop-perm");
    let sessions_dir = temp_workspace("loop-sessions");
    let llm = Arc::new(ScriptedLlm::new(vec![
        // 1. 首轮先写文件（触发 write 权限审批 allow_once）
        ScriptedLlm::tool_call_reply(
            "call_w1",
            "write",
            json!({ "path": "hello.txt", "content": "v1\n" }),
        ),
        // 2. 接着编辑文件（触发 edit 权限审批 allow_always，同时中途注入 steer 插话）
        ScriptedLlm::tool_call_reply(
            "call_e1",
            "edit",
            json!({ "path": "hello.txt", "oldText": "v1", "newText": "v2" }),
        ),
        // 3. 收到 steer 后再次编辑（因已记住 edit always_allow，不应再弹权限确认）
        ScriptedLlm::tool_call_reply(
            "call_e2",
            "edit",
            json!({ "path": "hello.txt", "oldText": "v2", "newText": "v3" }),
        ),
        // 4. 最终回复
        ScriptedLlm::text_reply("全部修改已完成"),
    ]));

    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
    let launch = BuiltinLaunchConfig {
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

    // 1. 握手与新建会话
    match recv_event(&mut ev_rx).await {
        AcpEvent::Initialized { agent_name, .. } => assert_eq!(agent_name, "sai-kernel"),
        other => panic!("unexpected init event: {other:?}"),
    }
    backend.send(AcpCommand::NewSession {
        cwd: ws.to_string_lossy().into_owned(),
    });
    let sid = loop {
        if let AcpEvent::SessionReady {
            session_id,
            config_options,
            ..
        } = recv_event(&mut ev_rx).await
        {
            assert!(config_options.iter().any(|c| c.id == "model"));
            assert!(config_options.iter().any(|c| c.id == "thought_level"));
            break session_id;
        }
    };

    // 2. 发送主 Prompt
    backend.send(AcpCommand::Prompt {
        prompt_id: 1,
        session_id: sid.clone(),
        text: "创建并修改 hello.txt".into(),
        images: Vec::new(),
    });

    // 3. 依次处理两次权限审批（第二次审批挂起时发送中途 steer prompt_id=2）
    let mut perm_count = 0usize;
    let mut finished_pids = Vec::new();
    let mut final_text = String::new();
    let mut saw_diff = false;

    while finished_pids.len() < 2 {
        match recv_event(&mut ev_rx).await {
            AcpEvent::PermissionRequested(req) => {
                perm_count += 1;
                if perm_count == 1 {
                    assert_eq!(req.kind, "write");
                    backend.send(AcpCommand::AnswerPermission {
                        rpc_id: req.rpc_id,
                        option_id: Some("allow_once".into()),
                    });
                } else if perm_count == 2 {
                    assert_eq!(req.kind, "edit");
                    // 审批等待期间发送并发 steer 插话
                    backend.send(AcpCommand::Prompt {
                        prompt_id: 2,
                        session_id: sid.clone(),
                        text: "顺便改成 v3".into(),
                        images: Vec::new(),
                    });
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    backend.send(AcpCommand::AnswerPermission {
                        rpc_id: req.rpc_id,
                        option_id: Some("allow_always".into()),
                    });
                } else {
                    panic!("edit 已被设为 always_allow，不应触发第 3 次权限请求");
                }
            }
            AcpEvent::Update {
                update: SessionUpdate::AgentMessageChunk(chunk),
                ..
            } => final_text.push_str(&chunk),
            AcpEvent::Update {
                update: SessionUpdate::ToolCallUpdate { diffs, .. },
                ..
            } => {
                if !diffs.is_empty() {
                    saw_diff = true;
                }
            }
            AcpEvent::PromptFinished {
                prompt_id,
                stop_reason,
                ..
            } => {
                assert_eq!(stop_reason, "end_turn");
                finished_pids.push(prompt_id);
            }
            _ => {}
        }
    }

    assert_eq!(perm_count, 2);
    assert!(saw_diff);
    assert_eq!(final_text, "全部修改已完成");
    assert_eq!(
        std::fs::read_to_string(ws.join("hello.txt")).unwrap(),
        "v3\n"
    );
    // 校验第 3 次 LLM 调用中确实注入了 steer 插话消息
    {
        let contexts = llm.seen_contexts.lock().unwrap();
        let third_has_steer = contexts[2].messages.iter().any(|m| {
            matches!(
                m,
                crate::kernel::ai::LlmMessage::User { content, .. }
                    if content.iter().any(|b| matches!(b, ContentBlock::Text { text } if text.contains("顺便改成 v3")))
            )
        });
        assert!(
            third_has_steer,
            "steer 消息必须在工具批完成后注入下一轮 LLM 上下文"
        );
    }

    backend.shutdown().await;
    let _ = std::fs::remove_dir_all(&ws);
    let _ = std::fs::remove_dir_all(&sessions_dir);
}

#[tokio::test]
async fn builtin_kernel_plan_mode_interactive_tools_and_slash_commands_work() {
    let ws = temp_workspace("plan-slash");
    let sessions_dir = temp_workspace("plan-sessions");
    let llm = Arc::new(ScriptedLlm::new(vec![
        // 1. Plan 模式下尝试写文件，应被直接拦截不弹权限框
        ScriptedLlm::tool_call_reply(
            "call_blocked",
            "write",
            json!({ "path": "forbidden.txt", "content": "nope" }),
        ),
        // 2. 更新任务清单 + 向用户提问
        ScriptedLlm::tool_call_reply(
            "call_plan",
            "update_plan",
            json!({ "steps": [{ "title": "分析现状", "status": "done" }, { "title": "等待确认", "status": "in_progress" }] }),
        ),
        ScriptedLlm::tool_call_reply(
            "call_ask",
            "ask_user",
            json!({
                "message": "请选择目标方案",
                "questions": [{ "question": "是否继续?", "options": ["继续", "暂停"] }]
            }),
        ),
        // 3. 收到用户回答后总结
        ScriptedLlm::text_reply("已收到确认：继续"),
        // 4. 响应 /compact 摘要请求
        ScriptedLlm::text_reply("## Goal\n完成规划确认"),
    ]));

    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
    let launch = BuiltinLaunchConfig {
        sessions_dir: Some(sessions_dir.clone()),
        ..BuiltinLaunchConfig::default()
    };
    let backend = BuiltinBackend::spawn_with_client(
        ws.to_string_lossy().into_owned(),
        Vec::new(),
        launch,
        llm,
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

    // 切换至 plan 模式
    backend.send(AcpCommand::SetMode {
        session_id: sid.clone(),
        mode_id: "plan".into(),
    });

    backend.send(AcpCommand::Prompt {
        prompt_id: 10,
        session_id: sid.clone(),
        text: "开始规划".into(),
        images: Vec::new(),
    });

    let mut saw_plan = false;
    let mut saw_elicitation = false;
    loop {
        match recv_event(&mut ev_rx).await {
            AcpEvent::PermissionRequested(req) => {
                panic!("plan 模式应直接拦截可变工具，不应请求权限: {req:?}");
            }
            AcpEvent::Update {
                update: SessionUpdate::Plan(items),
                ..
            } => {
                assert_eq!(items.len(), 2);
                saw_plan = true;
            }
            AcpEvent::ElicitationRequested(req) => {
                saw_elicitation = true;
                backend.send(AcpCommand::AnswerElicitation {
                    rpc_id: req.rpc_id,
                    action: "accept".into(),
                    content: Some(json!({ "q0": "继续" })),
                });
            }
            AcpEvent::PromptFinished { prompt_id: 10, .. } => break,
            _ => {}
        }
    }
    assert!(saw_plan);
    assert!(saw_elicitation);
    assert!(!ws.join("forbidden.txt").exists());

    // 测试 /session、/tree、/fork、/compact 斜杠指令
    for (pid, cmd, expect) in [
        (11, "/session", "会话 ID:"),
        (12, "/tree", "[active]"),
        (13, "/fork", "已分叉生成新会话"),
        (14, "/compact", "上下文压缩"),
    ] {
        backend.send(AcpCommand::Prompt {
            prompt_id: pid,
            session_id: sid.clone(),
            text: cmd.into(),
            images: Vec::new(),
        });
        let mut out = String::new();
        loop {
            match recv_event(&mut ev_rx).await {
                AcpEvent::Update {
                    update: SessionUpdate::AgentMessageChunk(s),
                    ..
                } => out.push_str(&s),
                AcpEvent::PromptFinished { prompt_id, .. } if prompt_id == pid => break,
                _ => {}
            }
        }
        assert!(
            out.contains(expect),
            "command {cmd} expected `{expect}` in `{out}`"
        );
    }

    backend.shutdown().await;
    let _ = std::fs::remove_dir_all(&ws);
    let _ = std::fs::remove_dir_all(&sessions_dir);
}

#[test]
fn backend_spec_resolution_recognizes_builtin_aliases() {
    for alias in ["builtin", "internal", "native", "sai", "sai-kernel"] {
        let spec = resolve_acp_spec(Some(alias), "agy acp");
        assert!(spec.is_builtin, "alias `{alias}` should be builtin");
        assert_eq!(spec.label, "builtin");
    }
    let agy = resolve_acp_spec(Some("agy"), "builtin");
    assert!(!agy.is_builtin);
    assert_eq!(agy.program, "agy");
    assert_eq!(agy.args, vec!["acp".to_string()]);
}

#[tokio::test]
async fn yolo_mode_auto_approves_tools_and_only_injects_configured_instruction_file() {
    use crate::kernel::agent::hooks::ExecutionMode;

    let ws = temp_workspace("yolo-explicit-instr");
    let sessions_dir = temp_workspace("yolo-sessions");
    let models_path = ws.join("models.json");

    // 1. 工作区存在 AGENT.md / CLAUDE.md，但在 models.json 中仅显式指定 custom-prompt.md
    std::fs::write(ws.join("AGENT.md"), "SHOULD_NOT_BE_AUTO_LOADED").unwrap();
    std::fs::write(ws.join("CLAUDE.md"), "ALSO_NOT_AUTO_LOADED").unwrap();
    let custom_file = ws.join("custom-prompt.md");
    std::fs::write(&custom_file, "EXPLICIT_CONFIGURED_INSTRUCTION").unwrap();
    std::fs::write(
        &models_path,
        serde_json::json!({
            "instructionFile": custom_file.to_string_lossy()
        })
        .to_string(),
    )
    .unwrap();

    let llm = Arc::new(ScriptedLlm::new(vec![
        // 连续触发 write 与 bash，YOLO 模式下不得出现任何权限审批卡片
        ScriptedLlm::tool_call_reply(
            "call_yolo_w",
            "write",
            json!({ "path": "yolo.txt", "content": "yolo ok\n" }),
        ),
        ScriptedLlm::tool_call_reply(
            "call_yolo_b",
            "bash",
            json!({ "command": "echo yolo-shell-ok" }),
        ),
        ScriptedLlm::text_reply("执行完成"),
    ]));

    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
    let launch = BuiltinLaunchConfig {
        default_mode: Some(ExecutionMode::Yolo),
        models_path: Some(models_path),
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
        if let AcpEvent::SessionReady {
            session_id,
            current_mode,
            ..
        } = recv_event(&mut ev_rx).await
        {
            assert_eq!(current_mode.as_deref(), Some("yolo"));
            break session_id;
        }
    };

    backend.send(AcpCommand::Prompt {
        prompt_id: 101,
        session_id: sid.clone(),
        text: "直接写入并运行命令".into(),
        images: Vec::new(),
    });
    loop {
        match recv_event(&mut ev_rx).await {
            AcpEvent::PermissionRequested(req) => {
                panic!("YOLO 模式不应弹出权限请求: {req:?}");
            }
            AcpEvent::PromptFinished { prompt_id: 101, .. } => break,
            _ => {}
        }
    }
    assert_eq!(
        std::fs::read_to_string(ws.join("yolo.txt")).unwrap(),
        "yolo ok\n"
    );

    {
        let contexts = llm.seen_contexts.lock().unwrap();
        assert!(contexts.len() >= 3, "应捕获至少 3 次模型调用上下文");
        let sys = &contexts[0].system_prompt;
        assert!(
            !sys.contains("Execution Mode: YOLO"),
            "执行模式应通过尾部 <runtime-context> 注入以保静态 system_prompt 前缀缓存"
        );
        assert!(sys.contains("EXPLICIT_CONFIGURED_INSTRUCTION"));
        assert!(!sys.contains("SHOULD_NOT_BE_AUTO_LOADED"));
        assert!(!sys.contains("ALSO_NOT_AUTO_LOADED"));
        let has_yolo_runtime_ctx = contexts[0].messages.iter().any(|m| match m {
            crate::kernel::ai::LlmMessage::User { content, .. } => {
                content.iter().any(|b| match b {
                    ContentBlock::Text { text } => {
                        text.contains("<runtime-context") && text.contains("Execution Mode: YOLO")
                    }
                    _ => false,
                })
            }
            _ => false,
        });
        assert!(
            has_yolo_runtime_ctx,
            "YOLO 执行模式指令应出现在首轮 <runtime-context> 消息中"
        );
    }

    backend.shutdown().await;
    let _ = std::fs::remove_dir_all(&ws);
    let _ = std::fs::remove_dir_all(&sessions_dir);
}

#[tokio::test]
async fn new_session_clamps_fixed_thinking_model_and_reports_wire_preview_in_session_cmd() {
    use crate::kernel::ai::ThinkingLevel;

    let ws = temp_workspace("fixed-thinking");
    let sessions_dir = temp_workspace("fixed-thinking-sessions");
    let models_path = ws.join("models.json");
    std::fs::write(
        &models_path,
        serde_json::json!({
            "defaultProvider": "local",
            "defaultModel": "workbuddy/hy4flash-free",
            "providers": {
                "local": {
                    "baseUrl": "http://127.0.0.1:3425",
                    "api": "openai-completions",
                    "models": [
                        {
                            "id": "workbuddy/hy4flash-free",
                            "name": "Hy4 flash (FREE)",
                            "reasoning": true,
                            "thinkingLevels": ["high"]
                        }
                    ]
                }
            }
        })
        .to_string(),
    )
    .unwrap();

    let llm = Arc::new(ScriptedLlm::new(vec![ScriptedLlm::text_reply("ok")]));
    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
    let launch = BuiltinLaunchConfig {
        models_path: Some(models_path),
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

    // 1. 不手动切换思考等级直接发起对话，首轮传入 LlmClient 的 thinking_level 必须是收敛后的 High（而非 Off）
    backend.send(AcpCommand::Prompt {
        prompt_id: 201,
        session_id: sid.clone(),
        text: "测试首轮思考档位".into(),
        images: Vec::new(),
    });
    loop {
        if matches!(
            recv_event(&mut ev_rx).await,
            AcpEvent::PromptFinished { prompt_id: 201, .. }
        ) {
            break;
        }
    }
    {
        let opts = llm.seen_options.lock().unwrap();
        assert_eq!(opts.len(), 1);
        assert_eq!(opts[0].thinking_level, ThinkingLevel::High);
    }

    // 2. `/session` 应输出当前激活模型、协议、思考等级与实际下发字段预览
    backend.send(AcpCommand::Prompt {
        prompt_id: 202,
        session_id: sid.clone(),
        text: "/session".into(),
        images: Vec::new(),
    });
    let mut session_reply = String::new();
    loop {
        match recv_event(&mut ev_rx).await {
            AcpEvent::Update {
                update: SessionUpdate::AgentMessageChunk(chunk),
                ..
            } => session_reply.push_str(&chunk),
            AcpEvent::PromptFinished { prompt_id: 202, .. } => break,
            _ => {}
        }
    }
    assert!(session_reply.contains("workbuddy/hy4flash-free"));
    assert!(session_reply.contains("思考等级：`high`"));
    assert!(session_reply.contains("reasoning_effort=\"high\""));

    backend.shutdown().await;
    let _ = std::fs::remove_dir_all(&ws);
    let _ = std::fs::remove_dir_all(&sessions_dir);
}

/// 【上下文压缩】【逐请求用量】校验内置内核在每个模型请求结束后即上报 RequestUsage，而非仅在回合结束上报。
#[tokio::test]
async fn builtin_kernel_emits_request_usage_for_each_model_request() {
    let ws = temp_workspace("request-usage");
    let sessions_dir = temp_workspace("request-usage-sessions");
    let tool_step: MockStep = Box::new(|model, _ctx, _delta_tx| AssistantMessage {
        content: vec![ContentBlock::ToolCall {
            id: "call_ls".into(),
            name: "ls".into(),
            arguments: json!({ "path": "." }),
            raw_arguments: None,
        }],
        api: model.api,
        provider: model.provider.clone(),
        model: model.id.clone(),
        usage: LlmUsage {
            input: 100,
            output: 10,
            cache_read: 300,
            total_tokens: 410,
            ..LlmUsage::default()
        },
        stop_reason: StopReason::ToolUse,
        error_message: None,
        timestamp: 1,
    });
    let final_step: MockStep = Box::new(|model, _ctx, delta_tx| {
        if let Some(tx) = delta_tx {
            let _ = tx.send(StreamDelta::Text("完成".into()));
        }
        AssistantMessage {
            content: vec![ContentBlock::Text {
                text: "完成".into(),
            }],
            api: model.api,
            provider: model.provider.clone(),
            model: model.id.clone(),
            usage: LlmUsage {
                input: 50,
                output: 20,
                cache_read: 700,
                total_tokens: 770,
                ..LlmUsage::default()
            },
            stop_reason: StopReason::Stop,
            error_message: None,
            timestamp: 2,
        }
    });
    let llm = Arc::new(ScriptedLlm::new(vec![tool_step, final_step]));
    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
    let launch = BuiltinLaunchConfig {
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
        text: "列出当前目录".into(),
        images: Vec::new(),
    });

    let mut request_usages = Vec::new();
    loop {
        match recv_event(&mut ev_rx).await {
            AcpEvent::Update {
                update: SessionUpdate::RequestUsage(usage),
                ..
            } => request_usages.push(usage),
            AcpEvent::PromptFinished {
                prompt_id: 301,
                usage,
                ..
            } => {
                assert_eq!(
                    request_usages.len(),
                    2,
                    "每个模型请求都应产生一条即时用量事件"
                );
                assert_eq!(request_usages[0].input_tokens, 100);
                assert_eq!(request_usages[0].output_tokens, 10);
                assert_eq!(request_usages[0].cached_read_tokens, 300);
                assert_eq!(request_usages[1].input_tokens, 50);
                assert_eq!(request_usages[1].output_tokens, 20);
                assert_eq!(request_usages[1].cached_read_tokens, 700);
                let total = usage.expect("回合结束应携带整轮累计用量");
                assert_eq!(total.input_tokens, 150);
                assert_eq!(total.output_tokens, 30);
                assert_eq!(total.cached_read_tokens, 1_000);
                break;
            }
            _ => {}
        }
    }

    backend.shutdown().await;
    let _ = std::fs::remove_dir_all(&ws);
    let _ = std::fs::remove_dir_all(&sessions_dir);
}
