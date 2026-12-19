//! 【上下文自管理】【请求校验】覆盖编辑完成后的协议顺序、同轮成本与失败回执。

use super::ai::{ContentBlock, LlmMessage, StopReason};
use super::session::freehand::{
    FREEHAND_TOOL_NAME, FreehandTurnCollector as Collector, ops::execute_freehand_action,
    turn_end::candidate_tree,
};
use super::tests_freehand::{asst_msg, tool_res, user_msg};
use super::tests_freehand_ranges::{add, apply, history, result, run};
use serde_json::{Value, json};

/// 【上下文自管理】【工具样本】用 id、name 和 args 返回一条助手工具调用块。
fn call(id: &str, name: &str, args: Value) -> ContentBlock {
    ContentBlock::ToolCall {
        id: id.into(),
        name: name.into(),
        arguments: args,
        raw_arguments: None,
    }
}

/// 【上下文自管理】【最终角色】无参数，验证合并后的历史摘要可作为上下文起点，单独删除导致助手开头则拒绝，无返回值。
#[test]
fn roles_are_validated_after_all_merges_and_drops() {
    let drop = json!({"op":"drop","ids":["1..1"]});
    let merge = json!({"op":"shorten","ids":["2..4"],"text":"historical"});
    let (_, out) = run(
        &mut history(),
        json!({"ops":[{"op":"recall","ids":["1"]},drop]}),
    );
    assert!(
        out.is_error && out.display_output.contains("ops[1] invalid_roles"),
        "{}",
        out.display_output
    );
    for ops in [json!([drop, merge]), json!([merge, drop])] {
        let mut tree = history();
        apply(&mut tree, json!({"ops":ops}));
        let wire = serde_json::to_string(&tree.model_messages()[..2]).unwrap();
        assert!(wire.contains("[ctx:s1 source:2..4]") && wire.contains("[ctx:5"));
    }
}

/// 【上下文自管理】【协议边界】无参数，验证真实请求不依赖适配层合成回执，错误分支、顺序与重复调用都拒绝，无返回值。
#[test]
fn incomplete_or_mismatched_history_cannot_be_published() {
    for fault in [
        "missing",
        "interleaved",
        "wrong_name",
        "wrong_owner",
        "duplicate",
        "orphan",
        "duplicate_call",
    ] {
        let mut tree = history();
        let mut blocks = vec![call("file", "read", json!({}))];
        if fault == "duplicate_call" {
            blocks.push(blocks[0].clone());
        }
        let owner = add(&mut tree, asst_msg(blocks, StopReason::ToolUse));
        if fault == "interleaved" {
            add(&mut tree, user_msg("interrupted"));
        }
        if fault != "missing" {
            let name = if fault == "wrong_name" {
                "other"
            } else {
                "read"
            };
            let id = if fault == "orphan" { "stray" } else { "file" };
            let source = if fault == "wrong_owner" {
                tree.entries[1].id.clone()
            } else {
                owner.clone()
            };
            tree.append_model_message(tool_res(id, name, "data"), true, Some(&source));
            if fault == "duplicate" {
                tree.append_model_message(tool_res(id, name, "again"), true, Some(&owner));
            }
        }
        add(&mut tree, user_msg("continue"));
        let (collector, out) = run(
            &mut tree,
            json!({"ops":[{"op":"shorten","ids":["1..2"],"text":"archived"}]}),
        );
        assert!(
            out.is_error
                && out.display_output.contains("incomplete_group")
                && collector.actions.is_empty(),
            "{fault}: {}",
            out.display_output
        );
    }
}

/// 【上下文自管理】【混合回合】无参数，验证预览和提交都只用管理开销判断缩短收益，保留业务工具和召回结果，无返回值。
#[test]
fn unrelated_calls_and_recall_do_not_consume_the_shorten_gain() {
    for business_first in [false, true] {
        let args = json!({"ops":[{"op":"shorten","ids":["1..2"],"text":"prior"},{"op":"recall","ids":["2"]}]});
        let mut tree = history();
        let mut calls = vec![
            call("manage", FREEHAND_TOOL_NAME, args.clone()),
            call("file", "write", json!({"text":"data".repeat(4000)})),
        ];
        if business_first {
            calls.reverse();
        }
        let owner = add(&mut tree, asst_msg(calls, StopReason::ToolUse));
        let mut collector = Collector::new(owner.clone(), 2);
        let mut plan = args.clone();
        plan["preview"] = json!(true);
        let preview = execute_freehand_action(&tree, 272_000, 500, &mut collector, &plan);
        assert!(
            !preview.is_error
                && preview.display_output.contains("edit_net_saved=")
                && !preview.display_output.contains("edit_net_saved=-"),
            "{}",
            preview.display_output
        );
        let out = execute_freehand_action(&tree, 272_000, 500, &mut collector, &args);
        assert!(!out.is_error, "{}", out.display_output);
        let mut receipt = tool_res("manage", FREEHAND_TOOL_NAME, "");
        if let LlmMessage::ToolResult { content, .. } = &mut receipt {
            *content = out.content;
        }
        let mut messages = [receipt, tool_res("file", "write", &"saved".repeat(4000))];
        if business_first {
            messages.reverse();
        }
        let ids = messages.map(|msg| tree.append_model_message(msg, true, Some(&owner)).id);
        let candidate = candidate_tree(&tree, &collector, &ids, 272_000, 500).unwrap();
        let wire = serde_json::to_string(&candidate.model_messages()).unwrap();
        assert!(
            wire.contains("Original entry 2")
                && wire.contains("savedsaved")
                && wire.contains("edits applied")
        );
    }
}

/// 【上下文自管理】【实际开销】无参数，验证提交按实际回执拒绝净收益为负的缩短，错误指向原始操作，无返回值。
#[test]
fn unexpectedly_large_receipt_rejects_the_edit_at_its_actual_index() {
    let mut tree = history();
    let (collector, mut out) = run(
        &mut tree,
        json!({"ops":[{"op":"drop","ids":["3"]},{"op":"shorten","ids":["2"],"text":"new"}]}),
    );
    assert!(!out.is_error, "{}", out.display_output);
    out.content.push(ContentBlock::Text {
        text: "extra".repeat(2000),
    });
    let id = result(&mut tree, &collector, out);
    let err = candidate_tree(&tree, &collector, &[id], 272_000, 500)
        .err()
        .unwrap();
    assert!(err.contains("ops[1] not_smaller"), "{err}");
    assert!(tree.entries.iter().all(|entry| entry.batch.is_none()));
}
