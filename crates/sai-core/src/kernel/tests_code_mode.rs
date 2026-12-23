//! 【内置内核】【Code Mode 持久 JS 沙盒回归测试】全面验证对标 Codex 的 `exec` + `wait` 运行时：
//! 1. `// @exec: {...}` Pragma 解析、`Promise.all` 并发嵌套工具调度与跨 Cell `store`/`load` 持久化；
//! 2. `setTimeout` 事件循环排空、短窗口 `yield` 与 `wait` 续等、以及 `terminate: true` 硬中断死循环；
//! 3. `CodeModeOnly` 模式下拦截直调业务工具、允许 `ask_user` 顶层保留与 `exec` 内嵌执行；
//! 4. `/tools` 与 `/codemode` 斜杠指令实时切换。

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
use crate::kernel::tools::BoxFuture;
use crate::kernel::tools::exposure::{ToolMode, ToolPolicyConfig};
use crate::kernel::{BuiltinBackend, BuiltinLaunchConfig};

fn temp_ws(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "sai-codemode-test-{tag}-{}-{}",
        std::process::id(),
        rand::random::<u32>()
    ));
    let _ = std::fs::create_dir_all(&dir);
    dir
}

type StepFn = Box<dyn Fn(&ModelSpec, &LlmContext) -> AssistantMessage + Send + Sync>;

struct CodeModeMockLlm {
    steps: Mutex<VecDeque<StepFn>>,
    seen: Mutex<Vec<LlmContext>>,
}

impl CodeModeMockLlm {
    fn new(steps: Vec<StepFn>) -> Self {
        Self {
            steps: Mutex::new(VecDeque::from(steps)),
            seen: Mutex::new(Vec::new()),
        }
    }

    fn tool_calls(calls: Vec<(&str, &str, Value)>) -> StepFn {
        let owned: Vec<(String, String, Value)> = calls
            .into_iter()
            .map(|(id, name, args)| (id.to_string(), name.to_string(), args))
            .collect();
        Box::new(move |model, _ctx| AssistantMessage {
            content: owned
                .iter()
                .map(|(id, name, args)| ContentBlock::ToolCall {
                    id: id.clone(),
                    name: name.clone(),
                    arguments: args.clone(),
                    raw_arguments: None,
                })
                .collect(),
            api: model.api,
            provider: model.provider.clone(),
            model: model.id.clone(),
            usage: LlmUsage {
                input: 40,
                output: 10,
                total_tokens: 50,
                ..LlmUsage::default()
            },
            stop_reason: StopReason::ToolUse,
            error_message: None,
            timestamp: 1,
        })
    }

    fn text(body: &str) -> StepFn {
        let b = body.to_string();
        Box::new(move |model, _ctx| AssistantMessage {
            content: vec![ContentBlock::Text { text: b.clone() }],
            api: model.api,
            provider: model.provider.clone(),
            model: model.id.clone(),
            usage: LlmUsage {
                input: 40,
                output: 10,
                total_tokens: 50,
                ..LlmUsage::default()
            },
            stop_reason: StopReason::Stop,
            error_message: None,
            timestamp: 1,
        })
    }

    fn seen_contexts(&self) -> Vec<LlmContext> {
        self.seen.lock().unwrap().clone()
    }
}

impl LlmClient for CodeModeMockLlm {
    fn stream<'a>(
        &'a self,
        model: &'a ModelSpec,
        context: &'a LlmContext,
        _options: &'a StreamOptions,
        delta_tx: Option<mpsc::UnboundedSender<StreamDelta>>,
        _cancel: watch::Receiver<bool>,
    ) -> BoxFuture<'a, AssistantMessage> {
        self.seen.lock().unwrap().push(context.clone());
        let step = self.steps.lock().unwrap().pop_front();
        let msg = match step {
            Some(f) => f(model, context),
            None => Self::text("done")(model, context),
        };
        Box::pin(async move {
            if let Some(tx) = delta_tx {
                let text = msg.joined_text();
                if !text.is_empty() {
                    let _ = tx.send(StreamDelta::Text(text));
                }
            }
            msg
        })
    }
}

