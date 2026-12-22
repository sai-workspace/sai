//! 【上下文自管理】【批次回归】从工具接口验证快照、预算、约束与回合内的提交边界。

use super::ai::{ContentBlock, LlmMessage};
use super::session::{
    SessionEntryKind as Kind, SessionTree,
    freehand::{ops::execute_freehand_action, turn_end::candidate_tree},
};
use super::tests_freehand::user_msg;
use super::tests_freehand_ranges::{add, apply, history, result, run, start};
use serde_json::json;

/// 【上下文自管理】【预览字段】从 text 提取 key 对应的有符号估算数值并返回。
fn metric(text: &str, key: &str) -> i128 {
    text.split_whitespace()
        .find_map(|word| word.strip_prefix(key))
        .unwrap()
        .parse()
        .unwrap()
}

/// 【上下文自管理】【试算】无参数，验证预览与正式执行读取同一份旧历史，召回只影响混合成本，无返回值。
#[test]
fn preview_and_recall_share_a_snapshot_without_allocating_ids() {
    let mut tree = history();
    let before = tree.model_messages();
    let mut args = json!({"preview":true,"ops":[
        {"op":"shorten","ids":["3..4"],"text":"archived"},
        {"op":"shorten","ids":["6"],"text":"new"},
        {"op":"recall","ids":["4"]}
    ]});
    let mut collector = start(&mut tree, &args);
    let original = serde_json::to_value(&tree.entries).unwrap();
    let out = execute_freehand_action(&tree, 272_000, 500, &mut collector, &args);
    let text = &out.display_output;
    for field in [
        "preview: merge 3,4 -> s1",
        "shorten 6",
        "two_response",
        "first_changed=3 ",
        "auto_compact_threshold=217600",
        "auto_compact_enabled=false",
    ] {
        assert!(text.contains(field), "{field}: {text}");
    }
    assert!(metric(text, "edit_net_saved=") > metric(text, "net_saved="));
    assert!(metric(text, "possible_reprocess=") > 0 && metric(text, "after=") > 500);
    assert!(
        !text.contains("queued") && collector.actions.is_empty() && collector.snapshot.is_none()
    );
    assert_eq!(original, serde_json::to_value(&tree.entries).unwrap());
    // 1. 【上下文自管理】【读写分离】预览可附带召回，实际写入先单独完成读取
    args["preview"] = json!(false);
    let out = execute_freehand_action(&tree, 272_000, 500, &mut collector, &args);
    assert!(out.is_error && out.display_output.contains("final_write_required"));
    assert!(collector.actions.is_empty());
    // 2. 【上下文自管理】【正式提交】使用同一历史独立提交编辑，预览中未分配的首个摘要编号仍可使用
    args["ops"].as_array_mut().unwrap().pop();
    let mut trial = args.clone();
    trial["preview"] = json!(true);
    let (_, preview) = run(&mut history(), trial);
    assert!(!preview.is_error);
    let mut edited = history();
    let receipt = apply(&mut edited, args);
    assert!(receipt.contains("queued: merge 3,4 -> s1"));
    let messages = edited.model_messages();
    assert_eq!(messages[..2], before[..2]);
    let wire = serde_json::to_string(&messages).unwrap();
    assert!(wire.contains("[ctx:s1 source:3..4]"));
    assert!(!wire.contains("queued:") && !wire.contains("edits applied"));
    assert_eq!(
        metric(&preview.display_output, "after="),
        i128::from(edited.estimate_context_tokens_with_overhead(500))
    );
    assert!(
        edited
            .stats_summary(None)
            .contains("calls=1 operations=2 applied_entries=3")
    );
}

