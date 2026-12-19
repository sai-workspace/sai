//! 【上下文自管理】【FreeHand 压缩替换回归测试】验证：
//! 1. 开启 FreeHand（默认 `auto_compact=false`）时，`maybe_idle_microcompact` 与阈值 `maybe_auto_compact`
//!    均被旁路替换，由模型全权自管理上下文；
//! 2. 显式开启 `auto_compact=true` 时，阈值自动压缩回退重新生效。

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde_json::json;
use tokio::sync::{Mutex as AsyncMutex, mpsc, watch};

use crate::acp::AcpEvent;
use crate::kernel::BuiltinLaunchConfig;
use crate::kernel::adapter_host::AdapterHost;
use crate::kernel::agent::BuiltinSession;
use crate::kernel::agent::compaction_driver::{maybe_auto_compact, maybe_idle_microcompact};
use crate::kernel::agent::hooks::ExecutionMode;
use crate::kernel::agent::loop_runner::LoopRuntime;
use crate::kernel::agent::runtime_config::SharedRuntimeConfig;
use crate::kernel::ai::{
    AssistantMessage, ContentBlock, LlmClient, LlmContext, LlmMessage, LlmUsage, ModelSpec,
    StopReason, StreamDelta, StreamOptions, ThinkingLevel, WireApi,
};
use crate::kernel::session::compaction::CompactionSettings;
use crate::kernel::session::freehand::ContextFreehandConfig;
use crate::kernel::session::{SessionEntryKind, SessionTree};
use crate::kernel::tools::background::BackgroundTaskManager;
use crate::kernel::tools::exposure::ToolPolicyConfig;
use crate::kernel::tools::file_lock::FileLockTable;
use crate::kernel::tools::skill_policy::SkillPolicyConfig;
use crate::kernel::tools::web::WebRuntime;
use crate::kernel::tools::{BoxFuture, ToolRegistry};

fn temp_ws(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "sai-freehand-comp-{tag}-{}-{}",
        std::process::id(),
        rand::random::<u32>()
    ));
    let _ = std::fs::create_dir_all(&dir);
    dir
}

struct StubCompactionLlm {
    replies: Mutex<VecDeque<String>>,
    calls: Mutex<usize>,
}

impl StubCompactionLlm {
    fn new(replies: Vec<&str>) -> Self {
        Self {
            replies: Mutex::new(replies.into_iter().map(String::from).collect()),
            calls: Mutex::new(0),
        }
    }

    fn call_count(&self) -> usize {
        *self.calls.lock().unwrap()
    }
}

impl LlmClient for StubCompactionLlm {
    fn stream<'a>(
        &'a self,
        model: &'a ModelSpec,
        _context: &'a LlmContext,
        _options: &'a StreamOptions,
        delta_tx: Option<mpsc::UnboundedSender<StreamDelta>>,
        _cancel: watch::Receiver<bool>,
    ) -> BoxFuture<'a, AssistantMessage> {
        *self.calls.lock().unwrap() += 1;
        let text = self
            .replies
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| "## Goal\nFallback summary.".into());
        let msg = AssistantMessage {
            content: vec![ContentBlock::Text { text: text.clone() }],
            api: model.api,
            provider: model.provider.clone(),
            model: model.id.clone(),
            usage: LlmUsage {
                input: 400,
                output: 30,
                total_tokens: 430,
                ..Default::default()
            },
            stop_reason: StopReason::Stop,
            error_message: None,
            timestamp: 1,
        };
        Box::pin(async move {
            if let Some(tx) = delta_tx {
                let _ = tx.send(StreamDelta::Text(text));
            }
            msg
        })
    }
}

