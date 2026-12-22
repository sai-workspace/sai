//! 【上下文自管理】【区间与来源】仅通过工具入口排队，模拟执行器追加结果后再检验候选请求。

use super::ai::{ContentBlock, LlmMessage, StopReason};
use super::session::{
    SessionTree,
    freehand::{
        FREEHAND_TOOL_NAME, FreehandTurnCollector as Collector, ops::execute_freehand_action,
        projection::project_branch_entries, turn_end::candidate_tree,
    },
};
use super::tests_freehand::{asst_msg, tool_res, user_msg};
use super::tools::ToolOutput;
use serde_json::{Value, json};

/// 【上下文自管理】【添加消息】按 msg 追加到 tree，返回原始 ID。
pub(super) fn add(tree: &mut SessionTree, msg: LlmMessage) -> String {
    tree.append_model_message(msg, true, None).id
}

/// 【上下文自管理】【工具回合】向 tree 添加 args 对应的管理调用并返回收集器。
pub(super) fn start(tree: &mut SessionTree, args: &Value) -> Collector {
    let call = ContentBlock::ToolCall {
        id: format!("manage_{}", tree.entries.len()),
        name: FREEHAND_TOOL_NAME.into(),
        arguments: args.clone(),
        raw_arguments: None,
    };
    Collector::new(add(tree, asst_msg(vec![call], StopReason::ToolUse)), 1)
}

/// 【上下文自管理】【工具入队】对 tree 使用 args 执行管理调用，返回收集器和原始回执。
pub(super) fn run(tree: &mut SessionTree, args: Value) -> (Collector, ToolOutput) {
    let mut collector = start(tree, &args);
    let out = execute_freehand_action(tree, 272_000, 500, &mut collector, &args);
    (collector, out)
}

/// 【上下文自管理】【工具结果】按 collector 所属的真实调用写入 out，返回 tree 新增结果节点 ID。
pub(super) fn result(tree: &mut SessionTree, collector: &Collector, out: ToolOutput) -> String {
    let owner = tree
        .entries
        .iter()
        .find(|e| e.id == collector.assistant_entry_id)
        .unwrap();
    let super::session::SessionEntryKind::Message {
        message: LlmMessage::Assistant(a),
    } = &owner.kind
    else {
        panic!()
    };
    let mut msg = tool_res(&a.tool_calls()[0].0, FREEHAND_TOOL_NAME, "");
    if let LlmMessage::ToolResult { content, .. } = &mut msg {
        *content = out.content;
    }
    tree.append_model_message(msg, true, Some(&owner.id.clone()))
        .id
}

/// 【上下文自管理】【模拟提交】无磁盘写入，按 args 提交 tree 的完整工具回合并返回排队回执。
pub(super) fn apply(tree: &mut SessionTree, args: Value) -> String {
    let (collector, out) = run(tree, args);
    let text = out.display_output.clone();
    assert!(!out.is_error, "{text}");
    assert!(text.contains("queued"));
    let receipt = result(tree, &collector, out);
    *tree = candidate_tree(tree, &collector, &[receipt], 272_000, 500).unwrap();
    text
}

/// 【上下文自管理】【样本】无参数，返回三段可压缩历史和一个在途用户问题。
pub(super) fn history() -> SessionTree {
    let mut tree = SessionTree::new("/tmp".into(), None);
    for s in ["one", "two", "three"] {
        add(&mut tree, user_msg(s));
        add(
            &mut tree,
            asst_msg(
                vec![ContentBlock::Text {
                    text: format!("{s}_response {}", "a".repeat(4500)),
                }],
                StopReason::Stop,
            ),
        );
    }
    add(&mut tree, user_msg("active user"));
    tree
}