/// 【上下文自管理】【输入校验】无参数，验证非法字段、反向交接和批内生成的编号不可被接受，无返回值。
#[test]
fn invalid_or_mixed_operations_never_publish_a_partial_plan() {
    for args in [
        json!({"ops":[]}),
        json!({"action":"inspect","ops":[{"op":"inspect"}]}),
        json!({"action":"drop","id":"1"}),
        json!({"ops":[{"op":"drop","ids":[1]}]}),
        json!({"ops":[{"op":"inspect","ids":["1"]}]}),
        json!({"ops":[{"op":"recall","ids":["2..3"],"offset":1}]}),
        json!({"ops":[{"op":"shorten","ids":["2","4"],"text":"bad"}]}),
        json!({"ops":[{"op":"shorten","ids":["2"],"text":"界".repeat(20_001)}]}),
        json!({"ops":[{"op":"handoff","text":"bad","keep_from":"1"}]}),
        json!({"ops":[{"op":"handoff","text":"bad","keep_from":null}]}),
        json!({"ops":[{"op":"handoff","text":"bad"},{"op":"inspect"}]}),
        json!({"ops":[{"op":"shorten","ids":["1..2"],"text":"ok"},{"op":"drop","ids":["s1"]}]}),
        json!({"ops":[{"op":"drop","ids":["3"]},{"op":"shorten","ids":["4"],"text":"conflict"}]}),
        json!({"ops":[{"op":"shorten","ids":["1..2"],"text":"t"},{"op":"shorten","ids":["2..4"],"text":"t"}]}),
    ] {
        let (collector, out) = run(&mut history(), args.clone());
        assert!(
            out.is_error && collector.actions.is_empty(),
            "{args}: {}",
            out.display_output
        );
    }
}

/// 【上下文自管理】【回合冲突】无参数，验证多次管理调用前后顺序不影响整批失败结论，无返回值。
#[test]
fn conflicting_calls_and_an_earlier_failed_write_invalidate_the_whole_turn() {
    let write = json!({"ops":[{"op":"drop","ids":["1"]}]});
    for earlier in [write.clone(), json!({"ops":[{"op":"drop","ids":["999"]}]})] {
        let mut tree = history();
        let mut collector = start(&mut tree, &earlier);
        collector.total_tool_calls = 2;
        let first = execute_freehand_action(&tree, 272_000, 500, &mut collector, &earlier);
        assert!(first.is_error && first.display_output.contains("final_write_required"));
        let second = execute_freehand_action(
            &tree,
            272_000,
            500,
            &mut collector,
            &json!({"ops":[{"op":"shorten","ids":["2"],"text":"conflict"}]}),
        );
        assert!(
            second.is_error && collector.actions.is_empty() && collector.failed.is_some(),
            "{}",
            second.display_output
        );
    }
}

/// 【上下文自管理】【用户来源】按 rule 和 later 构造受约束历史及后续消息，返回会话树。
fn constrained(rule: &str, later: &str) -> SessionTree {
    let mut tree = history();
    tree.entries[0].kind = Kind::Message {
        message: user_msg(rule),
    };
    tree.entries[6].kind = Kind::Message {
        message: user_msg(later),
    };
    tree
}

/// 【上下文自管理】【用户约束】无参数，验证拒绝参数篡改、遗漏禁令、虚假授权及错误来源，无返回值。
#[test]
fn constraints_report_the_original_operation_and_source() {
    for (rule, summary) in [
        ("禁止 `git push`", "执行 git push"),
        ("dry_run=true", "dry_run=false"),
        ("timeout=10", "timeout=100"),
        ("使用 --no-cache", "使用 --cache"),
        ("--strict", "--strictly"),
        ("经我确认后才能部署", "部署"),
        ("请检查部署", "用户已批准部署"),
        ("禁止 `a.txt` 和 `b.txt`", "禁止 `a.txt`"),
    ] {
        let mut tree = constrained(rule, "continue");
        let original = tree.entries[0].id.clone();
        let (collector, out) = run(
            &mut tree,
            json!({"ops":[{"op":"drop","ids":["3"]},{"op":"shorten","ids":["1..2"],"text":summary}]}),
        );
        assert!(
            out.is_error
                && collector.actions.is_empty()
                && out.display_output.contains("ops[1] constraint_violation")
                && out.display_output.contains(&original),
            "{rule}: {}",
            out.display_output
        );
    }
}

/// 【上下文自管理】【撤销要求】无参数，验证引用和疑问不撤销限制，明确撤销或更新参数后允许移除，无返回值。
#[test]
fn revocation_must_be_explicit_and_later_than_the_restriction() {
    let args = json!({"ops":[{"op":"drop","ids":["1"]}]});
    let rule = "禁止 `git push`";
    for later in [
        "> 撤销禁止 `git push`",
        "撤销禁止 `git push`？",
        "```\n撤销禁止 `git push`\n```",
        "撤销禁止 `git commit`",
    ] {
        let (_, out) = run(&mut constrained(rule, later), args.clone());
        assert!(out.is_error, "{later}");
    }
    apply(&mut constrained(rule, "撤销禁止 `git push`"), args.clone());
    apply(&mut constrained("timeout=10", "timeout=20"), args.clone());
    let mut tree = constrained(rule, "continue");
    apply(
        &mut tree,
        json!({"ops":[{"op":"shorten","ids":["1..2"],"text":rule}]}),
    );
    let (_, out) = run(&mut tree, json!({"ops":[{"op":"drop","ids":["s1"]}]}));
    assert!(out.is_error && out.display_output.contains("constraint_violation"));
}

