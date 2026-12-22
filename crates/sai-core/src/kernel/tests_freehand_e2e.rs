//! 【上下文自管理】【FreeHand 端到端会话回归测试】验证：
//! 1. 默认关闭态零行为变化：不暴露 `context_freehand`、不附着 `[context_freehand]` 状态尺；
//! 2. 完整回合流转：工具回合自动附着状态尺、`inspect` -> `shorten` -> `handoff`（全量与部分交接省略自身）生效；
//! 3. `/freehand status|auto-compact on|off` 实时热切换当前会话并持久化至 `agent.json`。

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::sync::{mpsc, watch};

use crate::acp::{AcpCommand, AcpEvent, SessionUpdate};
use crate::kernel::agent::hooks::ExecutionMode;
use crate::kernel::ai::{
    AssistantMessage, ContentBlock, LlmClient, LlmContext, LlmMessage, LlmUsage, ModelSpec,
    StopReason, StreamDelta, StreamOptions,
};
use crate::kernel::config_store::load_freehand_config;
use crate::kernel::session::freehand::{
    ContextFreehandConfig, FREEHAND_CONTEXT_GUIDELINE, FREEHAND_TOOL_NAME, HANDOFF_APPLIED_MARK,
};
use crate::kernel::tools::BoxFuture;
use crate::kernel::{BuiltinBackend, BuiltinLaunchConfig};

mod terminal;

fn temp_ws(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "sai-freehand-e2e-{tag}-{}-{}",
        std::process::id(),
        rand::random::<u32>()
    ));
    let _ = std::fs::create_dir_all(&dir);
    dir
}

type StepFn = Box<dyn Fn(&ModelSpec, &LlmContext) -> AssistantMessage + Send + Sync>;

struct ScriptedLlm {
    steps: Mutex<VecDeque<StepFn>>,
}

impl ScriptedLlm {
    fn new(steps: Vec<StepFn>) -> Self {
        Self {
            steps: Mutex::new(steps.into()),
        }
    }

    fn text(body: impl Into<String>) -> StepFn {
        let body = body.into();
        Box::new(move |spec, _| AssistantMessage {
            content: vec![ContentBlock::Text { text: body.clone() }],
            api: spec.api,
            provider: spec.provider.clone(),
            model: spec.id.clone(),
            usage: LlmUsage {
                input: 400,
                cache_read: 200,
                output: 40,
                total_tokens: 640,
                cost_usd: 0.002,
                ..Default::default()
            },
            stop_reason: StopReason::Stop,
            error_message: None,
            timestamp: 1,
        })
    }

    fn tool(call_id: &'static str, name: &'static str, args: Value) -> StepFn {
        Box::new(move |spec, _| AssistantMessage {
            content: vec![ContentBlock::ToolCall {
                id: call_id.to_string(),
                name: name.to_string(),
                arguments: args.clone(),
                raw_arguments: None,
            }],
            api: spec.api,
            provider: spec.provider.clone(),
            model: spec.id.clone(),
            usage: LlmUsage {
                input: 500,
                cache_read: 100,
                output: 50,
                total_tokens: 650,
                cost_usd: 0.003,
                ..Default::default()
            },
            stop_reason: StopReason::ToolUse,
            error_message: None,
            timestamp: 1,
        })
    }
}

