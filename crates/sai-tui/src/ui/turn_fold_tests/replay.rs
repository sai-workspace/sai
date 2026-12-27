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

/// 【后台任务】【历史界面】验证原工具卡、嵌套命令、输入历史与异步回复的实际折叠效果，无参数和返回值。
#[test]
fn background_replay_keeps_results_in_tool_cards_and_only_real_user_turns() {
    use crate::kernel::ai::{AssistantMessage, ContentBlock, LlmMessage, WireApi};
    use crate::kernel::session::{SessionEntryKind, SessionTree};
    use crate::transcript::EntryKind;
    use serde_json::json;

    // 1. 【后台任务】【旧版记录】同一轮保存普通命令与父脚本，脚本内的后台命令没有独立启动记录
    let mut tree = SessionTree::new("/tmp/sai-replay-bg".into(), None);
    let text = |s: &str| ContentBlock::Text { text: s.into() };
    let user = |s: &str| SessionEntryKind::Message {
        message: LlmMessage::User {
            content: vec![text(s)],
            timestamp: 1,
        },
    };
    let assistant = |content| SessionEntryKind::Message {
        message: LlmMessage::Assistant(AssistantMessage {
            content,
            api: WireApi::OpenAiCompletions,
            provider: "test".into(),
            model: "test".into(),
            usage: Default::default(),
            stop_reason: Default::default(),
            error_message: None,
            timestamp: 1,
        }),
    };
    tree.append(user("Check both builds"));
    tree.append(assistant(vec![
        ContentBlock::ToolCall {
            id: "direct".into(),
            name: "bash".into(),
            arguments: json!({"command":"cargo check"}),
            raw_arguments: None,
        },
        ContentBlock::ToolCall {
            id: "script".into(),
            name: "exec".into(),
            arguments: json!({"code":"await tools.bash({command: 'cargo test'})"}),
            raw_arguments: None,
        },
    ]));
    for (id, name, output) in [
        (
            "direct",
            "bash",
            "Command is running in the background (task_id: `bg-1`).",
        ),
        (
            "script",
            "exec",
            "Script completed\nOutput:\nCommand is running in the background (task_id: `bg-2`).",
        ),
    ] {
        tree.append(SessionEntryKind::Message {
            message: LlmMessage::ToolResult {
                tool_call_id: id.into(),
                tool_name: name.into(),
                content: vec![text(output)],
                is_error: false,
                timestamp: 2,
            },
        });
    }
    tree.append(assistant(vec![text("Builds started")]));
    tree.append(SessionEntryKind::TurnMetrics {
        metrics: Default::default(),
    });
    tree.append(user("[后台任务完成通知]\n- task_id: bg-2\n- 状态: failed (exit 101)\n- 耗时: 1.0s\n- 命令: cargo test\n- 完整日志: /tmp/test.log\n\n最近输出：\nFAILED_CASE_42\n\n请基于上述后台任务结果继续推进或简洁向用户汇报。"));
    tree.append(user("[后台任务完成通知]\n- task_id: bg-1\n- 状态: completed (exit 0)\n- 耗时: 2.1s\n- 命令: cargo check\n\n最近输出：\nCHECK_OK_42\n\n请基于上述后台任务结果继续推进或简洁向用户汇报。"));
    tree.append(assistant(vec![text("Checks passed, tests failed")]));
    tree.append(SessionEntryKind::TurnMetrics {
        metrics: Default::default(),
    });

    // 2. 【后台任务】【会话恢复】通过正常事件入口回放，保留两条真实回复和一条用户输入
    theme::init(ThemePreset::MiyuLavender, true);
    let mut app = App::new(None, tree.header.cwd.clone(), None, true, false);
    app.tool_labels = ToolLabelStyle::Semantic;
    app.connecting = true;
    app.pending_resume = Some(tree.header.id.clone());
    for update in tree.replay_updates() {
        app.handle_acp_event(AcpEvent::Update {
            session_id: tree.header.id.clone(),
            update,
        });
    }
    app.handle_acp_event(AcpEvent::SessionReady {
        session_id: tree.header.id,
        config_options: Vec::new(),
        modes: Vec::new(),
        current_mode: None,
        current_model_name: None,
        tier: None,
        is_load: true,
    });
    let prompts = app.transcript.user_prompts(10);
    assert_eq!(prompts.len(), 1);
    assert_eq!(prompts[0].1, "Check both builds");
    let tools: Vec<_> = app
        .transcript
        .entries
        .iter()
        .filter_map(|e| match &e.kind {
            EntryKind::Tool { name, status, .. } => Some((e.id, name.as_str(), status.as_str())),
            _ => None,
        })
        .collect();
    assert_eq!(
        tools.iter().map(|&(_, n, s)| (n, s)).collect::<Vec<_>>(),
        [
            ("run_command", "completed"),
            ("exec", "completed"),
            ("run_command", "failed")
        ]
    );
    let ids = [tools[0].0, tools[2].0];
    let view = render_text(&mut app, 132, 44);
    assert!(
        view.contains("Builds started") && view.contains("Checks passed, tests failed"),
        "{view}"
    );
    assert!(
        !view.contains("后台任务完成通知") && !view.contains("cargo check"),
        "{view}"
    );
    assert_eq!(app.transcript.active_turn_folds().len(), 2, "{view}");

    // 3. 【后台任务】【展开输出】打开各自的过程和工具详情，最终输出可见且未夹带内部唤醒指令
    for id in ids {
        assert!(app.transcript.set_entry_expanded(id, true));
    }
    let expanded = render_text(&mut app, 132, 50);
    for expected in [
        "cargo check",
        "CHECK_OK_42",
        "cargo test",
        "FAILED_CASE_42",
        "failed (exit 101)",
        "/tmp/test.log",
    ] {
        assert!(expanded.contains(expected), "{expected}\n{expanded}");
    }
    assert!(!expanded.contains("后台任务完成通知") && !expanded.contains("请基于上述"));
}

