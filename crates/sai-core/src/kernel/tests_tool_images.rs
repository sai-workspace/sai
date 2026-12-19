//! 【模型协议】【图片来源】验证并行回执重排后，图片与产生该图片的调用仍然可以配对。

use super::ai::{
    AssistantMessage, ContentBlock, LlmContext, LlmMessage, LlmUsage, StopReason, StreamOptions,
    WireApi, anthropic, gemini, openai_chat, openai_resp,
};
use super::tests_unit_helpers::sample_model;
use serde_json::json;

/// 【模型协议】【图片转发】无参数，验证多协议在有无视觉能力下的图片、来源及空回执，无返回值。
#[test]
fn tool_result_images_forwarded_across_all_protocols_and_gated_by_capability() {
    let build_ctx = |api: WireApi, provider: &str, model_id: &str| LlmContext {
        system_prompt: "sys".into(),
        messages: vec![
            LlmMessage::User {
                content: vec![ContentBlock::Text {
                    text: "请查看这两份文件".into(),
                }],
                timestamp: 1,
            },
            LlmMessage::Assistant(AssistantMessage {
                content: vec![
                    ContentBlock::ToolCall {
                        id: "call_img".into(),
                        name: "read".into(),
                        arguments: json!({ "path": "a.png" }),
                        raw_arguments: None,
                    },
                    ContentBlock::ToolCall {
                        id: "call_txt".into(),
                        name: "read".into(),
                        arguments: json!({ "path": "notes.txt" }),
                        raw_arguments: None,
                    },
                ],
                api,
                provider: provider.into(),
                model: model_id.into(),
                usage: LlmUsage::default(),
                stop_reason: StopReason::ToolUse,
                error_message: None,
                timestamp: 2,
            }),
            LlmMessage::ToolResult {
                tool_call_id: "call_img".into(),
                tool_name: "read".into(),
                content: vec![
                    ContentBlock::Text {
                        text: "Read image file a.png [image/png, 4 bytes]".into(),
                    },
                    ContentBlock::Image {
                        mime_type: "image/png".into(),
                        data: "QUJD".into(),
                    },
                ],
                is_error: false,
                timestamp: 3,
            },
            LlmMessage::ToolResult {
                tool_call_id: "call_txt".into(),
                tool_name: "read".into(),
                content: vec![ContentBlock::Text {
                    text: "plain text content".into(),
                }],
                is_error: false,
                timestamp: 4,
            },
        ],
        tools: Vec::new(),
    };

    // 1. OpenAI Chat Completions: supports_images = true
    let mut chat_model = sample_model("openai", "gpt-4.1", WireApi::OpenAiCompletions);
    let chat_ctx = build_ctx(WireApi::OpenAiCompletions, "openai", "gpt-4.1");
    let chat_body =
        openai_chat::build_request_body(&chat_model, &chat_ctx, &StreamOptions::default());
    let chat_msgs = chat_body["messages"].as_array().unwrap();
    assert_eq!(
        chat_msgs.len(),
        6,
        "应为 system + user + assistant + 2*tool + 1*user(image)"
    );
    assert_eq!(chat_msgs[3]["role"], "tool");
    assert_eq!(chat_msgs[3]["tool_call_id"], "call_img");
    assert_eq!(chat_msgs[4]["role"], "tool");
    assert_eq!(chat_msgs[4]["tool_call_id"], "call_txt");
    assert_eq!(chat_msgs[5]["role"], "user");
    let chat_img_parts = chat_msgs[5]["content"].as_array().unwrap();
    assert_eq!(chat_img_parts.len(), 2);
    assert_eq!(
        chat_img_parts[0]["text"],
        "Attached image from tool call call_img:"
    );
    assert_eq!(chat_img_parts[1]["type"], "image_url");
    assert_eq!(
        chat_img_parts[1]["image_url"]["url"],
        "data:image/png;base64,QUJD"
    );

    // OpenAI Chat Completions: supports_images = false
    chat_model.supports_images = false;
    let chat_no_img =
        openai_chat::build_request_body(&chat_model, &chat_ctx, &StreamOptions::default());
    let chat_no_img_msgs = chat_no_img["messages"].as_array().unwrap();
    assert_eq!(
        chat_no_img_msgs.len(),
        5,
        "纯文本模型不应追加图片 user 消息"
    );
    assert!(
        chat_no_img_msgs[3]["content"]
            .as_str()
            .unwrap()
            .contains("[image: image/png]")
    );

    // 2. OpenAI Responses: supports_images = true
    let mut resp_model = sample_model("openai", "gpt-5", WireApi::OpenAiResponses);
    let resp_ctx = build_ctx(WireApi::OpenAiResponses, "openai", "gpt-5");
    let resp_body =
        openai_resp::build_request_body(&resp_model, &resp_ctx, &StreamOptions::default());
    let resp_items = resp_body["input"].as_array().unwrap();
    assert_eq!(
        resp_items.len(),
        6,
        "应为 user + 2*function_call + 2*function_call_output + 1*user(image)"
    );
    assert_eq!(resp_items[3]["type"], "function_call_output");
    assert_eq!(resp_items[3]["call_id"], "call_img");
    assert_eq!(resp_items[4]["type"], "function_call_output");
    assert_eq!(resp_items[4]["call_id"], "call_txt");
    assert_eq!(resp_items[5]["role"], "user");
    let resp_img_parts = resp_items[5]["content"].as_array().unwrap();
    assert_eq!(resp_img_parts.len(), 2);
    assert_eq!(
        resp_img_parts[0]["text"],
        "Attached image from tool call call_img:"
    );
    assert_eq!(resp_img_parts[1]["type"], "input_image");
    assert_eq!(resp_img_parts[1]["image_url"], "data:image/png;base64,QUJD");

    // OpenAI Responses: supports_images = false
    resp_model.supports_images = false;
    let resp_no_img =
        openai_resp::build_request_body(&resp_model, &resp_ctx, &StreamOptions::default());
    let resp_no_img_items = resp_no_img["input"].as_array().unwrap();
    assert_eq!(
        resp_no_img_items.len(),
        5,
        "纯文本模型不应追加 input_image 消息"
    );
    assert!(
        resp_no_img_items[3]["output"]
            .as_str()
            .unwrap()
            .contains("[image: image/png]")
    );

    // 3. Google Gemini: supports_images = true
    let mut gem_model = sample_model("google", "gemini-2.5-pro", WireApi::GoogleGenerativeAi);
    let gem_ctx = build_ctx(WireApi::GoogleGenerativeAi, "google", "gemini-2.5-pro");
    let gem_body = gemini::build_request_body(&gem_model, &gem_ctx, &StreamOptions::default());
    let gem_contents = gem_body["contents"].as_array().unwrap();
    assert_eq!(
        gem_contents.len(),
        3,
        "Gemini 应将所有 functionResponse 与 inlineData 归入同一条 user 消息"
    );
    assert_eq!(gem_contents[2]["role"], "user");
    let gem_parts = gem_contents[2]["parts"].as_array().unwrap();
    assert_eq!(gem_parts.len(), 4);
    assert_eq!(gem_parts[0]["functionResponse"]["id"], "call_img");
    assert_eq!(gem_parts[1]["functionResponse"]["id"], "call_txt");
    assert_eq!(
        gem_parts[2]["text"],
        "Attached image from tool call call_img:"
    );
    assert_eq!(gem_parts[3]["inlineData"]["mimeType"], "image/png");
    assert_eq!(gem_parts[3]["inlineData"]["data"], "QUJD");

    // Google Gemini: supports_images = false
    gem_model.supports_images = false;
    let gem_no_img = gemini::build_request_body(&gem_model, &gem_ctx, &StreamOptions::default());
    let gem_no_img_parts = gem_no_img["contents"][2]["parts"].as_array().unwrap();
    assert_eq!(gem_no_img_parts.len(), 2, "纯文本模型不应附带 inlineData");
    assert!(
        gem_no_img_parts[0]["functionResponse"]["response"]["output"]
            .as_str()
            .unwrap()
            .contains("[image: image/png]")
    );

    // 4. Anthropic Messages 回归校验: supports_images = true / false
    let mut ant_model = sample_model("anthropic", "claude-sonnet-4-6", WireApi::AnthropicMessages);
    let ant_ctx = build_ctx(WireApi::AnthropicMessages, "anthropic", "claude-sonnet-4-6");
    let ant_body = anthropic::build_request_body(&ant_model, &ant_ctx, &StreamOptions::default());
    let ant_tool_blocks = ant_body["messages"][2]["content"][0]["content"]
        .as_array()
        .unwrap();
    assert!(
        ant_tool_blocks
            .iter()
            .any(|b| b["type"] == "image" && b["source"]["data"] == "QUJD")
    );
    ant_model.supports_images = false;
    let ant_no_img = anthropic::build_request_body(&ant_model, &ant_ctx, &StreamOptions::default());
    let ant_no_img_blocks = ant_no_img["messages"][2]["content"][0]["content"]
        .as_array()
        .unwrap();
    assert!(!ant_no_img_blocks.iter().any(|b| b["type"] == "image"));

    // 5. 纯图片块（无文本）兜底校验：不产生空 output，且不污染后续空文本工具结果
    let img_only_ctx = LlmContext {
        system_prompt: String::new(),
        messages: vec![
            LlmMessage::ToolResult {
                tool_call_id: "c1".into(),
                tool_name: "read".into(),
                content: vec![ContentBlock::Image {
                    mime_type: "image/jpeg".into(),
                    data: "WVlZ".into(),
                }],
                is_error: false,
                timestamp: 1,
            },
            LlmMessage::ToolResult {
                tool_call_id: "c2".into(),
                tool_name: "read".into(),
                content: Vec::new(),
                is_error: false,
                timestamp: 2,
            },
        ],
        tools: Vec::new(),
    };
    resp_model.supports_images = true;
    let resp_only =
        openai_resp::build_request_body(&resp_model, &img_only_ctx, &StreamOptions::default());
    assert_eq!(resp_only["input"][0]["output"], "[image attached below]");
    assert_eq!(resp_only["input"][1]["output"], "");
    assert_eq!(
        resp_only["input"][2]["content"][1]["image_url"],
        "data:image/jpeg;base64,WVlZ"
    );

    gem_model.supports_images = true;
    let gem_only = gemini::build_request_body(&gem_model, &img_only_ctx, &StreamOptions::default());
    assert_eq!(
        gem_only["contents"][0]["parts"][0]["functionResponse"]["response"]["output"],
        "[image attached in parts]"
    );
    assert_eq!(
        gem_only["contents"][0]["parts"][1]["functionResponse"]["response"]["output"],
        ""
    );
    assert_eq!(
        gem_only["contents"][0]["parts"][2]["text"],
        "Attached image from tool call c1:"
    );
    assert_eq!(
        gem_only["contents"][0]["parts"][3]["inlineData"]["data"],
        "WVlZ"
    );
}
