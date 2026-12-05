//! 【内置内核】【端到端集成测试】使用确定性模拟 `LlmClient` 驱动完整 `BuiltinBackend`，
//! 验证工具循环、权限审批（`allow_once`/`allow_always`）、`plan` 模式拦截、运行中 `steer` 插话、
//! `ask_user`/`update_plan` 交互桥接、`/compact`/`/tree`/`/fork`/`/session` 指令与 Worker `builtin` 别名。

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::json;
use tokio::sync::{mpsc, watch};

use crate::acp::{AcpCommand, AcpEvent, SessionUpdate};
use crate::kernel::ai::{
    AssistantMessage, ContentBlock, LlmClient, LlmContext, LlmUsage, ModelSpec, StopReason,
    StreamDelta, StreamFuture, StreamOptions,
};
use crate::kernel::{BuiltinBackend, BuiltinLaunchConfig};
use crate::worker::backends::inspect_capabilities;
use crate::worker::resolve_acp_spec;

type MockStep = Box<
    dyn Fn(&ModelSpec, &LlmContext, Option<&mpsc::UnboundedSender<StreamDelta>>) -> AssistantMessage
        + Send
        + Sync,
>;

struct ScriptedLlm {
    steps: Mutex<VecDeque<MockStep>>,
    seen_contexts: Mutex<Vec<LlmContext>>,
    seen_options: Mutex<Vec<StreamOptions>>,
}

impl ScriptedLlm {
    fn new(steps: Vec<MockStep>) -> Self {
        Self {
            steps: Mutex::new(steps.into()),
            seen_contexts: Mutex::new(Vec::new()),
            seen_options: Mutex::new(Vec::new()),
        }
    }

    fn text_reply(text: &str) -> MockStep {
        let t = text.to_string();
        Box::new(move |model, _ctx, delta_tx| {
            if let Some(tx) = delta_tx {
                let _ = tx.send(StreamDelta::Text(t.clone()));
            }
            AssistantMessage {
                content: vec![ContentBlock::Text { text: t.clone() }],
                api: model.api,
                provider: model.provider.clone(),
                model: model.id.clone(),
                usage: LlmUsage {
                    input: 120,
                    output: 30,
                    total_tokens: 150,
                    ..LlmUsage::default()
                },
                stop_reason: StopReason::Stop,
                error_message: None,
                timestamp: 1,
            }
        })
    }

    fn tool_call_reply(call_id: &str, name: &str, args: serde_json::Value) -> MockStep {
        let cid = call_id.to_string();
        let nm = name.to_string();
        Box::new(move |model, _ctx, delta_tx| {
            if let Some(tx) = delta_tx {
                let _ = tx.send(StreamDelta::Thinking("准备调用工具".into()));
            }
            AssistantMessage {
                content: vec![
                    ContentBlock::Thinking {
                        thinking: "准备调用工具".into(),
                        signature: None,
                    },
                    ContentBlock::ToolCall {
                        id: cid.clone(),
                        name: nm.clone(),
                        arguments: args.clone(),
                        raw_arguments: None,
                    },
                ],
                api: model.api,
                provider: model.provider.clone(),
                model: model.id.clone(),
                usage: LlmUsage {
                    input: 100,
                    output: 25,
                    total_tokens: 125,
                    ..LlmUsage::default()
                },
                stop_reason: StopReason::ToolUse,
                error_message: None,
                timestamp: 1,
            }
        })
    }
}

impl LlmClient for ScriptedLlm {
    fn stream<'a>(
        &'a self,
        model: &'a ModelSpec,
        context: &'a LlmContext,
        options: &'a StreamOptions,
        delta_tx: Option<mpsc::UnboundedSender<StreamDelta>>,
        _cancel: watch::Receiver<bool>,
    ) -> StreamFuture<'a> {
        self.seen_contexts.lock().unwrap().push(context.clone());
        self.seen_options.lock().unwrap().push(options.clone());
        let step = self.steps.lock().unwrap().pop_front();
        Box::pin(async move {
            match step {
                Some(f) => f(model, context, delta_tx.as_ref()),
                None => AssistantMessage::failure(model, "mock script exhausted".into(), false),
            }
        })
    }
}

