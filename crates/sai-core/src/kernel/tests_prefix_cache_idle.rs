#![allow(unused_imports)]
use super::tests_prefix_cache_helpers::*;
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::json;
use tokio::sync::{Mutex as AsyncMutex, mpsc, watch};

use crate::acp::{AcpCommand, AcpEvent, GoalCommandOp, SessionUpdate};
use crate::kernel::adapter::AdapterHost;
use crate::kernel::agent::compaction_driver::{idle_microcompact_threshold, maybe_auto_compact};
use crate::kernel::agent::hooks::ExecutionMode;
use crate::kernel::agent::loop_runner::LoopRuntime;
use crate::kernel::agent::{ActiveTurnHandle, BuiltinSession, TurnQueues};
use crate::kernel::ai::{
    AssistantMessage, CacheRetention, ContentBlock, LlmClient, LlmContext, LlmMessage, LlmUsage,
    ModelCost, ModelSpec, StopReason, StreamDelta, StreamOptions, ThinkingLevel, ToolSchema,
    WireApi,
};
use crate::kernel::config::ModelRegistry;
use crate::kernel::goal::runtime::GoalRuntimeHandle;
use crate::kernel::session::compaction::{
    CompactionRunContext, CompactionSettings, run_compaction_with_context,
};
use crate::kernel::session::microcompact::plan_image_only_offload;
use crate::kernel::session::{SessionEntryKind, SessionTree, estimate_fixed_prefix_tokens};
use crate::kernel::tools::ToolRegistry;
use crate::kernel::tools::background::BackgroundTaskManager;
use crate::kernel::tools::file_lock::FileLockTable;
use crate::kernel::{BuiltinBackend, BuiltinLaunchConfig};

#[test]
fn idle_window_tracking_and_image_low_watermark_hysteresis() {
    assert_eq!(
        idle_microcompact_threshold(CacheRetention::Short),
        Duration::from_secs(30 * 60)
    );
    assert_eq!(
        idle_microcompact_threshold(CacheRetention::Long),
        Duration::from_secs(65 * 60)
    );

    let mut tree = SessionTree::new("/repo".into(), None);
    let _ = tree.append(SessionEntryKind::Message {
        message: LlmMessage::User {
            content: vec![ContentBlock::Text {
                text: "old turn".into(),
            }],
            timestamp: 1,
        },
    });
    let forty_five_mins_ago = (chrono::Utc::now() - chrono::Duration::minutes(45)).to_rfc3339();
    tree.entries[0].timestamp = forty_five_mins_ago;

    let model = make_model(
        "anthropic",
        "claude-sonnet-4-6",
        WireApi::AnthropicMessages,
        "https://api.anthropic.com",
    );
    let mut sess = BuiltinSession::with_mode(
        tree,
        None,
        "/repo".into(),
        model,
        ThinkingLevel::Medium,
        ExecutionMode::Default,
    );
    assert!(sess.idle_elapsed() >= Duration::from_secs(44 * 60));
    sess.touch_activity();
    assert!(sess.idle_elapsed() < Duration::from_secs(5));

    // 大图 8 MiB 低水位滞回：6 张 3.2 MiB 大图一次卸回 2 张（<= 8 MiB），再加 1 张（~9.6 MiB）不触发抖动卸载
    let mut img_tree = SessionTree::new("/repo".into(), None);
    let big_b64 = "A".repeat(3_200_000);
    for i in 0..6 {
        img_tree.append(SessionEntryKind::Message {
            message: LlmMessage::User {
                content: vec![
                    ContentBlock::Text {
                        text: format!("screen {i}"),
                    },
                    ContentBlock::Image {
                        mime_type: "image/png".into(),
                        data: big_b64.clone(),
                    },
                ],
                timestamp: i as i64,
            },
        });
    }
    let first_plan = plan_image_only_offload(&img_tree).expect("19.2 MiB 应触发首次滞回批量卸载");
    assert_eq!(first_plan.offloaded_image_entries.len(), 4);
    img_tree.append(SessionEntryKind::MicroCompact {
        folded_tool_results: HashMap::new(),
        offloaded_image_entries: first_plan.offloaded_image_entries,
        tokens_saved: first_plan.estimated_tokens_saved,
        reason: "image_watermark".into(),
    });
    img_tree.append(SessionEntryKind::Message {
        message: LlmMessage::User {
            content: vec![
                ContentBlock::Text {
                    text: "screen 6".into(),
                },
                ContentBlock::Image {
                    mime_type: "image/png".into(),
                    data: big_b64,
                },
            ],
            timestamp: 6,
        },
    });
    assert!(plan_image_only_offload(&img_tree).is_none());
}