/// 【上下文压缩】【历史与分支】验证同一回合的压缩标记只在展开时显示，无参数和返回值。
#[test]
fn context_compaction_replays_only_inside_expanded_process() {
    use crate::kernel::ai::{AssistantMessage, ContentBlock, LlmMessage, WireApi};
    use crate::kernel::session::{SessionEntryKind, SessionTree};
    use crate::transcript::EntryKind;

    // 1. 【上下文压缩】【构造分支】压缩前后都保留可展开的工具和助手正文
    let mut tree = SessionTree::new("/tmp/sai-divider".into(), None);
    let part = |id: &str, text: &str| SessionEntryKind::Message {
        message: LlmMessage::Assistant(AssistantMessage {
            content: vec![
                ContentBlock::ToolCall {
                    id: id.into(),
                    name: "bash".into(),
                    arguments: serde_json::json!({"command": format!("echo {id}")}),
                    raw_arguments: None,
                },
                ContentBlock::Text { text: text.into() },
            ],
            api: WireApi::OpenAiCompletions,
            provider: "test".into(),
            model: "test".into(),
            usage: Default::default(),
            stop_reason: Default::default(),
            error_message: None,
            timestamp: 1,
        }),
    };
    tree.append(SessionEntryKind::Message {
        message: LlmMessage::User {
            content: vec![ContentBlock::Text {
                text: "Check builds".into(),
            }],
            timestamp: 1,
        },
    });
    let first = tree.append(part("alpha", "Before checkpoint"));
    tree.append(SessionEntryKind::MicroCompact {
        folded_tool_results: [("alpha".into(), "folded".into())].into(),
        offloaded_image_entries: vec![],
        tokens_saved: 1024,
        reason: "idle".into(),
    });
    tree.append(SessionEntryKind::Compaction {
        summary: "private summary".into(),
        first_kept_entry_id: Some(first.id.clone()),
        tokens_before: 4096,
        read_files: vec![],
        modified_files: vec![],
        incremental: true,
        archived_from_id: None,
        archived_to_id: None,
        is_snip: false,
    });
    tree.append(part("beta", "Between checkpoints"));
    tree.append(SessionEntryKind::MicroCompact {
        folded_tool_results: [("beta".into(), "folded".into())].into(),
        offloaded_image_entries: vec![],
        tokens_saved: 512,
        reason: "idle".into(),
    });
    tree.append(part("gamma", "Final answer"));
    tree.append(SessionEntryKind::TurnMetrics {
        metrics: Default::default(),
    });

    // 2. 【上下文压缩】【回放绘制】已折叠和展开时，文字、顺序和用户历史均保持正确
    theme::init(ThemePreset::MiyuLavender, true);
    let mut app = App::new(None, tree.header.cwd.clone(), None, true, false);
    app.tool_labels = ToolLabelStyle::Semantic;
    app.connecting = true;
    app.pending_resume = Some(tree.header.id.clone());
    for update in tree.replay_updates() {
        app.handle_acp_event(AcpEvent::Update {
            session_id: tree.header.id.clone(),
            update,
        });
    }
    app.handle_acp_event(AcpEvent::SessionReady {
        session_id: tree.header.id.clone(),
        config_options: vec![],
        modes: vec![],
        current_mode: None,
        current_model_name: None,
        tier: None,
        is_load: true,
    });
    let view = render_text(&mut app, 110, 42);
    assert_eq!(view.matches("Collapsed process").count(), 1, "{view}");
    assert!(!view.contains("Context compacted"), "{view}");
    assert!(!view.contains("Between checkpoints"), "{view}");
    assert!(view.contains("Final answer") && !view.contains("private summary"));
    assert_eq!(app.transcript.user_prompts(10).len(), 1);
    let folds = app.transcript.active_turn_folds();
    assert_eq!(folds.len(), 1);
    let fold = folds[0];
    assert!(matches!(
        app.transcript.entries[fold.anchor_idx].kind,
        EntryKind::Assistant { .. }
    ));
    assert_eq!(app.last_hits.turn_fold_rows.len(), 1);
    let y = *app.last_hits.turn_fold_rows.keys().next().unwrap();
    let x = app.last_hits.body.x + 2;
    click_at(&mut app, x, y);

    let expanded = render_text(&mut app, 110, 42);
    let parts: Vec<_> = expanded.split("─ Context compacted ─").collect();
    assert_eq!(parts.len(), 3, "{expanded}");
    assert!(parts[0].contains("Before checkpoint") && parts[0].contains("alpha"));
    assert!(parts[1].contains("Between checkpoints") && parts[1].contains("beta"));
    assert!(parts[2].contains("Final answer") && parts[2].contains("gamma"));
    assert!(!expanded.contains("private summary"));

    let y = *app.last_hits.turn_fold_rows.keys().max().unwrap();
    click_at(&mut app, x, y);
    assert_eq!(render_text(&mut app, 110, 42), view);
    // 3. 【上下文压缩】【分支导航】切回旧节点时不会显示另一分支的分割线
    tree.navigate_to(&first.id).unwrap();
    assert!(
        !tree
            .replay_updates()
            .iter()
            .any(|u| matches!(u, SessionUpdate::ContextCompacted))
    );
}

