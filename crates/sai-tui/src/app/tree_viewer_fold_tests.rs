//! 【会话分支树】【工具分组折叠回归测试】验证默认仅展示用户与最终答复、工具分组可展开跳转及一键折叠。

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use tokio::sync::mpsc;

use crate::acp::{AcpCommand, AcpEvent, SessionTreeNode, SessionTreeNodeKind, SessionTreeSnapshot};
use crate::backend::BackendHandle;

use super::App;

#[test]
fn tree_viewer_default_folds_multi_round_tool_calls_and_expands_for_jump() {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let backend = BackendHandle::dummy_for_test(tx);
    let mut app = App::new(Some(backend), "/tmp/repo".into(), None, false, false);
    app.connecting = false;
    app.transcript.session_id = Some("sess-tree-fold".into());

    let make_node = |id: &str,
                     short_id: &str,
                     parent: Option<&str>,
                     kind: SessionTreeNodeKind,
                     has_tool_calls: bool,
                     summary: &str,
                     active: bool| SessionTreeNode {
        id: id.into(),
        short_id: short_id.into(),
        parent_id: parent.map(str::to_owned),
        depth: 0,
        kind,
        has_tool_calls,
        timestamp: String::new(),
        summary: summary.into(),
        detail_markdown: format!("## {id}\n\n{summary}"),
        user_text: None,
        is_active_leaf: active,
        on_active_path: true,
        child_count: 0,
    };
    let nodes = vec![
        make_node(
            "root",
            "root",
            None,
            SessionTreeNodeKind::Root,
            false,
            "会话起点",
            false,
        ),
        make_node(
            "u1",
            "u1",
            Some("root"),
            SessionTreeNodeKind::User,
            false,
            "第一轮提问",
            false,
        ),
        make_node(
            "a1",
            "a1",
            Some("u1"),
            SessionTreeNodeKind::Assistant,
            true,
            "思考后调用工具",
            false,
        ),
        make_node(
            "t1",
            "t1",
            Some("a1"),
            SessionTreeNodeKind::ToolResult,
            false,
            "grep (成功)",
            false,
        ),
        make_node(
            "a2",
            "a2",
            Some("t1"),
            SessionTreeNodeKind::Assistant,
            true,
            "继续调用工具",
            false,
        ),
        make_node(
            "t2",
            "t2",
            Some("a2"),
            SessionTreeNodeKind::ToolResult,
            false,
            "read_file (成功)",
            false,
        ),
        make_node(
            "a-final",
            "a-final",
            Some("t2"),
            SessionTreeNodeKind::Assistant,
            false,
            "最终答复完成",
            true,
        ),
    ];
    app.handle_acp_event(AcpEvent::SessionTreeSnapshot(SessionTreeSnapshot {
        session_id: "sess-tree-fold".into(),
        session_title: "折叠测试".into(),
        cwd: "/tmp/repo".into(),
        active_leaf_id: Some("a-final".into()),
        total_entries: nodes.len(),
        branch_count: 1,
        nodes,
    }));

    // 1. 默认折叠为单个工具分组行，仅保留用户消息与最终助手回复
    {
        let tv = app.tree_viewer.as_ref().unwrap();
        let visible_nodes: Vec<&str> = tv
            .visible_rows
            .iter()
            .filter(|row| row.tool_group.is_none())
            .filter_map(|row| tv.visible_node_for_row(row).map(|n| n.id.as_str()))
            .collect();
        assert_eq!(visible_nodes, vec!["root", "u1", "a-final"]);
        let group = tv
            .visible_rows
            .iter()
            .find_map(|row| row.tool_group.as_ref())
            .expect("multi-round tool calls should collapse into one group");
        assert_eq!(group.node_indices.len(), 4);
        assert!(!group.expanded);
        assert_eq!(tv.selected_node().map(|n| n.id.as_str()), Some("a-final"));
    }

    // 2. 选中分组行按 Enter 展开，再选择工具结果节点按 Enter 正常派发分支跳转
    {
        let tv = app.tree_viewer.as_mut().unwrap();
        let group_idx = tv
            .visible_rows
            .iter()
            .position(|row| row.tool_group.is_some())
            .unwrap();
        tv.select_index(group_idx);
    }
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    {
        let tv = app.tree_viewer.as_ref().unwrap();
        assert!(!tv.has_collapsed_tool_groups());
        let visible_nodes: Vec<&str> = tv
            .visible_rows
            .iter()
            .filter(|row| row.tool_group.is_none())
            .filter_map(|row| tv.visible_node_for_row(row).map(|n| n.id.as_str()))
            .collect();
        assert_eq!(
            visible_nodes,
            vec!["root", "u1", "a1", "t1", "a2", "t2", "a-final"]
        );
        let t1_idx = tv
            .visible_rows
            .iter()
            .position(|row| tv.visible_node_for_row(row).is_some_and(|n| n.id == "t1"))
            .unwrap();
        app.tree_viewer.as_mut().unwrap().select_index(t1_idx);
    }
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    match rx
        .try_recv()
        .expect("expanded tool node should be jumpable")
    {
        AcpCommand::NavigateSessionTree {
            session_id,
            target_id,
        } => {
            assert_eq!(session_id, "sess-tree-fold");
            assert_eq!(target_id, "t1");
        }
        other => panic!("unexpected cmd: {other:?}"),
    }

    // 3. `t` 可一键折叠全部工具分组并回到仅用户与最终回复视图
    app.handle_key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE));
    let tv = app.tree_viewer.as_ref().unwrap();
    assert_eq!(
        tv.visible_rows
            .iter()
            .filter(|row| row.tool_group.is_none())
            .count(),
        3
    );
}
