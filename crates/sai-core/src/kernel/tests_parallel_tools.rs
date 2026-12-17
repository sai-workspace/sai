//! 【内置内核】【并行工具批执行与审批解耦回归测试】验证分段 `RwLock` 屏障、免审批只读工具穿透、
//! 可变工具按序审批链与 `allow_always` 同批传播、插话短路与同路径文件锁一致性。

use std::collections::{HashMap, HashSet, VecDeque};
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
use crate::kernel::{BuiltinBackend, BuiltinLaunchConfig};

fn temp_ws(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "sai-parallel-test-{tag}-{}-{}",
        std::process::id(),
        rand::random::<u32>()
    ));
    let _ = std::fs::create_dir_all(&dir);
    dir
}

type StepFn = Box<dyn Fn(&ModelSpec, &LlmContext) -> AssistantMessage + Send + Sync>;

struct ParallelMockLlm {
    steps: Mutex<VecDeque<StepFn>>,
    seen: Mutex<Vec<LlmContext>>,
}

impl ParallelMockLlm {
    fn new(steps: Vec<StepFn>) -> Self {
        Self {
            steps: Mutex::new(VecDeque::from(steps)),
            seen: Mutex::new(Vec::new()),
        }
    }

    fn tool_batch(calls: Vec<(&str, &str, Value)>) -> StepFn {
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

impl LlmClient for ParallelMockLlm {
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
        .expect("等待内核事件超时")
        .expect("事件通道意外关闭")
}

async fn boot_session(
    ws: &std::path::Path,
    mode: ExecutionMode,
    llm: Arc<ParallelMockLlm>,
) -> (BuiltinBackend, mpsc::UnboundedReceiver<AcpEvent>, String) {
    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
    let launch = BuiltinLaunchConfig {
        default_mode: Some(mode),
        ephemeral: true,
        ..BuiltinLaunchConfig::default()
    };
    let backend = BuiltinBackend::spawn_with_client(
        ws.to_string_lossy().into_owned(),
        Vec::new(),
        launch,
        llm,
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
    (backend, ev_rx, sid)
}

fn extract_tool_result_ids(ctx: &LlmContext) -> Vec<String> {
    ctx.messages
        .iter()
        .filter_map(|m| match m {
            LlmMessage::ToolResult { tool_call_id, .. } => Some(tool_call_id.clone()),
            _ => None,
        })
        .collect()
}

/// 【回归】同批包含高风险待审批命令与只读工具时，只读工具必须在权限弹窗尚未答复前即执行完成，
/// 且落盘到会话历史的 ToolResult 仍严格保持原调用顺序。
#[tokio::test]
async fn readonly_tools_complete_immediately_while_mutating_tool_awaits_approval() {
    let ws = temp_ws("readonly-bypass");
    std::fs::write(ws.join("note.txt"), "hello parallel\n").unwrap();

    let llm = Arc::new(ParallelMockLlm::new(vec![
        ParallelMockLlm::tool_batch(vec![
            ("call_b1", "bash", json!({ "command": "echo approved_ok" })),
            ("call_r1", "read", json!({ "path": "note.txt" })),
            ("call_ls1", "ls", json!({ "path": "." })),
        ]),
        ParallelMockLlm::text("done"),
    ]));
    let (backend, mut ev_rx, sid) = boot_session(&ws, ExecutionMode::Default, llm.clone()).await;

    backend.send(AcpCommand::Prompt {
        prompt_id: 1,
        session_id: sid,
        text: "先执行命令同时读文件".into(),
        images: Vec::new(),
    });

    // 1. 暂扣 call_b1 的权限弹窗不答复，等待 call_r1 与 call_ls1 先行执行完成
    let mut pending_rpc_id: Option<Value> = None;
    let mut completed_before_answer: HashSet<String> = HashSet::new();
    while pending_rpc_id.is_none() || completed_before_answer.len() < 2 {
        match recv_ev(&mut ev_rx).await {
            AcpEvent::PermissionRequested(req) => {
                assert_eq!(req.tool_call_id, "call_b1");
                pending_rpc_id = Some(req.rpc_id);
            }
            AcpEvent::Update {
                update:
                    SessionUpdate::ToolCallUpdate {
                        call_id,
                        status: Some(status),
                        ..
                    },
                ..
            } if status == "completed" => {
                assert_ne!(call_id, "call_b1", "未答复审批前 bash 不得提前执行完成");
                completed_before_answer.insert(call_id);
            }
            _ => {}
        }
    }
    assert!(completed_before_answer.contains("call_r1"));
    assert!(completed_before_answer.contains("call_ls1"));

    // 2. 放行 call_b1 并等待整轮结束
    backend.send(AcpCommand::AnswerPermission {
        rpc_id: pending_rpc_id.unwrap(),
        option_id: Some("allow_once".into()),
    });
    let mut bash_completed = false;
    loop {
        match recv_ev(&mut ev_rx).await {
            AcpEvent::Update {
                update:
                    SessionUpdate::ToolCallUpdate {
                        call_id,
                        status: Some(status),
                        ..
                    },
                ..
            } if call_id == "call_b1" && status == "completed" => {
                bash_completed = true;
            }
            AcpEvent::PromptFinished { prompt_id: 1, .. } => break,
            _ => {}
        }
    }
    assert!(bash_completed);

    // 3. 校验下一轮 LLM 上下文中的 ToolResult 严格维持原调用顺序
    let seen = llm.seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 2);
    assert_eq!(
        extract_tool_result_ids(&seen[1]),
        vec!["call_b1", "call_r1", "call_ls1"]
    );

    backend.shutdown().await;
    let _ = std::fs::remove_dir_all(&ws);
}

/// 构造跨平台并发握手命令：创建 `self_flag` 后轮询等待并发伙伴的 `peer_flag` 出现；
/// 若被误降级为串行执行则超时并退出非零，严格数学证明同段并发而不依赖墙钟耗时阈值。
fn parallel_handshake_cmd(self_flag: &str, peer_flag: &str) -> String {
    if cfg!(windows) {
        format!(
            "Set-Content -Path '{self_flag}' -Value '1'; \
             $ok = $false; \
             for ($i = 0; $i -lt 150; $i++) {{ \
                 if (Test-Path '{peer_flag}') {{ $ok = $true; break }} \
                 Start-Sleep -Milliseconds 20 \
             }}; \
             if (-not $ok) {{ Write-Error 'PEER_TIMEOUT'; exit 1 }}; \
             Write-Output 'HANDSHAKE_OK:{self_flag}'"
        )
    } else {
        format!(
            "touch '{self_flag}'; \
             i=0; \
             while [ ! -f '{peer_flag}' ] && [ $i -lt 150 ]; do \
                 sleep 0.02; \
                 i=$((i + 1)); \
             done; \
             [ -f '{peer_flag}' ] || {{ echo 'PEER_TIMEOUT' >&2; exit 1; }}; \
             echo 'HANDSHAKE_OK:{self_flag}'"
        )
    }
}

/// 【回归】批次中夹带 `Sequential` 工具（`ask_user`）时，仅在其前后形成读写屏障，
/// 不再将整批降级为串行；前后两段并发工具各自并行执行并按原序落盘结果。
#[tokio::test]
async fn sequential_tool_creates_barrier_without_downgrading_parallel_segments() {
    let ws = temp_ws("segmented-barrier");

    let llm = Arc::new(ParallelMockLlm::new(vec![
        ParallelMockLlm::tool_batch(vec![
            (
                "b1",
                "bash",
                json!({ "command": parallel_handshake_cmd("b1.flag", "b2.flag") }),
            ),
            (
                "b2",
                "bash",
                json!({ "command": parallel_handshake_cmd("b2.flag", "b1.flag") }),
            ),
            (
                "ask1",
                "ask_user",
                json!({
                    "message": "请确认中间屏障",
                    "questions": [{ "question": "是否继续?", "options": ["继续", "取消"] }]
                }),
            ),
            (
                "b3",
                "bash",
                json!({ "command": parallel_handshake_cmd("b3.flag", "b4.flag") }),
            ),
            (
                "b4",
                "bash",
                json!({ "command": parallel_handshake_cmd("b4.flag", "b3.flag") }),
            ),
        ]),
        ParallelMockLlm::text("barrier ok"),
    ]));
    let (backend, mut ev_rx, sid) = boot_session(&ws, ExecutionMode::Yolo, llm.clone()).await;

    backend.send(AcpCommand::Prompt {
        prompt_id: 1,
        session_id: sid,
        text: "测试分段读写屏障".into(),
        images: Vec::new(),
    });

    let mut completed: HashSet<String> = HashSet::new();
    let mut outputs: HashMap<String, String> = HashMap::new();
    let mut saw_elicitation = false;
    loop {
        match recv_ev(&mut ev_rx).await {
            AcpEvent::Update {
                update:
                    SessionUpdate::ToolCallUpdate {
                        call_id,
                        status: Some(status),
                        output,
                        ..
                    },
                ..
            } if status == "completed" => {
                if let Some(text) = output {
                    outputs.insert(call_id.clone(), text);
                }
                completed.insert(call_id);
            }
            AcpEvent::ElicitationRequested(req) => {
                // 1. 到达串行屏障时，前段 b1/b2 必须已全部完成，后段 b3/b4 尚未启动完成
                assert!(completed.contains("b1"), "串行工具启动前 b1 必须完成");
                assert!(completed.contains("b2"), "串行工具启动前 b2 必须完成");
                assert!(!completed.contains("b3"), "串行工具完成前 b3 不得越过屏障");
                assert!(!completed.contains("b4"), "串行工具完成前 b4 不得越过屏障");
                assert!(!ws.join("b3.flag").exists(), "屏障释放前 b3 不得启动");
                assert!(!ws.join("b4.flag").exists(), "屏障释放前 b4 不得启动");
                saw_elicitation = true;
                backend.send(AcpCommand::AnswerElicitation {
                    rpc_id: req.rpc_id,
                    action: "accept".into(),
                    content: Some(json!({ "q0": "继续" })),
                });
            }
            AcpEvent::PromptFinished { prompt_id: 1, .. } => break,
            _ => {}
        }
    }

    assert!(saw_elicitation);
    for id in ["b1", "b2", "ask1", "b3", "b4"] {
        assert!(completed.contains(id), "工具 {id} 应执行完成");
    }
    for (id, flag) in [
        ("b1", "b1.flag"),
        ("b2", "b2.flag"),
        ("b3", "b3.flag"),
        ("b4", "b4.flag"),
    ] {
        let out = outputs.get(id).map(String::as_str).unwrap_or("");
        assert!(
            out.contains(&format!("HANDSHAKE_OK:{flag}")),
            "工具 {id} 应完成同段并发握手，实际输出: {out:?}"
        );
    }

    let seen = llm.seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 2);
    assert_eq!(
        extract_tool_result_ids(&seen[1]),
        vec!["b1", "b2", "ask1", "b3", "b4"]
    );

    backend.shutdown().await;
    let _ = std::fs::remove_dir_all(&ws);
}

/// 【回归】同批多个可变工具按原始顺序依次申请权限，勾选 `allow_always` 后立即对同批后续同类工具生效。
#[tokio::test]
async fn mutating_tools_serialize_approvals_in_order_and_propagate_allow_always() {
    let ws = temp_ws("approval-chain");
    std::fs::write(ws.join("a.txt"), "old_a\n").unwrap();
    std::fs::write(ws.join("b.txt"), "old_b\n").unwrap();

    let llm = Arc::new(ParallelMockLlm::new(vec![
        ParallelMockLlm::tool_batch(vec![
            (
                "e1",
                "edit",
                json!({ "path": "a.txt", "oldText": "old_a", "newText": "new_a" }),
            ),
            (
                "e2",
                "edit",
                json!({ "path": "b.txt", "oldText": "old_b", "newText": "new_b" }),
            ),
            ("b1", "bash", json!({ "command": "echo hi" })),
        ]),
        ParallelMockLlm::text("edited"),
    ]));
    let (backend, mut ev_rx, sid) = boot_session(&ws, ExecutionMode::Default, llm.clone()).await;

    backend.send(AcpCommand::Prompt {
        prompt_id: 1,
        session_id: sid,
        text: "编辑两个文件并运行命令".into(),
        images: Vec::new(),
    });

    let mut perm_calls: Vec<(String, String)> = Vec::new();
    loop {
        match recv_ev(&mut ev_rx).await {
            AcpEvent::PermissionRequested(req) => {
                perm_calls.push((req.tool_call_id.clone(), req.kind.clone()));
                let option = if req.tool_call_id == "e1" {
                    "allow_always"
                } else {
                    "allow_once"
                };
                backend.send(AcpCommand::AnswerPermission {
                    rpc_id: req.rpc_id,
                    option_id: Some(option.into()),
                });
            }
            AcpEvent::PromptFinished { prompt_id: 1, .. } => break,
            _ => {}
        }
    }

    assert_eq!(
        perm_calls,
        vec![
            ("e1".to_string(), "edit".to_string()),
            ("b1".to_string(), "execute".to_string()),
        ],
        "e1 勾选 allow_always 后同批 e2 应直接免弹窗放行，且审批严格按原序执行"
    );
    assert_eq!(
        std::fs::read_to_string(ws.join("a.txt")).unwrap(),
        "new_a\n"
    );
    assert_eq!(
        std::fs::read_to_string(ws.join("b.txt")).unwrap(),
        "new_b\n"
    );

    let seen = llm.seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 2);
    assert_eq!(extract_tool_result_ids(&seen[1]), vec!["e1", "e2", "b1"]);

