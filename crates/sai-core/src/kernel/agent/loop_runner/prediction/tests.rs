//! 【输入预测】【离线回归】检查问答来源、对话预算及候选过滤，不访问外部服务。

use super::{Dialogue, candidate};
use crate::kernel::ai::{AssistantMessage, ContentBlock, LlmMessage, StopReason, WireApi};
use crate::kernel::build_user_llm_message;
use crate::kernel::session::{PromptSource, SessionEntryKind as Kind, SessionTree};
use serde_json::json;

/// 【输入预测】【模拟输入】把真人输入 text 追加到 tree，返回节点编号。
fn user(tree: &mut SessionTree, text: &str) -> String {
    tree.append_with_source(
        Kind::Message {
            message: build_user_llm_message(text.into(), vec![]),
        },
        Some(PromptSource::User),
    )
    .id
}

/// 【输入预测】【模拟回复】用 text 生成带思考块的正常回复，返回独立消息。
fn reply(text: &str) -> AssistantMessage {
    AssistantMessage {
        content: vec![
            ContentBlock::Thinking {
                thinking: "不可见思考".into(),
                signature: None,
            },
            ContentBlock::Text { text: text.into() },
        ],
        api: WireApi::OpenAiCompletions,
        provider: "relay".into(),
        model: "chat".into(),
        usage: Default::default(),
        stop_reason: StopReason::Stop,
        error_message: None,
        timestamp: 1,
    }
}

/// 【输入预测】【分支与插话】无参数，验证预测只看到当前分支的有效问答和连续插话，无返回值。
#[test]
fn recent_dialogue_preserves_intent_without_internal_messages() {
    let mut tree = SessionTree::new(String::new(), None);
    user(
        &mut tree,
        "<file_context ref=\"a\">文件正文</file_context>\n<selection ref=\"s\">选区</selection>\n先修复超时，再补回归测试",
    );
    tree.append_context_hint(
        build_user_llm_message("<jev-preselect>路由</jev-preselect>".into(), vec![]),
        false,
    );
    let mut progress = reply("进度说明");
    progress.stop_reason = StopReason::ToolUse;
    tree.append(Kind::Message {
        message: LlmMessage::Assistant(progress),
    });
    let branch = tree.append(Kind::Message {
        message: LlmMessage::Assistant(reply("<think>隐藏</think>已定位")),
    });
    user(&mut tree, "其他分支");
    tree.navigate_to(&branch.id).unwrap();
    tree.append_with_source(
        Kind::Message {
            message: build_user_llm_message("通知".into(), vec![]),
        },
        Some(PromptSource::Background {
            call_id: "a".into(),
            name: "bash".into(),
        }),
    );
    tree.append(Kind::Message {
        message: LlmMessage::Assistant(reply("后台答复")),
    });
    user(&mut tree, "<active_editor file=\"a\" />\n\n改吧");
    user(&mut tree, "只改客户端");
    let answer = reply("<think>分析</think>已修复");
    tree.append(Kind::Message {
        message: LlmMessage::Assistant(answer.clone()),
    });
    let dialogue = Dialogue::collect(&tree, &answer, "relay").unwrap();
    assert_eq!(
        json!(dialogue),
        json!({
            "recent": [
                {"user":"先修复超时，再补回归测试", "assistant":"已定位"},
                {"user":"改吧"}
            ],
            "user":"只改客户端", "assistant":"已修复"
        })
    );
}

