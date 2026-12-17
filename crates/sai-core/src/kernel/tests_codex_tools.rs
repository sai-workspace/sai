//! 【内置内核】【Codex 工具与 6 态暴露面回归测试】验证 `apply_patch` 多文件原子补丁、
//! 跨会话记忆 CRUD/BM25、`skills_list`/`skills_read`/`clock_now`/`get_context_remaining`
//! 以及 `tool_search` -> `invoke_tool` 保 KV 前缀缓存与多协议 `wire_name` 闭环。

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
use crate::kernel::tools::apply_patch::ApplyPatchTool;
use crate::kernel::tools::file_lock::FileLockTable;
use crate::kernel::tools::memory::{
    MemoryListTool, MemoryReadTool, MemorySearchTool, MemoryWriteTool,
};
use crate::kernel::tools::{
    BoxFuture, ElicitationAnswer, InteractiveHost, KernelTool, ToolContext,
};
use crate::kernel::{BuiltinBackend, BuiltinLaunchConfig};

fn temp_ws(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "sai-codex-test-{tag}-{}-{}",
        std::process::id(),
        rand::random::<u32>()
    ));
    let _ = std::fs::create_dir_all(&dir);
    dir
}

struct NoopHost;
impl InteractiveHost for NoopHost {
    fn request_permission<'a>(
        &'a self,
        _req: crate::acp::PermissionRequest,
    ) -> BoxFuture<'a, Option<String>> {
        Box::pin(async { Some("allow_once".into()) })
    }
    fn request_elicitation<'a>(
        &'a self,
        _req: crate::acp::ElicitationRequest,
    ) -> BoxFuture<'a, Option<ElicitationAnswer>> {
        Box::pin(async { None })
    }
    fn update_plan(&self, _session_id: &str, _items: Vec<crate::acp::PlanItem>) {}
}

fn make_ctx(cwd: PathBuf, memories_dir: Option<PathBuf>) -> ToolContext {
    let (_tx, cancel) = watch::channel(false);
    ToolContext {
        session_id: "sess-codex-unit".into(),
        cwd,
        extra_env: Vec::new(),
        file_locks: Arc::new(FileLockTable::default()),
        cancel,
        user_steer: None,
        on_output_delta: Arc::new(|_| {}),
        host: Arc::new(NoopHost),
        background_tasks: None,
        goal_runtime: None,
        session_history: None,
        memories_dir,
        runtime_bridge: None,
        worker_bridge: None,
        web_runtime: None,
        im_runtime: None,
        write_scope: Default::default(),
        worker_depth: 0,
    }
}

type StepFn = Box<dyn Fn(&ModelSpec, &LlmContext) -> AssistantMessage + Send + Sync>;

struct ScriptedMockLlm {
    steps: Mutex<VecDeque<StepFn>>,
    seen: Mutex<Vec<LlmContext>>,
}

