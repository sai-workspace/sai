//! 【会话分支树】【回退编辑】验证左方向键打开分支树后，选中用户消息只回填草稿。

use crossterm::event::KeyCode;
use tokio::sync::mpsc;

use crate::acp::{AcpCommand, AcpEvent, SessionTreeNavigated, SessionTreeSnapshot, SessionUpdate};
use crate::app::App;
use crate::backend::BackendHandle;

use super::{make_sample_tree_snapshot, render_text};

/// 【会话分支树】【快捷键】使用左方向键请求 snapshot，返回已打开分支树的应用和命令接收端。
fn open_tree(snapshot: SessionTreeSnapshot) -> (App, mpsc::UnboundedReceiver<AcpCommand>) {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut app = App::new(
        Some(BackendHandle::dummy_for_test(tx)),
        "/tmp/repo".into(),
        None,
        true,
        false,
    );
    app.connecting = false;
    app.transcript.session_id = Some(snapshot.session_id.clone());
    app.handle_key(KeyCode::Left.into());
    assert!(
        matches!(rx.try_recv(), Ok(AcpCommand::InspectSessionTree { session_id }) if session_id == snapshot.session_id)
    );
    app.handle_acp_event(AcpEvent::SessionTreeSnapshot(snapshot));
    (app, rx)
}

/// 【会话分支树】【跳转目标】从 rx 读取回退命令，返回内核将要回放到的节点标识。
fn target(rx: &mut mpsc::UnboundedReceiver<AcpCommand>) -> String {
    match rx.try_recv().expect("应向内核请求回退") {
        AcpCommand::NavigateSessionTree { target_id, .. } => target_id,
        other => panic!("意外的回退命令：{other:?}"),
    }
}

/// 【会话分支树】【回放完成】向 app 投递指定 leaf 和 updates 的导航回执，无返回值。
fn replay(app: &mut App, leaf: Option<&str>, updates: Vec<SessionUpdate>) {
    app.handle_acp_event(AcpEvent::SessionTreeNavigated(SessionTreeNavigated {
        session_id: app.transcript.session_id.clone().unwrap(),
        target_leaf_id: leaf.map(str::to_owned),
        updates,
        used_tokens: 0,
        context_window: 200_000,
        current_mode: "default".into(),
        model_name: None,
        config_options: Vec::new(),
    }));
}

/// 【会话分支树】【回退编辑】实际父节点由树拓扑决定，不能选相邻行或在回放后删掉前一条用户消息。
#[test]
fn left_tree_replays_only_the_parent_and_restores_selected_input() {
    let (mut app, mut rx) = open_tree(make_sample_tree_snapshot());
    app.transcript
        .push_user("改用方案二重写".into(), Vec::new());
    // 1. 选中另一分支旁的第二条用户消息，等待回执时保持原界面不变
    app.handle_key(KeyCode::Up.into());
    app.handle_key(KeyCode::Enter.into());
    assert_eq!(target(&mut rx), "user-1");
    assert!(app.editor.is_empty());
    assert!(app.tree_viewer.is_some());

    // 2. 上一条用户消息仍在正文，待编辑内容仅在输入框出现一次
    replay(
        &mut app,
        Some("user-1"),
        vec![SessionUpdate::UserMessageChunk {
            sent_at_ms: None,
            text: "检查项目编译错误".into(),
            images: Vec::new(),
        }],
    );
    assert!(app.tree_viewer.is_none());
    assert_eq!(app.editor.text_before_cursor(), "改用方案二重写");
    assert_eq!(app.transcript.entries.len(), 1);
    assert_eq!(app.transcript.entries[0].text, "检查项目编译错误");
    let screen = render_text(&mut app, 120, 32);
    assert_eq!(screen.matches("改用方案二重写").count(), 1, "{screen}");
    assert!(rx.try_recv().is_err());

    // 3. 【会话分支树】【重新发送】只有确认发送后才在正文中追加修改后的问题
    app.editor.set_text("改为方案三");
    app.handle_key(KeyCode::Enter.into());
    assert!(matches!(rx.try_recv(), Ok(AcpCommand::Prompt { text, .. }) if text == "改为方案三"));
    assert!(rx.try_recv().is_err());
    assert!(app.editor.is_empty());
    assert_eq!(app.transcript.entries.len(), 2);
    assert_eq!(app.transcript.entries[1].text, "改为方案三");
}

/// 【会话分支树】【首条消息】即使选中的是当前叶节点，仍须回到空根；斜杠文本只作为可编辑草稿。
#[test]
fn first_user_including_active_leaf_rewinds_to_root() {
    for active in [false, true] {
        let mut snapshot = make_sample_tree_snapshot();
        snapshot.nodes[1].user_text = Some("/help".into());
        if active {
            snapshot.nodes.truncate(2);
            snapshot.nodes[1].is_active_leaf = true;
            snapshot.nodes[1].child_count = 0;
            snapshot.active_leaf_id = Some("user-1".into());
        }
        let (mut app, mut rx) = open_tree(snapshot);
        app.transcript.push_user("/help".into(), Vec::new());
        app.handle_key(KeyCode::Home.into());
        app.handle_key(KeyCode::Down.into());
        app.handle_key(KeyCode::Enter.into());
        assert_eq!(target(&mut rx), "root");
        replay(&mut app, None, Vec::new());
        assert!(app.transcript.entries.is_empty());
        assert_eq!(app.editor.text(), "/help");
        assert!(app.active_completion_menu().is_none());
        assert!(app.picker.is_none());
    }
}

/// 【会话分支树】【保留导航】没有可编辑文本的图片消息、显式节点跳转和分叉仍指向原始节点。
#[test]
fn non_editing_actions_keep_the_selected_node() {
    let mut snapshot = make_sample_tree_snapshot();
    snapshot.nodes[4].user_text = Some(String::new());
    let (mut app, mut rx) = open_tree(snapshot);
    app.handle_key(KeyCode::Up.into());
    app.handle_key(KeyCode::Enter.into());
    assert_eq!(target(&mut rx), "user-b2");
    replay(&mut app, Some("user-b2"), Vec::new());
    assert!(app.editor.is_empty());
    app.submit_text("/tree user-1".into());
    assert_eq!(target(&mut rx), "user-1");

    let (mut app, mut rx) = open_tree(make_sample_tree_snapshot());
    app.handle_key(KeyCode::Up.into());
    app.handle_key(KeyCode::Char('f').into());
    assert!(
        matches!(rx.try_recv(), Ok(AcpCommand::ForkSessionFromNode {target_id, ..}) if target_id.as_deref() == Some("user-b2"))
    );
}

/// 【会话分支树】【保护草稿】关闭树视图或收到其他目标的回执时，不能把旧选择写入输入框。
#[test]
fn cancelled_or_unrelated_navigation_does_not_restore_input() {
    for cancelled in [true, false] {
        let (mut app, mut rx) = open_tree(make_sample_tree_snapshot());
        app.handle_key(KeyCode::Up.into());
        app.handle_key(KeyCode::Enter.into());
        assert_eq!(target(&mut rx), "user-1");
        if cancelled {
            app.handle_key(KeyCode::Esc.into());
        }
        app.editor.set_text("新草稿");
        let leaf = if cancelled { "user-1" } else { "asst-a1" };
        replay(&mut app, Some(leaf), Vec::new());
        assert_eq!(app.editor.text(), "新草稿");
    }
}
