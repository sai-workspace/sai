//! 【内置内核】【实时插话解除命令阻塞回归测试】验证前台长耗时/卡死 `bash` 命令与
//! `manage_task(wait)` 在运行期间收到用户 `Ctrl+S` 并发插话时能立即让出前台不卡死。

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::json;
use tokio::sync::{mpsc, watch};

use crate::acp::{AcpCommand, AcpEvent, SessionUpdate};
use crate::kernel::agent::hooks::ExecutionMode;
use crate::kernel::ai::{
    AssistantMessage, ContentBlock, LlmClient, LlmContext, LlmMessage, LlmUsage, ModelSpec,
    StopReason, StreamDelta, StreamOptions,
};
use crate::kernel::tools::BoxFuture;
use crate::kernel::{BuiltinBackend, BuiltinLaunchConfig};

fn temp_ws(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "sai-steer-test-{tag}-{}-{}",
        std::process::id(),
        rand::random::<u32>()
    ));
    let _ = std::fs::create_dir_all(&dir);
    dir
}

type StepFn = Box<dyn Fn(&ModelSpec, &LlmContext) -> AssistantMessage + Send + Sync>;

struct SteerMockLlm {
    steps: Mutex<VecDeque<StepFn>>,
    seen: Mutex<Vec<LlmContext>>,
}

impl SteerMockLlm {
    fn new(steps: Vec<StepFn>) -> Self {
        Self {
            steps: Mutex::new(VecDeque::from(steps)),
            seen: Mutex::new(Vec::new()),
        }
    }

    fn tool_call(call_id: &str, name: &str, args: serde_json::Value) -> StepFn {
        let cid = call_id.to_string();
        let nm = name.to_string();
        Box::new(move |model, _ctx| AssistantMessage {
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
                input: 50,
                output: 10,
                total_tokens: 60,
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
                input: 50,
                output: 10,
                total_tokens: 60,
                ..LlmUsage::default()
            },
            stop_reason: StopReason::Stop,
            error_message: None,
            timestamp: 1,
        })
    }
}

impl LlmClient for SteerMockLlm {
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
            None => Self::text("fallback")(model, context),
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

async fn recv_ev(rx: &mut mpsc::UnboundedReceiver<AcpEvent>) -> AcpEvent {
    tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("等待内核事件超时（发生阻塞缺陷）")
        .expect("事件通道提前关闭")
}

#[tokio::test]
async fn user_ctrl_s_steer_immediately_unblocks_hung_bash_and_allows_stopping_bg_task() {
    let ws = temp_ws("hung-bash");
    let long_cmd = if cfg!(windows) {
        "Start-Sleep -Seconds 30"
    } else {
        "sleep 30"
    };

    // 1. 首步发起一个卡住 30 秒的前台 bash；第 2 步收到用户插话与 bg-1 句柄后立即调用 manage_task(stop)；第 3 步收尾回复
    let llm = Arc::new(SteerMockLlm::new(vec![
        SteerMockLlm::tool_call("call_hung", "bash", json!({ "command": long_cmd })),
        SteerMockLlm::tool_call(
            "call_stop",
            "manage_task",
            json!({ "action": "stop", "task_id": "bg-1" }),
        ),
        SteerMockLlm::text("已立即终止无关命令 bg-1"),
    ]));

    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
    let launch = BuiltinLaunchConfig {
        ephemeral: true,
        default_mode: Some(ExecutionMode::Yolo),
        ..BuiltinLaunchConfig::default()
    };
    let backend = BuiltinBackend::spawn_with_client(
        ws.to_string_lossy().into_owned(),
        Vec::new(),
        launch,
        llm.clone(),
        ev_tx,
    );

    let _ = recv_ev(&mut ev_rx).await; // Initialized
    backend.send(AcpCommand::NewSession {
        cwd: ws.to_string_lossy().into_owned(),
    });
    let sid = loop {
        if let AcpEvent::SessionReady { session_id, .. } = recv_ev(&mut ev_rx).await {
            break session_id;
        }
    };

    let started = Instant::now();
    backend.send(AcpCommand::Prompt {
        prompt_id: 1,
        session_id: sid.clone(),
        text: "检查工作区工具".into(),
        images: Vec::new(),
    });

    // 等待卡死 bash 工具进入 Running 状态后，模拟用户按 Ctrl+S 并发强发插话
    let mut sent_steer = false;
    let mut finished_pids = Vec::new();
    let mut final_text = String::new();
    while finished_pids.len() < 2 {
        match recv_ev(&mut ev_rx).await {
            AcpEvent::Update {
                update:
                    SessionUpdate::ToolCall {
                        call_id, status, ..
                    },
                ..
            } if !sent_steer && call_id == "call_hung" && status == "in_progress" => {
                // 给子进程 80ms 启动进入阻塞态，再发送用户 Ctrl+S 并发插话
                tokio::time::sleep(Duration::from_millis(80)).await;
                backend.send(AcpCommand::Prompt {
                    prompt_id: 2,
                    session_id: sid.clone(),
                    text: "和 /usr/bin/workbuddy 毫无关系，打开这个干啥？".into(),
                    images: Vec::new(),
                });
                sent_steer = true;
            }
            AcpEvent::Update {
                update: SessionUpdate::AgentMessageChunk(chunk),
                ..
            } => final_text.push_str(&chunk),
            AcpEvent::PromptFinished { prompt_id, .. } => {
                finished_pids.push(prompt_id);
            }
            _ => {}
        }
    }

    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_secs(4),
        "用户 Ctrl+S 强发消息必须在秒级解除卡死命令阻塞，实际耗时 {elapsed:?}"
    );
    assert!(sent_steer);
    assert!(final_text.contains("已立即终止无关命令 bg-1"));

