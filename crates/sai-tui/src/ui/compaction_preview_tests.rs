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

/// 【上下文压缩】【点击标题】按 app 上一帧记录的条目 id 触发完整左键点击，无返回值。
fn click_header(app: &mut App, id: u64) {
    use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
    let row = app
        .last_hits
        .body_rows
        .iter()
        .find(|(_, entry, clickable, _)| *entry == id && *clickable)
        .unwrap()
        .0;
    for kind in [
        MouseEventKind::Down(MouseButton::Left),
        MouseEventKind::Up(MouseButton::Left),
    ] {
        app.handle_mouse(MouseEvent {
            kind,
            column: app.last_hits.body.x + 1,
            row,
            modifiers: KeyModifiers::NONE,
        });
    }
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
    let id = app.transcript.entries.last().unwrap().id;
    assert!(
        app.last_hits
            .body_rows
            .iter()
            .any(|(_, eid, toggle, _)| *eid == id && *toggle),
        "最终摘要缺少折叠入口"
    );
    // 1. 【上下文压缩】【成功输出】单独排版不触发折叠，最终正文提交后才需要重绘
    assert!(app.transcript.compaction_pending(id));
    assert!(screen(&mut app).contains("Build passed"));
    assert!(app.frame_presented());
    let collapsed = screen(&mut app);
    assert!(
        collapsed.contains("Context compacted ▸") && !collapsed.contains("Build passed"),
        "{collapsed}"
    );
    assert!(!app.frame_presented());
    // 2. 【上下文压缩】【手动操作】真实点击重新展开，后续提交帧不会重复收起
    click_header(&mut app, id);
    assert!(screen(&mut app).contains("Build passed"));
    assert!(!app.frame_presented());
    assert!(screen(&mut app).contains("Build passed"));
    click_header(&mut app, id);
    assert!(!screen(&mut app).contains("Build passed"));
    app.transcript.toggle_all_details(true);
    assert!(screen(&mut app).contains("Build passed"));
    app.transcript.toggle_all_details(false);
    assert!(!screen(&mut app).contains("Build passed"));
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
    assert!(!app.frame_presented());
    let fold = app.transcript.active_turn_folds()[0];
    assert!(app.transcript.toggle_turn_fold(fold.anchor_id));
    let expanded = screen(&mut app);
    assert!(expanded.contains("Context compacted") && expanded.contains("Final answer"));
    assert_eq!(expanded.matches("Verified tail").count(), 1);
    assert!(app.frame_presented());
    assert!(!screen(&mut app).contains("Verified tail"));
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
    send(&mut app, "main", 2, Progress::ManualCommitted);
    send(&mut app, "main", 2, Progress::Text("stale".into()));
    assert_eq!(app.transcript.compaction_preview(), Some("**Review**"));
    assert!(screen(&mut app).contains("Review"), "回执到达前预览消失");
    app.handle_acp_event(AcpEvent::Update {
        session_id: "main".into(),
        update: SessionUpdate::AgentMessageChunk("Done\n\n**Review**".into()),
    });
    app.transcript.finish_turn("mock", "end_turn", None);
    let reply = screen(&mut app);
    assert!(reply.contains("Done"));
    let id = app.transcript.entries.last().unwrap().id;
    assert!(
        app.last_hits
            .body_rows
            .iter()
            .any(|(_, eid, toggle, _)| *eid == id && *toggle),
        "手动压缩回执缺少折叠入口"
    );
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
    let original = app.transcript.full_conversation_markdown();
    assert!(app.frame_presented());
    let collapsed = screen(&mut app);
    assert!(
        collapsed.contains("Done ▸") && !collapsed.contains("Review"),
        "{collapsed}"
    );
    assert_eq!(app.transcript.full_conversation_markdown(), original);
    assert_eq!(
        app.transcript.nth_assistant_text(1),
        Some("Done\n\n**Review**")
    );
    click_header(&mut app, id);
    assert_eq!(screen(&mut app).matches("Review").count(), 1);
    assert!(!app.frame_presented());
}

