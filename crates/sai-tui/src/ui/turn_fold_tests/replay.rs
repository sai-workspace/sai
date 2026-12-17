//! 【TUI】【历史回放】验证已完成回合的折叠与跳转。

use super::*;

#[test]
fn session_resume_replay_folds_completed_turns_and_sidebar_jump_expands_hidden_entry() {
    theme::init(ThemePreset::MiyuLavender, true);
    let mut app = App::new(None, "/tmp/sai-replay-fold".into(), None, true, false);
    app.tool_labels = ToolLabelStyle::Semantic;
    app.connecting = true;
    app.pending_resume = Some("sess-hist-1".into());
    app.auto_follow = false;
    app.scroll = 0;

    // 1. 模拟加载历史会话逐条回放两轮记录（第 1 轮已完成最终答复，第 2 轮停留在工具调用未收尾）
    let replay = [
        SessionUpdate::UserMessageChunk {
            sent_at_ms: None,
            text: "Inspect src/lib.rs".into(),
            images: Vec::new(),
        },
        SessionUpdate::AgentThoughtChunk("Reading lib.rs first".into()),
        SessionUpdate::ToolCall {
            call_id: "hist_t1".into(),
            name: "read_file".into(),
            title: "src/lib.rs".into(),
            kind: "read".into(),
            status: "completed".into(),
            raw_input: None,
            output: Some("pub fn demo() {}".into()),
            diffs: Vec::new(),
            images: Vec::new(),
        },
        SessionUpdate::Plan(vec![PlanItem {
            content: "Review exported API".into(),
            status: "completed".into(),
        }]),
        SessionUpdate::AgentMessageChunk("Summary: lib.rs exports demo().".into()),
        SessionUpdate::UserMessageChunk {
            sent_at_ms: None,
            text: "Run smoke check".into(),
            images: Vec::new(),
        },
        SessionUpdate::ToolCall {
            call_id: "hist_t2".into(),
            name: "run_command".into(),
            title: "cargo check".into(),
            kind: "execute".into(),
            status: "completed".into(),
            raw_input: None,
            output: Some("ok".into()),
            diffs: Vec::new(),
            images: Vec::new(),
        },
    ];
    for update in replay {
        app.handle_acp_event(AcpEvent::Update {
            session_id: "sess-hist-1".into(),
            update,
        });
    }
    app.handle_acp_event(AcpEvent::SessionReady {
        session_id: "sess-hist-1".into(),
        config_options: Vec::new(),
        modes: Vec::new(),
        current_mode: None,
        current_model_name: None,
        tier: None,
        is_load: true,
    });

    // 2. 第 1 轮已完成最终答复应自动收起（英文 Semantic 文案），第 2 轮无最终正文保持展开可见
    let folds = app.transcript.active_turn_folds();
    assert_eq!(
        folds.len(),
        1,
        "only completed turn with final assistant body should fold"
    );
    assert!(folds[0].collapsed);
    let plan_entry_id = app.transcript.latest_plan_entry_id.expect("plan entry id");

    let view = render_text(&mut app, 130, 36);
    assert!(
        view.contains("Collapsed process")
            && view.contains("1 thought")
            && view.contains("1 tool")
            && view.contains("1 plan")
            && view.contains("Summary: lib.rs exports demo().")
            && view.contains("cargo check"),
        "replayed session should render English collapsed process bar and preserve incomplete turn:\n{view}"
    );
    assert!(
        !view.contains("Reading lib.rs first"),
        "folded historical thought should stay hidden before expanding:\n{view}"
    );

    // 3. 模拟点击侧栏任务条目跳转：自动展开所属折叠回合，使被隐藏条目立即可见
    assert!(app.transcript.set_entry_expanded(plan_entry_id, true));
    assert!(
        !app.transcript.is_turn_fold_collapsed(folds[0].anchor_id),
        "expanding an entry inside a collapsed turn must auto-expand its turn fold"
    );
    let expanded = render_text(&mut app, 130, 36);
    assert!(
        expanded.contains("Process")
            && expanded.contains("Collapse process")
            && expanded.contains("Review exported API"),
        "auto-expanded turn must show plan detail and semantic collapse controls:\n{expanded}"
    );
}