async fn wait_session_ready(rx: &mut mpsc::UnboundedReceiver<AcpEvent>) -> String {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let evt = tokio::time::timeout_at(deadline, rx.recv())
            .await
            .expect("SessionReady timeout")
            .expect("channel closed");
        if let AcpEvent::SessionReady { session_id, .. } = evt {
            return session_id;
        }
    }
}

async fn collect_until_prompt_finished(
    rx: &mut mpsc::UnboundedReceiver<AcpEvent>,
    target_pid: u64,
) -> (String, Vec<AcpEvent>) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    let mut text = String::new();
    let mut events = Vec::new();
    loop {
        let evt = tokio::time::timeout_at(deadline, rx.recv())
            .await
            .expect("PromptFinished timeout")
            .expect("channel closed");
        if let AcpEvent::Update {
            update: SessionUpdate::AgentMessageChunk(chunk),
            ..
        } = &evt
        {
            text.push_str(chunk);
        }
        let done = matches!(
            &evt,
            AcpEvent::PromptFinished { prompt_id, .. } if *prompt_id == target_pid
        );
        events.push(evt);
        if done {
            return (text, events);
        }
    }
}

#[tokio::test]
async fn code_mode_exec_pragma_parallel_tools_and_cross_cell_store() {
    let ws = temp_ws("codemode-store");
    std::fs::write(ws.join("alpha.txt"), "ALPHA_VAL").unwrap();
    std::fs::write(ws.join("beta.txt"), "BETA_VAL").unwrap();

    let cell1 = "\
// @exec: {\"yield_time_ms\": 5000, \"max_output_tokens\": 2000}
const [a, b] = await Promise.all([
  tools.read({ path: 'alpha.txt' }),
  tools.read({ path: 'beta.txt' }),
]);
store('combined', { a, b });
text('stored ok');
";
    let cell2 = "\
const saved = load('combined');
text('loaded:' + saved.a.includes('ALPHA_VAL') + ':' + saved.b.includes('BETA_VAL'));
";

    let llm = Arc::new(CodeModeMockLlm::new(vec![
        CodeModeMockLlm::tool_calls(vec![("e1", "exec", json!({ "code": cell1 }))]),
        CodeModeMockLlm::tool_calls(vec![("e2", "exec", json!({ "code": cell2 }))]),
        CodeModeMockLlm::text("codemode ok"),
    ]));

    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
    let backend = BuiltinBackend::spawn_with_clients(
        ws.to_string_lossy().into_owned(),
        Vec::new(),
        BuiltinLaunchConfig {
            ephemeral: true,
            default_mode: Some(ExecutionMode::Yolo),
            tool_policy: Some(ToolPolicyConfig {
                mode: ToolMode::CodeMode,
                ..ToolPolicyConfig::default()
            }),
            ..BuiltinLaunchConfig::default()
        },
        llm.clone(),
        None,
        ev_tx,
    );
    backend.send(AcpCommand::NewSession {
        cwd: ws.to_string_lossy().into_owned(),
    });
    let sid = wait_session_ready(&mut ev_rx).await;

    backend.send(AcpCommand::Prompt {
        prompt_id: 1,
        session_id: sid,
        text: "run code mode".into(),
        images: Vec::new(),
    });
    let (reply, _) = collect_until_prompt_finished(&mut ev_rx, 1).await;
    assert!(reply.contains("codemode ok"));

    let seen = llm.seen_contexts();
    let last_msgs = &seen[2].messages;
    let joined_tool_out: String = last_msgs
        .iter()
        .filter_map(|m| match m {
            LlmMessage::ToolResult {
                tool_name, content, ..
            } if tool_name == "exec" => Some(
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
        .collect::<Vec<_>>()
        .join("\n---\n");
    assert!(
        joined_tool_out.contains("loaded:true:true"),
        "跨 Cell store/load 与 Promise.all 并行嵌套工具应成功: {joined_tool_out}"
    );

    backend.shutdown().await;
    let _ = std::fs::remove_dir_all(&ws);
}

/// 【内置内核】【Code Mode 图片】无参数，验证嵌套 read 的多文件文本与图片自动回传到模型上下文，无返回值。
#[tokio::test]
async fn code_mode_nested_read_forwards_images_and_batch_text_to_model() {
    let ws = temp_ws("codemode-images");
    std::fs::write(ws.join("one.txt"), "ONE_MULTI_TEXT").unwrap();
    std::fs::write(ws.join("two.txt"), "TWO_MULTI_TEXT").unwrap();
    std::fs::write(ws.join("shot.png"), b"fake-png-bytes").unwrap();
    std::fs::write(ws.join("shot2.png"), b"shot2-png").unwrap();

    let script = "\
const [bundle, gallery] = await Promise.all([
  tools.read({ paths: ['one.txt', 'two.txt'] }),
  tools.read({ paths: ['shot.png', 'shot2.png'] }),
]);
text('bundle:' + bundle.includes('ONE_MULTI_TEXT') + ':' + bundle.includes('TWO_MULTI_TEXT'));
text('gallery:' + gallery.includes('shot.png') + ':' + gallery.includes('shot2.png'));
";

    let llm = Arc::new(CodeModeMockLlm::new(vec![
        CodeModeMockLlm::tool_calls(vec![("e1", "exec", json!({ "code": script }))]),
        CodeModeMockLlm::text("images ok"),
    ]));

    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
    let backend = BuiltinBackend::spawn_with_clients(
        ws.to_string_lossy().into_owned(),
        Vec::new(),
        BuiltinLaunchConfig {
            ephemeral: true,
            default_mode: Some(ExecutionMode::Yolo),
            tool_policy: Some(ToolPolicyConfig {
                mode: ToolMode::CodeMode,
                ..ToolPolicyConfig::default()
            }),
            ..BuiltinLaunchConfig::default()
        },
        llm.clone(),
        None,
        ev_tx,
    );
    backend.send(AcpCommand::NewSession {
        cwd: ws.to_string_lossy().into_owned(),
    });
    let sid = wait_session_ready(&mut ev_rx).await;

    backend.send(AcpCommand::Prompt {
        prompt_id: 1,
        session_id: sid,
        text: "read multiple files and an image".into(),
        images: Vec::new(),
    });
    let (reply, _) = collect_until_prompt_finished(&mut ev_rx, 1).await;
    assert!(reply.contains("images ok"));

    let seen = llm.seen_contexts();
    let exec_content = seen[1]
        .messages
        .iter()
        .find_map(|message| match message {
            LlmMessage::ToolResult {
                tool_name, content, ..
            } if tool_name == "exec" => Some(content),
            _ => None,
        })
        .expect("exec tool result should exist");
    let text = exec_content
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(text.contains("bundle:true:true"), "{text}");
    assert!(text.contains("gallery:true:true"), "{text}");
    let images: Vec<_> = exec_content
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Image { mime_type, data }
            | ContentBlock::ToolImage { mime_type, data } => {
                Some((mime_type.as_str(), data.as_str()))
            }
            _ => None,
        })
        .collect();
    assert_eq!(images.len(), 2, "批量图片应全部附加且不重复");
    assert!(images.iter().all(|(mime, _)| *mime == "image/png"));
    let payloads: Vec<&str> = images.iter().map(|(_, data)| *data).collect();
    assert_eq!(payloads, ["ZmFrZS1wbmctYnl0ZXM=", "c2hvdDItcG5n"]);

    backend.shutdown().await;
    let _ = std::fs::remove_dir_all(&ws);
}