/// 【上下文自管理】【嵌套摘要】无参数，验证跳过已移除来源、二次缩短保号及按原始顺序召回，无返回值。
#[test]
fn nested_summaries_preserve_exact_noncontiguous_origins() {
    let mut tree = history();
    apply(
        &mut tree,
        json!({"ops":[{"op":"drop","ids":["3","3","3..4"]}]}),
    );
    // 1. 【上下文自管理】【净收益】嵌套压缩仅需为摘要本身和来源标注预留空间
    let batch = json!({"ops":[
        {"op":"shorten","ids":["1..2"],"text":"A".repeat(1600)},
        {"op":"shorten","ids":["5..6"],"text":"B".repeat(1600)}
    ]});
    let text = apply(&mut tree, batch);
    assert!(text.contains("s1") && text.contains("s2"));
    apply(
        &mut tree,
        json!({"ops":[{"op":"shorten","ids":["s1..s2"],"text":"C".repeat(850)}]}),
    );
    apply(
        &mut tree,
        json!({"ops":[{"op":"shorten","ids":["s3"],"text":"conclusion"}]}),
    );
    let rows = project_branch_entries(&tree);
    assert_eq!(rows[0].entry_id, "s3");
    assert_eq!(
        rows[0].sources,
        [0, 1, 4, 5].map(|i| tree.entries[i].id.clone())
    );
    let text = serde_json::to_string(&tree.model_messages()[0]).unwrap();
    assert!(text.contains("[ctx:s3 source:4-entries]") && text.contains("conclusion"));
    let (owner, recall) = run(
        &mut tree,
        json!({"ops":[{"op":"recall","ids":["s3","1","s1"]}]}),
    );
    assert!(!recall.is_error, "{}", recall.display_output);
    assert_eq!(
        recall.display_output.matches("Original entry 1 ").count(),
        1
    );
    assert!(recall.display_output.contains("remaining ids: 5,6"));
    // 2. 【上下文自管理】【只读回执】按真实执行顺序完成每个召回回合，再继续编辑
    result(&mut tree, &owner, recall);
    let (owner, recall) = run(&mut tree, json!({"ops":[{"op":"recall","ids":["3..5"]}]}));
    assert!(recall.display_output.contains("two_response"));
    result(&mut tree, &owner, recall);
    apply(&mut tree, json!({"ops":[{"op":"drop","ids":["s3"]}]}));
    assert!(
        !project_branch_entries(&tree)
            .iter()
            .any(|r| r.entry_id == "s3")
    );
    let (_, recall) = run(&mut tree, json!({"ops":[{"op":"recall","ids":["s3"]}]}));
    assert!(recall.display_output.contains("one_response"));
}

/// 【上下文自管理】【净收益】无参数，验证摘要只占一份，其他移除仍不能掩盖单份摘要膨胀，无返回值。
#[test]
fn terminal_arguments_are_not_charged_twice_but_each_summary_must_shrink() {
    for drop in [false, true] {
        let mut ops = vec![json!({"op":"shorten","ids":["1..2"],"text":"A".repeat(2400)})];
        if drop {
            ops.push(json!({"op":"drop","ids":["3..6"]}));
        }
        let mut tree = history();
        apply(&mut tree, json!({"ops":ops}));
        let serialized = serde_json::to_string(&tree.entries).unwrap();
        assert_eq!(serialized.matches(&"A".repeat(2400)).count(), 1);
        assert!(!serialized.contains("queued:") && !serialized.contains("manage_"));
        ops[0]["text"] = json!("A".repeat(4600));
        let (collector, out) = run(&mut history(), json!({"ops":ops}));
        assert!(
            out.is_error && out.display_output.contains("not_smaller"),
            "{}",
            out.display_output
        );
        assert!(collector.actions.is_empty());
    }
}