    backend.shutdown().await;
    let _ = std::fs::remove_dir_all(&ws);
}

/// 【回归】首个可变工具等待审批期间收到实时用户插话后：已由用户批准的首个工具仍正常执行，
/// 同批排队等待审批的后续可变工具与后续串行段自动短路跳过，不再弹出过期审批或提问框。
#[tokio::test]
async fn live_steer_during_first_approval_skips_queued_mutating_tool_and_subsequent_segments() {
    let ws = temp_ws("steer-skip");
    std::fs::write(ws.join("a.txt"), "v1\n").unwrap();

    let llm = Arc::new(ParallelMockLlm::new(vec![
        ParallelMockLlm::tool_batch(vec![
            (
                "e1",
                "edit",
                json!({ "path": "a.txt", "oldText": "v1", "newText": "v2" }),
            ),
            ("b2", "bash", json!({ "command": "echo should_not_run" })),
            (
                "ask3",
                "ask_user",
                json!({
                    "message": "不应弹出的提问",
                    "questions": [{ "question": "继续?", "options": ["是"] }]
                }),
            ),
        ]),
        ParallelMockLlm::text("收到插话已停止后续步骤"),
    ]));
    let (backend, mut ev_rx, sid) = boot_session(&ws, ExecutionMode::Default, llm.clone()).await;

    backend.send(AcpCommand::Prompt {
        prompt_id: 1,
        session_id: sid.clone(),
        text: "改文件后跑命令并提问".into(),
        images: Vec::new(),
    });

    let mut finished_pids = Vec::new();
    let mut failed_calls: HashSet<String> = HashSet::new();
    while finished_pids.len() < 2 {
        match recv_ev(&mut ev_rx).await {
            AcpEvent::PermissionRequested(req) => {
                assert_eq!(
                    req.tool_call_id, "e1",
                    "插话后排队中的 b2 不应再弹出过期权限确认"
                );
                backend.send(AcpCommand::Prompt {
                    prompt_id: 2,
                    session_id: sid.clone(),
                    text: "先停一下，别跑后续命令".into(),
                    images: Vec::new(),
                });
                tokio::time::sleep(Duration::from_millis(20)).await;
                backend.send(AcpCommand::AnswerPermission {
                    rpc_id: req.rpc_id,
                    option_id: Some("allow_once".into()),
                });
            }
            AcpEvent::ElicitationRequested(req) => {
                panic!("收到实时插话后后续串行段 ask3 不应再弹出提问框: {req:?}");
            }
            AcpEvent::Update {
                update:
                    SessionUpdate::ToolCallUpdate {
                        call_id,
                        status: Some(status),
                        ..
                    },
                ..
            } if status == "failed" => {
                failed_calls.insert(call_id);
            }
            AcpEvent::PromptFinished { prompt_id, .. } => {
                finished_pids.push(prompt_id);
            }
            _ => {}
        }
    }

    assert_eq!(std::fs::read_to_string(ws.join("a.txt")).unwrap(), "v2\n");
    assert!(failed_calls.contains("b2"));
    assert!(failed_calls.contains("ask3"));

    let seen = llm.seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 2);
    assert_eq!(extract_tool_result_ids(&seen[1]), vec!["e1", "b2", "ask3"]);

    backend.shutdown().await;
    let _ = std::fs::remove_dir_all(&ws);
}