impl ScriptedMockLlm {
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

impl LlmClient for ScriptedMockLlm {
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
async fn apply_patch_multi_file_add_update_move_delete_and_crlf() {
    let ws = temp_ws("apply-patch-multi");
    std::fs::write(ws.join("old.txt"), "line1\r\nold_mid\r\nline3\r\n").unwrap();
    std::fs::write(ws.join("remove.txt"), "bye\n").unwrap();

    let patch = "\
*** Begin Patch
*** Add File: sub/created.txt
+hello
+world
*** Update File: old.txt
*** Move to: renamed.txt
@@
 line1
-old_mid
+new_mid
 line3
*** Delete File: remove.txt
*** End Patch";

    let out = ApplyPatchTool
        .execute("c1", json!({ "patch": patch }), make_ctx(ws.clone(), None))
        .await;
    assert!(!out.is_error, "apply_patch failed: {}", out.display_output);
    assert_eq!(out.diffs.len(), 3);
    assert_eq!(
        std::fs::read_to_string(ws.join("sub/created.txt")).unwrap(),
        "hello\nworld\n"
    );
    assert!(!ws.join("old.txt").exists());
    assert_eq!(
        std::fs::read_to_string(ws.join("renamed.txt")).unwrap(),
        "line1\r\nnew_mid\r\nline3\r\n"
    );
    assert!(!ws.join("remove.txt").exists());
    let _ = std::fs::remove_dir_all(&ws);
}

#[tokio::test]
async fn apply_patch_atomic_rollback_on_failed_hunk() {
    let ws = temp_ws("apply-patch-atomic");
    std::fs::write(ws.join("a.txt"), "alpha\nbeta\n").unwrap();
    std::fs::write(ws.join("b.txt"), "one\ntwo\n").unwrap();

    let bad_patch = "\
*** Begin Patch
*** Update File: a.txt
@@
 alpha
-beta
+BETA_CHANGED
*** Update File: b.txt
@@
 one
-NON_EXISTENT_LINE
+TWO_CHANGED
*** End Patch";

    let out = ApplyPatchTool
        .execute(
            "c2",
            json!({ "patch": bad_patch }),
            make_ctx(ws.clone(), None),
        )
        .await;
    assert!(out.is_error);
    assert_eq!(
        std::fs::read_to_string(ws.join("a.txt")).unwrap(),
        "alpha\nbeta\n",
        "原子预校验失败时第一个文件绝不可被提前改写"
    );
    let _ = std::fs::remove_dir_all(&ws);
}

#[tokio::test]
async fn apply_patch_concurrent_overlapping_paths_no_deadlock() {
    let ws = temp_ws("apply-patch-lock");
    std::fs::write(ws.join("f1.txt"), "a\nb\n").unwrap();
    std::fs::write(ws.join("f2.txt"), "x\ny\n").unwrap();

    let ctx1 = make_ctx(ws.clone(), None);
    let mut ctx2 = make_ctx(ws.clone(), None);
    ctx2.file_locks = Arc::clone(&ctx1.file_locks);

    let p1 = "*** Begin Patch\n*** Update File: f1.txt\n@@\n-a\n+a1\n b\n*** Update File: f2.txt\n@@\n-x\n+x1\n y\n*** End Patch";
    let p2 = "*** Begin Patch\n*** Update File: f2.txt\n@@\n x1\n-y\n+y2\n*** Update File: f1.txt\n@@\n a1\n-b\n+b2\n*** End Patch";

    let t1 = tokio::spawn(async move {
        ApplyPatchTool
            .execute("p1", json!({ "patch": p1 }), ctx1)
            .await
    });
    let t2 = tokio::spawn(async move {
        ApplyPatchTool
            .execute("p2", json!({ "patch": p2 }), ctx2)
            .await
    });
    let (r1, r2) = tokio::time::timeout(Duration::from_secs(5), async { tokio::join!(t1, t2) })
        .await
        .expect("concurrent apply_patch deadlocked");
    assert!(r1.is_ok() && r2.is_ok());
    let _ = std::fs::remove_dir_all(&ws);
}

#[tokio::test]
async fn memory_tools_crud_bm25_and_path_traversal_guard() {
    let ws = temp_ws("memory-crud");
    let mem_dir = ws.join("memories");

    // 1. 拒绝路径穿越名称
    let bad = MemoryWriteTool
        .execute(
            "m0",
            json!({ "name": "../escape", "content": "bad" }),
            make_ctx(ws.clone(), Some(mem_dir.clone())),
        )
        .await;
    assert!(bad.is_error);

    // 2. 写入、追加、列出、BM25 中英文搜索、读取与删除完整闭环
    let w1 = MemoryWriteTool
        .execute(
            "m1",
            json!({
                "name": "coding-style",
                "content": "# 编码规范\n使用 pnpm 与 uv，严禁使用 log.warn。"
            }),
            make_ctx(ws.clone(), Some(mem_dir.clone())),
        )
        .await;
    assert!(!w1.is_error);
    let w2 = MemoryWriteTool
        .execute(
            "m2",
            json!({
                "name": "coding-style",
                "action": "append",
                "content": "单文件上限 800 行。"
            }),
            make_ctx(ws.clone(), Some(mem_dir.clone())),
        )
        .await;
    assert!(!w2.is_error);

    let list = MemoryListTool
        .execute("m3", json!({}), make_ctx(ws.clone(), Some(mem_dir.clone())))
        .await;
    assert!(!list.is_error && list.display_output.contains("coding-style"));

    let search = MemorySearchTool
        .execute(
            "m4",
            json!({ "query": "编码规范 pnpm" }),
            make_ctx(ws.clone(), Some(mem_dir.clone())),
        )
        .await;
    assert!(!search.is_error && search.display_output.contains("coding-style"));

    let read = MemoryReadTool
        .execute(
            "m5",
            json!({ "name": "coding-style" }),
            make_ctx(ws.clone(), Some(mem_dir.clone())),
        )
        .await;
    assert!(!read.is_error && read.display_output.contains("单文件上限 800 行"));

    let del = MemoryWriteTool
        .execute(
            "m6",
            json!({ "name": "coding-style", "action": "delete" }),
            make_ctx(ws.clone(), Some(mem_dir.clone())),
        )
        .await;
    assert!(!del.is_error);
    assert!(!mem_dir.join("coding-style.md").exists());
    let _ = std::fs::remove_dir_all(&ws);
}

#[tokio::test]
async fn deferred_tool_search_and_invoke_preserves_prefix_cache_and_wire_name() {
    let ws = temp_ws("deferred-prefix");
    let mem_dir = ws.join("memories");

    let llm = Arc::new(ScriptedMockLlm::new(vec![
        ScriptedMockLlm::tool_calls(vec![("c1", "tool_search", json!({ "query": "memory" }))]),
        ScriptedMockLlm::tool_calls(vec![(
            "c2",
            "invoke_tool",
            json!({
                "tool_name": "memory_write",
                "arguments": { "name": "pref", "content": "use rust" }
            }),
        )]),
        ScriptedMockLlm::tool_calls(vec![(
            "c3",
            "invoke_tool",
            json!({
                "tool_name": "memory_read",
                "arguments": { "name": "pref" }
            }),
        )]),
        ScriptedMockLlm::text("all good"),
    ]));

    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
    let launch = BuiltinLaunchConfig {
        ephemeral: true,
        default_mode: Some(ExecutionMode::Yolo),
        memories_dir: Some(mem_dir.clone()),
        ..BuiltinLaunchConfig::default()
    };
    let backend = BuiltinBackend::spawn_with_client(
        ws.to_string_lossy().into_owned(),
        Vec::new(),
        launch,
        llm.clone(),
        ev_tx,
    );
    backend.send(AcpCommand::NewSession {
        cwd: ws.to_string_lossy().into_owned(),
    });
    let sid = wait_session_ready(&mut ev_rx).await;

    backend.send(AcpCommand::Prompt {
        prompt_id: 1,
        session_id: sid.clone(),
        text: "save and read memory".into(),
        images: Vec::new(),
    });
    let (reply, _) = collect_until_prompt_finished(&mut ev_rx, 1).await;
    assert!(reply.contains("all good"));

    let seen = llm.seen_contexts();
    assert_eq!(seen.len(), 4);

    // 1. 验证默认 Direct 模式顶层静态工具集合包含 apply_patch 与发现网关，不含延迟工具与 exec/wait，且 4 步完全字节恒定
    let top_names: Vec<&str> = seen[0].tools.iter().map(|t| t.name.as_str()).collect();
    assert!(top_names.contains(&"apply_patch"));
    assert!(top_names.contains(&"tool_search"));
    assert!(top_names.contains(&"invoke_tool"));
    assert!(!top_names.contains(&"exec"));
    assert!(!top_names.contains(&"wait"));
    assert!(!top_names.contains(&"memory_write"));
    assert!(!top_names.contains(&"clock_now"));
    for step in &seen[1..] {
        assert_eq!(
            step.system_prompt, seen[0].system_prompt,
            "解锁延迟工具绝不可改写冻结 system_prompt"
        );
        assert_eq!(
            serde_json::to_string(&step.tools).unwrap(),
            serde_json::to_string(&seen[0].tools).unwrap(),
            "解锁延迟工具绝不可改写顶层 tools 数组（保 KV 前缀缓存）"
        );
    }

    // 2. 验证 invoke_tool 回传 ToolResult.tool_name 严格保留 "invoke_tool"（兼容 Gemini 协议校验）
    let final_msgs = &seen[3].messages;
    let invoke_results: Vec<&LlmMessage> = final_msgs
        .iter()
        .filter(|m| {
            matches!(
                m,
                LlmMessage::ToolResult { tool_name, is_error: false, .. }
                    if tool_name == "invoke_tool"
            )
        })
        .collect();
    assert_eq!(invoke_results.len(), 2);

    backend.shutdown().await;
    let _ = std::fs::remove_dir_all(&ws);
}

#[tokio::test]
async fn skills_clock_and_context_remaining_tools_work_end_to_end() {
    let ws = temp_ws("skills-utility-e2e");
    let skill_dir = ws.join(".claude/skills/audit-demo");
    std::fs::create_dir_all(&skill_dir).unwrap();
    std::fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: audit-demo\ndescription: Demo audit workflow\n---\nRUN_CARGO_CHECK_FIRST",
    )
    .unwrap();

