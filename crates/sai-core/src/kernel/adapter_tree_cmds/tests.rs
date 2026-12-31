//! 【内置内核】【会话树测试】核对节点展示、分支切换和历史消息编辑的导航目标。

use super::*;
use crate::kernel::agent::hooks::ExecutionMode;
use crate::kernel::ai::{AssistantMessage, LlmUsage, StopReason, ThinkingLevel, WireApi};
use crate::kernel::tests_unit_helpers::sample_model;

/// 根据正文 `text` 返回一条用户消息记录。
fn user_msg(text: &str) -> SessionEntryKind {
    SessionEntryKind::Message {
        message: LlmMessage::User {
            content: vec![ContentBlock::Text {
                text: text.to_owned(),
            }],
            timestamp: 0,
        },
    }
}

/// 根据正文 `text` 返回一条不含工具调用的助手回复记录。
fn asst_msg(text: &str) -> SessionEntryKind {
    SessionEntryKind::Message {
        message: LlmMessage::Assistant(AssistantMessage {
            content: vec![ContentBlock::Text {
                text: text.to_owned(),
            }],
            api: WireApi::OpenAiCompletions,
            provider: "test".into(),
            model: "test-model".into(),
            usage: LlmUsage::default(),
            stop_reason: StopReason::Stop,
            error_message: None,
            timestamp: 0,
        }),
    }
}

/// 【会话树】【历史编辑】检查定位用户消息父节点时能跳过隐藏上下文并保留旧分支。
#[test]
fn resolves_before_user_turn_parent_and_forks_sibling_branch_cleanly() {
    let mut tree = SessionTree::new("/tmp/test-tree".into(), None);
    let _u0 = tree.append(user_msg("第一轮问题"));
    let a0 = tree.append(asst_msg("第一轮答复"));
    // 模拟运行期注入的隐藏上下文消息，父指针解析应透明跳过它
    let _ctx = tree.append(user_msg(
        "<runtime-context kind=\"delta\">cwd=/tmp</runtime-context>",
    ));
    let u1 = tree.append(user_msg("第二轮旧问题"));
    let a1 = tree.append(asst_msg("第二轮旧答复"));
    let _u2 = tree.append(user_msg("第三轮问题"));

    assert_eq!(
        resolve_navigation_target(&tree, "__before_user_turn__:0").unwrap(),
        "root"
    );
    assert_eq!(
        resolve_navigation_target(&tree, "__before_user_turn__:1").unwrap(),
        a0.id
    );
    assert_eq!(
        resolve_navigation_target(&tree, "__before_user_turn__:2").unwrap(),
        a1.id
    );
    assert!(resolve_navigation_target(&tree, "__before_user_turn__:3").is_err());

    // 切换到第 2 轮父节点并发送改写后的新消息，形成与旧分支并列的兄弟分支
    let parent = resolve_navigation_target(&tree, "__before_user_turn__:1").unwrap();
    let _leaf = tree.navigate_to(&parent).unwrap();
    let u1_edited = tree.append(user_msg("第二轮改写后的新问题"));
    assert_eq!(u1_edited.parent_id.as_deref(), Some(a0.id.as_str()));
    assert_ne!(u1_edited.id, u1.id);
    let active_texts: Vec<String> = tree
        .path_to_leaf()
        .into_iter()
        .filter_map(|e| match &e.kind {
            SessionEntryKind::Message {
                message: LlmMessage::User { content, .. },
            } => content.first().and_then(|b| match b {
                ContentBlock::Text { text } => Some(text.clone()),
                _ => None,
            }),
            _ => None,
        })
        .collect();
    assert_eq!(
        active_texts,
        vec!["第一轮问题".to_owned(), "第二轮改写后的新问题".to_owned()]
    );
}

/// 【会话树】【回合结束】从空根构造一次完整问答，核对界面读取的节点徽标和导航目标。
#[test]
fn completed_turn_has_one_start_and_one_end() {
    let mut session = tree_session();
    session.tree.append(user_msg("查看项目结构"));
    session.tree.append(asst_msg("已列出目录"));
    let end = session.tree.append(turn_metrics());

    let snapshot = build_session_tree_snapshot(&session);
    let badges: Vec<_> = snapshot.nodes.iter().map(SessionTreeNode::badge).collect();
    assert_eq!(badges, ["起点", "用户", "助手", "终点"]);
    assert_eq!(snapshot.nodes[3].kind, SessionTreeNodeKind::TurnMetrics);
    assert_eq!(snapshot.nodes[0].summary, snapshot.session_title);
    assert_eq!(snapshot.active_leaf_id.as_ref(), Some(&end.id));
    assert_eq!(snapshot.nodes[3].id, end.id);
    assert!(snapshot.nodes[3].is_active_leaf);
    assert_eq!(snapshot.nodes[3].summary, "回合统计 · test-model");
}

/// 【会话树】【空白会话】空根即使处于当前选中状态也只显示起点。
#[test]
fn empty_tree_has_only_the_start() {
    let snapshot = build_session_tree_snapshot(&tree_session());
    assert_eq!(snapshot.branch_count, 0);
    assert_eq!(snapshot.nodes.len(), 1);
    let root = &snapshot.nodes[0];
    assert_eq!(root.badge(), "起点");
    assert_eq!(root.summary, "空白会话");
    assert!(root.is_active_leaf);
}