/// 【上下文自管理】【隔离环境】按 ws 和 llm 构造测试运行时，返回无持久化的内核依赖。
fn runtime_with_llm(ws: &std::path::Path, llm: Arc<dyn LlmClient>) -> LoopRuntime {
    let (ev_tx, _ev_rx) = mpsc::unbounded_channel::<AcpEvent>();
    let (bg_tx, _bg_rx) = mpsc::unbounded_channel();
    let tools = Arc::new(ToolRegistry::default_coding_tools());
    let shared_config = SharedRuntimeConfig::new(BuiltinLaunchConfig {
        ephemeral: true,
        freehand: Some(ContextFreehandConfig {
            enabled: true,
            auto_compact: false,
        }),
        ..Default::default()
    });
    LoopRuntime {
        llm,
        tools,
        host: Arc::new(AdapterHost::new(ev_tx.clone())),
        file_locks: Arc::new(FileLockTable::default()),
        background_tasks: BackgroundTaskManager::new(ev_tx.clone(), bg_tx),
        store: None,
        event_tx: ev_tx,
        extra_env: Vec::new(),
        compaction: CompactionSettings {
            reserve_tokens: 4_000,
            keep_recent_tokens: 1_000,
            ..CompactionSettings::default()
        },
        web_runtime: Arc::new(WebRuntime::from_shared_config(shared_config.clone())),
        config: shared_config,
        jev_evaluator: None,
        memories_dir: ws.join("memories"),
        worker_bridge: None,
        im_runtime: None,
        worker_depth: 0,
    }
}

/// 【上下文自管理】【存储用例】按 ws 构造不发起网络请求的测试运行时并返回。
pub(super) fn test_runtime(ws: &std::path::Path) -> LoopRuntime {
    runtime_with_llm(ws, Arc::new(StubCompactionLlm::new(vec![])))
}

#[tokio::test]
async fn freehand_replaces_core_auto_compaction_and_idle_microcompact() {
    let ws = temp_ws("bypass");
    let llm = Arc::new(StubCompactionLlm::new(vec![
        "## Goal\nCompacted fallback summary.",
    ]));
    let runtime = runtime_with_llm(&ws, llm.clone());
    let tools = Arc::clone(&runtime.tools);

    // 1. 构造超大工具输出与远超 10k 窗口自动压缩阈值的历史会话
    let mut tree = SessionTree::new(ws.display().to_string(), None);
    for idx in 0..4 {
        let call_id = format!("read_{idx}");
        tree.append(SessionEntryKind::Message {
            message: LlmMessage::User {
                content: vec![ContentBlock::Text {
                    text: format!("inspect batch {idx}"),
                }],
                timestamp: idx + 1,
            },
        });
        tree.append(SessionEntryKind::Message {
            message: LlmMessage::Assistant(AssistantMessage {
                content: vec![ContentBlock::ToolCall {
                    id: call_id.clone(),
                    name: "read".into(),
                    arguments: json!({"path": format!("file_{idx}.rs")}),
                    raw_arguments: None,
                }],
                api: WireApi::AnthropicMessages,
                provider: "anthropic".into(),
                model: "test-model".into(),
                usage: LlmUsage {
                    input: 9_000,
                    output: 200,
                    total_tokens: 9_200,
                    ..Default::default()
                },
                stop_reason: StopReason::ToolUse,
                error_message: None,
                timestamp: idx + 10,
            }),
        });
        tree.append(SessionEntryKind::Message {
            message: LlmMessage::ToolResult {
                tool_call_id: call_id,
                tool_name: "read".into(),
                content: vec![ContentBlock::Text {
                    text: "X".repeat(6_000),
                }],
                is_error: false,
                timestamp: idx + 20,
            },
        });
    }

    let model = ModelSpec {
        id: "test-model".into(),
        name: "Test Model".into(),
        api: WireApi::AnthropicMessages,
        provider: "anthropic".into(),
        base_url: "http://127.0.0.1".into(),
        api_key_env: None,
        api_key_literal: Some("test-key".into()),
        headers: Default::default(),
        reasoning: false,
        thinking_levels: Vec::new(),
        supports_images: false,
        context_window: 10_000,
        context_limit: None,
        max_tokens: 2_048,
        cost: Default::default(),
        cache_retention: Default::default(),
    };
    let mut sess_inner = BuiltinSession::with_runtime_policy(
        tree,
        None,
        ws.display().to_string(),
        model,
        ThinkingLevel::Off,
        ExecutionMode::Yolo,
        &tools,
        ToolPolicyConfig::default(),
        SkillPolicyConfig::default(),
        false,
        false,
    );
    sess_inner.set_freehand(
        ContextFreehandConfig {
            enabled: true,
            auto_compact: false,
        },
        &tools,
    );
    let sid = sess_inner.tree.header.id.clone();
    let session = Arc::new(AsyncMutex::new(sess_inner));
    let (_cancel_tx, cancel_rx) = watch::channel(false);

    // 2. FreeHand 开启（auto_compact=false）时：闲置微压缩与阈值自动压缩均应被完全旁路
    maybe_idle_microcompact(&runtime, &session, &sid).await;
    maybe_auto_compact(&runtime, &session, &sid, cancel_rx.clone()).await;
    {
        let guard = session.lock().await;
        assert!(
            !guard.tree.has_compaction_history(),
            "FreeHand 接管时不应写入任何 MicroCompact 或 Compaction 节点"
        );
    }
    assert_eq!(llm.call_count(), 0, "旁路期间不应发起压缩 LLM 请求");

    // 3. 显式开启 auto_compact=true 回退后：阈值自动压缩应重新生效
    {
        let mut guard = session.lock().await;
        guard.set_freehand(
            ContextFreehandConfig {
                enabled: true,
                auto_compact: true,
            },
            &tools,
        );
    }
    maybe_auto_compact(&runtime, &session, &sid, cancel_rx).await;
    {
        let guard = session.lock().await;
        assert!(
            guard.tree.entries.iter().any(|e| matches!(
                e.kind,
                SessionEntryKind::Compaction {
                    is_freehand_handoff: false,
                    ..
                }
            )),
            "auto_compact=true 回退开启后应允许核心 L2 自动压缩"
        );
    }
    let _ = std::fs::remove_dir_all(&ws);
}