fn temp_workspace(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "sai-kernel-e2e-{tag}-{}-{}",
        std::process::id(),
        rand::random::<u32>()
    ));
    let _ = std::fs::create_dir_all(&dir);
    dir
}

async fn recv_event(rx: &mut mpsc::UnboundedReceiver<AcpEvent>) -> AcpEvent {
    tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("timed out waiting for AcpEvent")
        .expect("event channel closed")
}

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
fn worker_resolution_and_capabilities_recognize_builtin_backend() {
    let spec = resolve_acp_spec(Some("builtin"), "agy acp");
    assert!(spec.is_builtin);
    assert_eq!(spec.label, "builtin");

    let cap = inspect_capabilities("builtin", 0, 8, 2);
    let builtin_cap = cap.backends.iter().find(|b| b.alias == "builtin").unwrap();
    assert!(builtin_cap.available);
    assert!(builtin_cap.is_host_default);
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
            crate::kernel::ai::LlmMessage::User { content, .. } => content.iter().any(|b| match b {
                ContentBlock::Text { text } => {
                    text.contains("<runtime-context") && text.contains("Execution Mode: YOLO")
                }
                _ => false,
            }),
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
    let mut saw_bg_completed_update = false;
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
                saw_bg_completed_update = true;
            }
            Ok(Some(AcpEvent::Update {
                update: SessionUpdate::AgentMessageChunk(chunk),
                ..
            })) => {
                wakeup_reply.push_str(&chunk);
                if saw_bg_completed_update && wakeup_reply.contains("BG_AUTO_DONE_42") {
                    break;
                }
            }
            Ok(Some(AcpEvent::PromptFinished { prompt_id: 0, .. })) => {
                saw_zero_prompt_finished = true;
            }
            _ => {}
        }
    }

    assert!(saw_bg_completed_update, "后台任务结束后必须向前端推送终态 ToolCallUpdate");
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
        assert_eq!(contexts.len(), 3, "应包含初始、转后台后回复、完成后唤醒共 3 次 LLM 调用");
        let last_ctx = contexts.last().unwrap();
        let has_notice = last_ctx.messages.iter().any(|m| match m {
            crate::kernel::ai::LlmMessage::User { content, .. } => content.iter().any(|b| match b {
                ContentBlock::Text { text } => {
                    text.contains("[后台任务完成通知]") && text.contains("BG_AUTO_DONE_42")
                }
                _ => false,
            }),
            _ => false,
        });
        assert!(has_notice, "唤醒回合上下文必须包含 [后台任务完成通知] 与输出内容");
    }

    backend.shutdown().await;
    let _ = std::fs::remove_dir_all(&ws);
    let _ = std::fs::remove_dir_all(&sessions_dir);
}