/// 【会话树】【分支终点】切回中间回合后，两个分支各自保留终点，当前统计节点仍可继续对话。
#[test]
fn branch_ends_follow_children_independently_of_navigation() {
    let mut session = tree_session();
    let tree = &mut session.tree;
    tree.append(user_msg("比较两种方案"));
    tree.append(asst_msg("可以分别尝试"));
    let fork = tree.append(turn_metrics());

    // 1. 【会话树】【构造分支】从同一轮统计节点继续两次，记录各自的回合终点
    let ends = ["方案一", "方案二"].map(|question| {
        tree.navigate_to(&fork.id).unwrap();
        tree.append(user_msg(question));
        tree.append(asst_msg("完成"));
        tree.append(turn_metrics()).id
    });

    // 2. 【会话树】【切换分支】跳回分叉处，验证当前节点与两个终点互相独立
    tree.navigate_to(&fork.id).unwrap();
    let snapshot = build_session_tree_snapshot(&session);
    let nodes = &snapshot.nodes;
    let current = nodes.iter().find(|node| node.is_active_leaf).unwrap();
    assert_eq!(current.id, fork.id);
    assert_eq!(current.badge(), "统计");
    assert_eq!(current.child_count, 2);
    assert_eq!(snapshot.branch_count, 2);
    assert_eq!(
        nodes.iter().filter(|node| node.badge() == "起点").count(),
        1
    );
    let tips: Vec<_> = nodes
        .iter()
        .filter(|node| node.badge() == "终点")
        .map(|node| &node.id)
        .collect();
    assert_eq!(tips, ends.each_ref());
}

/// 【会话树】【选择边界】保存和恢复跳转记录时保留原节点，并验证后续模型变更及旧格式兼容性。
#[test]
fn navigation_restores_selection_without_rewriting_branch_history() {
    let mut session = tree_session();
    let tree = &mut session.tree;
    tree.append(SessionEntryKind::ThinkingLevelChange {
        level: ThinkingLevel::Low,
    });
    let answer = tree.append(asst_msg("旧回复"));
    let saved = SessionModelSelection {
        model: Some(("relay".into(), "next".into())),
        thinking: Some(ThinkingLevel::High),
    };
    // 1. 【会话树】【保存选择】跳转不生成可见分支，根节点与旧消息都可恢复当前选择
    for target in ["root", &answer.id] {
        let marker = tree
            .navigate_with_selection(target, Some(saved.clone()))
            .unwrap();
        assert_eq!(marker.parent_id, tree.leaf_id);
        assert_eq!(tree.model_selection(), saved);
        let context = tree.build_context();
        assert_eq!(context.model, saved.model);
        assert_eq!(context.thinking, saved.thinking);
        assert_eq!(context.messages.len(), usize::from(target != "root"));
    }
    let before = tree.entries.len();
    assert!(
        tree.navigate_with_selection("missing", Some(saved.clone()))
            .is_err()
    );
    assert_eq!(tree.entries.len(), before);
    assert_eq!(tree.leaf_id.as_ref(), Some(&answer.id));
    assert_eq!(tree.path_to_leaf().last().copied(), Some(&answer));
    // 2. 【会话树】【后续变更】回复中记录的别名不覆盖用户选择，明确切换仍应生效
    tree.append(asst_msg("另一回复"));
    assert_eq!(tree.model_selection(), saved);
    tree.append(SessionEntryKind::ModelChange {
        provider: "another".into(),
        model_id: "later".into(),
    });
    tree.append(SessionEntryKind::ThinkingLevelChange {
        level: ThinkingLevel::Medium,
    });
    let selected = tree.model_selection();
    assert_eq!(selected.model, Some(("another".into(), "later".into())));
    assert_eq!(selected.thinking, Some(ThinkingLevel::Medium));
    // 3. 【会话树】【旧版兼容】旧跳转记录不携带选择，按原分支推断且不借用之前的快照
    let legacy = tree.navigate_to(&answer.id).unwrap();
    assert!(
        serde_json::to_value(legacy)
            .unwrap()
            .get("selection")
            .is_none()
    );
    let entries = serde_json::from_slice(&serde_json::to_vec(&tree.entries).unwrap()).unwrap();
    let restored = SessionTree::from_parts(tree.header.clone(), entries);
    assert_eq!(
        restored.model_selection().model,
        Some(("test".into(), "test-model".into()))
    );
    assert_eq!(
        restored.model_selection().thinking,
        Some(ThinkingLevel::Low)
    );
    let snap = build_session_tree_snapshot(&session);
    assert_eq!(snap.branch_count, 1);
    assert_eq!(snap.active_leaf_id, Some(answer.id));
}

/// 【会话树】【初始化测试】无参数，返回仅含空根的内存会话。
fn tree_session() -> BuiltinSession {
    BuiltinSession::with_mode(
        SessionTree::new("/work".into(), None),
        None,
        "/work".into(),
        sample_model("test", "test-model", WireApi::OpenAiCompletions),
        ThinkingLevel::Off,
        ExecutionMode::Default,
    )
}

/// 【会话树】【模拟回合】无参数，返回内核在回合结束时追加的统计记录。
fn turn_metrics() -> SessionEntryKind {
    SessionEntryKind::TurnMetrics {
        metrics: crate::acp::TurnMetrics {
            model_label: "test-model".into(),
            ..Default::default()
        },
    }
}