/// 【上下文压缩】【实时折叠】验证独立压缩标记不增加空白行或空过程控件，无参数和返回值。
#[test]
fn context_compaction_without_a_process_preserves_body_layout() {
    use crate::ui::rows::{MdCache, build_body};

    let body = |with_markers| {
        let mut transcript = crate::transcript::Transcript::new();
        if with_markers {
            transcript.push_context_compaction();
        }
        transcript.push_user("Check builds".into(), vec![]);
        if with_markers {
            transcript.push_context_compaction();
        }
        transcript.append_assistant("Final answer");
        if with_markers {
            transcript.push_context_compaction();
        }
        transcript.begin_turn();
        transcript.apply_turn_metrics(crate::acp::TurnMetrics {
            finished_at_ms: 1_700_000_000_000,
            ..Default::default()
        });
        transcript.finish_turn("test", "end_turn", None);
        transcript.collapse_completed_turns();
        assert!(transcript.active_turn_folds().is_empty());
        build_body(
            &transcript,
            &[],
            80,
            false,
            0,
            ToolLabelStyle::Semantic,
            &mut MdCache::new(),
        )
        .rows
        .into_iter()
        .map(|row| {
            row.spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
    };
    assert_eq!(body(true), body(false));
}

/// 【上下文压缩】【并行会话】验证用量变化不触发分割线，后台压缩不会串入前台，无参数和返回值。
#[test]
fn context_compaction_respects_parallel_session_routing() {
    use crate::transcript::EntryKind;
    let mut app = App::new(None, "/tmp/sai-divider".into(), None, true, false);
    app.connecting = false;
    app.transcript.session_id = Some("build".into());
    app.transcript.push_user("build".into(), vec![]);
    app.park_foreground_session(true);
    app.transcript.session_id = Some("test".into());
    for used in [8000, 2000] {
        app.handle_acp_event(AcpEvent::Update {
            session_id: "test".into(),
            update: SessionUpdate::Usage { used, size: 9000 },
        });
    }
    app.handle_acp_event(AcpEvent::Update {
        session_id: "build".into(),
        update: SessionUpdate::ContextCompacted,
    });
    assert!(app.transcript.entries.is_empty());
    assert!(matches!(
        app.parallel_sessions["build"]
            .transcript
            .entries
            .last()
            .unwrap()
            .kind,
        EntryKind::ContextCompacted
    ));
}
