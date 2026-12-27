//! 【上下文压缩】【终端预览】验证候选替换、临时行和并行会话隔离。

use ratatui::{Terminal, backend::TestBackend};

use crate::acp::{AcpEvent, CompactionProgress as Progress, SessionUpdate};
use crate::app::App;
use crate::theme::{self, ThemePreset};

use super::rows::{MdCache, RowAction, ToolLabelStyle, build_body};

/// 创建已连接到主会话的终端应用，返回独立应用状态。
fn app() -> App {
    theme::init(ThemePreset::MiyuLavender, true);
    let mut app = App::new(None, "/tmp/sai-preview".into(), None, true, false);
    app.connecting = false;
    app.tool_labels = ToolLabelStyle::Semantic;
    app.transcript.session_id = Some("main".into());
    app
}

/// 将编号 id 的候选进度 progress 投递给 app 中的 sid 会话，无返回值。
fn send(app: &mut App, sid: &str, id: u64, progress: Progress) {
    app.handle_acp_event(AcpEvent::Update {
        session_id: sid.into(),
        update: SessionUpdate::CompactionProgress { id, progress },
    });
}

/// 绘制 app 并返回终端缓冲区的可见内容。
fn screen(app: &mut App) -> String {
    let mut terminal = Terminal::new(TestBackend::new(110, 34)).unwrap();
    terminal.draw(|frame| app.render(frame)).unwrap();
    terminal
        .backend()
        .buffer()
        .content
        .iter()
        .map(|cell| cell.symbol())
        .collect()
}

/// 【上下文压缩】【流式渲染】无参数，检查跨增量的 Markdown 标记能在预览期间渲染，无返回值。
#[test]
fn compaction_preview_renders_split_markdown() {
    let mut app = app();
    send(&mut app, "main", 1, Progress::Started);
    send(
        &mut app,
        "main",
        1,
        Progress::Text("## Build\n\n**Res".into()),
    );
    assert!(screen(&mut app).contains("Build"));
    send(&mut app, "main", 1, Progress::Text("ult** `ok`".into()));
    let view = screen(&mut app);
    assert!(view.contains("Result") && view.contains("ok"));
    assert!(
        !view.contains("**Result**") && !view.contains("`ok`"),
        "{view}"
    );
}

/// 【上下文压缩】【末段绘制】无参数，验证同一帧收到末段与成功事件时，仍能读到完整摘要，无返回值。
#[test]
fn compaction_preview_retains_final_chunk_through_commit() {
    let mut app = app();
    app.transcript.push_user("Check build".into(), vec![]);
    app.transcript.begin_turn();
    send(&mut app, "main", 1, Progress::Started);
    send(&mut app, "main", 1, Progress::Text("Build".into()));
    assert!(screen(&mut app).contains("Build"));
    send(&mut app, "main", 1, Progress::Text(" passed".into()));
    app.handle_acp_event(AcpEvent::Update {
        session_id: "main".into(),
        update: SessionUpdate::ContextCompacted,
    });
    send(
        &mut app,
        "main",
        1,
        Progress::Committed("Build passed".into()),
    );
    let view = screen(&mut app);
    assert!(view.contains("Build passed"), "{view}");
    assert!(!view.contains("Compacting context"));
}

/// 【上下文压缩】【自动提交】无参数，验证末段未通过增量送达、快速续答和重新展开时都能看到最终正文，无返回值。
#[test]
fn compaction_preview_uses_accepted_body_and_follows_turn_fold() {
    let mut app = app();
    app.transcript.push_user("Check build".into(), vec![]);
    app.transcript.begin_turn();
    send(&mut app, "main", 1, Progress::Started);
    send(&mut app, "main", 1, Progress::Text("Draft".into()));
    send(&mut app, "main", 2, Progress::Started);
    app.handle_acp_event(AcpEvent::Update {
        session_id: "main".into(),
        update: SessionUpdate::ContextCompacted,
    });
    send(&mut app, "main", 1, Progress::Committed("stale".into()));
    assert!(screen(&mut app).contains("Draft"));
    send(
        &mut app,
        "main",
        2,
        Progress::Committed("## Build\n\n**Verified** `tail`".into()),
    );
    send(&mut app, "main", 2, Progress::Committed("duplicate".into()));
    assert!(app.transcript.turn_first_token.is_none());
    assert_eq!(app.transcript.compaction_preview(), None);
    assert_eq!(app.transcript.last_turn_final_assistant_text(), None);
    assert!(
        !app.transcript
            .full_conversation_markdown()
            .contains("Verified")
    );

    // 1. 【上下文压缩】【自动续答】最终回复和压缩挤在同一帧时，已折叠过程仍有可展开的入口
    app.transcript.append_assistant("Final answer");
    app.transcript.finish_turn("mock", "end_turn", None);
    let collapsed = screen(&mut app);
    assert!(collapsed.contains("Collapsed process") && collapsed.contains("Final answer"));
    assert!(!collapsed.contains("Context compacted") && !collapsed.contains("Verified"));
    let fold = app.transcript.active_turn_folds()[0];
    assert!(app.transcript.toggle_turn_fold(fold.anchor_id));
    let expanded = screen(&mut app);
    assert!(expanded.contains("Context compacted") && expanded.contains("Final answer"));
    assert_eq!(expanded.matches("Verified tail").count(), 1);
    for absent in ["Draft", "stale", "duplicate", "**Verified**", "`tail`"] {
        assert!(!expanded.contains(absent));
    }
    assert!(app.transcript.toggle_turn_fold(fold.anchor_id));
    assert_eq!(screen(&mut app), collapsed);
}