impl LlmClient for ScriptedLlm {
    fn stream<'a>(
        &'a self,
        model: &'a ModelSpec,
        context: &'a LlmContext,
        _options: &'a StreamOptions,
        delta_tx: Option<mpsc::UnboundedSender<StreamDelta>>,
        _cancel: watch::Receiver<bool>,
    ) -> BoxFuture<'a, AssistantMessage> {
        let step = self
            .steps
            .lock()
            .unwrap()
            .pop_front()
            .expect("unexpected extra LLM call in ScriptedLlm");
        let msg = step(model, context);
        Box::pin(async move {
            if let Some(tx) = delta_tx {
                // 【上下文自管理】【流式模拟】按协议顺序发送工具边界和正文，验证实时界面与回放一致
                for block in &msg.content {
                    match block {
                        ContentBlock::Text { text } => {
                            let _ = tx.send(StreamDelta::Text(text.clone()));
                        }
                        ContentBlock::ToolCall {
                            id,
                            name,
                            arguments,
                            ..
                        } => {
                            let _ = tx.send(StreamDelta::ToolCallStart {
                                id: id.clone(),
                                name: name.clone(),
                            });
                            let _ = tx.send(StreamDelta::ToolCallArguments {
                                id: id.clone(),
                                chunk: arguments.to_string(),
                            });
                            let _ = tx.send(StreamDelta::ToolCallReady {
                                id: id.clone(),
                                name: name.clone(),
                                arguments: arguments.clone(),
                            });
                        }
                        _ => {}
                    }
                }
            }
            msg
        })
    }
}

async fn wait_session_ready(rx: &mut mpsc::UnboundedReceiver<AcpEvent>) -> String {
    let deadline = tokio::time::sleep(Duration::from_secs(10));
    tokio::pin!(deadline);
    loop {
        tokio::select! {
            _ = &mut deadline => panic!("timed out waiting for SessionReady"),
            ev = rx.recv() => match ev {
                Some(AcpEvent::SessionReady { session_id, .. }) => return session_id,
                Some(AcpEvent::Error(e)) => panic!("unexpected error: {e}"),
                None => panic!("channel closed before SessionReady"),
                _ => {}
            }
        }
    }
}

async fn run_prompt(
    backend: &BuiltinBackend,
    rx: &mut mpsc::UnboundedReceiver<AcpEvent>,
    sid: &str,
    prompt_id: u64,
    text: &str,
) -> String {
    backend.send(AcpCommand::Prompt {
        prompt_id,
        session_id: sid.to_string(),
        text: text.to_string(),
        images: Vec::new(),
    });
    let mut chunks = String::new();
    let deadline = tokio::time::sleep(Duration::from_secs(10));
    tokio::pin!(deadline);
    loop {
        tokio::select! {
            _ = &mut deadline => panic!("timed out waiting for PromptFinished(pid={prompt_id})"),
            ev = rx.recv() => match ev {
                Some(AcpEvent::Update { update: SessionUpdate::AgentMessageChunk(t), .. }) => {
                    chunks.push_str(&t);
                }
                Some(AcpEvent::Update { update: SessionUpdate::ToolCall { call_id, .. }
                    | SessionUpdate::ToolCallArgumentDelta { call_id, .. }
                    | SessionUpdate::ToolCallUpdate { call_id, .. }, .. })
                    if matches!(call_id.as_str(), "manage" | "c_short" | "c_ho") => {
                        panic!("末段写入不应在时间线产生工具记录 {call_id}");
                    }
                Some(AcpEvent::PromptFinished { prompt_id: pid, .. }) if pid == prompt_id => {
                    return chunks;
                }
                Some(AcpEvent::Error(e)) => panic!("unexpected AcpEvent::Error: {e}"),
                None => panic!("event channel closed unexpectedly"),
                _ => {}
            }
        }
    }
}