/// 【上下文压缩】【异步复核】无参数，验证旧分支摘要、无效保留锚点和已取消的请求都不能发布检查点，无返回值。
#[tokio::test]
async fn stale_compaction_never_discards_the_current_branch() {
    use super::agent::compaction_driver::commit_compaction_output;
    use super::session::snip::build_emergency_snip_compaction;
    use super::tests_freehand_ranges::history;
    use super::tests_prefix_cache_helpers::make_model;

    let ws = temp_ws("stale");
    let runtime = test_runtime(&ws);
    let tree = history();
    let sid = tree.header.id.clone();
    let output = build_emergency_snip_compaction(&tree, None, 500).unwrap();
    let model = make_model(
        "test",
        "test",
        WireApi::AnthropicMessages,
        "https://example.invalid",
    );
    let session = Arc::new(AsyncMutex::new(BuiltinSession::with_mode(
        tree.clone(),
        None,
        ws.display().to_string(),
        model,
        ThinkingLevel::Off,
        ExecutionMode::Yolo,
    )));
    let (tx, cancel) = watch::channel(false);
    // 1. 【上下文压缩】【取消与锚点】提前拦截取消和不在有效历史中的保留节点
    let mut invalid = output.clone();
    invalid.first_kept_entry_id = Some("missing".into());
    assert!(
        commit_compaction_output(&runtime, &session, &sid, &tree, invalid, 50, &cancel)
            .await
            .is_none()
    );
    tx.send(true).unwrap();
    assert!(
        commit_compaction_output(&runtime, &session, &sid, &tree, output.clone(), 50, &cancel)
            .await
            .is_none()
    );
    tx.send(false).unwrap();
    assert_eq!(session.lock().await.tree.entries, tree.entries);
    // 2. 【上下文压缩】【分支切换】旧结果不得截断新分支，即使后来导航回原位置也要重新生成
    for id in [&tree.entries[0].id, tree.leaf_id.as_ref().unwrap()] {
        let before = {
            let mut guard = session.lock().await;
            guard.tree.navigate_to(id).unwrap();
            guard.tree.entries.clone()
        };
        assert!(
            commit_compaction_output(&runtime, &session, &sid, &tree, output.clone(), 50, &cancel)
                .await
                .is_none()
        );
        assert_eq!(session.lock().await.tree.entries, before);
    }
    std::fs::remove_dir_all(ws).unwrap();
}