/// 【上下文压缩】【失败回退】无参数，验证自动摘要失败后即使裁剪成功，也不折叠后续多段回复，无返回值。
#[test]
fn compaction_preview_never_folds_a_normal_reply_after_fallback() {
    let mut app = app();
    send(&mut app, "main", 1, Progress::Started);
    send(&mut app, "main", 1, Progress::Text("rejected".into()));
    app.transcript.push_context_compaction();
    send(&mut app, "main", 1, Progress::Finished);
    app.transcript
        .append_assistant("Answer\n\nNormal paragraph");
    app.transcript.finish_turn("mock", "end_turn", None);
    let view = screen(&mut app);
    assert!(!view.contains("rejected") && view.contains("Normal paragraph"));
    assert!(!app.frame_presented(), "普通回复不应触发压缩折叠");
    assert!(screen(&mut app).contains("Normal paragraph"));
}

/// 【上下文压缩】【回执行高】无参数，验证摘要末行排除统计信息，吸顶范围仍覆盖完整条目，无返回值。
#[test]
fn compaction_preview_tracks_the_body_tail_before_turn_statistics() {
    let mut app = app();
    send(&mut app, "main", 1, Progress::Started);
    app.transcript.push_context_compaction();
    send(&mut app, "main", 1, Progress::ManualCommitted);
    let reply = format!("Done\n\n{}\nSummary tail", "- step\n".repeat(15));
    app.transcript.append_assistant(&reply);
    app.transcript.finish_turn("mock", "end_turn", None);
    let body = build_body(
        &app.transcript,
        &[],
        80,
        false,
        0,
        app.tool_labels,
        &mut MdCache::new(),
    );
    let id = app.transcript.entries.last().unwrap().id;
    let tail = body.rows.len() - 3;
    assert_eq!(body.compaction_ends, [(id, tail)]);
    assert!(
        body.rows[tail]
            .spans
            .iter()
            .any(|span| span.content.contains("Summary tail"))
    );
    assert_eq!(body.sticky_folds.last().unwrap().end_row, body.rows.len());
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

/// 【上下文压缩】【动态标题】无参数，验证压缩等待和重试共用工具动画，正文不受批量折叠影响，无返回值。
#[test]
fn compaction_preview_reuses_tool_motion_while_expanded() {
    let mut app = app();
    send(&mut app, "main", 1, Progress::Started);
    send(&mut app, "main", 1, Progress::Text("**streaming**".into()));
    app.transcript.toggle_all_details(false);
    let mut cache = MdCache::new();
    for ms in [0, 64, 320, 544] {
        if ms == 320 {
            send(&mut app, "main", 2, Progress::Started);
        }
        let body = build_body(
            &app.transcript,
            &[],
            80,
            false,
            ms,
            app.tool_labels,
            &mut cache,
        );
        let indicator = super::motion::tool_indicator(ms);
        let leading = &body.rows[0].spans[0];
        assert_eq!(leading.content.trim(), indicator.glyph);
        assert_eq!(leading.style, indicator.style);
        assert!(screen(&mut app).contains("streaming"));
    }
}

/// 【上下文压缩】【最终帧】无参数，验证长预览吸顶，翻阅上文、打开用量页和弹窗时不提前收起，无返回值。
#[test]
fn compaction_preview_waits_for_visible_tail_and_successful_frame() {
    use crate::usage::tests::render_screen;
    use crossterm::event::KeyCode;
    let mut app = app();
    app.primary_host.builtin_launch.sessions_dir =
        Some(std::env::temp_dir().join(sai_core::kernel::session::generate_session_id()));
    app.transcript.push_user("Test long summary".into(), vec![]);
    send(&mut app, "main", 1, Progress::Started);
    let text = format!("{}\n**last line**", "- summary item\n".repeat(60));
    send(&mut app, "main", 1, Progress::Text(text.clone()));
    assert!(app.compaction_animating() && !app.is_generating());
    let live = render_screen(&mut app, 60, 18);
    assert!(
        live.contains("Compacting context") && live.contains("last line"),
        "{live}"
    );
    assert!(!app.frame_presented());
    // 1. 【上下文压缩】【切换页面】统计页接收后台完成事件，不提交对话的显示状态
    app.submit_text("/stats".into());
    assert!(!app.compaction_animating());
    app.transcript.push_context_compaction();
    send(&mut app, "main", 1, Progress::Committed(text));
    let id = app.transcript.entries.last().unwrap().id;
    assert!(screen(&mut app).contains("Usage statistics"));
    assert!(!app.frame_presented());
    app.handle_key(KeyCode::Esc.into());
    app.submit_text("/status".into());
    screen(&mut app);
    assert!(!app.frame_presented());
    app.handle_key(KeyCode::Esc.into());
    // 2. 【上下文压缩】【末行可见】翻阅开头时尚未显示末行，回到底部并提交完成帧后再折叠
    app.auto_follow = false;
    app.scroll = 0;
    let start = render_screen(&mut app, 60, 18);
    assert!(
        start.contains("Context compacted") && !start.contains("last line"),
        "{start}"
    );
    assert!(!app.frame_presented() && app.transcript.compaction_pending(id));
    app.auto_follow = true;
    let end = render_screen(&mut app, 60, 18);
    assert!(end.contains("last line"), "{end}");
    assert!(app.frame_presented());
    assert!(render_screen(&mut app, 60, 18).contains("Context compacted ▸"));
    assert!(!app.frame_presented());
}

/// 【上下文压缩】【后台隔离】无参数，验证后台完成不会折叠前台的同编号消息，切回会话后才提交，无返回值。
#[test]
fn compaction_preview_folds_only_the_rendered_session() {
    let mut app = app();
    send(&mut app, "main", 1, Progress::Started);
    app.park_foreground_session(true);
    app.transcript.session_id = Some("other".into());
    app.transcript.append_assistant("Normal\n\nvisible");
    app.handle_acp_event(AcpEvent::Update {
        session_id: "main".into(),
        update: SessionUpdate::ContextCompacted,
    });
    send(
        &mut app,
        "main",
        1,
        Progress::Committed("Background result".into()),
    );
    assert!(screen(&mut app).contains("visible"));
    assert!(!app.frame_presented());
    assert_eq!(app.transcript.compaction_expanded(1), None);
    app.switch_or_load_session("main".into());
    assert!(screen(&mut app).contains("Background result"));
    assert!(app.frame_presented());
    assert!(!screen(&mut app).contains("Background result"));
}

/// 【上下文压缩】【终端提交】无参数，模拟同步输出最后一次刷新失败，验证失败帧不触发折叠，成功帧只触发一次。
#[cfg(unix)]
#[test]
fn compaction_preview_folds_after_synchronized_output_succeeds() {
    use ratatui::{TerminalOptions, Viewport, backend::CrosstermBackend, layout::Rect};
    use std::io::{self, Write};

    struct Output(Vec<u8>);

    impl Write for Output {
        /// 【上下文压缩】【记录输出】把本次写入的 bytes 追加到内存，返回写入的字节数。
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.write(bytes)
        }

        /// 【上下文压缩】【模拟失败】无参数，只在收到结束同步更新指令时返回写入错误。
        fn flush(&mut self) -> io::Result<()> {
            if self.0.ends_with(b"\x1b[?2026l") {
                return Err(io::Error::other("sync flush failed"));
            }
            Ok(())
        }
    }

    let mut app = app();
    send(&mut app, "main", 1, Progress::Started);
    app.transcript.push_context_compaction();
    send(&mut app, "main", 1, Progress::Committed("finaltail".into()));
    let id = app.transcript.entries.last().unwrap().id;
    let viewport = Viewport::Fixed(Rect::new(0, 0, 80, 24));
    let mut presenter = crate::term_image::TerminalImagePresenter::new();

    // 1. 【上下文压缩】【失败帧】正文已经输出，最后一次刷新返回错误时仍保留展开状态
    let mut buffer = Output(Vec::new());
    let mut broken = Terminal::with_options(
        CrosstermBackend::new(&mut buffer),
        TerminalOptions {
            viewport: viewport.clone(),
        },
    )
    .unwrap();
    let error = crate::draw_frame(&mut broken, &mut app, &mut presenter).unwrap_err();
    drop(broken);
    assert_eq!(error.to_string(), "sync flush failed");
    assert!(String::from_utf8_lossy(&buffer.0).contains("finaltail"));
    assert!(app.transcript.compaction_pending(id));

    // 2. 【上下文压缩】【成功帧】完整输出后请求重绘，下一帧只保留折叠标题
    let mut terminal = Terminal::with_options(
        CrosstermBackend::new(Vec::new()),
        TerminalOptions { viewport },
    )
    .unwrap();
    assert!(crate::draw_frame(&mut terminal, &mut app, &mut presenter).unwrap());
    assert_eq!(app.transcript.compaction_expanded(id), Some(false));
    assert!(!crate::draw_frame(&mut terminal, &mut app, &mut presenter).unwrap());
    assert!(!screen(&mut app).contains("finaltail"));
}