/// 【回归】并发段内对同一路径的多次 `edit` 通过 `FileLockTable` 串行化防止写覆盖，同时不同路径保持并发。
#[tokio::test]
async fn concurrent_same_path_edits_serialize_via_file_lock_without_lost_update() {
    let ws = temp_ws("file-lock");
    std::fs::write(ws.join("shared.txt"), "alpha=1\nbeta=2\n").unwrap();
    std::fs::write(ws.join("other.txt"), "gamma=3\n").unwrap();

    let llm = Arc::new(ParallelMockLlm::new(vec![
        ParallelMockLlm::tool_batch(vec![
            (
                "e1",
                "edit",
                json!({ "path": "shared.txt", "oldText": "alpha=1", "newText": "alpha=10" }),
            ),
            (
                "e2",
                "edit",
                json!({ "path": "shared.txt", "oldText": "beta=2", "newText": "beta=20" }),
            ),
            (
                "e3",
                "edit",
                json!({ "path": "other.txt", "oldText": "gamma=3", "newText": "gamma=30" }),
            ),
        ]),
        ParallelMockLlm::text("locks ok"),
    ]));
    let (backend, mut ev_rx, sid) = boot_session(&ws, ExecutionMode::Yolo, llm.clone()).await;

    backend.send(AcpCommand::Prompt {
        prompt_id: 1,
        session_id: sid,
        text: "并发修改共享文件与独立文件".into(),
        images: Vec::new(),
    });

    loop {
        if let AcpEvent::PromptFinished { prompt_id: 1, .. } = recv_ev(&mut ev_rx).await {
            break;
        }
    }

    assert_eq!(
        std::fs::read_to_string(ws.join("shared.txt")).unwrap(),
        "alpha=10\nbeta=20\n"
    );
    assert_eq!(
        std::fs::read_to_string(ws.join("other.txt")).unwrap(),
        "gamma=30\n"
    );

    let seen = llm.seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 2);
    assert_eq!(extract_tool_result_ids(&seen[1]), vec!["e1", "e2", "e3"]);

    backend.shutdown().await;
    let _ = std::fs::remove_dir_all(&ws);
}