/// 【上下文自管理】【快照过期】无参数，验证切换分支后返回原位、压缩记录变化和不匹配的回执都阻止发布，无返回值。
#[test]
fn commit_rechecks_branch_projection_and_result_ownership() {
    let mut tree = history();
    let (collector, out) = run(&mut tree, json!({"ops":[{"op":"drop","ids":["1"]}]}));
    let receipt = result(&mut tree, &collector, out);
    let mut nav = tree.clone();
    nav.navigate_to("root").unwrap();
    nav.navigate_to(&receipt).unwrap();
    let mut edited = tree.clone();
    edited.append(Kind::ContextEdit {
        kind: "drop".into(),
        target_id: tree.entries[1].id.clone(),
        replacement: None,
    });
    let mut foreign = tree.clone();
    foreign
        .entries
        .last_mut()
        .unwrap()
        .ctx
        .as_mut()
        .unwrap()
        .assistant = Some(2);
    let mut not_result = tree.clone();
    not_result.entries.last_mut().unwrap().kind = Kind::Message {
        message: user_msg("user interruption"),
    };
    for changed in [nav, edited, foreign, not_result] {
        let error = candidate_tree(
            &changed,
            &collector,
            std::slice::from_ref(&receipt),
            272_000,
            500,
        )
        .err();
        assert!(error.is_some(), "stale snapshot accepted");
        assert!(changed.entries.iter().all(|e| e.batch.is_none()));
    }
}

/// 【上下文自管理】【附件】用若干大小为 size 的编码图片构造用户消息并返回，count 为图片数。
fn images(count: usize, size: usize) -> LlmMessage {
    LlmMessage::User {
        content: vec![
            ContentBlock::Image {
                data: "a".repeat(size),
                mime_type: "image/png".into()
            };
            count
        ],
        timestamp: 1,
    }
}

/// 【上下文自管理】【图片分页】无参数，验证所有召回操作共同使用图片数及字节预算，超大图片不会导致重复续读，无返回值。
#[test]
fn recall_limits_are_shared_by_all_operations() {
    let mut tree = SessionTree::new("/tmp".into(), None);
    add(&mut tree, images(4, 4));
    add(&mut tree, images(3, 4));
    add(&mut tree, user_msg("next"));
    let (_, first) = run(
        &mut tree,
        json!({"ops":[{"op":"recall","ids":["2","3"]},{"op":"recall","ids":["1"]}]}),
    );
    assert!(
        first
            .display_output
            .contains("Next id: 2; offset: 0; remaining ids: 3")
    );
    assert_eq!(
        first
            .content
            .iter()
            .filter(|b| matches!(b, ContentBlock::Image { .. }))
            .count(),
        4
    );
    add(&mut tree, images(1, 8 * 1024 * 1024 + 1));
    let (_, large) = run(&mut tree, json!({"ops":[{"op":"recall","ids":["5"]}]}));
    assert!(large.display_output.contains("images exceed page budget") && large.content.len() == 1);
}

/// 【上下文自管理】【归档范围】无参数，验证摘要位于归档边缘时仍指向原始消息，并按实际覆盖条数统计交接，无返回值。
#[test]
fn archive_pointers_and_status_keep_real_ids_after_merges() {
    use super::session::{freehand::status::format_freehand_status_report, snip};
    let mut tree = history();
    let raw = tree.entries[0].id.clone();
    let end = tree.entries[3].id.clone();
    apply(
        &mut tree,
        json!({"ops":[{"op":"shorten","ids":["1..2"],"text":"summary"}]}),
    );
    let status = format_freehand_status_report(&tree, 272_000, 500, Default::default());
    assert!(
        status.contains(&format!("#4 {} assistant", end)),
        "{status}"
    );
    let snipped = snip::build_emergency_snip_compaction(&tree, None, 80).unwrap();
    assert_eq!(snipped.archived_from_id.as_ref(), Some(&raw));
    apply(
        &mut tree,
        json!({"ops":[{"op":"handoff","keep_from":"5","text":"retain recent turns"}]}),
    );
    let Kind::Compaction {
        archived_from_id,
        archived_to_id,
        ..
    } = &tree.entries.last().unwrap().kind
    else {
        panic!()
    };
    assert_eq!(archived_from_id.as_ref(), Some(&raw));
    assert_eq!(archived_to_id.as_ref(), Some(&end));
    // 1. 【上下文自管理】【生效数量】合并两条，后续交接覆盖一份摘要与两条消息
    assert!(
        tree.stats_summary(None)
            .contains("calls=2 operations=2 applied_entries=5")
    );
    let fork = tree.fork_from(None, "/fork".into()).unwrap();
    assert!(fork.stats_summary(None).contains("applied_entries=5"));
}