#[tokio::test]
async fn code_mode_yield_wait_and_terminate_infinite_loop() {
    let ws = temp_ws("codemode-yield-kill");

    let yield_script = "\
text('phase-1');
setTimeout(() => { text('phase-2-after-timer'); }, 220);
";
    let spin_script = "while (true) {}";

    let llm = Arc::new(CodeModeMockLlm::new(vec![
        // 1. 先运行定时器脚本（短 yield 窗口触发 Script yielded）
        CodeModeMockLlm::tool_calls(vec![(
            "y1",
            "exec",
            json!({ "code": yield_script, "yield_time_ms": 50 }),
        )]),
        // 2. 从上一个 ToolResult 中提取 cell_id 并调用 wait 续等
        Box::new(|model, ctx| {
            let cell_id = extract_last_cell_id(ctx).expect("should yield a cell_id");
            CodeModeMockLlm::tool_calls(vec![(
                "w1",
                "wait",
                json!({ "cell_id": cell_id, "yield_time_ms": 3000 }),
            )])(model, ctx)
        }),
        // 3. 运行同步死循环并主动 terminate 强杀
        CodeModeMockLlm::tool_calls(vec![(
            "s1",
            "exec",
            json!({ "code": spin_script, "yield_time_ms": 80 }),
        )]),
        Box::new(|model, ctx| {
            let cell_id = extract_last_cell_id(ctx).expect("spin cell should yield cell_id");
            CodeModeMockLlm::tool_calls(vec![(
                "w2",
                "wait",
                json!({ "cell_id": cell_id, "terminate": true }),
            )])(model, ctx)
        }),
        CodeModeMockLlm::text("lifecycle verified"),
    ]));

    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
    let backend = BuiltinBackend::spawn_with_clients(
        ws.to_string_lossy().into_owned(),
        Vec::new(),
        BuiltinLaunchConfig {
            ephemeral: true,
            default_mode: Some(ExecutionMode::Yolo),
            tool_policy: Some(ToolPolicyConfig {
                mode: ToolMode::CodeMode,
                ..ToolPolicyConfig::default()
            }),
            ..BuiltinLaunchConfig::default()
        },
        llm.clone(),
        None,
        ev_tx,
    );
    backend.send(AcpCommand::NewSession {
        cwd: ws.to_string_lossy().into_owned(),
    });
    let sid = wait_session_ready(&mut ev_rx).await;

    backend.send(AcpCommand::Prompt {
        prompt_id: 1,
        session_id: sid,
        text: "test yield and terminate".into(),
        images: Vec::new(),
    });
    let (reply, _) = collect_until_prompt_finished(&mut ev_rx, 1).await;
    assert!(reply.contains("lifecycle verified"));

    let seen = llm.seen_contexts();
    let all_wait_outputs: Vec<String> = seen
        .last()
        .unwrap()
        .messages
        .iter()
        .filter_map(|m| match m {
            LlmMessage::ToolResult {
                tool_name, content, ..
            } if tool_name == "wait" => Some(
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
        .collect();
    assert!(
        all_wait_outputs
            .iter()
            .any(|s| s.contains("phase-2-after-timer")),
        "wait 续等应收到定时器产出: {all_wait_outputs:?}"
    );
    assert!(
        all_wait_outputs
            .iter()
            .any(|s| s.contains("Script terminated")),
        "wait(terminate=true) 应通过中断钩子终止死循环 Cell: {all_wait_outputs:?}"
    );

    backend.shutdown().await;
    let _ = std::fs::remove_dir_all(&ws);
}

#[tokio::test]
async fn code_mode_only_blocks_direct_business_tool_and_slash_switches_live() {
    let ws = temp_ws("codemode-only");
    std::fs::write(ws.join("hello.txt"), "HELLO_ONLY").unwrap();

    let llm = Arc::new(CodeModeMockLlm::new(vec![
        // 1. CodeModeOnly 模式下直接调用 read 应被路由器拒绝
        CodeModeMockLlm::tool_calls(vec![("d1", "read", json!({ "path": "hello.txt" }))]),
        // 2. 改由 exec 内嵌调用 tools.read 应成功
        CodeModeMockLlm::tool_calls(vec![(
            "e1",
            "exec",
            json!({ "code": "const txt = await tools.read({ path: 'hello.txt' }); text(txt);" }),
        )]),
        CodeModeMockLlm::text("only mode verified"),
    ]));

    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
    let launch = BuiltinLaunchConfig {
        ephemeral: true,
        default_mode: Some(ExecutionMode::Yolo),
        tool_policy: Some(ToolPolicyConfig {
            mode: ToolMode::CodeModeOnly,
            ..ToolPolicyConfig::default()
        }),
        ..BuiltinLaunchConfig::default()
    };
    let backend = BuiltinBackend::spawn_with_clients(
        ws.to_string_lossy().into_owned(),
        Vec::new(),
        launch,
        llm.clone(),
        None,
        ev_tx,
    );
    backend.send(AcpCommand::NewSession {
        cwd: ws.to_string_lossy().into_owned(),
    });
    let sid = wait_session_ready(&mut ev_rx).await;

    backend.send(AcpCommand::Prompt {
        prompt_id: 1,
        session_id: sid.clone(),
        text: "read file in code_mode_only".into(),
        images: Vec::new(),
    });
    let (reply, _) = collect_until_prompt_finished(&mut ev_rx, 1).await;
    assert!(reply.contains("only mode verified"));

    let seen = llm.seen_contexts();
    let top_names: Vec<&str> = seen[0].tools.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(top_names, vec!["exec", "wait", "ask_user"]);

    let direct_read_rejected = seen[1].messages.iter().any(|m| {
        matches!(
            m,
            LlmMessage::ToolResult {
                tool_name,
                is_error: true,
                ..
            } if tool_name == "read"
        )
    });
    assert!(direct_read_rejected, "CodeModeOnly 必须拦截直接调用 read");

    let exec_succeeded = seen[2].messages.iter().any(|m| match m {
        LlmMessage::ToolResult {
            tool_name,
            is_error: false,
            content,
            ..
        } if tool_name == "exec" => content
            .iter()
            .any(|b| matches!(b, ContentBlock::Text { text } if text.contains("HELLO_ONLY"))),
        _ => false,
    });
    assert!(
        exec_succeeded,
        "CodeModeOnly 通过 exec 调用 tools.read 必须成功"
    );

    // 3. 验证 /tools 与 /codemode off 斜杠指令实时生效
    backend.send(AcpCommand::Prompt {
        prompt_id: 2,
        session_id: sid.clone(),
        text: "/tools".into(),
        images: Vec::new(),
    });
    let (tools_reply, _) = collect_until_prompt_finished(&mut ev_rx, 2).await;
    assert!(tools_reply.contains("code_mode_only"));

    backend.send(AcpCommand::Prompt {
        prompt_id: 3,
        session_id: sid,
        text: "/codemode off".into(),
        images: Vec::new(),
    });
    let (cm_reply, _) = collect_until_prompt_finished(&mut ev_rx, 3).await;
    assert!(cm_reply.contains("`direct`"));

    backend.shutdown().await;
    let _ = std::fs::remove_dir_all(&ws);
}

fn extract_last_cell_id(ctx: &LlmContext) -> Option<String> {
    ctx.messages.iter().rev().find_map(|m| {
        let LlmMessage::ToolResult { content, .. } = m else {
            return None;
        };
        for b in content {
            if let ContentBlock::Text { text } = b
                && let Some(pos) = text.find("cell-")
            {
                let rest = &text[pos..];
                let id: String = rest
                    .chars()
                    .take_while(|c| c.is_ascii_alphanumeric() || *c == '-')
                    .collect();
                if id.len() > 5 {
                    return Some(id);
                }
            }
        }
        None
    })
}
