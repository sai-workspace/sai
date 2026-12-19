//! 【划词复制】【软折行无损还原回归测试】覆盖代码块、正文、用户气泡、工具命令/输出、Diff、思考块、
//! 窄屏卡片表格以及临界列宽裁切与局部拖选场景，确保软折行既不丢空格也不误插空格。

use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use serde_json::json;

use crate::acp::{AcpEvent, SessionUpdate, ToolDiff};
use crate::app::App;
use crate::theme::{self, ThemePreset};
use crate::ui::TextSelection;

/// 构造用于划词复制端到端验证的轻量对话实例。
fn make_test_app() -> App {
    theme::init(ThemePreset::MiyuLavender, true);
    let mut app = App::new(None, "/tmp/sai-selection-test".into(), None, false, false);
    app.connecting = false;
    app.auto_follow = true;
    app
}

/// 在指定终端尺寸渲染整屏正文并返回框选整个正文区的复制结果。
fn render_and_copy_all_body(app: &mut App, width: u16, height: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|f| app.render(f)).unwrap();
    let bz = app.last_hits.body_text;
    let sel = TextSelection {
        anchor: (bz.x, bz.y),
        head: (bz.right().saturating_sub(1), bz.bottom().saturating_sub(1)),
        zone: bz,
    };
    app.last_hits.extract_selection(sel)
}

/// 【划词复制】【滚轮事件】向 app 的指定坐标发送 kind，要求交互触发重绘，无返回值。
fn mouse(app: &mut App, kind: MouseEventKind, column: u16, row: u16) {
    assert!(app.handle_mouse(MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    }));
}

/// 【划词复制】【跨屏拖选】无参数，验证滚轮移动正文时保留起点、拖动状态和屏外文本，无返回值。
#[test]
fn wheel_during_drag_preserves_anchor_and_offscreen_text() {
    let mut app = make_test_app();
    app.auto_follow = false;
    let lines: Vec<_> = (0..60).map(|i| format!("line {i:03}")).collect();
    app.transcript
        .append_assistant(&format!("```text\n{}\n```", lines.join("\n")));
    let mut terminal = Terminal::new(TestBackend::new(60, 20)).unwrap();
    terminal.draw(|f| app.render(f)).unwrap();
    let body = app.last_hits.body_text;
    let start = (body.y..body.bottom())
        .find(|&y| {
            app.last_hits
                .screen_snapshot
                .slice_row_text(y, body.x, body.right())
                .contains("line 001")
        })
        .unwrap();
    let x = body.x + app.last_hits.row_copy_meta[&start].content_left;
    let end = start + 2;
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), x, start);
    mouse(
        &mut app,
        MouseEventKind::Drag(MouseButton::Left),
        x + 7,
        end,
    );
    assert_eq!(
        app.last_hits.extract_selection(app.selection.unwrap()),
        lines[1..=3].join("\n")
    );

    // 1. 【划词复制】【滚动正文】起点滚出屏幕后，拖选终点仍跟随鼠标
    for _ in 0..6 {
        mouse(&mut app, MouseEventKind::ScrollDown, x + 7, end);
        terminal.draw(|f| app.render(f)).unwrap();
        assert!(app.selection.is_some(), "wheel cleared the selection");
        assert!(app.dragging, "wheel ended the drag");
    }
    assert_eq!(app.scroll, 18);
    assert_eq!(
        app.last_hits.extract_selection(app.selection.unwrap()),
        lines[1..=21].join("\n")
    );
    // 2. 【划词复制】【跨屏回滚】松开后两端同时离屏，仍能复制完整正文
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), x + 7, end);
    for _ in 0..3 {
        mouse(&mut app, MouseEventKind::ScrollUp, x, end);
    }
    terminal.draw(|f| app.render(f)).unwrap();
    assert_eq!(
        app.last_hits.extract_selection(app.selection.unwrap()),
        lines[1..=21].join("\n")
    );
    app.handle_key(crossterm::event::KeyEvent::new(
        crossterm::event::KeyCode::Char('c'),
        KeyModifiers::CONTROL,
    ));
    assert!(app.selection.is_none() && !app.should_quit);
}