    let llm = Arc::new(ScriptedMockLlm::new(vec![
        ScriptedMockLlm::tool_calls(vec![
            ("s1", "tool_search", json!({ "query": "skill" })),
            (
                "s2",
                "tool_search",
                json!({ "query": "clock context budget" }),
            ),
        ]),
        ScriptedMockLlm::tool_calls(vec![
            (
                "i1",
                "invoke_tool",
                json!({ "tool_name": "skills_list", "arguments": {} }),
            ),
            (
                "i2",
                "invoke_tool",
                json!({ "tool_name": "skills_read", "arguments": { "name": "audit-demo" } }),
            ),
            (
                "i3",
                "invoke_tool",
                json!({ "tool_name": "clock_now", "arguments": {} }),
            ),
            (
                "i4",
                "invoke_tool",
                json!({ "tool_name": "get_context_remaining", "arguments": {} }),
            ),
        ]),
        ScriptedMockLlm::text("skills and utilities verified"),
    ]));

    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
    let backend = BuiltinBackend::spawn_with_client(
        ws.to_string_lossy().into_owned(),
        Vec::new(),
        BuiltinLaunchConfig {
            ephemeral: true,
            default_mode: Some(ExecutionMode::Yolo),
            ..BuiltinLaunchConfig::default()
        },
        llm.clone(),
        ev_tx,
    );
    backend.send(AcpCommand::NewSession {
        cwd: ws.to_string_lossy().into_owned(),
    });
    let sid = wait_session_ready(&mut ev_rx).await;

    backend.send(AcpCommand::Prompt {
        prompt_id: 1,
        session_id: sid,
        text: "inspect skills clock and budget".into(),
        images: Vec::new(),
    });
    let (reply, _) = collect_until_prompt_finished(&mut ev_rx, 1).await;
    assert!(reply.contains("skills and utilities verified"));

    let last_ctx = llm.seen_contexts().pop().unwrap();
    let all_outputs: String = last_ctx
        .messages
        .iter()
        .filter_map(|m| match m {
            LlmMessage::ToolResult {
                is_error: false,
                content,
                ..
            } => Some(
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
        .join("\n===\n");
    assert!(all_outputs.contains("audit-demo"));
    assert!(all_outputs.contains("RUN_CARGO_CHECK_FIRST"));
    assert!(all_outputs.contains("utc_rfc3339"));
    assert!(all_outputs.contains("remaining_tokens"));

    backend.shutdown().await;
    let _ = std::fs::remove_dir_all(&ws);
}
