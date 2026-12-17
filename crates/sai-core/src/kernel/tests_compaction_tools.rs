//! 【内置内核】【上下文压缩回查工具动态注入回归测试】验证：
//! 1. 未发生压缩前，`history_search` / `history_read` 对模型、检索与 Code Mode 完全隐藏，静态系统提示词也不输出回查说明；
//! 2. 首轮 `/compact` 共享前缀压缩请求仍复用压缩前工具定义以命中 KV 缓存，落盘后立即自动注入 `history_search` / `history_read` 并经 `<runtime-context>` 补充使用指引；
//! 3. 0-LLM `MicroCompact` 首次落盘同样自动触发注入；`denyTools` / `forceDirect` / `forceDeferred` 策略覆盖保持最高优先级。

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use tokio::sync::{Mutex as AsyncMutex, mpsc, watch};

use crate::acp::{AcpCommand, AcpEvent, SessionUpdate};
use crate::kernel::adapter_host::AdapterHost;
use crate::kernel::agent::BuiltinSession;
use crate::kernel::agent::compaction_driver::commit_microcompact;
use crate::kernel::agent::hooks::ExecutionMode;
use crate::kernel::agent::loop_runner::LoopRuntime;
use crate::kernel::agent::runtime_config::SharedRuntimeConfig;
use crate::kernel::ai::{
    AssistantMessage, ContentBlock, LlmClient, LlmContext, LlmMessage, LlmUsage, ModelSpec,
    StopReason, StreamDelta, StreamOptions, ThinkingLevel,
};
use crate::kernel::session::compaction::CompactionSettings;
use crate::kernel::session::microcompact::MicroCompactPlan;
use crate::kernel::session::{SessionEntryKind, SessionTree};
use crate::kernel::tools::background::BackgroundTaskManager;
use crate::kernel::tools::exposure::{ToolExposure, ToolMode, ToolPolicyConfig};
use crate::kernel::tools::file_lock::FileLockTable;
use crate::kernel::tools::router::ToolRouter;
use crate::kernel::tools::{BoxFuture, ToolRegistry};
use crate::kernel::{BuiltinBackend, BuiltinLaunchConfig};

fn temp_ws(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "sai-compact-tools-test-{tag}-{}-{}",
        std::process::id(),
        rand::random::<u32>()
    ));
    let _ = std::fs::create_dir_all(&dir);
    dir
}

type StepFn = Box<dyn Fn(&ModelSpec, &LlmContext) -> AssistantMessage + Send + Sync>;

struct ScriptedLlm {
    steps: Mutex<VecDeque<StepFn>>,
    seen: Mutex<Vec<LlmContext>>,
}