/// 【划词复制】【独立滚动】无参数，验证侧栏滚动不移动正文选区，侧栏选区也能单独跨屏复制。
#[test]
fn sidebar_wheel_preserves_body_and_sidebar_selections() {
    let mut app = make_test_app();
    app.show_sidebar = true;
    app.recent_sessions = (0..12)
        .map(|i| crate::acp::SessionSummary {
            session_id: format!("selection-{i}"),
            cwd: app.cwd.clone(),
            title: format!("会话 {i}"),
            updated_at: String::new(),
            backend: String::new(),
            parent_session_id: None,
        })
        .collect();
    app.transcript.append_assistant("正文内容");
    let mut term = Terminal::new(TestBackend::new(130, 14)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let side = app.last_hits.sidebar.viewport.area;
    let body = app.last_hits.body_text;
    assert!(app.last_hits.sidebar.max_scroll > 0);
    mouse(
        &mut app,
        MouseEventKind::Down(MouseButton::Left),
        body.x,
        body.y,
    );
    mouse(
        &mut app,
        MouseEventKind::Drag(MouseButton::Left),
        body.x + 7,
        body.y,
    );
    mouse(&mut app, MouseEventKind::ScrollDown, side.x, side.y);
    term.draw(|f| app.render(f)).unwrap();
    assert_eq!(
        app.last_hits.extract_selection(app.selection.unwrap()),
        "正文内容"
    );
    mouse(&mut app, MouseEventKind::ScrollUp, side.x, side.y);
    term.draw(|f| app.render(f)).unwrap();
    let expected = app
        .last_hits
        .screen_snapshot
        .slice_row_text(side.y, side.x, side.right());
    assert!(!expected.trim().is_empty());
    mouse(
        &mut app,
        MouseEventKind::Down(MouseButton::Left),
        side.x,
        side.y,
    );
    mouse(
        &mut app,
        MouseEventKind::Drag(MouseButton::Left),
        side.right() - 1,
        side.y,
    );
    mouse(
        &mut app,
        MouseEventKind::ScrollDown,
        side.right() - 1,
        side.y,
    );
    term.draw(|f| app.render(f)).unwrap();
    let selected = app.last_hits.extract_selection(app.selection.unwrap());
    assert!(selected.starts_with(expected.trim_end()), "{selected:?}");
    assert!(!selected.contains("正文内容"));
}

/// 【划词复制】【松开后滚动】无参数，验证高亮随原文移动，离屏可复制，滚回后恢复，单击仍可取消。
#[test]
fn wheel_after_release_keeps_text_and_restores_highlight() {
    use ratatui::style::Modifier;

    let mut app = make_test_app();
    app.auto_follow = false;
    let lines: Vec<_> = (0..40).map(|i| format!("row {i:03}")).collect();
    app.transcript
        .append_assistant(&format!("```\n{}\n```", lines.join("\n")));
    let mut term = Terminal::new(TestBackend::new(70, 22)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let area = app.last_hits.body_text;
    let y = (area.y..area.bottom())
        .find(|&y| {
            app.last_hits
                .screen_snapshot
                .slice_row_text(y, area.x, area.right())
                .contains("row 004")
        })
        .unwrap();
    let x = area.x + app.last_hits.row_copy_meta[&y].content_left + 4;
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), x, y);
    mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), x + 2, y);
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), x + 2, y);

    // 1. 【划词复制】【离屏回滚】滚出视口时不高亮同一屏幕位置的新内容
    for offset in [3, 6, 9, 6, 3, 0] {
        let kind = if offset > app.scroll {
            MouseEventKind::ScrollDown
        } else {
            MouseEventKind::ScrollUp
        };
        mouse(&mut app, kind, x, y);
        term.draw(|f| app.render(f)).unwrap();
        assert!(!app.dragging);
        assert_eq!(app.scroll, offset);
        assert_eq!(
            app.last_hits.extract_selection(app.selection.unwrap()),
            "004"
        );
        for row in area.y..area.bottom() {
            assert_eq!(
                term.backend().buffer()[(x, row)]
                    .modifier
                    .contains(Modifier::REVERSED),
                usize::from(row) + offset == usize::from(y)
            );
        }
    }
    // 2. 【划词复制】【取消选区】单击时正常取消高亮
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), x, y);
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), x, y);
    assert!(app.selection.is_none());
}