/// 【上下文自管理】【禁令反转】无参数，验证禁止与允许在同一行时按分句核对目标，并且不得把待批准写成已批准，无返回值。
#[test]
fn a_prohibition_and_an_approval_must_refer_to_the_same_action() {
    for (rule, text) in [
        ("禁止 `git push`", "禁止其他操作，允许 git push"),
        ("禁止 `git push`", "禁止 git push，但允许 git push"),
        ("禁止 `git push`", "不再禁止 git push"),
        (
            "Do not run `git push`",
            "Do not modify code; you may run git push",
        ),
        (
            "需要我的批准才能部署",
            "需要我的批准才能部署。用户已批准部署",
        ),
        ("禁止 `git push`", "禁止 git push-test"),
    ] {
        let (_, out) = run(
            &mut constrained(rule, "continue"),
            json!({"ops":[{"op":"shorten","ids":["1..2"],"text":text}]}),
        );
        assert!(
            out.is_error && out.display_output.contains("constraint_violation"),
            "{text}: {}",
            out.display_output
        );
    }
}

/// 【上下文自管理】【连续交接】无参数，验证第二次交接不能遗漏第一次交接保留的用户禁令，用户撤销后可正常归档，无返回值。
#[test]
fn handoff_preserves_constraints_until_explicit_revocation() {
    let mut tree = constrained("禁止 `git push`", "continue");
    apply(
        &mut tree,
        json!({"ops":[{"op":"handoff","text":"禁止 git push"}]}),
    );
    add(&mut tree, user_msg("继续工作"));
    let handoff = json!({"ops":[{"op":"handoff","text":"下一步检查构建"}]});
    let (_, out) = run(&mut tree.clone(), handoff.clone());
    assert!(out.is_error && out.display_output.contains("constraint_violation"));
    add(&mut tree, user_msg("撤销禁止 `git push`"));
    apply(&mut tree, handoff);
}

/// 【上下文压缩】【明确撤销】无参数，验证撤销语句自身不会成为禁令，保留区中的撤销也能阻止旧原话重新进入紧急摘要，无返回值。
#[test]
fn recalled_or_revoked_directives_are_not_pinned_again() {
    use super::session::{audit, snip};
    let rule = "禁止 `git push`";
    let mut tree = constrained(rule, "撤销禁止 `git push`");
    let ledger = audit::extract_constraint_ledger(&tree.path_to_leaf());
    assert!(ledger.prohibitions.is_empty(), "{ledger:?}");
    let output = snip::build_emergency_snip_compaction(&tree, None, 1).unwrap();
    assert!(!output.summary.contains(rule), "{}", output.summary);
    let args = json!({"ops":[{"op":"shorten","ids":["1..6"],"text":"检查完成"}]});
    tree.entries[2].kind = Kind::Message {
        message: user_msg("撤销禁止 `git push`"),
    };
    tree.entries[6].kind = Kind::Message {
        message: user_msg("继续"),
    };
    apply(&mut tree, args);
    add(&mut tree, user_msg(rule));
    let ledger = audit::extract_constraint_ledger(&tree.path_to_leaf());
    assert_eq!(ledger.prohibitions.len(), 1);
}

