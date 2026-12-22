//! 【上下文自管理】【FreeHand 核心单元测试】覆盖配置持久化、动态工具门控、提示词指引、
//! `inspect`/`shorten`/`drop`/`handoff`/`recall` 规则边界、角色交替校验与状态报告生成。

use std::collections::HashSet;
use std::path::PathBuf;

use serde_json::json;

use crate::kernel::agent::prompt::build_static_system_prompt;
use crate::kernel::ai::{
    AssistantMessage, ContentBlock, LlmMessage, LlmUsage, StopReason, WireApi,
};
use crate::kernel::config_store::{agent_config_path, load_freehand_config, save_freehand_config};
use crate::kernel::session::freehand::ops::execute_freehand_action;
use crate::kernel::session::freehand::projection::{
    content_size, editable_entries, project_branch_entries, shortened_blocks,
};
use crate::kernel::session::freehand::rules::{drop_group, valid_keep_from};
use crate::kernel::session::freehand::status::format_freehand_status_report;
use crate::kernel::session::freehand::{
    CONTEXT_EDIT_KIND_DROP, CONTEXT_EDIT_KIND_SHORTEN, CONTEXT_EDIT_KIND_STATUS,
    ContextFreehandConfig, FREEHAND_CONTEXT_GUIDELINE, FREEHAND_TOOL_NAME, FreehandTurnCollector,
    PendingFreehandAction, SUMMARY_MARK,
};
use crate::kernel::session::{SessionEntryKind, SessionTree};
use crate::kernel::tools::ToolRegistry;
use crate::kernel::tools::exposure::{
    COMPACTION_RECALL_TOOLS, DynamicToolGates, ToolExposure, ToolMode, ToolPolicyConfig,
};
use crate::kernel::tools::router::ToolRouter;

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "sai-freehand-unit-{tag}-{}-{}",
        std::process::id(),
        rand::random::<u32>()
    ));
    let _ = std::fs::create_dir_all(&dir);
    dir
}

pub(super) fn user_msg(text: &str) -> LlmMessage {
    LlmMessage::User {
        content: vec![ContentBlock::Text {
            text: text.to_string(),
        }],
        timestamp: 1,
    }
}

pub(super) fn asst_msg(blocks: Vec<ContentBlock>, stop_reason: StopReason) -> LlmMessage {
    LlmMessage::Assistant(AssistantMessage {
        content: blocks,
        api: WireApi::AnthropicMessages,
        provider: "anthropic".into(),
        model: "claude-sonnet".into(),
        usage: LlmUsage {
            input: 1_000,
            cache_read: 500,
            output: 100,
            total_tokens: 1_600,
            cost_usd: 0.0123,
            ..Default::default()
        },
        stop_reason,
        error_message: None,
        timestamp: 2,
    })
}

pub(super) fn tool_res(call_id: &str, name: &str, text: &str) -> LlmMessage {
    LlmMessage::ToolResult {
        tool_call_id: call_id.to_string(),
        tool_name: name.to_string(),
        content: vec![ContentBlock::Text {
            text: text.to_string(),
        }],
        is_error: false,
        timestamp: 3,
    }
}