impl ScriptedLlm {
    fn new(steps: Vec<StepFn>) -> Self {
        Self {
            steps: Mutex::new(steps.into()),
            seen: Mutex::new(Vec::new()),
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
                input: 100,
                output: 20,
                total_tokens: 120,
                ..Default::default()
            },
            stop_reason: StopReason::Stop,
            error_message: None,
            timestamp: 1,
        })
    }

    fn tool_calls(calls: Vec<(&'static str, &'static str, Value)>) -> StepFn {
        Box::new(move |spec, _| AssistantMessage {
            content: calls
                .iter()
                .map(|(id, name, args)| ContentBlock::ToolCall {
                    id: (*id).to_string(),
                    name: (*name).to_string(),
                    arguments: args.clone(),
                    raw_arguments: None,
                })
                .collect(),
            api: spec.api,
            provider: spec.provider.clone(),
            model: spec.id.clone(),
            usage: LlmUsage {
                input: 120,
                output: 30,
                total_tokens: 150,
                ..Default::default()
            },
            stop_reason: StopReason::ToolUse,
            error_message: None,
            timestamp: 1,
        })
    }

    fn seen_contexts(&self) -> Vec<LlmContext> {
        self.seen.lock().unwrap().clone()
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
        self.seen.lock().unwrap().push(context.clone());
        let step = self
            .steps
            .lock()
            .unwrap()
            .pop_front()
            .expect("ScriptedLlm ran out of steps");
        let msg = step(model, context);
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

async fn wait_session_ready(ev_rx: &mut mpsc::UnboundedReceiver<AcpEvent>) -> String {
    while let Some(ev) = ev_rx.recv().await {
        if let AcpEvent::SessionReady { session_id, .. } = ev {
            return session_id;
        }
    }
    panic!("event channel closed before SessionReady");
}

async fn run_prompt(
    backend: &BuiltinBackend,
    ev_rx: &mut mpsc::UnboundedReceiver<AcpEvent>,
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
    let mut out = String::new();
    while let Some(ev) = ev_rx.recv().await {
        match ev {
            AcpEvent::Update {
                update: SessionUpdate::AgentMessageChunk(chunk),
                ..
            } => out.push_str(&chunk),
            AcpEvent::PromptFinished { prompt_id: pid, .. } if pid == prompt_id => break,
            _ => {}
        }
    }
    out
}

#[test]
fn compaction_recall_tools_hidden_before_compaction_and_injected_after() {
    let reg = ToolRegistry::default_coding_tools();
    let policy = ToolPolicyConfig {
        mode: ToolMode::CodeMode,
        ..Default::default()
    };

    // 1. 未压缩前：history_search / history_read 不得出现在直连、延迟或 Code Mode 目录中
    let before = ToolRouter::build_with_compaction(&reg, &policy, false, false);
    assert!(before.get("history_search").is_none());
    assert!(before.get("history_read").is_none());
    assert!(!before.direct_names().contains(&"history_search"));
    assert!(!before.direct_names().contains(&"history_read"));
    assert!(
        !before
            .code_mode_catalog()
            .iter()
            .any(|e| e.tool_name == "history_search" || e.tool_name == "history_read")
    );

    // 2. 首轮压缩后：即便开启 Jev 路由或 defer_non_core 也自动注入为 Direct
    let after = ToolRouter::build_with_compaction(&reg, &policy, true, true);
    assert!(after.direct_names().contains(&"history_search"));
    assert!(after.direct_names().contains(&"history_read"));
    assert!(
        after
            .code_mode_catalog()
            .iter()
            .any(|e| e.tool_name == "history_search")
    );

    // 3. 策略覆写优先级：denyTools 始终拦截，forceDirect 可提前强制暴露，forceDeferred 可压缩后延迟
    let mut custom = ToolPolicyConfig::default();
    custom.deny_tools.push("history_read".into());
    custom.force_direct.push("history_search".into());
    assert_eq!(
        custom.resolve_exposure_with_compaction(
            "history_search",
            ToolExposure::Direct,
            false,
            false
        ),
        ToolExposure::Direct
    );
    assert_eq!(
        custom.resolve_exposure_with_compaction("history_read", ToolExposure::Direct, false, true),
        ToolExposure::Hidden
    );

    let mut deferred_policy = ToolPolicyConfig::default();
    deferred_policy.force_deferred.push("history_search".into());
    assert_eq!(
        deferred_policy.resolve_exposure_with_compaction(
            "history_search",
            ToolExposure::Direct,
            false,
            true
        ),
        ToolExposure::Deferred
    );
}

#[tokio::test]
async fn e2e_hides_history_tools_before_compact_and_auto_injects_after_first_compact() {
    let ws = temp_ws("e2e-compact-inject");
    let sessions_dir = temp_ws("e2e-compact-sessions");

    let summary_body = "\
## 1. 目标与核心约束\n保留关键标记 `ALPHA_ANCHOR_7788`。\n\
## 2. 已完成进展与关键决策\n首轮对话已记录关键锚点。\n\
## 3. 涉及文件与精确变更\n暂无文件改动。\n\
## 4. 近期关键原话锚点\n（由引擎确定性补全）";

    let llm = Arc::new(ScriptedLlm::new(vec![
        // Turn 1: 未压缩时检索 history 工具并回复
        ScriptedLlm::tool_calls(vec![(
            "s1",
            "tool_search",
            json!({ "query": "history_search history_read" }),
        )]),
        ScriptedLlm::text("turn 1 recorded ALPHA_ANCHOR_7788"),
        // Turn 2: 后续一轮以便 /compact 产生归档区间
        ScriptedLlm::text("turn 2 ok"),
        // /compact 摘要请求
        ScriptedLlm::text(summary_body),
        // Turn 3: 首轮压缩后自动注入 history_search，模型可直接调用
        ScriptedLlm::tool_calls(vec![(
            "h1",
            "history_search",
            json!({ "queries": ["ALPHA_ANCHOR_7788"] }),
        )]),
        ScriptedLlm::text("recalled ALPHA_ANCHOR_7788 after compaction"),
    ]));

    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
    let backend = BuiltinBackend::spawn_with_clients(
        ws.to_string_lossy().into_owned(),
        Vec::new(),
        BuiltinLaunchConfig {
            ephemeral: false,
            sessions_dir: Some(sessions_dir.clone()),
            default_mode: Some(ExecutionMode::Yolo),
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

    // 1. 压缩前 Turn 1 与 Turn 2
    let _ = run_prompt(&backend, &mut ev_rx, &sid, 1, "请记住 ALPHA_ANCHOR_7788").await;
    let _ = run_prompt(&backend, &mut ev_rx, &sid, 2, "继续第二轮").await;

    // 2. 执行首轮 /compact
    let compact_out = run_prompt(&backend, &mut ev_rx, &sid, 3, "/compact").await;
    assert!(
        compact_out.contains("上下文压缩完成"),
        "首轮 /compact 应成功: {compact_out}"
    );

    // 3. 压缩后 Turn 3 直接调用自动注入的 history_search
    let recall_reply = run_prompt(&backend, &mut ev_rx, &sid, 4, "回查 ALPHA_ANCHOR_7788").await;
    assert!(recall_reply.contains("recalled ALPHA_ANCHOR_7788"));

    let seen = llm.seen_contexts();
    // seen[0]: Turn 1 第 1 步；seen[1]: Turn 1 第 2 步；seen[2]: Turn 2；seen[3]: /compact 共享前缀；seen[4]: Turn 3 第 1 步
    assert!(!seen[0].tools.iter().any(|t| t.name == "history_search"));
    assert!(!seen[0].tools.iter().any(|t| t.name == "history_read"));
    assert!(
        !seen[0].system_prompt.contains("Lossless history recall"),
        "未压缩前静态系统提示词不应暴露历史回查工具说明"
    );

    // tool_search 在未压缩前也不应暴露 history_search / history_read
    let search_out = seen[1]
        .messages
        .iter()
        .find_map(|m| match m {
            LlmMessage::ToolResult {
                tool_name, content, ..
            } if tool_name == "tool_search" => content.iter().find_map(|b| match b {
                ContentBlock::Text { text } => Some(text.as_str()),
                _ => None,
            }),
            _ => None,
        })
        .expect("should have tool_search result");
    let search_json: Value = serde_json::from_str(search_out).unwrap();
    let searched_tools = search_json["tools"].as_array().unwrap();
    assert!(
        !searched_tools
            .iter()
            .any(|t| t["name"] == "history_search" || t["name"] == "history_read"),
        "未压缩前 tool_search 的 tools 命中列表中不得包含 history_search / history_read"
    );

    // /compact 共享前缀请求复用压缩前工具定义，保证命中前缀缓存
    assert_eq!(seen[3].tools, seen[2].tools);

    // 首轮压缩后 Turn 3 自动注入 history_search 与 history_read，并在 <runtime-context> 补充回查指引
    assert!(seen[4].tools.iter().any(|t| t.name == "history_search"));
    assert!(seen[4].tools.iter().any(|t| t.name == "history_read"));
    let announced_recall = seen[4].messages.iter().any(|m| match m {
        LlmMessage::User { content, .. } => content.iter().any(|b| match b {
            ContentBlock::Text { text } => {
                text.contains("<runtime-context") && text.contains("Lossless history recall")
            }
            _ => false,
        }),
        _ => false,
    });
    assert!(
        announced_recall,
        "首轮压缩后应通过 <runtime-context> 补充无损历史回查指引"
    );

    backend.shutdown().await;
    let _ = std::fs::remove_dir_all(&ws);
    let _ = std::fs::remove_dir_all(&sessions_dir);
}

#[tokio::test]
async fn microcompact_commit_also_auto_injects_history_recall_tools() {
    let mut tree = SessionTree::new("/repo".into(), None);
    let msg_entry = tree.append(SessionEntryKind::Message {
        message: LlmMessage::User {
            content: vec![ContentBlock::Text {
                text: "hello".into(),
            }],
            timestamp: 1,
        },
    });
    let tools = Arc::new(ToolRegistry::default_coding_tools());
    let default_model = SharedRuntimeConfig::new(BuiltinLaunchConfig {
        ephemeral: true,
        ..Default::default()
    })
    .with_registry(|r| r.default_model());
    let session = Arc::new(AsyncMutex::new(BuiltinSession::with_runtime_policy(
        tree,
        None,
        "/repo".into(),
        default_model,
        ThinkingLevel::Off,
        ExecutionMode::Default,
        &tools,
        ToolPolicyConfig::default(),
        Default::default(),
        false,
        false,
    )));
    {
        let guard = session.lock().await;
        assert!(!guard.has_compacted);
        assert!(guard.tool_router.get("history_search").is_none());
    }

    let (ev_tx, _ev_rx) = mpsc::unbounded_channel();
    let (bg_tx, _bg_rx) = mpsc::unbounded_channel();
    let runtime = LoopRuntime {
        llm: Arc::new(ScriptedLlm::new(Vec::new())),
        tools,
        host: Arc::new(AdapterHost::new(ev_tx.clone())),
        file_locks: Arc::new(FileLockTable::default()),
        background_tasks: BackgroundTaskManager::new(ev_tx.clone(), bg_tx),
        store: None,
        event_tx: ev_tx.clone(),
        extra_env: Vec::new(),
        compaction: CompactionSettings::default(),
        config: SharedRuntimeConfig::new(BuiltinLaunchConfig {
            ephemeral: true,
            ..Default::default()
        }),
        jev_evaluator: None,
        memories_dir: std::env::temp_dir().join("sai-mc-tools-test"),
        worker_bridge: None,
        web_runtime: Arc::new(crate::kernel::tools::web::WebRuntime::from_registry(
            crate::kernel::tools::web::WebProviderRegistry::default(),
        )),
        im_runtime: None,
        worker_depth: 0,
    };

    let mut folded = HashMap::new();
    folded.insert(msg_entry.id, "[folded card]".to_string());
    let plan = MicroCompactPlan {
        folded_tool_results: folded,
        offloaded_image_entries: Vec::new(),
        estimated_tokens_saved: 500,
        deduped_count: 0,
        card_folded_count: 1,
        working_set_pinned: Vec::new(),
        reason: "idle",
    };
    commit_microcompact(&runtime, &session, "sess-mc", plan).await;

    let guard = session.lock().await;
    assert!(guard.has_compacted);
    assert!(guard.tool_router.get("history_search").is_some());
    assert!(guard.tool_router.get("history_read").is_some());
}
