//! 【上下文自管理】【缓存前缀】核对协议清洗和序列化后的请求，单独验证滚动断点和工具变化。

use super::ai::{
    CacheRetention, ContentBlock, LlmContext, ModelSpec, StopReason, StreamOptions, WireApi,
    anthropic, gemini, openai_chat, openai_resp, transform::transform_messages,
};
use super::session::{SessionTree, freehand::FREEHAND_TOOL_NAME};
use super::tests_freehand::{asst_msg, user_msg};
use super::tests_freehand_labels::parallel;
use super::tests_freehand_ranges::{apply, history};
use super::tests_prefix_wire::make_model;
use super::tools::{
    ToolRegistry,
    exposure::{DynamicToolGates, ToolPolicyConfig},
    router::ToolRouter,
};
use serde_json::{Value, json};

/// 【模型协议】【测试模型】无参数，返回四协议及 OpenRouter 显式缓存路径对应的模型。
fn models() -> [ModelSpec; 5] {
    use WireApi::*;
    [
        ("anthropic", "claude", AnthropicMessages),
        ("google", "gemini", GoogleGenerativeAi),
        ("openai", "gpt-5", OpenAiCompletions),
        ("openai", "gpt-5", OpenAiResponses),
        ("openrouter", "anthropic/claude", OpenAiCompletions),
    ]
    .map(|(provider, name, api)| make_model(provider, name, api, "https://example.invalid"))
}

/// 【模型协议】【最终报文】将 tree 的请求副本按 model 序列化，enabled 仅控制本次工具定义，返回请求和消息字段名。
fn wire(tree: &SessionTree, model: &ModelSpec, enabled: bool) -> (Value, &'static str) {
    let tools = ToolRouter::build_with_gates(
        &ToolRegistry::default_coding_tools(),
        &ToolPolicyConfig::default(),
        false,
        DynamicToolGates {
            freehand_enabled: enabled,
            has_compacted: tree.has_compaction_history(),
            has_goal: false,
        },
    )
    .direct_schemas();
    assert_eq!(tools.iter().any(|t| t.name == FREEHAND_TOOL_NAME), enabled);
    let ctx = LlmContext {
        system_prompt: "frozen".into(),
        messages: transform_messages(&tree.model_messages(), &model.provider, model.api),
        tools,
    };
    let opts = StreamOptions {
        session_id: Some(tree.header.id.clone()),
        cache_retention: CacheRetention::Short,
        ..Default::default()
    };
    match model.api {
        WireApi::AnthropicMessages => (
            anthropic::build_request_body(model, &ctx, &opts),
            "messages",
        ),
        WireApi::GoogleGenerativeAi => (gemini::build_request_body(model, &ctx, &opts), "contents"),
        WireApi::OpenAiCompletions => (
            openai_chat::build_request_body(model, &ctx, &opts),
            "messages",
        ),
        WireApi::OpenAiResponses => (openai_resp::build_request_body(model, &ctx, &opts), "input"),
    }
}

/// 【模型协议】【断点分离】仅移除 body 中供应商在用户块上滚动的缓存标记，返回其数量，保留消息结构和正文。
fn strip_rolling(body: &mut Value) -> usize {
    let mut count = 0;
    if let Some(messages) = body.get_mut("messages").and_then(Value::as_array_mut) {
        for msg in messages {
            if msg["role"] == "user"
                && let Some(parts) = msg["content"].as_array_mut()
            {
                for part in parts {
                    if let Some(value) = part.as_object_mut().unwrap().remove("cache_control") {
                        assert_eq!(value["type"], "ephemeral");
                        count += 1;
                    }
                }
            }
        }
    }
    count
}

/// 【模型协议】【追加与切换】无参数，检验工具图片、尾部状态、开关往返和多轮追加后的结构化历史，无返回值。
#[test]
fn request_prefix_survives_appends_and_tool_toggles() {
    let (mut tree, _) = parallel();
    tree.append(super::session::SessionEntryKind::ContextEdit {
        target_id: tree.leaf_id.clone().unwrap(),
        kind: "status".into(),
        replacement: Some(vec![ContentBlock::Text {
            text: "[context_freehand] turn 1 | context 400".into(),
        }]),
    });
    let before = tree.clone();
    for enabled in [false, true, true] {
        tree.append_model_message(
            asst_msg(
                vec![ContentBlock::Text {
                    text: "done".into(),
                }],
                StopReason::Stop,
            ),
            enabled,
            None,
        );
        tree.append_model_message(user_msg("next"), enabled, None);
    }
    for model in models() {
        let (mut first, key) = wire(&before, &model, true);
        let (mut next, _) = wire(&tree, &model, true);
        let (off, _) = wire(&tree, &model, false);
        // 1. 【模型协议】【开关】工具定义按开关变化，已有消息及其图片、历史状态均原样重放
        assert_ne!(next["tools"], off["tools"]);
        assert_eq!(next[key], off[key]);
        assert_eq!(
            next[key]
                .to_string()
                .matches("[context_freehand] turn 1")
                .count(),
            1
        );
        if model.provider == "openai" {
            assert_eq!(next["prompt_cache_key"], tree.header.id);
        }
        // 2. 【模型协议】【普通追加】只允许缓存断点移动，所有既有消息、工具定义、固定前缀与路由字段保持一致
        let expected = if matches!(model.provider.as_str(), "anthropic" | "openrouter") {
            2
        } else {
            0
        };
        assert_eq!(strip_rolling(&mut first), expected);
        assert_eq!(strip_rolling(&mut next), expected);
        next[key]
            .as_array_mut()
            .unwrap()
            .truncate(first[key].as_array().unwrap().len());
        assert_eq!(next[key], first[key], "{} {:?}", model.provider, model.api);
        assert_eq!(next, first);
    }
}