/// 【输入预测】【历史范围】无参数，验证检查点之前、失败回合和其他供应商的正文不会进入历史，无返回值。
#[test]
fn history_respects_checkpoints_failures_and_provider_boundary() {
    let mut tree = SessionTree::new(String::new(), None);
    user(&mut tree, "已归档");
    let keep = user(&mut tree, "先处理甲再处理乙");
    tree.append(Kind::Compaction {
        summary: "检查点内容".into(),
        first_kept_entry_id: Some(keep),
        tokens_before: 0,
        read_files: vec![],
        modified_files: vec![],
        incremental: false,
        archived_from_id: None,
        archived_to_id: None,
        is_snip: false,
    });
    for reason in [StopReason::Aborted, StopReason::Error, StopReason::Length] {
        user(&mut tree, "中断的问题");
        let mut failed = reply("未完成");
        failed.stop_reason = reason;
        tree.append(Kind::Message {
            message: LlmMessage::Assistant(failed),
        });
    }
    user(&mut tree, "先处理甲");
    let answer = reply("已处理甲");
    let same = Dialogue::collect(&tree, &answer, "relay").unwrap();
    assert_eq!(json!(same)["recent"], json!([{"user":"先处理甲再处理乙"}]));
    let other = Dialogue::collect(&tree, &answer, "other").unwrap();
    assert_eq!(json!(other)["recent"], json!([]));
    let mut foreign = reply("另一供应商");
    foreign.provider = "other".into();
    tree.append(Kind::Message {
        message: LlmMessage::Assistant(foreign),
    });
    user(&mut tree, "再检查一次");
    assert_eq!(
        json!(Dialogue::collect(&tree, &answer, "relay").unwrap())["recent"],
        json!([])
    );
}

/// 【输入预测】【正文预算】无参数，检查多字节首尾截断、历史轮数和纯附件不复用旧问题，无返回值。
#[test]
fn excerpts_bound_history_and_preserve_final_question() {
    let mut tree = SessionTree::new(String::new(), None);
    let long = "甲".repeat(2000);
    for n in 1..=5 {
        user(&mut tree, &format!("{n}{long}结尾"));
        tree.append(Kind::Message {
            message: LlmMessage::Assistant(reply(&long)),
        });
    }
    let answer = reply(&format!("开头{long}下一步？"));
    let payload = json!(Dialogue::collect(&tree, &answer, "relay").unwrap());
    let recent = payload["recent"].as_array().unwrap();
    assert_eq!(recent.len(), 3);
    assert!(recent[0]["user"].as_str().unwrap().starts_with('2'));
    for exchange in recent {
        assert_eq!(exchange["user"].as_str().unwrap().chars().count(), 300);
        assert_eq!(exchange["assistant"].as_str().unwrap().chars().count(), 160);
    }
    let current = payload["user"].as_str().unwrap();
    assert_eq!(current.chars().count(), 800);
    assert!(current.starts_with('5') && current.ends_with("结尾"));
    let result = payload["assistant"].as_str().unwrap();
    assert_eq!(result.chars().count(), 1800);
    assert!(result.starts_with("开头") && result.ends_with("下一步？"));
    for raw in [
        "",
        "<selection ref=\"a\">附件</selection>",
        "<file_context ref=\"a\">残缺附件",
        "[Worker 回复] name=w-1",
        "<runtime-context>内部消息</runtime-context>",
    ] {
        user(&mut tree, raw);
        assert!(Dialogue::collect(&tree, &answer, "relay").is_none());
    }
}

/// 【输入预测】【清理建议】无参数，验证保留具体追问和明确选项，过滤复读、套话、代答与不安全格式，无返回值。
#[test]
fn sanitize_prediction() {
    let select = |text| candidate::select(text, "Run   the tests!", "已完成检查。");
    for (raw, expected) in [
        ("<think>分析</think>\n“继续验证” ", "继续验证"),
        ("JSON", "JSON"),
        ("具体是哪一行？", "具体是哪一行？"),
        (
            "add a test for retry_timeout",
            "add a test for retry_timeout",
        ),
    ] {
        assert_eq!(select(raw).as_deref(), Some(expected));
    }
    for raw in [
        "NONE",
        "none.",
        "无建议",
        "  ",
        "<think>secret",
        "/new",
        "!ls",
        "`cmd`",
        "a\nb",
        "a\u{1b}b",
        "a\u{202e}b",
        "\u{200b}/clear",
        "...",
        "run the TESTS",
        "已完成检查",
        "继续",
        "好的。",
        "thanks!",
        "Go ahead",
        "我来检查一下",
        "Let me check",
        "User: run it",
        "one two three four five six seven eight nine ten eleven twelve thirteen",
        &"字".repeat(31),
        &"x".repeat(121),
    ] {
        assert_eq!(select(raw), None, "{raw:?}");
    }
}
