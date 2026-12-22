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
        json!({"preview":true,"ops":[{"op":"recall","ids":["1"]},drop]}),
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

/// 【上下文自管理】【混合回合】无参数，验证写入不能和业务工具并行，失败保留配对的业务结果，无返回值。
#[test]
fn business_tool_results_survive_a_rejected_mixed_turn() {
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
        let out = execute_freehand_action(&tree, 272_000, 500, &mut collector, &args);
        assert!(out.is_error && out.display_output.contains("final_write_required"));
        assert!(collector.actions.is_empty());
        let mut receipt = tool_res("manage", FREEHAND_TOOL_NAME, "");
        if let LlmMessage::ToolResult { content, .. } = &mut receipt {
            *content = out.content;
        }
        let mut messages = [receipt, tool_res("file", "write", &"saved".repeat(4000))];
        if business_first {
            messages.reverse();
        }
        let ids = messages.map(|msg| tree.append_model_message(msg, true, Some(&owner)).id);
        assert!(candidate_tree(&tree, &collector, &ids, 272_000, 500).is_err());
        let wire = serde_json::to_string(&tree.model_messages()).unwrap();
        assert!(wire.contains("final_write_required") && wire.contains("savedsaved"));
        assert!(wire.contains("one_response") && !wire.contains("edits applied"));
    }
}

/// 【上下文自管理】【实际开销】无参数，验证管理回执不影响已提交的净收益，超长内容也不会进入下一次请求，无返回值。
#[test]
fn terminal_receipt_is_not_part_of_the_next_request() {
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
    let candidate = candidate_tree(&tree, &collector, &[id], 272_000, 500).unwrap();
    let wire = serde_json::to_string(&candidate.entries).unwrap();
    assert!(!wire.contains("extraextra") && !wire.contains("manage_"));
    assert!(candidate.entries.last().unwrap().batch.is_some());
    assert!(tree.entries.iter().all(|entry| entry.batch.is_none()));
}

/// 【上下文自管理】【首轮边界】无参数，确认保留环境前缀时允许移除完整首轮，拒绝留下没有用户输入的助手回复，无返回值。
#[test]
fn runtime_prefix_survives_a_full_first_exchange_drop_only() {
    let mut tree = super::session::SessionTree::new("/tmp".into(), None);
    let prefix = user_msg("<runtime-context kind=\"session_env\">\nclock\n</runtime-context>");
    tree.append_context_hint(prefix.clone(), false);
    add(&mut tree, user_msg("old"));
    add(
        &mut tree,
        asst_msg(
            vec![ContentBlock::Text {
                text: "response".into(),
            }],
            StopReason::Stop,
        ),
    );
    add(&mut tree, user_msg("current"));
    let (_, rejected) = run(
        &mut tree.clone(),
        json!({"ops":[{"op":"drop","ids":["1..1"]}]}),
    );
    assert!(rejected.is_error && rejected.display_output.contains("invalid_roles"));
    apply(&mut tree, json!({"ops":[{"op":"drop","ids":["1"]}]}));
    let messages = tree.model_messages();
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0], prefix);
    assert!(
        serde_json::to_string(&messages[1])
            .unwrap()
            .contains("current")
    );
}

/// 【上下文自管理】【中断边界】无参数，验证流结束前后的取消和异常都不会留下没有配对结果的调用，无返回值。
#[test]
fn interrupted_final_calls_do_not_leave_orphan_tool_records() {
    use super::session::freehand::terminal;
    for (reason, cancelled) in [
        (StopReason::ToolUse, true),
        (StopReason::Aborted, false),
        (StopReason::Error, false),
    ] {
        let LlmMessage::Assistant(mut reply) = asst_msg(
            vec![
                ContentBlock::Text {
                    text: "answer".into(),
                },
                call(
                    "edit",
                    FREEHAND_TOOL_NAME,
                    json!({"ops":[{"op":"drop","ids":["1"]}]}),
                ),
            ],
            reason,
        ) else {
            panic!()
        };
        terminal::discard_interrupted_calls(&mut reply, cancelled);
        assert!(reply.tool_calls().is_empty());
        assert_eq!(reply.joined_text(), "answer");
        assert!(matches!(
            reply.stop_reason,
            StopReason::Aborted | StopReason::Error
        ));
        let mut tree = history();
        add(&mut tree, LlmMessage::Assistant(reply));
        add(&mut tree, user_msg("retry"));
        apply(&mut tree, json!({"ops":[{"op":"drop","ids":["1"]}]}));
        assert!(tree.entries.last().unwrap().batch.is_some());
    }
}

/// 【上下文自管理】【范围统计】无参数，验证静默交接只保留最后一条用户消息时仍统计为部分交接，无返回值。
#[test]
fn last_user_as_keep_from_is_a_partial_handoff() {
    use super::session::freehand::{ContextFreehandConfig, status::format_freehand_status_report};
    let mut tree = history();
    apply(
        &mut tree,
        json!({"ops":[{"op":"handoff","text":"prior work","keep_from":"7"}]}),
    );
    let report = format_freehand_status_report(
        &tree,
        200_000,
        0,
        ContextFreehandConfig {
            enabled: true,
            auto_compact: false,
        },
    );
    assert!(report.contains("handoff 1 (1 partial, 0 full)"), "{report}");
}