    // 校验第 2 次 LLM 调用同时收到“因用户插话转入后台 bg-1”的工具结果与用户的真实插话消息
    let seen = llm.seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 3);
    let second_ctx = &seen[1];
    let has_yielded_tool_res = second_ctx.messages.iter().any(|m| match m {
        LlmMessage::ToolResult {
            tool_call_id,
            content,
            ..
        } if tool_call_id == "call_hung" => content.iter().any(|b| match b {
            ContentBlock::Text { text } => {
                text.contains("live steering message") && text.contains("bg-1")
            }
            _ => false,
        }),
        _ => false,
    });
    assert!(
        has_yielded_tool_res,
        "卡死命令在用户插话后必须立即转入后台并返回 bg-1 句柄"
    );
    let has_user_steer = second_ctx.messages.iter().any(|m| match m {
        LlmMessage::User { content, .. } => content.iter().any(|b| match b {
            ContentBlock::Text { text } => text.contains("毫无关系"),
            _ => false,
        }),
        _ => false,
    });
    assert!(has_user_steer, "下一跳 LLM 必须立即收到用户的 Ctrl+S 插话");

    backend.shutdown().await;
    let _ = std::fs::remove_dir_all(&ws);
}

#[tokio::test]
async fn user_ctrl_s_steer_immediately_unblocks_manage_task_wait() {
    let ws = temp_ws("hung-wait");
    let long_cmd = if cfg!(windows) {
        "Start-Sleep -Seconds 30"
    } else {
        "sleep 30"
    };

    let llm = Arc::new(SteerMockLlm::new(vec![
        SteerMockLlm::tool_call(
            "call_bg",
            "bash",
            json!({ "command": long_cmd, "background": true, "wait_seconds": 0.1 }),
        ),
        SteerMockLlm::tool_call(
            "call_wait",
            "manage_task",
            json!({ "action": "wait", "task_id": "bg-1", "wait_seconds": 30 }),
        ),
        SteerMockLlm::tool_call(
            "call_stop",
            "manage_task",
            json!({ "action": "stop", "task_id": "bg-1" }),
        ),
        SteerMockLlm::text("已提前结束等待并停止后台任务"),
    ]));

    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
    let launch = BuiltinLaunchConfig {
        ephemeral: true,
        default_mode: Some(ExecutionMode::Yolo),
        ..BuiltinLaunchConfig::default()
    };
    let backend = BuiltinBackend::spawn_with_client(
        ws.to_string_lossy().into_owned(),
        Vec::new(),
        launch,
        llm.clone(),
        ev_tx,
    );

    let _ = recv_ev(&mut ev_rx).await;
    backend.send(AcpCommand::NewSession {
        cwd: ws.to_string_lossy().into_owned(),
    });
    let sid = loop {
        if let AcpEvent::SessionReady { session_id, .. } = recv_ev(&mut ev_rx).await {
            break session_id;
        }
    };

    let started = Instant::now();
    backend.send(AcpCommand::Prompt {
        prompt_id: 1,
        session_id: sid.clone(),
        text: "后台启动并等待任务".into(),
        images: Vec::new(),
    });

    let mut sent_steer = false;
    let mut finished_pids = Vec::new();
    while finished_pids.len() < 2 {
        match recv_ev(&mut ev_rx).await {
            AcpEvent::Update {
                update:
                    SessionUpdate::ToolCall {
                        call_id, status, ..
                    },
                ..
            } if !sent_steer && call_id == "call_wait" && status == "in_progress" => {
                tokio::time::sleep(Duration::from_millis(80)).await;
                backend.send(AcpCommand::Prompt {
                    prompt_id: 2,
                    session_id: sid.clone(),
                    text: "别等了，先停掉".into(),
                    images: Vec::new(),
                });
                sent_steer = true;
            }
            AcpEvent::PromptFinished { prompt_id, .. } => {
                finished_pids.push(prompt_id);
            }
            _ => {}
        }
    }

    assert!(
        started.elapsed() < Duration::from_secs(4),
        "manage_task(wait) 必须在收到用户 Ctrl+S 时立即解除等待"
    );
    let seen = llm.seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 4);
    let wait_yielded = seen[2].messages.iter().any(|m| match m {
        LlmMessage::ToolResult {
            tool_call_id,
            content,
            ..
        } if tool_call_id == "call_wait" => content.iter().any(|b| match b {
            ContentBlock::Text { text } => text.contains("实时插话"),
            _ => false,
        }),
        _ => false,
    });
    assert!(
        wait_yielded,
        "manage_task(wait) 结果应标明因用户实时插话提前结束等待"
    );

    backend.shutdown().await;
    let _ = std::fs::remove_dir_all(&ws);
}
