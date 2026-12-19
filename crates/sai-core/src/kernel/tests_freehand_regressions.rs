//! 【上下文自管理】【旧会话回归】检查分叉引用、状态尺、图片卸载和紧急裁剪。

use super::ai::{ContentBlock, LlmMessage};
use super::session::{SessionEntryKind as Kind, SessionTree, freehand, microcompact, snip};

/// 【上下文自管理】【构造正文】按 text 生成单个文本块，返回内容向量。
fn blocks(text: &str) -> Vec<ContentBlock> {
    vec![ContentBlock::Text { text: text.into() }]
}

/// 【上下文自管理】【写入记录】向 tree 追加正文 text，返回原始节点 ID。
fn user(tree: &mut SessionTree, text: &str) -> String {
    tree.append(Kind::Message {
        message: LlmMessage::User {
            content: blocks(text),
            timestamp: 1,
        },
    })
    .id
}

/// 【上下文自管理】【历史样本】无参数，返回带有旧版缩短记录的会话。
fn edited() -> SessionTree {
    let mut tree = SessionTree::new("/tmp".into(), None);
    let id = user(&mut tree, &"x".repeat(12_000));
    tree.append(Kind::ContextEdit {
        target_id: id,
        replacement: Some(blocks(&"y".repeat(4_000))),
        kind: "shorten".into(),
    });
    tree
}

/// 【上下文自管理】【继承分叉】无参数，验证分叉只换会话 ID，不改变编辑、时间戳和父链，无返回值。
#[test]
fn fork_keeps_edited_entries_and_checkpoint_references() {
    let mut tree = edited();
    let removed = user(&mut tree, "removed");
    tree.append(Kind::ContextEdit {
        target_id: removed,
        replacement: None,
        kind: "drop".into(),
    });
    let fork = tree.fork_from(None, "/tmp".into()).unwrap();
    assert_eq!(fork.estimate_context_tokens(), 1_000);
    assert_ne!(tree.header.id, fork.header.id);
    assert_eq!(
        serde_json::to_value(&tree.entries).unwrap(),
        serde_json::to_value(&fork.entries).unwrap()
    );
    let kept = user(&mut tree, "kept");
    tree.append(Kind::Compaction {
        summary: "handoff".into(),
        first_kept_entry_id: Some(kept),
        tokens_before: 1_000,
        read_files: vec![],
        modified_files: vec![],
        incremental: false,
        archived_from_id: None,
        archived_to_id: None,
        is_snip: false,
        is_freehand_handoff: true,
    });
    let fork = tree.fork_from(None, "/tmp".into()).unwrap();
    assert_eq!(fork.build_context().messages.len(), 2);
}

/// 【上下文压缩】【触发线】无参数，验证阈值展示与触发判断共享相同的边界，无返回值。
#[test]
fn reported_threshold_matches_trigger() {
    use super::session::compaction::{
        CompactionSettings, auto_compact_threshold, should_auto_compact,
    };
    let settings = CompactionSettings::default();
    assert_eq!(auto_compact_threshold(272_000, settings), 217_600);
    assert!(!should_auto_compact(217_599, 272_000, settings));
    assert!(should_auto_compact(217_600, 272_000, settings));
    assert!(!should_auto_compact(u64::MAX, 0, settings));
}

/// 【上下文自管理】【占用计量】无参数，验证状态尺不会重复扣除已经生效的编辑，无返回值。
#[test]
fn meter_reads_the_final_estimate_once() {
    let meter = freehand::ops::format_meter(&edited(), 10000, 0, 8000, 1, false);
    assert!(meter.contains("~1,000 / 10,000"), "{meter}");
}

/// 【上下文自管理】【旧版状态】无参数，验证旧状态不覆盖后续图片卸载和工具折叠，无返回值。
#[test]
fn legacy_meter_does_not_restore_images_or_old_output() {
    let mut tree = SessionTree::new("/tmp".into(), None);
    let mut content = blocks("old text");
    content.push(ContentBlock::Image {
        mime_type: "image/png".into(),
        data: "ZmFrZQ==".into(),
    });
    let id = tree
        .append(Kind::Message {
            message: LlmMessage::ToolResult {
                tool_call_id: "call".into(),
                tool_name: "read".into(),
                content: content.clone(),
                is_error: false,
                timestamp: 1,
            },
        })
        .id;
    content.extend(blocks("[context_freehand] turn 1 | context 900"));
    tree.append(Kind::ContextEdit {
        target_id: id.clone(),
        replacement: Some(content),
        kind: "status".into(),
    });
    tree.append(Kind::MicroCompact {
        folded_tool_results: Default::default(),
        offloaded_image_entries: vec![id],
        tokens_saved: 1_200,
        reason: "image".into(),
    });
    assert!(
        !serde_json::to_string(&tree.build_context().messages)
            .unwrap()
            .contains("ZmFrZQ==")
    );
    assert!(microcompact::plan_all_images_offload(&tree).is_none());
    tree.append(Kind::MicroCompact {
        folded_tool_results: [("call".into(), "folded".into())].into(),
        offloaded_image_entries: vec![],
        tokens_saved: 5,
        reason: "test".into(),
    });
    let text = serde_json::to_string(&tree.build_context().messages).unwrap();
    assert!(text.contains("folded") && !text.contains("old text"));
}

/// 【上下文自管理】【紧急裁剪】无参数，验证已移除的用户原话不能再次成为检查点锚点，无返回值。
#[test]
fn emergency_summary_never_reinserts_removed_text() {
    let mut tree = edited();
    let id = user(&mut tree, "DROPPED_PRIVATE_TEXT");
    tree.append(Kind::ContextEdit {
        target_id: id,
        replacement: None,
        kind: "drop".into(),
    });
    user(&mut tree, &"keep".repeat(256));
    let out = snip::build_emergency_snip_compaction(&tree, None, 32).unwrap();
    assert!(!out.summary.contains("DROPPED_PRIVATE_TEXT"));
    assert!(!out.summary.contains("xxxxxxxxxxxx"));
}