#[test]
fn freehand_config_defaults_off_and_persists_cleanly_in_agent_json() {
    let dir = temp_dir("cfg");
    let models_path = dir.join("models.json");
    assert!(ContextFreehandConfig::default().is_default());
    assert!(!ContextFreehandConfig::default().enabled);
    assert!(!ContextFreehandConfig::default().suppresses_auto_compaction());

    // 1. 开启并落盘至 agent.json
    let enabled_cfg = ContextFreehandConfig {
        enabled: true,
        auto_compact: false,
    };
    assert!(enabled_cfg.suppresses_auto_compaction());
    save_freehand_config(&models_path, enabled_cfg).unwrap();
    let loaded = load_freehand_config(Some(&models_path));
    assert_eq!(loaded, enabled_cfg);
    let raw_agent = std::fs::read_to_string(agent_config_path(&models_path)).unwrap();
    assert!(raw_agent.contains("\"freehand\""), "got: {raw_agent}");

    // 2. 开启 auto_compact 叠加回退后不再抑制阈值自动压缩
    let fallback_cfg = ContextFreehandConfig {
        enabled: true,
        auto_compact: true,
    };
    assert!(!fallback_cfg.suppresses_auto_compaction());
    save_freehand_config(&models_path, fallback_cfg).unwrap();
    assert_eq!(load_freehand_config(Some(&models_path)), fallback_cfg);

    // 3. 恢复默认关闭态时自动清理冗余键
    save_freehand_config(&models_path, ContextFreehandConfig::default()).unwrap();
    assert_eq!(
        load_freehand_config(Some(&models_path)),
        ContextFreehandConfig::default()
    );
    let cleaned = std::fs::read_to_string(agent_config_path(&models_path)).unwrap();
    assert!(!cleaned.contains("\"freehand\""), "got: {cleaned}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn freehand_tool_gate_exposes_model_only_and_hides_duplicate_history_recall() {
    let reg = ToolRegistry::default_coding_tools();
    let policy = ToolPolicyConfig {
        mode: ToolMode::CodeModeOnly,
        defer_non_core: true,
        ..Default::default()
    };

    // 1. 默认关闭态：context_freehand 完全隐藏，提示词不含 FreeHand 指引；压缩后 history_search 正常暴露
    let off_router = ToolRouter::build_with_gates(
        &reg,
        &policy,
        true,
        DynamicToolGates {
            has_compacted: true,
            has_goal: false,
            freehand_enabled: false,
        },
    );
    assert!(off_router.get(FREEHAND_TOOL_NAME).is_none());
    assert!(!off_router.direct_names().contains(&FREEHAND_TOOL_NAME));
    for name in COMPACTION_RECALL_TOOLS {
        assert!(off_router.get(name).is_some());
    }
    let off_prompt = build_static_system_prompt("/tmp/ws", &off_router.direct_names(), None, "");
    assert!(!off_prompt.contains(FREEHAND_CONTEXT_GUIDELINE));

    // 2. 开启态：即使在 CodeModeOnly + Jev 路由下仍以 DirectModelOnly 暴露，且隐藏重复历史回查工具
    let on_router = ToolRouter::build_with_gates(
        &reg,
        &policy,
        true,
        DynamicToolGates {
            has_compacted: true,
            has_goal: false,
            freehand_enabled: true,
        },
    );
    let fh_entry = on_router
        .get(FREEHAND_TOOL_NAME)
        .expect("开启 FreeHand 后应注册 context_freehand");
    assert_eq!(fh_entry.exposure, ToolExposure::DirectModelOnly);
    assert!(on_router.direct_names().contains(&FREEHAND_TOOL_NAME));
    assert!(
        !on_router
            .code_mode_catalog()
            .iter()
            .any(|c| c.tool_name == FREEHAND_TOOL_NAME),
        "DirectModelOnly 工具不应进入 Code Mode 沙箱"
    );
    for name in COMPACTION_RECALL_TOOLS {
        assert!(
            on_router.get(name).is_none(),
            "FreeHand 开启时应隐藏重复的 `{name}` 回查工具"
        );
    }
    let on_prompt = build_static_system_prompt("/tmp/ws", &on_router.direct_names(), None, "");
    assert!(on_prompt.contains(FREEHAND_CONTEXT_GUIDELINE));
}

#[test]
fn shorten_preserves_tool_calls_signed_thinking_and_opaque_reasoning() {
    let asst = asst_msg(
        vec![
            ContentBlock::Thinking {
                thinking: "signed thought".into(),
                signature: Some("sig_abc123".into()),
            },
            ContentBlock::Thinking {
                thinking: "unsigned thought to drop".into(),
                signature: None,
            },
            ContentBlock::OpaqueReasoning {
                kind: "openai_responses".into(),
                id: Some("rs_1".into()),
                data: "enc_payload".into(),
                summary: Some("opaque".into()),
            },
            ContentBlock::Text {
                text: "verbose prose".into(),
            },
            ContentBlock::ToolCall {
                id: "call_1".into(),
                name: "read".into(),
                arguments: json!({"path": "a.rs"}),
                raw_arguments: None,
            },
        ],
        StopReason::ToolUse,
    );

    let blocks = shortened_blocks(&asst, "entry_99", "brief summary");
    assert_eq!(blocks.len(), 4);
    assert!(matches!(
        &blocks[0],
        ContentBlock::Thinking {
            signature: Some(s),
            ..
        } if s == "sig_abc123"
    ));
    assert!(matches!(&blocks[1], ContentBlock::OpaqueReasoning { .. }));
    assert!(matches!(
        &blocks[2],
        ContentBlock::Text { text } if text.starts_with(&format!("{SUMMARY_MARK}entry_99;")) && text.ends_with("brief summary")
    ));
    assert!(matches!(&blocks[3], ContentBlock::ToolCall { id, .. } if id == "call_1"));

    // 仅含签名思考与工具调用（无可替换内容）时 replaceable_size 必须为 0
    let unreplaceable = asst_msg(
        vec![
            ContentBlock::Thinking {
                thinking: "signed only".into(),
                signature: Some("sig_only".into()),
            },
            ContentBlock::ToolCall {
                id: "call_2".into(),
                name: "ls".into(),
                arguments: json!({}),
                raw_arguments: None,
            },
        ],
        StopReason::ToolUse,
    );
    assert_eq!(
        content_size(
            match &unreplaceable {
                LlmMessage::Assistant(a) => &a.content,
                _ => unreachable!(),
            },
            true
        ),
        0
    );
}

#[test]
fn drop_group_respects_atomic_units_and_alternation_constraints() {
    let mut tree = SessionTree::new("/repo".into(), None);
    let u1 = tree.append(SessionEntryKind::Message {
        message: user_msg("turn 1 user"),
    });
    let a1 = tree.append(SessionEntryKind::Message {
        message: asst_msg(
            vec![ContentBlock::ToolCall {
                id: "c1".into(),
                name: "read".into(),
                arguments: json!({"path": "a.rs"}),
                raw_arguments: None,
            }],
            StopReason::ToolUse,
        ),
    });
    let tr1 = tree.append(SessionEntryKind::Message {
        message: tool_res("c1", "read", "file contents"),
    });
    let a1_done = tree.append(SessionEntryKind::Message {
        message: asst_msg(
            vec![ContentBlock::Text {
                text: "done turn 1".into(),
            }],
            StopReason::Stop,
        ),
    });
    let u2 = tree.append(SessionEntryKind::Message {
        message: user_msg("turn 2 user"),
    });
    let a2 = tree.append(SessionEntryKind::Message {
        message: asst_msg(
            vec![ContentBlock::ToolCall {
                id: "c2".into(),
                name: FREEHAND_TOOL_NAME.into(),
                arguments: json!({"action": "inspect"}),
                raw_arguments: None,
            }],
            StopReason::ToolUse,
        ),
    });

    let projected = project_branch_entries(&tree);
    let all = editable_entries(&projected);
    let mut busy = HashSet::new();
    busy.insert(a2.id.clone());

    // 1. 移除第一段完整用户往返（u1 + a1 + tr1 + a1_done）合法，剩余从 u2 开始
    let g_u1 = drop_group(&all, &busy, &projected, &u1.id, &HashSet::new())
        .expect("移除整段第一轮对话应合法");
    let g_ids: Vec<&str> = g_u1.iter().map(|e| e.id.as_str()).collect();
    assert_eq!(
        g_ids,
        vec![
            u1.id.as_str(),
            a1.id.as_str(),
            tr1.id.as_str(),
            a1_done.id.as_str()
        ]
    );

    // 2. 单独移除 a1 + tr1（夹在 u1 与 a1_done 之间）合法，因相邻 u1(user) 与 a1_done(asst) 仍交替
    let g_tr1 = drop_group(&all, &busy, &projected, &tr1.id, &HashSet::new())
        .expect("移除中间工具组 a1+tr1 后 u1 与 a1_done 仍交替，应合法");
    let g_tr1_ids: Vec<&str> = g_tr1.iter().map(|e| e.id.as_str()).collect();
    assert_eq!(g_tr1_ids, vec![a1.id.as_str(), tr1.id.as_str()]);

    // 3. 单独移除 a1_done 会使 tr1(user-like) 与 u2(user) 直接相邻且中间被移除的是 assistant，必须拒绝
    assert!(
        drop_group(&all, &busy, &projected, &a1_done.id, &HashSet::new()).is_none(),
        "移除 a1_done 破坏角色交替，必须被拒绝"
    );

    // 4. 禁止移除当前在途回合的 u2（其往返包含当前 busy 的 a2）
    assert!(
        drop_group(&all, &busy, &projected, &u2.id, &HashSet::new()).is_none(),
        "包含当前回合 busy 节点的往返不得被移除"
    );

    // 5. valid_keep_from：u1 作为首位消息前方无只读块时不可作为切分点，tr1 不可作为切分点，u2 合法
    let entries: Vec<_> = all
        .iter()
        .filter(|e| !busy.contains(&e.id))
        .cloned()
        .collect();
    assert!(!valid_keep_from(&projected, &entries, &u1.id));
    assert!(!valid_keep_from(&projected, &entries, &tr1.id));
    assert!(valid_keep_from(&projected, &entries, &u2.id));
}

#[test]
fn inspect_recall_cjk_images_and_handoff_validations_behave_faithfully() {
    let mut tree = SessionTree::new("/repo".into(), None);
    let long_cjk = "中文测试内容".repeat(450); // 2700 Unicode chars
    let u1 = tree.append(SessionEntryKind::Message {
        message: LlmMessage::User {
            content: vec![
                ContentBlock::Text {
                    text: long_cjk.clone(),
                },
                ContentBlock::Image {
                    mime_type: "image/png".into(),
                    data: "ZmFrZQ==".into(),
                },
            ],
            timestamp: 1,
        },
    });
    let a1 = tree.append(SessionEntryKind::Message {
        message: asst_msg(
            vec![ContentBlock::Text {
                text: "first answer".into(),
            }],
            StopReason::Stop,
        ),
    });
    let u2 = tree.append(SessionEntryKind::Message {
        message: user_msg("second question"),
    });
    let a2 = tree.append(SessionEntryKind::Message {
        message: asst_msg(
            vec![ContentBlock::ToolCall {
                id: "fh1".into(),
                name: FREEHAND_TOOL_NAME.into(),
                arguments: json!({"action": "inspect"}),
                raw_arguments: None,
            }],
            StopReason::ToolUse,
        ),
    });

    // 1. 先模拟一条 shorten 与一条 drop 叠加编辑，验证 recall 仍可读回完整 CJK 原文与首页附带图片
    tree.append(SessionEntryKind::ContextEdit {
        target_id: u1.id.clone(),
        replacement: Some(vec![ContentBlock::Text {
            text: format!(
                "{SUMMARY_MARK}{}; use recall for the original]\nshort",
                u1.id
            ),
        }]),
        kind: CONTEXT_EDIT_KIND_SHORTEN.into(),
    });
    tree.append(SessionEntryKind::ContextEdit {
        target_id: a1.id.clone(),
        replacement: None,
        kind: CONTEXT_EDIT_KIND_DROP.into(),
    });
    tree.append(SessionEntryKind::ContextEdit {
        target_id: u2.id.clone(),
        replacement: Some(vec![
            ContentBlock::Text {
                text: "second question".into(),
            },
            ContentBlock::Text {
                text: "[context_freehand] turn 1".into(),
            },
        ]),
        kind: CONTEXT_EDIT_KIND_STATUS.into(),
    });

    let mut collector = FreehandTurnCollector::new(a2.id.clone(), 1);

    // 2. inspect 活跃视图应列出 u1、u2，并提示 Archived: 1（被 drop 的 a1）
    let insp = execute_freehand_action(
        &tree,
        128_000,
        500,
        &mut collector,
        &json!({"action": "inspect"}),
    );
    assert!(!insp.is_error, "inspect err: {}", insp.display_output);
    assert!(insp.display_output.contains(&u1.id));
    assert!(insp.display_output.contains(&u2.id));
    assert!(
        !insp.display_output.contains(&a2.id),
        "不应包含当前在途回合"
    );
    assert!(insp.display_output.contains("Archived: 1"));

    // 3. inspect archived=true 应列出被 drop 的 a1
    let arch = execute_freehand_action(
        &tree,
        128_000,
        500,
        &mut collector,
        &json!({"action": "inspect", "archived": true}),
    );
    assert!(!arch.is_error);
    assert!(arch.display_output.contains(&a1.id));

    // 4. recall 首页应安全按 2000 字符切分 CJK 并重挂原图；下一页不重复附带图片
    let rec0 = execute_freehand_action(
        &tree,
        128_000,
        500,
        &mut collector,
        &json!({"action": "recall", "id": u1.id, "offset": 0}),
    );
    assert!(!rec0.is_error);
    assert!(rec0.display_output.contains("Next offset: 2000."));
    assert!(rec0.display_output.contains("1 image attached"));
    assert_eq!(
        rec0.content
            .iter()
            .filter(|b| matches!(b, ContentBlock::Image { .. }))
            .count(),
        1
    );

    let rec1 = execute_freehand_action(
        &tree,
        128_000,
        500,
        &mut collector,
        &json!({"action": "recall", "id": u1.id, "offset": 2000}),
    );
    assert!(!rec1.is_error);
    assert!(rec1.display_output.contains("End of output."));
    assert_eq!(
        rec1.content
            .iter()
            .filter(|b| matches!(b, ContentBlock::Image { .. }))
            .count(),
        0
    );

    // 5. 多工具并行回合禁止 handoff，单工具回合允许排队 handoff
    let mut parallel_collector = FreehandTurnCollector::new(a2.id.clone(), 2);
    let bad_ho = execute_freehand_action(
        &tree,
        128_000,
        500,
        &mut parallel_collector,
        &json!({"action": "handoff", "summary": "phase complete"}),
    );
    assert!(bad_ho.is_error);
    assert!(bad_ho.display_output.contains("Call handoff alone"));

    // 【上下文自管理】【独占交接】真实写入在新的助手回复末段发起
    tree.append_model_message(
        tool_res("fh1", FREEHAND_TOOL_NAME, "inspected"),
        true,
        Some(&a2.id),
    );
    let handoff = json!({"action": "handoff", "summary": "phase complete", "id": u2.id});
    let mut collector = super::tests_freehand_ranges::start(&mut tree, &handoff);
    let ok_ho = execute_freehand_action(&tree, 128_000, 500, &mut collector, &handoff);
    assert!(!ok_ho.is_error, "{}", ok_ho.display_output);
    assert_eq!(
        collector.actions,
        vec![PendingFreehandAction::Handoff {
            summary: "phase complete".into(),
            keep_from_id: Some(u2.id.clone()),
        }]
    );

    // 6. 状态报告应准确反映 shorten/drop 统计与开关文案
    let report = format_freehand_status_report(
        &tree,
        128_000,
        500,
        ContextFreehandConfig {
            enabled: true,
            auto_compact: false,
        },
    );
    assert!(report.contains("FreeHand (experimental): on"));
    assert!(report.contains("Applied: shorten 1, drop 1 entry"));
    assert!(report.contains("archived 1"));
}