/// 【模型协议】【局部编辑】无参数，验证缩短只改变对应位置以后的内容，交接后检查点仍能命中断点选择逻辑，无返回值。
#[test]
fn edits_preserve_the_prefix_before_the_target_and_anchor_handoffs() {
    let before = history();
    let mut edited = before.clone();
    apply(
        &mut edited,
        json!({"ops":[{"op":"shorten","ids":["6"],"text":"result"}]}),
    );
    let mut handoff = before.clone();
    apply(
        &mut handoff,
        json!({"ops":[{"op":"handoff","keep_from":"3","text":"checkpoint"}]}),
    );
    for model in models() {
        let (mut first, key) = wire(&before, &model, true);
        let (mut next, _) = wire(&edited, &model, true);
        strip_rolling(&mut first);
        strip_rolling(&mut next);
        let target = 5 + usize::from(model.api == WireApi::OpenAiCompletions);
        assert_eq!(
            &first[key].as_array().unwrap()[..target],
            &next[key].as_array().unwrap()[..target]
        );
        assert_ne!(first[key][target], next[key][target]);
        let (after, _) = wire(&handoff, &model, true);
        if matches!(model.provider.as_str(), "anthropic" | "openrouter") {
            let start = usize::from(model.provider == "openrouter");
            let block = &after[key][start]["content"][0];
            assert!(super::session::is_compaction_checkpoint_text(
                block["text"].as_str().unwrap()
            ));
            assert_eq!(block["cache_control"]["type"], "ephemeral");
            assert!(after.to_string().matches("\"cache_control\":").count() <= 4);
        }
    }
}

/// 【上下文压缩】【共享请求】无参数，验证共享摘要沿用主会话的标记、状态、工具列表和缓存键，只追加摘要指令，无返回值。
#[tokio::test]
async fn shared_summary_only_appends_the_summary_instruction() {
    use super::session::compaction::{
        CompactionRunContext, CompactionSettings, run_compaction_with_context,
    };
    use super::tests_prefix_cache_helpers::{RecordingMockLlm, sample_tools};
    let mut tree = history();
    apply(
        &mut tree,
        json!({"ops":[{"op":"shorten","ids":["2"],"text":"first"}]}),
    );
    tree.append_model_message(user_msg("continue"), true, None);
    let prefix = tree.model_messages();
    let llm = RecordingMockLlm::new(vec![RecordingMockLlm::text_reply(
        "## 1. Goals\nInvestigate history",
    )]);
    let tools = sample_tools();
    let (_tx, cancel) = tokio::sync::watch::channel(false);
    let model = &models()[0];
    run_compaction_with_context(
        &llm,
        model,
        &tree,
        CompactionSettings {
            keep_recent_tokens: 1,
            ..Default::default()
        },
        &CompactionRunContext {
            allow_cache_sharing: true,
            session_id: Some(&tree.header.id),
            session_system_prompt: Some("frozen"),
            session_tools: &tools,
            session_cache_retention: CacheRetention::Short,
            ..Default::default()
        },
        cancel,
    )
    .await
    .unwrap();
    let calls = llm.calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    let (ctx, options) = &calls[0];
    assert_eq!(ctx.system_prompt, "frozen");
    assert_eq!(options.session_id.as_ref(), Some(&tree.header.id));
    assert_eq!(
        serde_json::to_value(&ctx.tools).unwrap(),
        serde_json::to_value(&tools).unwrap()
    );
    assert!(ctx.messages.starts_with(&prefix));
    assert_eq!(ctx.messages.len(), prefix.len() + 1);
}