#[test]
fn build_context_compaction_microcompact_barrier_alignment_and_overhead_estimation() {
    let mut tree = SessionTree::new("/repo".into(), None);
    let _u1 = tree.append(SessionEntryKind::Message {
        message: LlmMessage::User {
            content: vec![ContentBlock::Text {
                text: "turn 1".into(),
            }],
            timestamp: 1,
        },
    });
    let u2 = tree.append(SessionEntryKind::Message {
        message: LlmMessage::User {
            content: vec![ContentBlock::Text {
                text: "turn 2 kept".into(),
            }],
            timestamp: 2,
        },
    });
    tree.append(SessionEntryKind::Message {
        message: LlmMessage::Assistant(AssistantMessage {
            content: vec![ContentBlock::ToolCall {
                id: "call_kept_folded".into(),
                name: "read".into(),
                arguments: json!({"path": "big.rs"}),
                raw_arguments: None,
            }],
            api: WireApi::AnthropicMessages,
            provider: "anthropic".into(),
            model: "claude-sonnet-4-6".into(),
            usage: LlmUsage::default(),
            stop_reason: StopReason::ToolUse,
            error_message: None,
            timestamp: 3,
        }),
    });
    tree.append(SessionEntryKind::Message {
        message: LlmMessage::ToolResult {
            tool_call_id: "call_kept_folded".into(),
            tool_name: "read".into(),
            content: vec![ContentBlock::Text {
                text: "RAW_HUGE_PAYLOAD_MUST_NOT_RESURRECT".repeat(400),
            }],
            is_error: false,
            timestamp: 4,
        },
    });
    let mut folded = HashMap::new();
    folded.insert("call_kept_folded".into(), "[file_card] big.rs".into());
    tree.append(SessionEntryKind::MicroCompact {
        folded_tool_results: folded,
        offloaded_image_entries: Vec::new(),
        tokens_saved: 3_000,
        reason: "idle".into(),
    });
    tree.append(SessionEntryKind::Compaction {
        summary: "summary of turn 1".into(),
        first_kept_entry_id: Some(u2.id.clone()),
        tokens_before: 50_000,
        read_files: Vec::new(),
        modified_files: Vec::new(),
        incremental: false,
        archived_from_id: None,
        archived_to_id: None,
        is_snip: false,
        is_freehand_handoff: false,
    });

    let built = tree.build_context();
    let tr_text = built
        .messages
        .iter()
        .find_map(|m| match m {
            LlmMessage::ToolResult {
                tool_call_id,
                content,
                ..
            } if tool_call_id == "call_kept_folded" => Some(match &content[0] {
                ContentBlock::Text { text } => text.clone(),
                _ => String::new(),
            }),
            _ => None,
        })
        .expect("保留段中的 ToolResult 应存在");
    assert_eq!(tr_text, "[file_card] big.rs");

    let msg_only = tree.estimate_context_tokens();
    let fixed_prefix = estimate_fixed_prefix_tokens(&"S".repeat(8_000), &sample_tools());
    assert!(fixed_prefix > 1_500);
    assert_eq!(
        tree.estimate_context_tokens_with_overhead(fixed_prefix),
        msg_only + fixed_prefix
    );
}