fn joined_tool_result_text(ctx: &LlmContext, tool_name_filter: Option<&str>) -> String {
    ctx.messages
        .iter()
        .rev()
        .find_map(|m| match m {
            LlmMessage::ToolResult {
                tool_name, content, ..
            } if tool_name_filter.is_none_or(|n| n == tool_name) => Some(
                content
                    .iter()
                    .filter_map(|b| match b {
                        ContentBlock::Text { text } => Some(text.as_str()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n"),
            ),
            _ => None,
        })
        .expect("expected matching ToolResult")
}

#[tokio::test]
async fn freehand_e2e_status_line_shorten_handoff_and_slash_toggle() {
    let ws = temp_ws("full-flow");
    std::fs::write(ws.join("notes.txt"), "ALPHA_PAYLOAD\n".repeat(400)).unwrap();
    let models_path = ws.join("models.json");

    let llm = Arc::new(ScriptedLlm::new(vec![
        // Turn 1: read -> 状态尺自动附着在 read 的 ToolResult 上
        ScriptedLlm::tool("c_read", "read", json!({"path": "notes.txt"})),
        Box::new(|spec, ctx| {
            let joined = joined_tool_result_text(ctx, Some("read"));
            assert!(
                joined.contains("[context_freehand] turn 1 | context"),
                "工具回合后应自动附着状态尺，实际: {joined}"
            );
            assert!(ctx.tools.iter().any(|t| t.name == FREEHAND_TOOL_NAME));
            assert!(ctx.system_prompt.contains(FREEHAND_CONTEXT_GUIDELINE));
            AssistantMessage {
                content: vec![ContentBlock::Text {
                    text: "read complete".into(),
                }],
                api: spec.api,
                provider: spec.provider.clone(),
                model: spec.id.clone(),
                usage: LlmUsage {
                    input: 800,
                    output: 20,
                    total_tokens: 820,
                    ..Default::default()
                },
                stop_reason: StopReason::Stop,
                error_message: None,
                timestamp: 2,
            }
        }),
        // 2. 【上下文自管理】【末段缩短】读取标号后提交缩短，等下一条真实输入再验证
        ScriptedLlm::tool("c_insp", FREEHAND_TOOL_NAME, json!({"action": "inspect"})),
        Box::new(|spec, ctx| {
            let insp = joined_tool_result_text(ctx, Some(FREEHAND_TOOL_NAME));
            let read_entry_id = insp
                .lines()
                .find(|line| line.contains("tool read"))
                .and_then(|line| line.split_whitespace().nth(1))
                .expect("expected tool read entry id in inspect output")
                .to_string();
            AssistantMessage {
                content: vec![ContentBlock::ToolCall {
                    id: "c_short".into(),
                    name: FREEHAND_TOOL_NAME.into(),
                    arguments: json!({
                        "action": "shorten",
                        "id": read_entry_id,
                        "summary": "notes.txt contains 400 lines of ALPHA_PAYLOAD"
                    }),
                    raw_arguments: None,
                }],
                api: spec.api,
                provider: spec.provider.clone(),
                model: spec.id.clone(),
                usage: LlmUsage {
                    input: 900,
                    output: 40,
                    total_tokens: 940,
                    ..Default::default()
                },
                stop_reason: StopReason::ToolUse,
                error_message: None,
                timestamp: 3,
            }
        }),
        Box::new(|spec, ctx| {
            let read_text = joined_tool_result_text(ctx, Some("read"));
            assert!(
                read_text.contains("notes.txt contains 400 lines of ALPHA_PAYLOAD")
                    && !read_text.contains("ALPHA_PAYLOAD\nALPHA_PAYLOAD"),
                "shorten 应替换原长输出，实际: {read_text}"
            );
            let wire = serde_json::to_string(&ctx.messages).unwrap();
            assert!(wire.contains("hand off now"));
            assert!(!wire.contains("c_short") && !wire.contains("queued:"));
            assert!(wire.contains("c_insp"), "仍需保留读取过的查询结果");
            ScriptedLlm::tool(
                "c_ho",
                FREEHAND_TOOL_NAME,
                json!({"action":"handoff","summary":"Phase 1 finished: verified notes.txt payload."}),
            )(spec, ctx)
        }),
        Box::new(|spec, ctx| {
            let saw_handoff = ctx.messages.iter().any(|m| match m {
                LlmMessage::User { content, .. } => content.iter().any(|b| match b {
                    ContentBlock::Text { text } => {
                        text.contains("Phase 1 finished: verified notes.txt payload.")
                            && !text.contains(HANDOFF_APPLIED_MARK)
                    }
                    _ => false,
                }),
                _ => false,
            });
            assert!(saw_handoff, "交接摘要应作为新上下文起点");
            let wire = serde_json::to_string(&ctx.messages).unwrap();
            assert!(wire.contains("verify checkpoint") && !wire.contains("c_ho"));
            AssistantMessage {
                content: vec![ContentBlock::Text {
                    text: "handoff done".into(),
                }],
                api: spec.api,
                provider: spec.provider.clone(),
                model: spec.id.clone(),
                usage: LlmUsage {
                    input: 250,
                    output: 15,
                    total_tokens: 265,
                    ..Default::default()
                },
                stop_reason: StopReason::Stop,
                error_message: None,
                timestamp: 5,
            }
        }),
        // Turn 4: `/freehand off` 后不再暴露工具并通过 <runtime-context> 告知模型已切回标准压缩
        Box::new(|spec, ctx| {
            assert!(!ctx.tools.iter().any(|t| t.name == FREEHAND_TOOL_NAME));
            let saw_disable = ctx.messages.iter().any(|m| match m {
                LlmMessage::User { content, .. } => content.iter().any(|b| match b {
                    ContentBlock::Text { text } => text.contains("has been disabled"),
                    _ => false,
                }),
                _ => false,
            });
            assert!(saw_disable, "关闭 FreeHand 后应下发停用增量消息");
            AssistantMessage {
                content: vec![ContentBlock::Text {
                    text: "back to core".into(),
                }],
                api: spec.api,
                provider: spec.provider.clone(),
                model: spec.id.clone(),
                usage: LlmUsage::default(),
                stop_reason: StopReason::Stop,
                error_message: None,
                timestamp: 6,
            }
        }),
    ]));

    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel::<AcpEvent>();
    let backend = BuiltinBackend::spawn_with_client(
        ws.display().to_string(),
        Vec::new(),
        BuiltinLaunchConfig {
            default_mode: Some(ExecutionMode::Yolo),
            models_path: Some(models_path.clone()),
            sessions_dir: Some(ws.join("sessions")),
            memories_dir: Some(ws.join("memories")),
            freehand: Some(ContextFreehandConfig {
                enabled: true,
                auto_compact: false,
            }),
            ..Default::default()
        },
        llm,
        ev_tx,
    );

    backend.send(AcpCommand::NewSession {
        cwd: ws.display().to_string(),
    });
    let sid = wait_session_ready(&mut ev_rx).await;

    for (pid, prompt) in [
        (1, "read notes.txt"),
        (2, "shorten the read output"),
        (3, "hand off now"),
    ] {
        let text = run_prompt(&backend, &mut ev_rx, &sid, pid, prompt).await;
        if pid > 1 {
            assert!(text.is_empty(), "末段写入不应再次请求确认语");
        }
    }
    assert_eq!(
        run_prompt(&backend, &mut ev_rx, &sid, 4, "verify checkpoint").await,
        "handoff done"
    );

    // 校验 `/freehand status` 遥测输出
    let status_out = run_prompt(&backend, &mut ev_rx, &sid, 5, "/freehand status").await;
    assert!(
        status_out.contains("FreeHand (experimental): on"),
        "got: {status_out}"
    );
    assert!(
        status_out.contains("Applied: shorten 1, drop 0 entries, handoff 1 (0 partial, 1 full)"),
        "got: {status_out}"
    );

    // 校验 `/freehand auto-compact on` 与 `/freehand off` 持久化与热切换
    let _ = run_prompt(&backend, &mut ev_rx, &sid, 6, "/freehand auto-compact on").await;
    assert_eq!(
        load_freehand_config(Some(&models_path)),
        ContextFreehandConfig {
            enabled: true,
            auto_compact: true,
        }
    );
    let _ = run_prompt(&backend, &mut ev_rx, &sid, 7, "/freehand off").await;
    assert!(!load_freehand_config(Some(&models_path)).enabled);

    let reply = run_prompt(&backend, &mut ev_rx, &sid, 8, "verify disabled").await;
    assert!(reply.contains("back to core"));

    backend.send(AcpCommand::Shutdown);
    let _ = std::fs::remove_dir_all(&ws);
}

#[tokio::test]
async fn freehand_partial_handoff_omits_self_and_default_off_has_zero_overhead() {
    let ws = temp_ws("partial-and-off");
    std::fs::write(ws.join("alpha.txt"), "alpha_content").unwrap();

    // 1. 默认关闭态回归：工具回合零状态尺、不暴露 context_freehand
    let llm_off = Arc::new(ScriptedLlm::new(vec![
        ScriptedLlm::tool("c_off_read", "read", json!({"path": "alpha.txt"})),
        Box::new(|spec, ctx| {
            assert!(!ctx.tools.iter().any(|t| t.name == FREEHAND_TOOL_NAME));
            let tr = joined_tool_result_text(ctx, Some("read"));
            assert!(!tr.contains("[context_freehand]"), "关闭时不得附着状态尺");
            AssistantMessage {
                content: vec![ContentBlock::Text {
                    text: "off-ok".into(),
                }],
                api: spec.api,
                provider: spec.provider.clone(),
                model: spec.id.clone(),
                usage: LlmUsage::default(),
                stop_reason: StopReason::Stop,
                error_message: None,
                timestamp: 1,
            }
        }),
    ]));
    let (ev_tx_off, mut ev_rx_off) = mpsc::unbounded_channel::<AcpEvent>();
    let backend_off = BuiltinBackend::spawn_with_client(
        ws.display().to_string(),
        Vec::new(),
        BuiltinLaunchConfig {
            default_mode: Some(ExecutionMode::Yolo),
            ephemeral: true,
            ..Default::default()
        },
        llm_off,
        ev_tx_off,
    );
    backend_off.send(AcpCommand::NewSession {
        cwd: ws.display().to_string(),
    });
    let sid_off = wait_session_ready(&mut ev_rx_off).await;
    assert_eq!(
        run_prompt(&backend_off, &mut ev_rx_off, &sid_off, 1, "read alpha").await,
        "off-ok"
    );
    backend_off.send(AcpCommand::Shutdown);

    // 2. 部分 handoff：保留第二轮用户消息并自动省略 handoff 回合自身调用避免摘要重复
    let llm_partial = Arc::new(ScriptedLlm::new(vec![
        ScriptedLlm::text("turn 1 answer"),
        ScriptedLlm::tool("c_i", FREEHAND_TOOL_NAME, json!({"action": "inspect"})),
        Box::new(|spec, ctx| {
            let insp = joined_tool_result_text(ctx, Some(FREEHAND_TOOL_NAME));
            let keep_id = insp
                .lines()
                .find(|l| l.contains("KEEP_ME_VERBATIM"))
                .and_then(|l| l.split_whitespace().nth(1))
                .expect("expected KEEP_ME_VERBATIM entry in inspect")
                .to_string();
            AssistantMessage {
                content: vec![ContentBlock::ToolCall {
                    id: "c_pho".into(),
                    name: FREEHAND_TOOL_NAME.into(),
                    arguments: json!({
                        "action": "handoff",
                        "id": keep_id,
                        "summary": "PARTIAL_SUMMARY_MARKER"
                    }),
                    raw_arguments: None,
                }],
                api: spec.api,
                provider: spec.provider.clone(),
                model: spec.id.clone(),
                usage: LlmUsage::default(),
                stop_reason: StopReason::ToolUse,
                error_message: None,
                timestamp: 3,
            }
        }),
        Box::new(|spec, ctx| {
            let saw_summary = ctx.messages.iter().any(|m| match m {
                LlmMessage::User { content, .. } => content.iter().any(|b| match b {
                    ContentBlock::Text { text } => text.contains("PARTIAL_SUMMARY_MARKER"),
                    _ => false,
                }),
                _ => false,
            });
            let saw_kept_user = ctx.messages.iter().any(|m| match m {
                LlmMessage::User { content, .. } => content.iter().any(|b| match b {
                    ContentBlock::Text { text } => text.contains("KEEP_ME_VERBATIM"),
                    _ => false,
                }),
                _ => false,
            });
            let saw_handoff_call_echo = ctx.messages.iter().any(|m| match m {
                LlmMessage::Assistant(a) => a.content.iter().any(|b| match b {
                    ContentBlock::ToolCall { id, .. } => id == "c_pho",
                    _ => false,
                }),
                _ => false,
            });
            assert!(saw_summary, "部分交接后应包含交接摘要检查点");
            assert!(!ctx.system_prompt.contains(FREEHAND_CONTEXT_GUIDELINE));
            let guides = ctx.messages.iter().filter(|m| {
                let LlmMessage::User { content, .. } = m else { return false };
                matches!(content.as_slice(), [ContentBlock::Text { text }]
                    if text.starts_with("<runtime-context") && text.contains(FREEHAND_CONTEXT_GUIDELINE))
            }).count();
            assert_eq!(guides, 1, "部分交接移除了运行期指引，应按需补充一次");
            assert!(
                saw_kept_user,
                "部分交接后应原样保留 keep_from_id 及之后的消息"
            );
            assert!(
                !saw_handoff_call_echo,
                "部分交接后应省略 handoff 回合自身工具调用避免摘要重复"
            );
            AssistantMessage {
                content: vec![ContentBlock::Text {
                    text: "partial-ok".into(),
                }],
                api: spec.api,
                provider: spec.provider.clone(),
                model: spec.id.clone(),
                usage: LlmUsage::default(),
                stop_reason: StopReason::Stop,
                error_message: None,
                timestamp: 4,
            }
        }),
    ]));
    let (ev_tx_p, mut ev_rx_p) = mpsc::unbounded_channel::<AcpEvent>();
    let backend_p = BuiltinBackend::spawn_with_client(
        ws.display().to_string(),
        Vec::new(),
        BuiltinLaunchConfig {
            default_mode: Some(ExecutionMode::Yolo),
            ephemeral: true,
            freehand: Some(ContextFreehandConfig::default()),
            ..Default::default()
        },
        llm_partial,
        ev_tx_p,
    );
    backend_p.send(AcpCommand::NewSession {
        cwd: ws.display().to_string(),
    });
    let sid_p = wait_session_ready(&mut ev_rx_p).await;
    assert_eq!(
        run_prompt(&backend_p, &mut ev_rx_p, &sid_p, 1, "first turn to archive").await,
        "turn 1 answer"
    );
    let _ = run_prompt(&backend_p, &mut ev_rx_p, &sid_p, 2, "/freehand on").await;
    assert_eq!(
        run_prompt(&backend_p, &mut ev_rx_p, &sid_p, 3, "KEEP_ME_VERBATIM").await,
        ""
    );
    assert_eq!(
        run_prompt(&backend_p, &mut ev_rx_p, &sid_p, 4, "verify partial").await,
        "partial-ok"
    );
    backend_p.send(AcpCommand::Shutdown);
    let _ = std::fs::remove_dir_all(&ws);
}

/// 【上下文自管理】【批次全流程】无参数，从真实调度器调用新版接口，核对后续请求、持久化与客户端回放，无返回值。
#[tokio::test]
async fn freehand_ops_preview_commit_and_restore_through_backend() {
    use crate::kernel::session::jsonl_store::JsonlSessionStore;
    let ws = temp_ws("ops");
    let sessions = ws.join("sessions");
    let args = json!({"ops":[{"op":"shorten","ids":["1..2"],"text":"prior review"}]});
    let mut preview = args.clone();
    preview["ops"]
        .as_array_mut()
        .unwrap()
        .push(json!({"op":"recall","ids":["1"]}));
    preview["preview"] = json!(true);
    let llm = Arc::new(ScriptedLlm::new(vec![
        ScriptedLlm::text("PRIOR_ANSWER".repeat(500)),
        ScriptedLlm::tool("plan", FREEHAND_TOOL_NAME, preview),
        Box::new(move |spec, ctx| {
            // 1. 【上下文自管理】【预览请求】只公开 ops，调用后第一轮原文仍在
            let schema = ctx
                .tools
                .iter()
                .find(|s| s.name == FREEHAND_TOOL_NAME)
                .unwrap();
            assert_eq!(schema.parameters["required"], json!(["ops"]));
            assert!(schema.parameters["properties"].get("action").is_none());
            let receipt = joined_tool_result_text(ctx, Some(FREEHAND_TOOL_NAME));
            assert!(
                receipt.contains("preview: merge 1,2 -> s1") && !receipt.contains("edits applied")
            );
            assert!(
                serde_json::to_string(&ctx.messages)
                    .unwrap()
                    .contains("PRIOR_ANSWER")
            );
            assert!(receipt.contains("Original entry 1 ") && receipt.contains("first question"));
            let mut msg = ScriptedLlm::tool("manage", FREEHAND_TOOL_NAME, args.clone())(spec, ctx);
            msg.content.insert(
                0,
                ContentBlock::Text {
                    text: "answer before edit".into(),
                },
            );
            msg.content.push(ContentBlock::Text {
                text: "unnecessary confirmation".into(),
            });
            msg
        }),
        Box::new(|spec, ctx| {
            // 2. 【上下文自管理】【确认生效】预览回执仍可见，成功写入只保存正文和编辑
            let wire = serde_json::to_string(&ctx.messages).unwrap();
            assert!(wire.contains("answer before edit") && wire.contains("after commit"));
            assert!(!wire.contains("\"manage\"") && !wire.contains("queued:"));
            assert!(wire.contains("[ctx:s1 source:1..2]") && !wire.contains("PRIOR_ANSWER"));
            assert!(wire.contains("[ctx:3 assistant:2]"));
            ScriptedLlm::text("committed")(spec, ctx)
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
    run_prompt(&backend, &mut rx, &sid, 1, "first question").await;
    assert_eq!(
        run_prompt(&backend, &mut rx, &sid, 2, "summarize").await,
        "answer before edit"
    );
    assert_eq!(
        run_prompt(&backend, &mut rx, &sid, 3, "after commit").await,
        "committed"
    );
    // 3. 【上下文自管理】【重载】检查回放原始对话和请求副本相互独立，预览没有写入任何编辑
    let (path, tree) = JsonlSessionStore::new(sessions).load(&sid, None).unwrap();
    let file = std::fs::read_to_string(path).unwrap();
    assert!(!file.contains("\"manage\"") && !file.contains("queued:"));
    assert_eq!(file.matches("answer before edit").count(), 1);
    assert!(!file.contains("unnecessary confirmation"));
    assert_eq!(tree.entries.iter().filter(|e| e.batch.is_some()).count(), 1);
    assert!(
        tree.stats_summary(None)
            .contains("calls=2 operations=3 applied_entries=2")
    );
    assert!(
        serde_json::to_string(&tree.model_messages())
            .unwrap()
            .contains("[ctx:s1 source:1..2]")
    );
    let replay = format!("{:?}", tree.replay_updates());
    assert!(replay.contains("PRIOR_ANSWER") && !replay.contains("[ctx:"));
    assert!(replay.contains("answer before edit") && !replay.contains("queued:"));
    backend.send(AcpCommand::Shutdown);
    std::fs::remove_dir_all(ws).unwrap();
}