/// 【上下文自管理】【运行期指引】无参数，验证中途开启、开关往返、恢复和旧冻结提示均以最少尾部增量更新，无返回值。
#[tokio::test]
async fn runtime_guidance_tracks_what_remains_visible() {
    use super::agent::{BuiltinSession, hooks::ExecutionMode, runtime_context::FrozenSystemPrompt};
    use super::ai::ThinkingLevel;
    use super::session::freehand::{ContextFreehandConfig, FREEHAND_CONTEXT_GUIDELINE};
    use super::tests_freehand_compaction::test_runtime;
    let runtime = test_runtime(std::path::Path::new("/tmp"));
    let mut session = BuiltinSession::with_mode(
        SessionTree::new("/tmp".into(), None),
        None,
        "/tmp".into(),
        models()[0].clone(),
        ThinkingLevel::Off,
        ExecutionMode::Default,
    );
    let old = "- Self-managed context (`context_freehand`): Your context is yours to manage.";
    session.frozen_system_prompt = Some(FrozenSystemPrompt {
        text: old.into(),
        base_prompt_hash: None,
        instruction_hash: None,
        skills_hash: None,
    });
    // 1. 【上下文自管理】【旧冻结提示】关闭态首次请求就必须纠正旧指引，不能拖到第二次请求
    let prepare = |s: &mut BuiltinSession, enabled| {
        s.set_freehand(
            ContextFreehandConfig {
                enabled,
                auto_compact: false,
            },
            &runtime.tools,
        );
        let before = s.tree.model_messages();
        let original = s.frozen_system_prompt.as_ref().unwrap().text.clone();
        assert_eq!(s.prepare_context(&runtime, false, false), original);
        let messages = s.tree.model_messages();
        assert!(messages.starts_with(&before));
        messages
            .into_iter()
            .skip(before.len())
            .filter_map(|m| match m {
                super::ai::LlmMessage::User { content, .. } => match content.into_iter().next() {
                    Some(ContentBlock::Text { text }) => Some(text),
                    _ => None,
                },
                _ => None,
            })
            .collect::<String>()
    };
    assert!(prepare(&mut session, false).contains("has been disabled"));
    assert!(prepare(&mut session, false).is_empty());
    assert!(prepare(&mut session, true).contains(FREEHAND_CONTEXT_GUIDELINE));
    assert!(prepare(&mut session, true).is_empty());
    // 2. 【上下文自管理】【恢复和切换】保留当前指引时不重复下发；再次启用只需简短增量
    session.runtime_context = Default::default();
    assert!(!prepare(&mut session, true).contains(FREEHAND_CONTEXT_GUIDELINE));
    assert!(prepare(&mut session, false).contains("has been disabled"));
    let resumed = prepare(&mut session, true);
    assert!(resumed.contains("context_freehand") && !resumed.contains(FREEHAND_CONTEXT_GUIDELINE));
    session.runtime_context = Default::default();
    assert!(!prepare(&mut session, true).contains(FREEHAND_CONTEXT_GUIDELINE));
    assert!(prepare(&mut session, true).is_empty());
}

/// 【上下文自管理】【指引边界】无参数，验证指令文件、用户引用及工具输出不会代替运行期指引，无返回值。
#[test]
fn quoted_guidance_does_not_change_the_runtime_baseline() {
    use super::session::freehand::{FREEHAND_CONTEXT_GUIDELINE as GUIDE, guidance::VisibleGuide};
    use super::tests_freehand::tool_res;
    let mut tree = SessionTree::new("/tmp".into(), None);
    let quoted =
        format!("<instruction-file path=\"notes\">\n- {GUIDE}\n{GUIDE}\n</instruction-file>");
    let off = format!("Tool guidelines:\n- rule\nEnvironment: os=linux\n\n{quoted}");
    tree.append_model_message(user_msg(GUIDE), true, None);
    tree.append_model_message(tool_res("a", "read", GUIDE), true, None);
    tree.append_context_hint(
        user_msg(&format!(
            "<runtime-context kind=\"delta\">\n{quoted}\n</runtime-context>"
        )),
        false,
    );
    assert_eq!(VisibleGuide::restore(&off, &tree).update(true), Some(GUIDE));
    assert_eq!(VisibleGuide::restore(&off, &tree).update(false), None);
    // 【上下文自管理】【冻结指引】已下发新版说明时，首轮请求与重新恢复都无需追加说明
    let on = format!("Tool guidelines:\n- {GUIDE}\nEnvironment: os=linux");
    assert_eq!(VisibleGuide::restore(&on, &tree).update(true), None);
}

/// 【上下文自管理】【旧版指引】无参数，检查旧冻结规范只追加一次末段约定，已关闭时只需追加停用说明，无返回值。
#[test]
fn previous_freehand_guidance_is_upgraded_without_rewriting_frozen_prompts() {
    use super::session::freehand::{FREEHAND_CONTEXT_GUIDELINE as GUIDE, guidance::VisibleGuide};
    let old = "Tool guidelines:\n- When `context_freehand` is available, edit only if substantial work remains. Queued edits apply at turn end.";
    let mut guide = VisibleGuide::frozen(old);
    assert_eq!(guide.update(true), Some(GUIDE));
    assert!(guide.update(true).is_none());
    assert!(
        VisibleGuide::frozen(old)
            .update(false)
            .unwrap()
            .contains("disabled")
    );
    assert!(GUIDE.contains("final block") && GUIDE.contains("Success ends this turn"));
    assert!(GUIDE.contains("errors and fixes") && GUIDE.contains("pending tasks"));
}