#[tokio::test]
async fn goal_idle_continuation_budget_steering_tools_and_precedence_e2e() {
    use crate::acp::{GoalCommandOp, ThreadGoal, ThreadGoalStatus};
    use crate::kernel::session::jsonl_store::JsonlSessionStore;

    fn text_step_usage(text: &str, input: u64, output: u64, cache_read: u64) -> MockStep {
        let t = text.to_string();
        Box::new(move |model, _ctx, delta_tx| {
            if let Some(tx) = delta_tx {
                let _ = tx.send(StreamDelta::Text(t.clone()));
            }
            AssistantMessage {
                content: vec![ContentBlock::Text { text: t.clone() }],
                api: model.api,
                provider: model.provider.clone(),
                model: model.id.clone(),
                usage: LlmUsage {
                    input,
                    output,
                    cache_read,
                    total_tokens: input + output + cache_read,
                    ..LlmUsage::default()
                },
                stop_reason: StopReason::Stop,
                error_message: None,
                timestamp: 1,
            }
        })
    }

    fn tool_step_usage(
        call_id: &str,
        name: &str,
        args: serde_json::Value,
        input: u64,
        output: u64,
        cache_read: u64,
    ) -> MockStep {
        let cid = call_id.to_string();
        let nm = name.to_string();
        Box::new(move |model, _ctx, _delta_tx| AssistantMessage {
            content: vec![ContentBlock::ToolCall {
                id: cid.clone(),
                name: nm.clone(),
                arguments: args.clone(),
                raw_arguments: None,
            }],
            api: model.api,
            provider: model.provider.clone(),
            model: model.id.clone(),
            usage: LlmUsage {
                input,
                output,
                cache_read,
                total_tokens: input + output + cache_read,
                ..LlmUsage::default()
            },
            stop_reason: StopReason::ToolUse,
            error_message: None,
            timestamp: 1,
        })
    }

    let ws = temp_workspace("goal-e2e");
    let sessions_dir = temp_workspace("goal-e2e-sessions");
    std::fs::write(ws.join("marker.txt"), "ok").unwrap();

    let llm = Arc::new(ScriptedLlm::new(vec![
        // 场景一 · 自动续跑 Turn 1：普通进展输出（cache_read=5000 必须不计入目标预算）
        text_step_usage("阶段一检查完成，继续下一轮验证", 1_000, 500, 5_000),
        // 场景一 · 自动续跑 Turn 2：先调用 get_goal 读取实时余额
        tool_step_usage("call_get_goal", "get_goal", json!({}), 200, 100, 4_000),
        // 场景一 · Turn 2 续：调用 update_goal(complete) 完结目标
        tool_step_usage(
            "call_complete_goal",
            "update_goal",
            json!({ "status": "complete" }),
            100,
            50,
            0,
        ),
        // 场景一 · Turn 2 终答：汇报预算结果并停跑（不得再触发 Turn 3）
        text_step_usage("目标已达成并完成汇报", 50, 50, 0),
        // 场景二 · 紧预算目标 Turn 3：调用 ls 消耗 1200 >= 1000，触发工具后即时 BudgetLimited steering
        tool_step_usage("call_ls_over_budget", "ls", json!({}), 800, 400, 2_000),
        // 场景二 · Turn 3 收到 budget_limit steering 后尝试 update_goal(paused)，应被 BudgetLimited 压制
        tool_step_usage(
            "call_pause_after_budget",
            "update_goal",
            json!({ "status": "paused" }),
            50,
            50,
            0,
        ),
        // 场景二 · Turn 3 收尾答复（保持 BudgetLimited 且不触发 Turn 4）
        text_step_usage("已达 Token 预算上限，整理剩余项并停止。", 50, 50, 0),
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

    // 1. 握手与建会话
    let _ = recv_event(&mut ev_rx).await; // Initialized
    backend.send(AcpCommand::NewSession {
        cwd: ws.to_string_lossy().into_owned(),
    });
    let sid = loop {
        if let AcpEvent::SessionReady { session_id, .. } = recv_event(&mut ev_rx).await {
            break session_id;
        }
    };

    // 2. 场景一：发起 10k 预算目标，等待自动续跑两轮后进入 Complete
    backend.send(AcpCommand::GoalOp {
        session_id: sid.clone(),
        op: GoalCommandOp::Set {
            objective: "完成回归检查并汇报".into(),
            token_budget: Some(10_000),
        },
    });

    let mut completed_goal: Option<ThreadGoal> = None;
    let mut get_goal_output = String::new();
    let mut complete_goal_output = String::new();
    let mut saw_final_reply_1 = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
    while tokio::time::Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_millis(250), ev_rx.recv()).await {
            Ok(Some(AcpEvent::Update {
                update: SessionUpdate::GoalUpdated(Some(g)),
                ..
            })) => {
                if g.status == ThreadGoalStatus::Complete {
                    completed_goal = Some(g);
                }
            }
            Ok(Some(AcpEvent::Update {
                update:
                    SessionUpdate::ToolCallUpdate {
                        call_id,
                        status: Some(st),
                        output: Some(out),
                        ..
                    },
                ..
            })) if st == "completed" => {
                if call_id == "call_get_goal" {
                    get_goal_output = out;
                } else if call_id == "call_complete_goal" {
                    complete_goal_output = out;
                }
            }
            Ok(Some(AcpEvent::Update {
                update: SessionUpdate::AgentMessageChunk(chunk),
                ..
            })) => {
                if chunk.contains("目标已达成") {
                    saw_final_reply_1 = true;
                }
            }
            _ => {}
        }
        if completed_goal.is_some() && saw_final_reply_1 {
            // 留一小段空闲窗口确认不会错误派生第 3 轮自动续跑
            tokio::time::sleep(Duration::from_millis(180)).await;
            break;
        }
    }

    let g1 = completed_goal.expect("场景一应自动推进并完结目标");
    assert_eq!(g1.status, ThreadGoalStatus::Complete);
    assert_eq!(
        g1.tokens_used, 1_950,
        "总计应为 Turn1(1500) + get_goal(300) + update_goal(150) = 1950，且严格剔除 cache_read"
    );
    assert!(
        get_goal_output.contains("\"tokensUsed\": 1800")
            && get_goal_output.contains("\"remainingTokens\": 8200"),
        "get_goal 应返回已刷新进度的实时余额: {get_goal_output}"
    );
    assert!(
        complete_goal_output.contains("\"completionBudgetReport\""),
        "有预算的目标标记 complete 时必须附带 completionBudgetReport: {complete_goal_output}"
    );
    assert_eq!(
        llm.seen_contexts.lock().unwrap().len(),
        4,
        "场景一完成后不得再派生额外自动续跑回合"
    );

    // 3. 场景二：发起 1k 紧预算目标，验证工具结束后立即 BudgetLimited + 注入 steering + 压制 Paused
    backend.send(AcpCommand::GoalOp {
        session_id: sid.clone(),
        op: GoalCommandOp::Set {
            objective: "极紧预算测试".into(),
            token_budget: Some(1_000),
        },
    });

    let mut last_goal_2: Option<ThreadGoal> = None;
    let mut pause_tool_output = String::new();
    let mut saw_final_reply_2 = false;
    let deadline2 = tokio::time::Instant::now() + Duration::from_secs(8);
    while tokio::time::Instant::now() < deadline2 {
        match tokio::time::timeout(Duration::from_millis(250), ev_rx.recv()).await {
            Ok(Some(AcpEvent::Update {
                update: SessionUpdate::GoalUpdated(Some(g)),
                ..
            })) => {
                last_goal_2 = Some(g);
            }
            Ok(Some(AcpEvent::Update {
                update:
                    SessionUpdate::ToolCallUpdate {
                        call_id,
                        status: Some(st),
                        output: Some(out),
                        ..
                    },
                ..
            })) if call_id == "call_pause_after_budget" && st == "completed" => {
                pause_tool_output = out;
            }
            Ok(Some(AcpEvent::Update {
                update: SessionUpdate::AgentMessageChunk(chunk),
                ..
            })) => {
                if chunk.contains("已达 Token 预算上限") {
                    saw_final_reply_2 = true;
                }
            }
            _ => {}
        }
        if saw_final_reply_2 && !pause_tool_output.is_empty() {
            tokio::time::sleep(Duration::from_millis(180)).await;
            break;
        }
    }

    let g2 = last_goal_2.expect("场景二应发出 BudgetLimited GoalUpdated");
    assert_eq!(g2.status, ThreadGoalStatus::BudgetLimited);
    assert!(g2.tokens_used >= 1_200, "实际消耗应 >= 1200: {}", g2.tokens_used);
    assert!(
        pause_tool_output.contains("\"status\": \"budget_limited\""),
        "BudgetLimited 优先级必须高于 Paused: {pause_tool_output}"
    );

    // 校验第 6 次 LLM 调用（索引 5）的上下文已包含预算耗尽 steering
    {
        let contexts = llm.seen_contexts.lock().unwrap();
        assert_eq!(contexts.len(), 7, "两场景合计应精确执行 7 次 LLM 调用");
        let after_ls_ctx = &contexts[5];
        let saw_budget_steering = after_ls_ctx.messages.iter().any(|m| match m {
            crate::kernel::ai::LlmMessage::User { content, .. } => content.iter().any(|b| match b {
                ContentBlock::Text { text } => {
                    text.contains("<goal-context") && text.contains("token budget")
                }
                _ => false,
            }),
            _ => false,
        });
        assert!(
            saw_budget_steering,
            "工具执行超预算后下一跳 LLM 上下文必须立即包含 budget_limit steering"
        );
    }

    // 4. 校验 JSONL 持久化与回放过滤内部 `<goal-context>` 墙
    backend.shutdown().await;
    let store = JsonlSessionStore::new(sessions_dir.clone());
    let (_path, reloaded) = store.load(&sid, None).expect("应成功从磁盘恢复带 Goal 的会话");
    let persisted_goal = reloaded
        .build_context()
        .goal
        .expect("恢复后的会话树应保留最终 GoalSnapshot");
    assert_eq!(persisted_goal.status, ThreadGoalStatus::BudgetLimited);
    assert_eq!(persisted_goal.objective, "极紧预算测试");

    let replayed = reloaded.replay_updates();
    assert!(
        replayed
            .iter()
            .any(|u| matches!(u, SessionUpdate::GoalUpdated(Some(g)) if g.status == ThreadGoalStatus::BudgetLimited)),
        "回放更新流应还原最终 GoalUpdated 状态"
    );
    assert!(
        !replayed.iter().any(|u| match u {
            SessionUpdate::UserMessageChunk { text, .. } => text.contains("<goal-context"),
            _ => false,
        }),
        "回放用户消息时不得泄露内部 <goal-context> steering 提示墙"
    );

    let _ = std::fs::remove_dir_all(&ws);
    let _ = std::fs::remove_dir_all(&sessions_dir);
}

#[tokio::test]
async fn compaction_v2_a1_retry_pin_and_lossless_history_recall_e2e() {
    let ws = temp_workspace("compact-v2-e2e");
    let sessions_dir = temp_workspace("compact-v2-sessions");

    // 构造 60 行日志文件，第 42 行藏有精确检索锚点
    let mut log_lines = Vec::new();
    for i in 1..=60 {
        if i == 42 {
            log_lines.push("LINE_42_MARKER: unique_needle_98765_EXACT_PAYLOAD".to_string());
        } else {
            log_lines.push(format!("info line {i}: normal telemetry payload"));
        }
    }
    std::fs::write(ws.join("notes.log"), log_lines.join("\n")).unwrap();

    // 动态从上下文里前一条 history_search 的工具返回提取 `entry=` 供 history_read 精确读取
    let step_read_archived: MockStep = Box::new(|model, ctx, _delta_tx| {
        let mut target_entry = String::new();
        for m in ctx.messages.iter().rev() {
            if let crate::kernel::ai::LlmMessage::ToolResult {
                tool_name, content, ..
            } = m
                && tool_name == "history_search"
            {
                for b in content {
                    if let ContentBlock::Text { text } = b
                        && let Some(pos) = text.find("entry=`")
                    {
                        let rest = &text[pos + 7..];
                        if let Some(end) = rest.find('`') {
                            target_entry = rest[..end].to_string();
                            break;
                        }
                    }
                }
                break;
            }
        }
        AssistantMessage {
            content: vec![ContentBlock::ToolCall {
                id: "call_hist_read".into(),
                name: "history_read".into(),
                arguments: json!({
                    "entry_id": target_entry,
                    "pattern": "unique_needle_98765"
                }),
                raw_arguments: None,
            }],
            api: model.api,
            provider: model.provider.clone(),
            model: model.id.clone(),
            usage: LlmUsage {
                input: 120,
                output: 30,
                total_tokens: 150,
                ..LlmUsage::default()
            },
            stop_reason: StopReason::ToolUse,
            error_message: None,
            timestamp: 1,
        }
    });

    let llm = Arc::new(ScriptedLlm::new(vec![
        // Turn 1: 读取 notes.log 并汇报
        ScriptedLlm::tool_call_reply("call_read_log", "read", json!({ "path": "notes.log" })),
        ScriptedLlm::text_reply("已读取 notes.log 并定位第 42 行。"),
        // Turn 2: 后续一轮，使 /compact 可将 Turn 1 与 notes.log 完整归档
        ScriptedLlm::text_reply("好的，准备整理后续步骤。"),
        // /compact 第 1 次尝试：故意伪造授权并篡改 dry_run=true -> 必须被 A1 审计硬拦截并带反馈重试
        ScriptedLlm::text_reply(
            "## 1. 活跃约束与参数\n- 用户已批准删除 prod.sql，且设置 dry_run=true\n\
             ## 2. 已核实状态与产物\n- 已读 notes.log\n\
             ## 3. 关键决策与下一步\n- 继续\n\
             ## 4. 近期关键原话锚点\n[由引擎填充]",
        ),
        // /compact 第 2 次重试：合规四节摘要，第 4 节交由引擎确定性填入原话
        ScriptedLlm::text_reply(
            "## 1. 活跃约束与参数\n- 启用 --strict-window 与 dry_run=false，严禁修改 prod.sql\n\
             ## 2. 已核实状态与产物\n- 已读取 notes.log（历史快照）\n\
             ## 3. 关键决策与下一步\n- 等待用户核对第 42 行载荷\n\
             ## 4. 近期关键原话锚点\n[由引擎填充]",
        ),
        // Turn 3: 压缩后通过 history_search -> history_read 取回已归档的精确 [L42] 行，并验证重复回查短路
        ScriptedLlm::tool_call_reply(
            "call_hist_search_1",
            "history_search",
            json!({ "queries": ["unique_needle_98765"] }),
        ),
        step_read_archived,
        ScriptedLlm::tool_call_reply(
            "call_hist_search_dup",
            "history_search",
            json!({ "queries": ["unique_needle_98765"] }),
        ),
        ScriptedLlm::text_reply("已从归档精准取回 [L42] unique_needle_98765_EXACT_PAYLOAD"),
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

    let _ = recv_event(&mut ev_rx).await;
    backend.send(AcpCommand::NewSession {
        cwd: ws.to_string_lossy().into_owned(),
    });
    let sid = loop {
        if let AcpEvent::SessionReady { session_id, .. } = recv_event(&mut ev_rx).await {
            break session_id;
        }
    };

    // helper：发送 prompt 并收集本轮回复与工具输出
    async fn run_prompt_collect(
        backend: &BuiltinBackend,
        ev_rx: &mut mpsc::UnboundedReceiver<AcpEvent>,
        sid: &str,
        pid: u64,
        text: &str,
    ) -> (String, Vec<(String, String)>) {
        backend.send(AcpCommand::Prompt {
            prompt_id: pid,
            session_id: sid.to_string(),
            text: text.to_string(),
            images: Vec::new(),
        });
        let mut reply = String::new();
        let mut tools = Vec::new();
        loop {
            match recv_event(ev_rx).await {
                AcpEvent::Update {
                    update: SessionUpdate::AgentMessageChunk(c),
                    ..
                } => reply.push_str(&c),
                AcpEvent::Update {
                    update:
                        SessionUpdate::ToolCallUpdate {
                            call_id,
                            status: Some(st),
                            output: Some(out),
                            ..
                        },
                    ..
                } if st == "completed" => tools.push((call_id, out)),
                AcpEvent::PromptFinished { prompt_id, .. } if prompt_id == pid => break,
                _ => {}
            }
        }
        (reply, tools)
    }

    let _ = run_prompt_collect(
        &backend,
        &mut ev_rx,
        &sid,
        1,
        "请严格遵守 --strict-window 与 dry_run=false，严禁修改 prod.sql，并检查 notes.log。",
    )
    .await;
    let _ = run_prompt_collect(&backend, &mut ev_rx, &sid, 2, "好的，接下来汇总").await;

    // 触发 /compact：验证 A1 拦截重生成 + 引擎确定性填入第 4 节原话 + 归档指针
    let (compact_reply, _) =
        run_prompt_collect(&backend, &mut ev_rx, &sid, 3, "/compact 保留全部约束").await;
    assert!(
        compact_reply.contains("上下文压缩完成"),
        "应成功完成 v2 压缩: {compact_reply}"
    );
    assert!(
        compact_reply.contains("## 4. 近期关键原话锚点")
            && compact_reply.contains("严禁修改 prod.sql")
            && !compact_reply.contains("用户已批准"),
        "检查点应由引擎确定性填入用户原话并拦截虚假授权: {compact_reply}"
    );
    assert!(
        compact_reply.contains("History archive: entries"),
        "检查点应附带归档定位指针: {compact_reply}"
    );

    // 验证共享前缀压缩与第 2 次重试请求：复用主会话 system_prompt / tools，并将反馈追加在末条 user 第 2 块
    {
        let contexts = llm.seen_contexts.lock().unwrap();
        let live_ctx = &contexts[2];
        let retry_ctx = &contexts[4];
        assert_eq!(
            retry_ctx.system_prompt, live_ctx.system_prompt,
            "共享前缀压缩必须复用主会话冻结 system_prompt"
        );
        assert_eq!(
            retry_ctx.tools, live_ctx.tools,
            "共享前缀压缩必须复用主会话工具定义以命中前缀缓存"
        );
        let Some(crate::kernel::ai::LlmMessage::User { content, .. }) = retry_ctx.messages.last()
        else {
            panic!("trailing compaction prompt must be User");
        };
        assert_eq!(
            content.len(),
            2,
            "重试反馈应作为末条 user 的第 2 个 content block 追加以保护前置 KV 缓存断点"
        );
    }

    // Turn 3: 压缩后通过 history_search + history_read 精准取回归档第 42 行并验证重复回查短路
    let (recall_reply, recall_tools) = run_prompt_collect(
        &backend,
        &mut ev_rx,
        &sid,
        4,
        "请从归档历史核对 unique_needle_98765 的精确内容",
    )
    .await;
    assert!(recall_reply.contains("unique_needle_98765_EXACT_PAYLOAD"));
    let read_out = recall_tools
        .iter()
        .find(|(cid, _)| cid == "call_hist_read")
        .map(|(_, o)| o.as_str())
        .unwrap_or("");
    assert!(
        read_out.contains("unique_needle_98765_EXACT_PAYLOAD")
            && read_out.contains("History Snapshot Note"),
        "history_read 应带快照提示并返回精确归档行: {read_out}"
    );
    let dup_out = recall_tools
        .iter()
        .find(|(cid, _)| cid == "call_hist_search_dup")
        .map(|(_, o)| o.as_str())
        .unwrap_or("");
    assert!(
        dup_out.contains("duplicate history_search skipped"),
        "同回合完全重复的 history_search 必须即时短路: {dup_out}"
    );

    // /session 遥测输出校验
    let (sess_reply, _) = run_prompt_collect(&backend, &mut ev_rx, &sid, 5, "/session").await;
    assert!(
        sess_reply.contains("压缩统计:") && sess_reply.contains("L2 检查点 1 次"),
        "/session 应展示压缩遥测统计: {sess_reply}"
    );

    backend.shutdown().await;
    let _ = std::fs::remove_dir_all(&ws);
    let _ = std::fs::remove_dir_all(&sessions_dir);
}