/// 【上下文压缩】【再次压缩】根据 handoff 和 revoke 构造已合并或交接的分支，返回附带足够裁剪空间的会话树。
fn edited_history(handoff: bool, revoke: bool) -> SessionTree {
    use super::tests_freehand::user_msg;
    use super::tests_freehand_ranges::{add, apply, history};
    let mut tree = history();
    tree.entries[0].kind = SessionEntryKind::Message {
        message: user_msg("禁止 `git push`\nPRIVATE_ORIGINAL timeout=17\n原始正文不可还原"),
    };
    let mut op = json!({"op":"shorten","ids":["1..2"],"text":"禁止 git push，timeout=17"});
    if handoff {
        op = json!({"op":"handoff","keep_from":"3","text":"禁止 git push，timeout=17"});
    }
    apply(&mut tree, json!({"ops":[op]}));
    add(
        &mut tree,
        user_msg(if revoke {
            "撤销禁止 `git push`\ntimeout=22"
        } else {
            "verify"
        }),
    );
    tree
}

/// 【上下文压缩】【来源隔离】以 summary 和 revoke 核对有效约束与归档原文的隔离，验证失败时显示摘要，无返回值。
fn assert_active_rules(summary: &str, revoke: bool) {
    assert!(
        !summary.contains("PRIVATE_ORIGINAL") && !summary.contains("原始正文不可还原"),
        "{summary}"
    );
    assert_eq!(summary.contains("git push"), !revoke, "{summary}");
    assert_eq!(summary.contains("timeout=17"), !revoke, "{summary}");
    assert!(!summary.contains("timeout=22"), "{summary}");
}

/// 【上下文压缩】【后续摘要】无参数，验证独立摘要遗漏局部摘要或交接里的约束时按原始来源补回，不引入保留区新参数，无返回值。
#[tokio::test]
async fn core_compaction_audits_constraints_inherited_from_freehand() {
    use super::session::compaction::{CompactionRunContext, run_compaction_with_context};
    use super::tests_prefix_cache_helpers::make_model;
    let model = make_model(
        "test",
        "test",
        WireApi::AnthropicMessages,
        "https://example.invalid",
    );
    for handoff in [false, true] {
        for revoke in [false, true] {
            let tree = edited_history(handoff, revoke);
            let llm = StubCompactionLlm::new(vec!["## 1. Goals\nInvestigate history"]);
            let (_, cancel) = watch::channel(false);
            let output = run_compaction_with_context(
                &llm,
                &model,
                &tree,
                CompactionSettings {
                    keep_recent_tokens: 1,
                    ..Default::default()
                },
                &CompactionRunContext {
                    force_full_merge: true,
                    ..Default::default()
                },
                cancel,
            )
            .await
            .unwrap();
            assert_active_rules(&output.summary, revoke);
        }
    }
}

/// 【上下文压缩】【紧急裁剪】无参数，验证确定性裁剪仍能保留被合并的规则，不把已撤销的旧要求写入原话锚点，无返回值。
#[test]
fn emergency_snip_audits_constraints_inherited_from_freehand() {
    use super::session::snip::build_emergency_snip_compaction;
    for handoff in [false, true] {
        for revoke in [false, true] {
            let tree = edited_history(handoff, revoke);
            let output = build_emergency_snip_compaction(&tree, None, 1).unwrap();
            assert_active_rules(&output.summary, revoke);
        }
    }
}