/// 【上下文压缩】【手动回执】无参数，验证手动回执只展示一次，取消的草稿不会被后续微压缩复用，无返回值。
#[test]
fn compaction_preview_manual_reply_and_cancel_never_duplicate_a_summary() {
    let mut app = app();
    app.transcript.push_user("/compact".into(), vec![]);
    send(&mut app, "main", 1, Progress::Started);
    send(&mut app, "main", 1, Progress::Text("discard me".into()));
    send(&mut app, "main", 1, Progress::Finished);
    app.transcript.push_context_compaction();
    send(&mut app, "main", 1, Progress::Committed("stale".into()));
    send(&mut app, "main", 2, Progress::Started);
    send(&mut app, "main", 2, Progress::Text("**Review**".into()));
    app.transcript.push_context_compaction();
    assert!(screen(&mut app).contains("Review"));
    send(&mut app, "main", 2, Progress::Finished);
    app.handle_acp_event(AcpEvent::Update {
        session_id: "main".into(),
        update: SessionUpdate::AgentMessageChunk("Done\n\n**Review**".into()),
    });
    let reply = screen(&mut app);
    assert!(reply.contains("Done"));
    assert_eq!(reply.matches("Review").count(), 1);
    for absent in [
        "Compacting context",
        "Context compacted",
        "discard me",
        "stale",
        "**Review**",
    ] {
        assert!(!reply.contains(absent));
    }
}

/// 验证等待、首段、重试和结束均不会写入时间线或修改首字时间。
#[test]
fn compaction_preview_is_transient_and_resets_for_each_attempt() {
    let mut app = app();
    let original = screen(&mut app);
    send(&mut app, "main", 1, Progress::Started);
    assert!(screen(&mut app).contains("Compacting context"));
    send(&mut app, "main", 1, Progress::Text("partial".into()));
    send(&mut app, "main", 1, Progress::Text(" result".into()));
    assert!(screen(&mut app).contains("partial result"));
    assert!(!app.busy && app.async_turn_last_event.is_none());
    assert!(app.transcript.turn_started.is_none());
    assert!(app.transcript.entries.is_empty());

    send(&mut app, "main", 2, Progress::Started);
    let retry = screen(&mut app);
    assert!(retry.contains("Retrying compaction") && retry.contains("partial result"));
    send(&mut app, "main", 1, Progress::Text("late".into()));
    send(&mut app, "main", 1, Progress::Finished);
    send(&mut app, "main", 2, Progress::Text("retry".into()));
    assert_eq!(app.transcript.compaction_preview(), Some("retry"));
    send(&mut app, "main", 2, Progress::Finished);
    send(&mut app, "main", 2, Progress::Text("late".into()));
    assert_eq!(app.transcript.compaction_preview(), None);
    assert_eq!(screen(&mut app), original);

    app.transcript.begin_turn();
    let start = app.transcript.turn_started;
    send(&mut app, "main", 3, Progress::Started);
    send(&mut app, "main", 3, Progress::Text("automatic".into()));
    assert_eq!(app.transcript.turn_started, start);
    assert!(app.transcript.turn_first_token.is_none());
    app.transcript.clear();
    send(&mut app, "main", 3, Progress::Text("late".into()));
    assert_eq!(app.transcript.compaction_preview(), None);
}

/// 验证极窄列和混合字素下的临时行无历史定位、复制、链接或点击操作。
#[test]
fn compaction_preview_rows_fit_and_are_decorative() {
    let mut app = app();
    send(&mut app, "main", 1, Progress::Started);
    send(
        &mut app,
        "main",
        1,
        Progress::Text("测试e\u{301}\t片段\n\x1b[31mhttps://example.org".into()),
    );
    for width in 1..=40 {
        let body = build_body(
            &app.transcript,
            &[],
            width,
            false,
            0,
            app.tool_labels,
            &mut MdCache::new(),
        );
        assert!(body.entry_starts.is_empty() && body.previews.is_empty());
        assert!(body.rows.len() >= 3);
        for row in body.rows {
            assert!(row.copy_meta.decorative);
            assert!(row.links.is_empty() && row.buttons.is_empty());
            assert_eq!(row.action, RowAction::None);
            assert!(
                row.spans.iter().map(|s| s.width()).sum::<usize>() <= usize::from(width),
                "width={width} spans={:?}",
                row.spans
            );
            assert!(
                row.spans
                    .iter()
                    .all(|s| !s.content.contains(char::is_control))
            );
        }
    }
}

/// 验证无会话、错误会话及后台更新不会串入前台，恢复会话后可继续原预览。
#[test]
fn compaction_preview_tracks_the_exact_session() {
    let mut app = app();
    app.park_foreground_session(true);
    send(&mut app, "unknown", 1, Progress::Started);
    assert_eq!(app.transcript.compaction_preview(), None);
    app.transcript.session_id = Some("other".into());
    send(&mut app, "", 2, Progress::Started);
    send(&mut app, "main", 3, Progress::Started);
    send(&mut app, "main", 3, Progress::Text("background".into()));
    assert_eq!(app.transcript.compaction_preview(), None);
    let slot = &app.parallel_sessions["main"];
    assert_eq!(slot.transcript.compaction_preview(), Some("background"));
    assert!(slot.transcript.entries.is_empty() && !slot.is_generating());
    app.switch_or_load_session("main".into());
    assert!(screen(&mut app).contains("background"));
    app.handle_acp_event(AcpEvent::Disconnected("connection lost".into()));
    send(&mut app, "main", 3, Progress::Text("late".into()));
    assert_eq!(app.transcript.compaction_preview(), None);
}