/// 【上下文自管理】【调用完整性】无参数，验证并行工具组的部分移除、单条缩短和助手组展开，无返回值。
#[test]
fn expanded_drop_distinguishes_owner_from_sibling_result() {
    let mut original = SessionTree::new("/tmp".into(), None);
    add(&mut original, user_msg("lookup"));
    let calls = ["a", "b"].map(|id| ContentBlock::ToolCall {
        id: id.into(),
        name: "read".into(),
        arguments: json!({}),
        raw_arguments: None,
    });
    let id = add(&mut original, asst_msg(calls.to_vec(), StopReason::ToolUse));
    for call in ["a", "b"] {
        original.append_model_message(tool_res(call, "read", &call.repeat(4000)), true, Some(&id));
    }
    add(
        &mut original,
        asst_msg(
            vec![ContentBlock::Text {
                text: "done".into(),
            }],
            StopReason::Stop,
        ),
    );
    add(&mut original, user_msg("next"));
    for op in [
        json!({"op":"drop","ids":["3"]}),
        json!({"op":"drop","ids":["2..3"]}),
        json!({"op":"shorten","ids":["3..4"],"text":"bad"}),
    ] {
        let (_, out) = run(&mut original.clone(), json!({"ops":[op]}));
        assert!(
            out.is_error
                && out.display_output.contains("incomplete_group")
                && out.display_output.contains("2,3,4"),
            "{}",
            out.display_output
        );
    }
    let mut tree = original.clone();
    apply(
        &mut tree,
        json!({"ops":[{"op":"shorten","ids":["3"],"text":"first"}]}),
    );
    let messages = tree.build_context().messages;
    assert_eq!(messages[1], original.build_context().messages[1]);
    assert_eq!(messages[3], original.build_context().messages[3]);
    assert!(
        serde_json::to_string(&messages[2])
            .unwrap()
            .contains("first")
    );
    let receipt = apply(&mut original, json!({"ops":[{"op":"drop","ids":["2"]}]}));
    assert!(receipt.contains("2,3,4"));
    assert!(
        original
            .build_context()
            .messages
            .iter()
            .all(|m| !matches!(m,LlmMessage::ToolResult{tool_name,..} if tool_name=="read"))
    );
}

/// 【上下文自管理】【消息边界】无参数，验证跨分支、反向、当前问题和内部消息均不可编辑，无返回值。
#[test]
fn ranges_are_resolved_only_on_the_current_branch() {
    let mut tree = history();
    let root = tree.entries[0].id.clone();
    tree.navigate_to(&root).unwrap();
    add(
        &mut tree,
        user_msg("<runtime-context>readonly</runtime-context>"),
    );
    add(&mut tree, user_msg(&"another branch".repeat(300)));
    add(&mut tree, user_msg("now"));
    for spec in ["1..8", "8..1", "1..7", "9", "10", "1..", "s1"] {
        let (collector, out) = run(
            &mut tree.clone(),
            json!({"ops":[{"op":"shorten","ids":[spec],"text":"bad"}]}),
        );
        assert!(
            out.is_error && collector.actions.is_empty(),
            "{spec}: {}",
            out.display_output
        );
    }
    let (_, out) = run(&mut tree, json!({"ops":[{"op":"recall","ids":["1..8"]}]}));
    assert!(
        !out.is_error
            && !out.display_output.contains("readonly")
            && !out.display_output.contains("two_response")
    );
}

/// 【上下文自管理】【机密推理】无参数，验证检索、分页召回和显式合并均不暴露签名思考或不透明块，无返回值。
#[test]
fn reads_never_disclose_protected_thinking() {
    let mut tree = SessionTree::new("/tmp".into(), None);
    add(&mut tree, user_msg("question"));
    add(
        &mut tree,
        asst_msg(
            vec![
                ContentBlock::Thinking {
                    thinking: "SECRET_REASONING".into(),
                    signature: Some("SIGNED".into()),
                },
                ContentBlock::Text {
                    text: "公开".repeat(1600),
                },
            ],
            StopReason::Stop,
        ),
    );
    add(&mut tree, user_msg("now"));
    let (_, out) = run(
        &mut tree.clone(),
        json!({"ops":[{"op":"inspect"},{"op":"recall","ids":["2","2"]}]}),
    );
    assert!(!out.is_error && !out.display_output.contains("SECRET_REASONING"));
    assert!(out.display_output.contains("Next offset: 2000."));
    let (_, out) = run(
        &mut tree,
        json!({"ops":[{"op":"shorten","ids":["1..2"],"text":"history"}]}),
    );
    assert!(out.is_error && out.display_output.contains("protected_reasoning"));
}
