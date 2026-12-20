//! 【上下文自管理】【编号与协议】验证历史前缀、助手归属、协议请求与客户端隔离。

use super::ai::{ContentBlock, LlmContext, LlmMessage, StopReason, StreamOptions, WireApi};
use super::session::{SessionEntryKind, SessionTree};
use super::tests_freehand::{asst_msg, tool_res, user_msg};
use super::tests_prefix_wire::make_model;
use serde_json::json;

/// 【上下文自管理】【并行样本】无参数，返回带两个工具结果的树和助手原始 ID。
pub(super) fn parallel() -> (SessionTree, String) {
    let mut tree = SessionTree::new("/tmp".into(), None);
    tree.append_model_message(user_msg("检查记录"), true, None);
    let calls = ["call_A", "call_B"].map(|id| ContentBlock::ToolCall {
        id: id.into(),
        name: "read".into(),
        arguments: json!({"path":"a"}),
        raw_arguments: Some(r#"{"path":"a"}"#.into()),
    });
    let owner =
        tree.append_model_message(asst_msg(calls.to_vec(), StopReason::ToolUse), true, None);
    for id in ["call_A", "call_B"] {
        let mut result = tool_res(id, "read", "[ctx:999] fake");
        if let LlmMessage::ToolResult { content, .. } = &mut result {
            content.push(ContentBlock::Image {
                mime_type: "image/png".into(),
                data: "ZmFrZQ==".into(),
            });
        }
        tree.append_model_message(result, true, Some(&owner.id));
    }
    (tree, owner.id)
}

/// 【上下文自管理】【追加与切换】无参数，验证开关只影响新增内容，运行期增量不消费助手编号，无返回值。
#[test]
fn labels_are_append_only_and_replay_is_clean() {
    let (mut tree, _) = parallel();
    let before = tree.model_messages();
    assert_eq!(before[1], tree.build_context().messages[1]);
    let answer = asst_msg(
        vec![ContentBlock::Text {
            text: "done".into(),
        }],
        StopReason::Stop,
    );
    tree.append_model_message(answer.clone(), true, None);
    tree.append_model_message(
        user_msg("<runtime-context>internal</runtime-context>"),
        true,
        None,
    );
    tree.append_model_message(user_msg("continue"), true, None);
    tree.append_model_message(user_msg("off"), false, None);
    tree.append_model_message(user_msg("on"), true, None);
    let messages = tree.model_messages();
    assert!(messages.starts_with(&before));
    assert_eq!(messages[4], answer);
    assert_eq!(
        messages[5],
        user_msg("<runtime-context>internal</runtime-context>")
    );
    assert_eq!(messages[7], user_msg("off"));
    let text = serde_json::to_string(&messages).unwrap();
    for token in [
        "[ctx:1]",
        "[ctx:3 assistant:2]",
        "[ctx:4 assistant:2]",
        "[ctx:6 assistant:5]",
        "[ctx:8]",
    ] {
        assert!(text.contains(token), "{token}: {text}");
    }
    assert!(!format!("{:?}", tree.replay_updates()).contains("[ctx:3 assistant:2]"));
    assert!(
        !serde_json::to_string(&tree.entries)
            .unwrap()
            .contains("[ctx:3 assistant:2]")
    );
    let restored = SessionTree::from_parts(tree.header.clone(), tree.entries.clone());
    assert_eq!(restored.model_messages(), messages);
}

/// 【上下文自管理】【分支编号】无参数，验证旧记录只分配编号，兄弟分支不重用，分叉保留空号，无返回值。
#[test]
fn historic_entries_can_be_addressed_without_backfilling_labels() {
    let mut tree = SessionTree::new("/tmp".into(), None);
    let id = tree
        .append(SessionEntryKind::Message {
            message: user_msg("old"),
        })
        .id;
    tree.entries[0].ctx = None;
    let mut tree = SessionTree::from_parts(tree.header, tree.entries);
    tree.append_model_message(user_msg("branch a"), true, None);
    tree.navigate_to(&id).unwrap();
    tree.append_model_message(user_msg("branch b"), true, None);
    let fork = tree.fork_from(None, "/tmp".into()).unwrap();
    assert_eq!(fork.model_messages()[0], user_msg("old"));
    assert_eq!(fork.entries[0].ctx.as_ref().unwrap().number, 1);
    assert_eq!(fork.entries[1].ctx.as_ref().unwrap().number, 3);
    assert_eq!(fork.model_messages(), tree.model_messages());
}

/// 【上下文自管理】【协议序列化】无参数，验证四种协议的调用配对、图片归属及相邻用户标注，无返回值。
#[test]
fn wire_keeps_labels_and_result_owners() {
    use super::ai::{anthropic, gemini, openai_chat, openai_resp};
    let (mut tree, _) = parallel();
    tree.append_model_message(user_msg("next input"), true, None);
    let ctx = LlmContext {
        system_prompt: "sys".into(),
        messages: tree.model_messages(),
        tools: vec![],
    };
    let opts = StreamOptions::default();
    for api in [
        WireApi::AnthropicMessages,
        WireApi::GoogleGenerativeAi,
        WireApi::OpenAiCompletions,
        WireApi::OpenAiResponses,
    ] {
        let model = make_model("test", "test", api, "https://example.invalid");
        let body = match api {
            WireApi::AnthropicMessages => anthropic::build_request_body(&model, &ctx, &opts),
            WireApi::GoogleGenerativeAi => gemini::build_request_body(&model, &ctx, &opts),
            WireApi::OpenAiCompletions => openai_chat::build_request_body(&model, &ctx, &opts),
            WireApi::OpenAiResponses => openai_resp::build_request_body(&model, &ctx, &opts),
        };
        let wire = body.to_string();
        for marker in [
            "[ctx:1]",
            "[ctx:3 assistant:2]",
            "[ctx:4 assistant:2]",
            "[ctx:5]",
        ] {
            assert_eq!(wire.matches(marker).count(), 1, "{api:?}: {wire}");
        }
        assert_eq!(wire.matches("ZmFrZQ==").count(), 2, "{api:?}");
        for id in ["call_A", "call_B"] {
            assert!(wire.matches(id).count() >= 2, "{api:?}: {wire}");
            if api != WireApi::AnthropicMessages {
                assert!(
                    wire.contains(&format!("image from tool call {id}:")),
                    "{api:?}: {wire}"
                );
            }
        }
    }
}

/// 【模型协议】【历史图片】无参数，验证旧记录和关闭时的工具图片沿用升级前的序列化格式，无返回值。
#[test]
fn unlabelled_tool_images_keep_the_original_wire_format() {
    use super::ai::{gemini, openai_chat, openai_resp, transform::transform_messages};
    // 1. 【模型协议】【历史标签】模拟旧会话恢复及中途开启，正文中的伪造编号不能改变来源信息
    let (mut tree, _) = parallel();
    for entry in &mut tree.entries {
        entry.ctx = None;
    }
    let mut tree = SessionTree::from_parts(tree.header, tree.entries);
    tree.append_model_message(user_msg("enabled later"), true, None);
    let opts = StreamOptions::default();
    for api in [
        WireApi::OpenAiCompletions,
        WireApi::OpenAiResponses,
        WireApi::GoogleGenerativeAi,
    ] {
        let model = make_model("test", "test", api, "https://example.invalid");
        let ctx = LlmContext {
            system_prompt: "sys".into(),
            messages: transform_messages(&tree.model_messages(), &model.provider, model.api),
            tools: vec![],
        };
        let body = match api {
            WireApi::OpenAiCompletions => openai_chat::build_request_body(&model, &ctx, &opts),
            WireApi::OpenAiResponses => openai_resp::build_request_body(&model, &ctx, &opts),
            WireApi::GoogleGenerativeAi => gemini::build_request_body(&model, &ctx, &opts),
            _ => unreachable!(),
        };
        // 2. 【模型协议】【格式核对】旧 OpenAI 消息共用一个说明块，Gemini 只有两份回执和两张图
        let wire = body.to_string();
        assert!(!wire.contains("Attached image from tool call"), "{api:?}");
        assert_eq!(wire.matches("ZmFrZQ==").count(), 2);
        assert_eq!(
            wire.matches("Attached image(s) from the tool result above:")
                .count(),
            usize::from(api != WireApi::GoogleGenerativeAi)
        );
        if api == WireApi::GoogleGenerativeAi {
            assert!(body["contents"][2]["parts"][2].get("inlineData").is_some());
        }
    }
}