#[tokio::test]
async fn cache_sharing_compaction_reuses_prefix_and_overflow_falls_back_cleanly() {
    let mut tree = SessionTree::new("/repo".into(), None);
    for i in 0..4 {
        tree.append(SessionEntryKind::Message {
            message: LlmMessage::User {
                content: vec![ContentBlock::Text {
                    text: format!(
                        "用户任务第 {i} 轮：请保持 --strict-mode 参数。{}",
                        "内容 ".repeat(80)
                    ),
                }],
                timestamp: (i * 2) as i64,
            },
        });
        tree.append(SessionEntryKind::Message {
            message: LlmMessage::Assistant(RecordingMockLlm::text_reply(&format!(
                "完成第 {i} 步 {}",
                "细节 ".repeat(80)
            ))),
        });
    }

    let mut model = make_model(
        "anthropic",
        "claude-sonnet-4-6",
        WireApi::AnthropicMessages,
        "https://api.anthropic.com",
    );
    model.cache_retention = CacheRetention::Long;
    let tools = sample_tools();
    let frozen_sp = "FROZEN_SESSION_SYSTEM_PROMPT_EXACT";

    let llm = RecordingMockLlm::new(vec![
        RecordingMockLlm::err_reply("prompt is too long: 210000 tokens"),
        RecordingMockLlm::text_reply(
            "## 1. 活跃约束与参数\n- 保持 --strict-mode\n\n## 2. 已核实状态与产物\n- 完成前序步骤\n\n## 3. 关键决策与下一步\n- 继续收尾\n\n## 4. 近期关键原话锚点\n[由引擎填充]",
        ),
    ]);
    let (_tx, cancel) = watch::channel(false);
    let run_ctx = CompactionRunContext {
        active_goal: None,
        active_plan: &[],
        session_thinking: ThinkingLevel::Max,
        custom_instructions: None,
        force_full_merge: false,
        enforce_strict_shrink: false,
        session_id: Some("sess-42"),
        session_system_prompt: Some(frozen_sp),
        session_tools: &tools,
        session_cache_retention: CacheRetention::Long,
        allow_cache_sharing: true,
    };
    let settings = CompactionSettings {
        keep_recent_tokens: 50,
        ..CompactionSettings::default()
    };

    let out = run_compaction_with_context(&llm, &model, &tree, settings, &run_ctx, cancel)
        .await
        .expect("超限回退独立模式后应成功生成检查点");
    assert!(out.summary.contains("--strict-mode"));

    let calls = llm.calls.lock().unwrap();
    assert_eq!(calls.len(), 2);

    let (ref share_ctx, ref share_opts) = calls[0];
    assert_eq!(share_ctx.system_prompt, frozen_sp);
    assert_eq!(share_ctx.tools, tools);
    assert_eq!(
        share_ctx.messages.len(),
        tree.build_context().messages.len() + 1
    );
    assert_eq!(share_opts.session_id.as_deref(), Some("sess-42"));
    assert_eq!(share_opts.cache_retention, CacheRetention::Long);
    assert_eq!(share_opts.thinking_level, ThinkingLevel::Max);

    let (ref fb_ctx, ref fb_opts) = calls[1];
    assert_ne!(fb_ctx.system_prompt, frozen_sp);
    assert!(fb_ctx.tools.is_empty());
    assert_eq!(fb_ctx.messages.len(), 1);
    assert_eq!(fb_opts.session_id.as_deref(), Some("sess-42-compact"));
    assert_eq!(fb_opts.cache_retention, CacheRetention::Short);
    assert_eq!(fb_opts.thinking_level, ThinkingLevel::Low);
}

#[test]
fn models_json_cache_retention_inheritance() {
    let dir = temp_dir("retention-cfg");
    let models_path = dir.join("models.json");
    std::fs::write(
        &models_path,
        json!({
            "defaultProvider": "p1",
            "defaultModel": "m_inherit_root",
            "cacheRetention": "long",
            "providers": {
                "p1": {
                    "baseUrl": "https://api.anthropic.com",
                    "api": "anthropic-messages",
                    "models": [
                        { "id": "m_inherit_root" },
                        { "id": "m_override_none", "cacheRetention": "none" }
                    ]
                },
                "p2": {
                    "baseUrl": "https://api.openai.com/v1",
                    "api": "openai-responses",
                    "cacheRetention": "short",
                    "models": [
                        { "id": "m_inherit_prov" }
                    ]
                }
            }
        })
        .to_string(),
    )
    .unwrap();

    let reg = ModelRegistry::load(&BuiltinLaunchConfig {
        models_path: Some(models_path),
        ..BuiltinLaunchConfig::default()
    });
    assert_eq!(
        reg.find_or_derive("p1/m_inherit_root")
            .unwrap()
            .cache_retention,
        CacheRetention::Long
    );
    assert_eq!(
        reg.find_or_derive("p1/m_override_none")
            .unwrap()
            .cache_retention,
        CacheRetention::None
    );
    assert_eq!(
        reg.find_or_derive("p2/m_inherit_prov")
            .unwrap()
            .cache_retention,
        CacheRetention::Short
    );
    let _ = std::fs::remove_dir_all(&dir);
}
