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
    for width in [1, 2, 5, 17, 40] {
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
            assert!(row.spans.iter().map(|s| s.width()).sum::<usize>() <= usize::from(width));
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