/// 【划词复制】【反向拖选】无参数，按下后连续上滚，验证两端跨屏时保留宽字符和软折行空白。
#[test]
fn reverse_wheel_selection_joins_offscreen_wraps_and_cjk() {
    let mut app = make_test_app();
    let text = format!("开始 {}结束", "路径 /tmp/example  中文 ".repeat(56));
    app.transcript
        .append_assistant(&format!("```text\n{text}\n```"));
    let mut term = Terminal::new(TestBackend::new(50, 18)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let area = app.last_hits.body_text;
    assert!(app.scroll > app.last_hits.visible_body_rows);
    mouse(
        &mut app,
        MouseEventKind::Down(MouseButton::Left),
        area.right() - 1,
        area.bottom() - 1,
    );
    let release = crossterm::event::Event::Mouse(MouseEvent {
        kind: MouseEventKind::Up(MouseButton::Left),
        column: area.x,
        row: area.y,
        modifiers: KeyModifiers::NONE,
    });
    // 1. 【划词复制】【连续滚动】模拟同一批次内多条滚轮事件，松开前只重绘一次
    for _ in 0..app.scroll.div_ceil(3) {
        mouse(&mut app, MouseEventKind::ScrollUp, area.x, area.y);
    }
    assert!(app.needs_selection_frame(&release));
    term.draw(|f| app.render(f)).unwrap();
    assert!(!app.needs_selection_frame(&release));
    assert_eq!(
        app.last_hits.extract_selection(app.selection.unwrap()),
        text
    );
}

#[test]
fn shell_code_block_preserves_space_before_absolute_path_across_all_widths() {
    let expected = concat!(
        "adb root\n",
        "adb shell rm /mnt/scratch/overlay/system/upper/system_ext/priv-app/ZuiSystemUI/ZuiSystemUI.apk\n",
        "adb reboot",
    );
    let md = format!("```bash\n{expected}\n```\n");

    // 覆盖窄屏（多次折行+路径内折行）、中屏（恰好在 `rm ` 后折行）与宽屏（不折行）全部宽度
    for width in [36u16, 48, 60, 74, 88, 96, 120] {
        let mut app = make_test_app();
        app.transcript.append_assistant(&md);
        let copied = render_and_copy_all_body(&mut app, width, 24);
        assert_eq!(
            copied, expected,
            "bash code block copy must stay bit-for-bit identical at width={width}:\ngot: {copied:?}"
        );
    }
}

#[test]
fn shell_symbols_flags_pipes_multiple_spaces_and_cjk_preserve_exact_whitespace() {
    let lines = [
        "ls -la --color=auto /var/log/syslog",
        "echo $HOME | grep ~/.config && cat ./src/main.rs > /tmp/out 2>&1",
        "adb shell rm   /mnt/scratch/a   /mnt/scratch/b",
        "执行命令 adb shell rm /mnt/scratch/foo.apk 与 hello 世界",
        "中文全角空格测试　/mnt/scratch/bar.apk",
        "你好世界这是一段完全不含空格的超长中文连续文本用来验证软折行绝不会误插空格",
    ];
    let expected = lines.join("\n");
    let md = format!("```bash\n{expected}\n```\n");

    for width in [34u16, 46, 58, 72] {
        let mut app = make_test_app();
        app.transcript.append_assistant(&md);
        let copied = render_and_copy_all_body(&mut app, width, 40);
        assert_eq!(
            copied, expected,
            "symbols/multi-space/CJK soft-wrap must preserve exact whitespace at width={width}:\ngot: {copied:?}"
        );
    }
}

#[test]
fn hard_wrapped_long_tokens_hashes_and_urls_never_insert_spurious_spaces() {
    let hash = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    let url = "https://example.com/api/v1/deployments/abcdefghijklmnopqrstuvwxyz0123456789/ZuiSystemUI.apk";
    let expr = "foo.bar(alpha_beta_gamma_delta_epsilon_zeta)[0].unwrap_or_default()";
    let expected = format!("{hash}\n{url}\n{expr}");
    let md = format!("```\n{expected}\n```\n");

    for width in [28u16, 36, 44, 56] {
        let mut app = make_test_app();
        app.transcript.append_assistant(&md);
        let copied = render_and_copy_all_body(&mut app, width, 36);
        assert_eq!(
            copied, expected,
            "hard-wrapped tokens/URLs/expressions must not gain spurious spaces at width={width}:\ngot: {copied:?}"
        );
    }
}

#[test]
fn space_clipped_at_exact_viewport_right_boundary_is_still_restored() {
    // 精确构造空格落在 `body_text.width` 边界处的普通段落，验证即使屏幕缓冲裁掉边界空格仍能还原
    let mut probe = make_test_app();
    probe.transcript.append_assistant("probe");
    let mut probe_term = Terminal::new(TestBackend::new(40, 20)).unwrap();
    probe_term.draw(|f| probe.render(f)).unwrap();
    let room = usize::from(probe.last_hits.body_text.width);
    assert!(
        room >= 16,
        "chat view body_text width should be >= 16, got {room}"
    );

    let left = "a".repeat(room);
    let right = "/mnt/scratch/ZuiSystemUI.apk";
    let expected = format!("{left} {right}");
    let mut app = make_test_app();
    app.transcript.append_assistant(&expected);

    let copied = render_and_copy_all_body(&mut app, 40, 20);
    assert_eq!(
        copied, expected,
        "trailing space clipped at exact right edge of paragraph (room={room}) must be restored"
    );
}

#[test]
fn partial_selection_across_wrap_preserves_space_and_ignores_right_margin_start() {
    let mut app = make_test_app();
    let cmd = "adb shell rm /mnt/scratch/overlay/system/upper/system_ext/priv-app/ZuiSystemUI/ZuiSystemUI.apk";
    app.transcript
        .append_assistant(&format!("```bash\n{cmd}\n```\n"));

    let mut terminal = Terminal::new(TestBackend::new(66, 20)).unwrap();
    terminal.draw(|f| app.render(f)).unwrap();
    let bz = app.last_hits.body_text;

    // 1. 找到 `adb shell rm` 所在视觉行（紧随其后为软折行 `/mnt/scratch/...`）
    let row0 = (bz.y..bz.bottom())
        .find(|&y| {
            app.last_hits
                .screen_snapshot
                .slice_row_text(y, bz.x, bz.right())
                .contains("adb shell rm")
        })
        .expect("find wrapped command row 0");
    let row0_text = app
        .last_hits
        .screen_snapshot
        .slice_row_text(row0, bz.x, bz.right());
    let rm_col = bz.x + u16::try_from(row0_text.find("rm").expect("rm offset")).unwrap();
    let row1 = row0 + 1;
    let row1_meta = app.last_hits.row_copy_meta.get(&row1).expect("row1 meta");
    assert!(
        row1_meta.join_previous,
        "row1 must be a soft-wrap continuation"
    );

    // 2. 从 `rm` 起选拖到下一行 `/mnt/scratch`：必须保留 `rm` 与 `/mnt/scratch` 之间的空格
    let row1_start_col = bz.x + row1_meta.content_left;
    let partial_sel = TextSelection {
        anchor: (rm_col, row0),
        head: (row1_start_col + 11, row1),
        zone: bz,
    };
    assert_eq!(
        app.last_hits.extract_selection(partial_sel),
        "rm /mnt/scratch"
    );

    // 3. 从上一行右侧空白留白处拖选到下一行 `/mnt/scratch`：不得在开头多出孤立空格
    let margin_sel = TextSelection {
        anchor: (bz.right().saturating_sub(2), row0),
        head: (row1_start_col + 11, row1),
        zone: bz,
    };
    assert_eq!(app.last_hits.extract_selection(margin_sel), "/mnt/scratch");
}

#[test]
fn user_bubble_tool_command_output_diff_thought_and_stacked_table_copy_losslessly() {
    let long_cmd = "adb shell rm /mnt/scratch/overlay/system/upper/system_ext/priv-app/ZuiSystemUI/ZuiSystemUI.apk";

    // 1. 用户气泡软折行
    let mut app_user = make_test_app();
    app_user.transcript.push_user(long_cmd.into(), Vec::new());
    assert_eq!(render_and_copy_all_body(&mut app_user, 56, 20), long_cmd);

    // 2. 工具调用展开态（命令行与工具输出均保留软折行无损还原，不插入多余换行或丢失空格）
    let mut app_tool = make_test_app();
    app_tool.handle_acp_event(AcpEvent::Update {
        session_id: "sess-copy".into(),
        update: SessionUpdate::ToolCall {
            call_id: "call_rm".into(),
            name: "run_command".into(),
            title: long_cmd.into(),
            kind: "execute".into(),
            status: "completed".into(),
            raw_input: Some(json!({ "command": long_cmd })),
            output: Some(format!("removed {long_cmd}")),
            diffs: Vec::new(),
            images: Vec::new(),
        },
    });
    for entry in &mut app_tool.transcript.entries {
        if let crate::transcript::EntryKind::Tool { expanded, .. } = &mut entry.kind {
            *expanded = true;
        }
    }
    let copied_tool = render_and_copy_all_body(&mut app_tool, 60, 28);
    assert!(
        copied_tool.contains(long_cmd),
        "expanded tool command must join soft wraps without losing space:\n{copied_tool:?}"
    );
    assert!(
        copied_tool.contains(&format!("removed {long_cmd}")),
        "expanded tool output must join soft wraps without losing space:\n{copied_tool:?}"
    );

    // 3. Myers Diff 软折行
    let mut app_diff = make_test_app();
    app_diff.handle_acp_event(AcpEvent::Update {
        session_id: "sess-diff".into(),
        update: SessionUpdate::ToolCall {
            call_id: "call_diff".into(),
            name: "edit_file".into(),
            title: "scripts/clean.sh".into(),
            kind: "edit".into(),
            status: "completed".into(),
            raw_input: None,
            output: None,
            diffs: vec![ToolDiff {
                path: "scripts/clean.sh".into(),
                old_text: "adb root\n".into(),
                new_text: format!("adb root\n{long_cmd}\n"),
            }],
            images: Vec::new(),
        },
    });
    for entry in &mut app_diff.transcript.entries {
        if let crate::transcript::EntryKind::Tool { expanded, .. } = &mut entry.kind {
            *expanded = true;
        }
    }
    let copied_diff = render_and_copy_all_body(&mut app_diff, 60, 28);
    assert!(
        copied_diff.contains(long_cmd),
        "diff line soft wrap must preserve space before path:\n{copied_diff:?}"
    );

    // 4. 思考块展开态软折行
    let mut app_thought = make_test_app();
    app_thought.transcript.append_thought(long_cmd);
    for entry in &mut app_thought.transcript.entries {
        if let crate::transcript::EntryKind::Thought { display, .. } = &mut entry.kind {
            *display = crate::transcript::ThoughtDisplay::Expanded;
        }
    }
    let copied_thought = render_and_copy_all_body(&mut app_thought, 56, 20);
    assert!(
        copied_thought.contains(long_cmd),
        "thought block soft wrap must preserve space before path:\n{copied_thought:?}"
    );

    // 5. 窄屏堆叠卡片表格续行（4 列触发 stacked 模式）：跳过 2 列挂起缩进并精确保留空格
    let mut app_table = make_test_app();
    let table_md = format!(
        "| 命令 | 目标目录 | 风险级别 | 说明 |\n|---|---|---|---|\n| `{long_cmd}` | overlay | 高 | 清理覆盖层 APK |\n"
    );
    app_table.transcript.append_assistant(&table_md);
    let copied_table = render_and_copy_all_body(&mut app_table, 40, 28);
    assert!(
        copied_table.contains(long_cmd),
        "stacked narrow table must preserve soft-wrap space without injecting hanging indent:\n{copied_table:?}"
    );
}

#[test]
fn screenshot_powershell_transparent_card_and_cjk_english_paragraph_copy_exact() {
    // 复现用户截图中的完整渲染：透明底色代码块（`powershell`）+ 紧随其后的中英混排说明段落
    theme::init(ThemePreset::MiyuLavender, false);
    let mut app = App::new(None, "/tmp/sai-selection-shot".into(), None, false, false);
    app.connecting = false;
    app.auto_follow = true;
    let cmd = "adb shell rm /mnt/scratch/overlay/system/upper/system_ext/priv-app/ZuiSystemUI/ZuiSystemUI.apk";
    let note_with_space = "注意：不要从 /system/system_ext/priv-app/ZuiSystemUI/ 路径去 rm（overlay 合并视图删除会产生 whiteout，把 lower 原版永久遮住，反而看不到原版）。";
    let md = format!("```powershell\nadb root\n{cmd}\nadb reboot\n```\n\n{note_with_space}\n");
    app.transcript.append_assistant(&md);

    // 宽度 92 时 `adb shell rm` 与 `/mnt/scratch/...` 恰好分为两行，且 `会产生 ` 与 `whiteout` 软折行
    let copied = render_and_copy_all_body(&mut app, 92, 24);
    assert!(
        copied.contains(&format!("adb root\n{cmd}\nadb reboot")),
        "transparent powershell code block must preserve space between rm and path:\n{copied:?}"
    );
    assert!(
        copied.contains(note_with_space),
        "CJK-to-English soft wrap must preserve exact space before `whiteout`:\n{copied:?}"
    );
}