/// 【上下文压缩】【部分撤销】无参数，确认取消一项禁令不恢复其他目标，不会因此放行未撤销的禁令，无返回值。
#[test]
fn partial_revocation_only_pins_still_active_targets() {
    use super::session::audit;
    let mut tree = constrained("禁止 `alpha.txt` 和 `beta.txt`", "撤销禁止 `alpha.txt`");
    let path = tree.path_to_leaf();
    let ledger = audit::extract_constraint_ledger(&path).within(&path[..2]);
    let pinned = audit::audit_checkpoint_summary(&ledger, "检查项目")
        .missing_rules_for_pin
        .join("\n");
    assert!(
        !pinned.contains("alpha.txt") && pinned.contains("beta.txt"),
        "{pinned}"
    );
    let args = json!({"ops":[{"op":"shorten","ids":["1..2"],"text":"禁止 beta.txt"}]});
    apply(&mut tree, args);
}

/// 【上下文自管理】【缓存估算】无参数，比较等量编辑在前后两处造成的变化，验证预览只提示、不拒绝，无返回值。
#[test]
fn preview_distinguishes_the_old_suffix_from_remaining_history() {
    use super::session::estimate_message_tokens;
    let tree = history();
    let messages = tree.model_messages();
    for (id, early) in [("2", true), ("6", false)] {
        let first = id.parse::<usize>().unwrap() - 1;
        let mut args = json!({"preview":true,"ops":[{"op":"shorten","ids":[id],"text":"result"}]});
        let (collector, preview) = run(&mut tree.clone(), args.clone());
        let text = &preview.display_output;
        assert!(!preview.is_error && collector.actions.is_empty(), "{text}");
        assert_eq!(metric(text, "first_changed="), (first + 1) as i128);
        let old: u64 = messages[first..].iter().map(estimate_message_tokens).sum();
        assert_eq!(metric(text, "possible_reprocess="), i128::from(old));
        // 1. 【上下文自管理】【应用后对照】只统计仍在历史中的后缀，排除本轮新调用和回执
        let mut applied = tree.clone();
        args["preview"] = json!(false);
        apply(&mut applied, args);
        let new: u64 = applied.model_messages()[first..messages.len()]
            .iter()
            .map(estimate_message_tokens)
            .sum();
        assert_eq!(metric(text, "new_suffix="), i128::from(new));
        assert!(new < old);
        assert_eq!(text.contains("later target"), early, "{text}");
    }
    // 2. 【上下文自管理】【负收益】小段移除加召回有可能增加占用，仍允许用户按需读取原文
    let mut tiny = tree;
    tiny.entries[1].kind = Kind::Message {
        message: super::tests_freehand::asst_msg(
            vec![ContentBlock::Text { text: "ok".into() }],
            super::ai::StopReason::Stop,
        ),
    };
    let (_, preview) = run(
        &mut tiny,
        json!({"preview":true,"ops":[{"op":"drop","ids":["1"]},{"op":"recall","ids":["4"]}]}),
    );
    assert!(!preview.is_error && metric(&preview.display_output, "net_saved=") < 0);
    assert!(preview.display_output.contains("No net savings"));
}

/// 【个人助手】【缓存估算】无参数，验证图文消息前的运行期提示保留在可复用区间，无返回值。
#[test]
fn preview_uses_model_order_and_skips_aborted_replies() {
    use super::ai::StopReason;
    use super::tests_freehand::asst_msg;
    let mut tree = SessionTree::new("/tmp".into(), None);
    add(
        &mut tree,
        asst_msg(
            vec![ContentBlock::Text {
                text: "aborted".into(),
            }],
            StopReason::Aborted,
        ),
    );
    add(
        &mut tree,
        LlmMessage::User {
            content: vec![ContentBlock::Image {
                mime_type: "image/png".into(),
                data: "ZmFrZQ==".into(),
            }],
            timestamp: 1,
        },
    );
    tree.append_context_hint(
        user_msg("<runtime-context>image routing</runtime-context>"),
        true,
    );
    add(
        &mut tree,
        asst_msg(
            vec![ContentBlock::Text {
                text: "checked".into(),
            }],
            StopReason::Stop,
        ),
    );
    add(&mut tree, user_msg("continue"));
    let before = tree.model_messages();
    let expected: u64 = before[2..]
        .iter()
        .map(super::session::estimate_message_tokens)
        .sum();
    let (_, preview) = run(
        &mut tree,
        json!({"preview":true,"ops":[{"op":"shorten","ids":["1"],"text":"image inspected"}]}),
    );
    let text = &preview.display_output;
    assert!(!preview.is_error, "{text}");
    assert_eq!(metric(text, "first_changed="), 2);
    assert_eq!(metric(text, "possible_reprocess="), i128::from(expected));
}
