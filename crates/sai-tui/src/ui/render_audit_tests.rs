//! TUI 绘制评估回归测试：覆盖矮终端安全边界、模态 Z-order 拦截、提问抽屉滚动、侧边栏滚轮与划词空格拼接。

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use unicode_width::UnicodeWidthStr;

use crate::acp::{
    ElicitationField, ElicitationFieldKind, ElicitationOption, ElicitationRequest,
    PermissionOption, PermissionRequest, SessionSummary,
};
use crate::app::{App, ElicitationState, WechatLoginOverlay};
use crate::theme::{self, ThemePreset};
use crate::wechat::login::WechatLoginPhase;

fn buffer_to_text(buf: &ratatui::buffer::Buffer, w: u16, h: u16) -> String {
    let mut rendered = String::new();
    for y in 0..h {
        let mut x = 0;
        while x < w {
            let sym = buf[(x, y)].symbol();
            rendered.push_str(sym);
            x += u16::try_from(sym.width()).unwrap_or(1).max(1);
        }
        rendered.push('\n');
    }
    rendered
}

#[test]
fn short_terminal_permission_drawer_renders_without_panic() {
    theme::init(ThemePreset::MiyuLavender, true);
    let mut app = App::new(None, "/tmp/agy-tui".into(), None, true, true);
    app.connecting = false;
    app.permission = Some((
        PermissionRequest {
            rpc_id: serde_json::json!(1),
            session_id: "demo-1".into(),
            tool_call_id: "tc-1".into(),
            title: "执行高风险终端命令并确认写入文件".into(),
            kind: "execute".into(),
            raw_input: Some(serde_json::json!({ "CommandLine": "rm -rf /tmp/demo_build" })),
            options: (0..6)
                .map(|i| PermissionOption {
                    option_id: format!("opt_{i}"),
                    name: format!("审批选项 #{i}"),
                    kind: "allow_once".into(),
                })
                .collect(),
            audit_escalation: None,
        },
        4,
    ));

    // 1. 极矮终端（height = 10 < 14）下不得触发 clamp(7, main_area.height / 2) panic，且保留权限标题与选中项
    for (w, h) in [(40, 10), (30, 8), (60, 12)] {
        let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
        terminal.draw(|f| app.render(f)).unwrap();
        let text = buffer_to_text(terminal.backend().buffer(), w, h);
        assert!(text.contains("权限确认"), "failed at {w}x{h}:\n{text}");
        if h >= 10 {
            assert!(
                text.contains("审批选项 #4"),
                "selected permission option should stay visible at {w}x{h}:\n{text}"
            );
        }
    }
}

#[test]
fn wechat_qr_modal_blocks_mouse_selection_and_hides_cursor() {
    theme::init(ThemePreset::MiyuNight, true);
    let mut app = App::new(None, "/tmp/agy-tui".into(), None, true, true);
    app.connecting = false;
    app.auto_follow = false;
    app.scroll = 0;
    app.wechat.login_overlay = Some(WechatLoginOverlay::new_for_test(
        WechatLoginPhase::Waiting,
        "https://example.com/qr".into(),
        vec![
            "████  ████".into(),
            "██  ██  ██".into(),
            "████  ████".into(),
        ],
        "请使用微信扫码确认".into(),
    ));

    let mut terminal = Terminal::new(TestBackend::new(120, 34)).unwrap();
    terminal.draw(|f| app.render(f)).unwrap();

    // 1. 微信扫码模态激活时必须屏蔽输入框硬件光标
    assert!(
        app.last_hits.cursor_pos.is_none(),
        "cursor_pos must be suppressed while WeChat QR modal is open"
    );

    // 2. 鼠标滚动与拖拽均应被模态层拦截，不得穿透滚动正文或建立选区
    let scroll_before = app.scroll;
    let body = app.last_hits.body_text;
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::ScrollDown,
        column: body.x + 2,
        row: body.y + 2,
        modifiers: KeyModifiers::NONE,
    });
    assert_eq!(
        app.scroll, scroll_before,
        "wheel must not scroll body behind WeChat modal"
    );

    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: body.x + 1,
        row: body.y + 1,
        modifiers: KeyModifiers::NONE,
    });
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Drag(MouseButton::Left),
        column: body.x + 10,
        row: body.y + 3,
        modifiers: KeyModifiers::NONE,
    });
    assert!(
        app.selection.is_none(),
        "drag must not create selection behind WeChat modal"
    );
}

#[test]
fn elicitation_drawer_scrolls_options_and_keeps_multi_question_tabs_visible() {
    theme::init(ThemePreset::MiyuLavender, true);
    let mut app = App::new(None, "/tmp/agy-tui".into(), None, true, true);
    app.connecting = false;
    let opts: Vec<ElicitationOption> = (0..12)
        .map(|i| ElicitationOption {
            value: format!("v{i}"),
            label: format!("候选项_{i:02}"),
            description: String::new(),
        })
        .collect();
    let req = ElicitationRequest {
        rpc_id: serde_json::json!(2),
        session_id: "demo-1".into(),
        elicitation_id: "el-1".into(),
        mode: "form".into(),
        message: "请选择实施方案".into(),
        url: None,
        fields: vec![
            ElicitationField {
                key: "q0".into(),
                title: "第一题：选择目标".into(),
                description: String::new(),
                required: true,
                kind: ElicitationFieldKind::SingleSelect(opts),
                other_key: None,
                other_title: String::new(),
            },
            ElicitationField {
                key: "q1".into(),
                title: "第二题：补充说明".into(),
                description: String::new(),
                required: false,
                kind: ElicitationFieldKind::Text {
                    default: String::new(),
                },
                other_key: None,
                other_title: String::new(),
            },
        ],
    };
    app.elicitation = Some(ElicitationState::new(req));

    // 1. 将焦点下移至第 10 项，在有限高度抽屉中验证第 10 项可见且顶部多题页签未滚出视野
    if let Some(el) = app.elicitation.as_mut() {
        el.answers[0].cursor_opt = 10;
    }
    let mut terminal = Terminal::new(TestBackend::new(100, 22)).unwrap();
    terminal.draw(|f| app.render(f)).unwrap();
    let text = buffer_to_text(terminal.backend().buffer(), 100, 22);
    assert!(
        text.contains("候选项_10"),
        "scrolled elicitation drawer should show focused option 10:\n{text}"
    );
    assert_eq!(
        app.last_hits.overlay.elicitation.tabs.len(),
        2,
        "multi-question tabs must stay pinned and clickable while options scroll"
    );

    // 2. 光标回到第 0 项后，第 0 项应重新滚回可见区
    if let Some(el) = app.elicitation.as_mut() {
        el.answers[0].cursor_opt = 0;
    }
    terminal.draw(|f| app.render(f)).unwrap();
    let top_text = buffer_to_text(terminal.backend().buffer(), 100, 22);
    assert!(
        top_text.contains("候选项_00"),
        "elicitation drawer should scroll back to option 0:\n{top_text}"
    );
}

#[test]
fn sidebar_wheel_scroll_shifts_items_and_hit_coordinates() {
    theme::init(ThemePreset::MiyuLavender, true);
    let mut app = App::new(None, "/tmp/agy-tui".into(), None, true, true);
    app.connecting = false;
    app.recent_sessions = (0..18)
        .map(|i| SessionSummary {
            session_id: format!("sess-{i:02}"),
            cwd: "/tmp/agy-tui".into(),
            title: format!("历史会话条目 {i:02}"),
            updated_at: "2026-12-04T12:00:00Z".into(),
            backend: String::new(),
            parent_session_id: None,
        })
        .collect();

    let mut terminal = Terminal::new(TestBackend::new(130, 26)).unwrap();
    terminal.draw(|f| app.render(f)).unwrap();

    let side = app.last_hits.sidebar.area;
    assert!(side.width > 0, "sidebar should be visible at width 130");
    assert!(
        app.last_hits.sidebar.max_scroll > 0,
        "overflowing sidebar must expose positive max_scroll"
    );
    let first_visible_before =
        app.last_hits.sidebar.session_rows.first().cloned().expect(
            "recent session hit targets should be visible on first screen after IA reorder",
        );

    // 1. 在侧边栏区域向下滚动滚轮，验证侧边栏偏移递增且热区坐标随滚动上移
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::ScrollDown,
        column: side.x + 2,
        row: side.y + 4,
        modifiers: KeyModifiers::NONE,
    });
    assert!(
        app.sidebar_scroll > 0,
        "wheel down on sidebar should increase sidebar_scroll"
    );
    terminal.draw(|f| app.render(f)).unwrap();
    let shifted_after = app.last_hits.sidebar.session_rows.first().cloned();
    assert_ne!(
        Some(first_visible_before),
        shifted_after,
        "sidebar hit targets should shift after wheel scroll"
    );
}

#[test]
fn selection_preserves_space_between_soft_wrapped_english_words() {
    theme::init(ThemePreset::MiyuLavender, true);
    let mut app = App::new(None, "/tmp/agy-tui".into(), None, false, false);
    app.connecting = false;
    app.auto_follow = true;
    app.transcript
        .push_user("测试软换行划词".into(), Vec::new());
    app.transcript.append_assistant(
        "alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu nu xi omicron pi",
    );

    let mut terminal = Terminal::new(TestBackend::new(56, 20)).unwrap();
    terminal.draw(|f| app.render(f)).unwrap();

    let bz = app.last_hits.body_text;
    let sel = crate::ui::TextSelection {
        anchor: (bz.x, bz.y),
        head: (bz.right().saturating_sub(1), bz.bottom().saturating_sub(1)),
        zone: bz,
    };
    let copied = app.last_hits.extract_selection(sel);
    assert!(
        copied.contains(
            "alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu nu xi omicron pi"
        ),
        "soft-wrapped English words must keep single space across line breaks:\n{copied:?}"
    );
}

#[test]
fn busy_pulse_line_still_displays_active_toast() {
    theme::init(ThemePreset::MiyuLavender, true);
    let mut app = App::new(None, "/tmp/agy-tui".into(), None, true, true);
    app.connecting = false;
    app.busy = true;
    app.toast("已复制到剪贴板", false);

    let mut terminal = Terminal::new(TestBackend::new(110, 28)).unwrap();
    terminal.draw(|f| app.render(f)).unwrap();
    let text = buffer_to_text(terminal.backend().buffer(), 110, 28);
    assert!(
        text.contains("已复制到剪贴板"),
        "active toast must remain visible on pulse line even while busy:\n{text}"
    );
}

#[test]
fn completion_menu_opens_and_masks_overlapping_image_placements() {
    theme::init(ThemePreset::MiyuLavender, true);
    let mut app = App::new(None, "/tmp/agy-tui".into(), None, true, true);
    app.connecting = false;
    app.editor.set_text("/");
    app.handle_key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE));

    let mut terminal = Terminal::new(TestBackend::new(110, 28)).unwrap();
    terminal.draw(|f| app.render(f)).unwrap();
    let comp = app.last_hits.overlay.completion.area;
    assert!(
        comp.height > 0 && comp.width > 0,
        "completion menu should render for /t"
    );
    for placement in &app.last_hits.image_placements {
        let overlaps = placement.rect.x < comp.right()
            && comp.x < placement.rect.right()
            && placement.rect.y < comp.bottom()
            && comp.y < placement.rect.bottom();
        assert!(
            !overlaps,
            "native image placement {:?} must be masked when overlapping completion menu {:?}",
            placement.rect, comp
        );
    }
}

#[test]
fn thought_and_todos_compact_commands_update_display_and_persist_prefs() {
    use crate::acp::PlanItem;
    use crate::app::UserPrefs;
    use crate::transcript::ThoughtDisplay;

    theme::init(ThemePreset::MiyuLavender, true);
    let mut app = App::new(None, "/tmp/agy-tui".into(), None, true, false);
    app.connecting = false;

    // 1. 默认偏好：Todos 默认单行（todos_compact = true, todo_bar_expanded = false），Thought 默认 3 行预览
    assert!(app.todos_compact);
    assert!(!app.todo_bar_expanded);
    assert!(!app.thought_compact);
    assert_eq!(
        app.transcript.default_thought_display,
        ThoughtDisplay::Preview
    );

    app.transcript.push_user("测试收缩配置".into(), Vec::new());
    app.transcript
        .append_thought("第一行思考\n第二行思考\n第三行思考\n第四行思考");
    app.transcript.update_plan(vec![
        PlanItem {
            content: "步骤一".into(),
            status: "completed".into(),
        },
        PlanItem {
            content: "步骤二".into(),
            status: "in_progress".into(),
        },
    ]);

    let mut term = Terminal::new(TestBackend::new(120, 28)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    assert!(
        app.last_hits.sidebar.todo_area.height >= 3,
        "sidebar Todos must stay multi-line even when left todo bar is collapsed, got {}",
        app.last_hits.sidebar.todo_area.height
    );
    assert_eq!(
        app.last_hits.todo_bar_toggle.height, 1,
        "bottom docked Todos bar should default to single-line mode"
    );

    // 2. 通过 `/thought compact` 将思考块配置为单行收起，正文不展开多行，且在标题右侧保留一行速览（思考结束后同样保留）
    app.transcript.finish_turn("gemini", "end_turn", None);
    app.submit_text("/thought compact".into());
    assert!(app.thought_compact);
    assert_eq!(
        app.transcript.default_thought_display,
        ThoughtDisplay::Collapsed
    );
    term.draw(|f| app.render(f)).unwrap();
    let collapsed_thought = buffer_to_text(term.backend().buffer(), 120, 28);
    assert!(
        collapsed_thought.contains("第一行思考"),
        "collapsed finished thought must keep 1-line inline preview on the right:\n{collapsed_thought}"
    );
    assert!(
        !collapsed_thought.contains("第二行思考"),
        "compact thought mode must collapse thought body to 1 line:\n{collapsed_thought}"
    );

    // 3. 通过 `/todos expand` 展开待办，侧边栏与底栏同步展开
    app.submit_text("/todos expand".into());
    assert!(!app.todos_compact);
    assert!(app.todo_bar_expanded);
    term.draw(|f| app.render(f)).unwrap();
    assert!(
        app.last_hits.sidebar.todo_area.height >= 3,
        "expanding Todos should reveal multi-line steps in sidebar"
    );

    // 4. 校验反序列化旧版 prefs.json 时 todos_compact 默认 true、thought_compact 默认 false
    let legacy: UserPrefs = serde_json::from_str(r#"{"theme":"nord"}"#).unwrap();
    assert!(legacy.todos_compact);
    assert!(!legacy.thought_compact);
}

#[test]
fn diff_copy_meta_skips_full_line_number_and_marker_gutter() {
    use crate::acp::ToolDiff;
    use crate::diff;

    theme::init(ThemePreset::MiyuNight, true);
    let mut old_lines = Vec::new();
    let mut new_lines = Vec::new();
    for i in 1..=110 {
        old_lines.push(format!("let v{i} = {i};"));
        if i == 105 {
            new_lines.push("let v105 = 999;".to_string());
        } else {
            new_lines.push(format!("let v{i} = {i};"));
        }
    }
    let td = ToolDiff {
        path: "src/sample.rs".into(),
        old_text: old_lines.join("\n"),
        new_text: new_lines.join("\n"),
    };
    let computed = diff::compute(&td.old_text, &td.new_text);
    let (lines, _) = diff::render_lines_meta_with_cap(&computed, &td.path, 80, true, 100);
    let added = lines
        .iter()
        .find(|l| {
            let txt: String = l.spans.iter().map(|s| s.content.as_ref()).collect();
            txt.contains("let v105 = 999;")
        })
        .expect("find added line 105");
    // 1 (left inset) + 3 (line no "105") + 1 (space) + 3 ("+  ") = 8 cols
    assert_eq!(
        added.content_left, 8,
        "content_left must skip left inset, 3-digit line number, and `+  ` marker"
    );
    assert!(!added.decorative);
}

#[test]
fn short_terminal_with_expanded_todos_still_preserves_body_rows() {
    use crate::acp::PlanItem;

    theme::init(ThemePreset::MiyuLavender, true);
    let mut app = App::new(None, "/tmp/agy-tui".into(), None, false, true);
    app.connecting = false;
    app.todo_bar_expanded = true;
    app.transcript.update_plan(
        (0..8)
            .map(|i| PlanItem {
                content: format!("任务项 {i}"),
                status: if i == 3 { "in_progress" } else { "pending" }.into(),
            })
            .collect(),
    );

    let mut term = Terminal::new(TestBackend::new(80, 15)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    assert!(
        app.last_hits.body.height >= 3,
        "expanded todo bar on short 15-row terminal must preserve >= 3 body rows, got {}",
        app.last_hits.body.height
    );
}

#[test]
fn home_screen_never_truncates_shortcuts_and_supports_clicking_actions_and_sessions() {
    use crate::acp::SessionSummary;
    use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

    theme::init(ThemePreset::MiyuLavender, true);
    let mut app = App::new(
        None,
        "/home/snemc/workspace/agy-tui".into(),
        None,
        true,
        false,
    );
    app.connecting = false;
    app.agent_banner = "Antigravity ACP Server v1.5.17".into();
    app.fallback_model_name = "Gemini 4 Neon".into();
    app.recent_sessions = vec![SessionSummary {
        session_id: "sess-recent-1".into(),
        cwd: "/home/snemc/workspace/agy-tui".into(),
        title: "排查 agy todo 展示与启动页布局".into(),
        updated_at: chrono::Local::now().to_rfc3339(),
        backend: String::new(),
        parent_session_id: None,
    }];

    for (w, h) in [(84u16, 26u16), (62u16, 24u16)] {
        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        term.draw(|f| app.render(f)).unwrap();
        let text: String = (0..h)
            .map(|row| app.last_hits.screen_snapshot.slice_row_text(row, 0, w))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("sai"), "missing title at {w}x{h}:\n{text}");
        assert!(
            text.contains("/resume 恢复会话"),
            "missing resume hint at {w}x{h}:\n{text}"
        );
        assert!(
            text.contains("/help 帮助"),
            "help hint must never truncate at {w}x{h}:\n{text}"
        );
        assert!(
            text.contains("排查 agy todo 展示与启动页布局"),
            "missing recent session preview at {w}x{h}:\n{text}"
        );
    }

    // 点击首页 /help 快捷项应直接弹出帮助浮层
    let mut term = Terminal::new(TestBackend::new(84, 26)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let help_rect = app
        .last_hits
        .home
        .actions
        .iter()
        .find(|(_, a)| *a == crate::ui::HomeAction::Help)
        .map(|(r, _)| *r)
        .expect("home help action hitbox");
    for kind in [
        MouseEventKind::Down(MouseButton::Left),
        MouseEventKind::Up(MouseButton::Left),
    ] {
        app.handle_mouse(MouseEvent {
            kind,
            column: help_rect.x + 1,
            row: help_rect.y,
            modifiers: KeyModifiers::NONE,
        });
    }
    assert!(
        app.picker
            .as_ref()
            .is_some_and(|p| p.kind == crate::ui::overlay::PickerKind::Help),
        "clicking /help on home screen should open help picker"
    );
}

#[test]
fn top_right_more_modal_hover_scrollbar_sidebar_i18n_and_partial_read_failure() {
    use crate::ui::HoverTarget;
    use crate::ui::overlay::PickerKind;
    use crate::ui::rows::{MdCache, ToolLabelStyle, build_body};
    use crossterm::event::{
        KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
    };

    theme::init(ThemePreset::MiyuLavender, true);
    let mut app = App::new(None, "/tmp/agy-tui".into(), None, true, false);
    app.connecting = false;
    app.tool_labels = ToolLabelStyle::Semantic;
    app.transcript.context_used = 12_000;
    app.transcript.context_window = 100_000;
    app.transcript.total_input = 8_000;
    app.transcript.total_output = 2_000;
    app.transcript.total_cached_read = 4_000;

    for i in 1..=4 {
        app.transcript
            .push_user(format!("用户提问第 {i} 条"), Vec::new());
        app.transcript.append_assistant(&format!(
            "这是第 {i} 轮回复\n{}\n",
            (0..8)
                .map(|n| format!("详情行 {i}-{n}"))
                .collect::<Vec<_>>()
                .join("\n")
        ));
        app.transcript.finish_turn("gemini", "end_turn", None);
    }

    let mut term = Terminal::new(TestBackend::new(130, 26)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let text = buffer_to_text(term.backend().buffer(), 130, 26);

    // 1. 右侧边栏已去除「跳转消息」，顶部紧凑身份区直接展示项目名与路径，且完成英文语义化适配
    assert!(
        !text.contains("跳转消息"),
        "sidebar must not show 跳转消息:\n{text}"
    );
    assert!(
        text.contains("agy-tui") && text.contains("/tmp/agy-tui"),
        "sidebar should show compact workspace identity:\n{text}"
    );
    assert!(
        text.contains("Context"),
        "sidebar should show Context:\n{text}"
    );
    assert!(text.contains("Usage"), "sidebar should show Usage:\n{text}");

    // 2. 正文右侧滚动条常态隐藏，悬停滚动条列时显示
    let bar_col = app.last_hits.scrollbar_col.expect("scrollbar col exists");
    let body = app.last_hits.body;
    let has_visible_bar = |buf: &ratatui::buffer::Buffer| -> bool {
        (body.y..body.bottom()).any(|y| matches!(buf[(bar_col, y)].symbol(), "┃" | "│"))
    };
    assert!(
        !has_visible_bar(term.backend().buffer()),
        "scrollbar must be hidden when not hovered"
    );
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Moved,
        column: bar_col,
        row: body.y + 1,
        modifiers: KeyModifiers::NONE,
    });
    assert_eq!(app.hover, HoverTarget::Scrollbar);
    term.draw(|f| app.render(f)).unwrap();
    assert!(
        has_visible_bar(term.backend().buffer()),
        "scrollbar must appear on hover"
    );

    // 3. 点击顶部右侧 `more` 打开用户消息跳转弹窗，确认后跳转到对应消息
    let more_rect = app.last_hits.sticky_prompt.more_area;
    assert!(
        more_rect.width > 0 && more_rect.height == 1,
        "top-right more button must exist"
    );
    for kind in [
        MouseEventKind::Down(MouseButton::Left),
        MouseEventKind::Up(MouseButton::Left),
    ] {
        app.handle_mouse(MouseEvent {
            kind,
            column: more_rect.x + 1,
            row: more_rect.y,
            modifiers: KeyModifiers::NONE,
        });
    }
    assert!(
        app.picker
            .as_ref()
            .is_some_and(|p| p.kind == PickerKind::UserMessages && p.items.len() == 4),
        "clicking top-right more should open UserMessages modal with all 4 prompts"
    );
    // 移到列表末项（最早的第 1 条用户消息）并按 Enter 跳转
    for _ in 0..3 {
        app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    }
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(app.picker.is_none());
    assert!(!app.auto_follow);
    assert_eq!(
        app.scroll, 0,
        "jumping to first user prompt should scroll to top"
    );

    // 4. 连续读取组部分失败：前缀用主题强调色，成功文件名用代码色，仅失败文件名标红，图标为橙色对勾 `✓`（theme::warn()）
    let mut tr = crate::transcript::Transcript::new();
    for (id, file, status) in [
        ("r1", "src/ok_a.rs", "completed"),
        ("r2", "src/missing.rs", "failed"),
        ("r3", "src/ok_b.rs", "completed"),
    ] {
        tr.upsert_tool(
            id.into(),
            Some("read_file".into()),
            Some(file.into()),
            Some("read".into()),
            Some(status.into()),
            None,
            None,
            Vec::new(),
        );
    }
    let mut cache = MdCache::new();
    let built = build_body(&tr, &[], 90, false, 0, ToolLabelStyle::Semantic, &mut cache);
    let row = built.rows.first().expect("read group row");
    let full_text: String = row.spans.iter().map(|s| s.content.as_ref()).collect();
    assert!(
        full_text.starts_with("✓ "),
        "partial failure should use orange ✓ icon: {full_text}"
    );
    assert_eq!(
        row.spans[0].style,
        theme::warn(),
        "partial failure checkmark should use theme::warn() orange style"
    );
    assert!(
        full_text.contains("1 failed"),
        "partial failure should show count: {full_text}"
    );
    let ok_span = row
        .spans
        .iter()
        .find(|s| s.content.as_ref() == "ok_a.rs")
        .expect("ok_a span");
    let err_span = row
        .spans
        .iter()
        .find(|s| s.content.as_ref() == "missing.rs")
        .expect("missing span");
    assert_eq!(
        ok_span.style,
        theme::md_code(),
        "succeeded file should use code color, not red"
    );
    assert_eq!(
        err_span.style,
        theme::error(),
        "only failed file should be error red"
    );
    let prefix_span = row
        .spans
        .iter()
        .find(|s| s.content.contains("Explored"))
        .expect("explore prefix span");
    assert_eq!(
        prefix_span.style,
        theme::accent_bold(),
        "explore prefix should use theme accent"
    );
}

#[test]
fn right_gutter_scrub_and_sticky_nav_distinct_coloring() {
    use crate::ui::HoverTarget;
    use crate::ui::rows::ToolLabelStyle;

    // 使用透明模式验证 `[more (N) ▾]` 与 `↑ Jump` 的专属导航着色不会与普通消息文本冲突
    theme::init(ThemePreset::MiyuLavender, false);
    let mut app = App::new(None, "/tmp/agy-tui".into(), None, true, false);
    app.connecting = false;
    app.tool_labels = ToolLabelStyle::Semantic;

    for i in 1..=3 {
        app.transcript
            .push_user(format!("测试顶栏导航第 {i} 条"), Vec::new());
        app.transcript.append_assistant(&format!(
            "回复 {i}\n{}\n",
            (0..12)
                .map(|n| format!("正文行 {i}-{n}"))
                .collect::<Vec<_>>()
                .join("\n")
        ));
        app.transcript.finish_turn("gemini", "end_turn", None);
    }

    let mut term = Terminal::new(TestBackend::new(120, 22)).unwrap();
    term.draw(|f| app.render(f)).unwrap();

    // 1. 滚动条隐藏时 right_gutter_scrub 应覆盖正文右侧 2 列空白槽；悬停显示滚动条后收窄为 1 列不擦滚动条
    let scrub = app
        .last_hits
        .right_gutter_scrub
        .expect("right gutter scrub rect");
    assert_eq!(
        scrub.width, 2,
        "hidden scrollbar should scrub both gap and scrollbar cols"
    );
    app.hover = HoverTarget::Scrollbar;
    term.draw(|f| app.render(f)).unwrap();
    let scrub_hover = app
        .last_hits
        .right_gutter_scrub
        .expect("gap col scrub rect");
    assert_eq!(
        scrub_hover.width, 1,
        "visible scrollbar should only scrub gap col"
    );

    // 2. 顶部黏性条右侧 `↑ Jump` 使用 accent 色、`more` 徽标使用 picked 色，均区别于 dim/faint 正文色
    app.hover = HoverTarget::None;
    term.draw(|f| app.render(f)).unwrap();
    let buf = term.backend().buffer();
    let more_rect = app.last_hits.sticky_prompt.more_area;
    assert!(more_rect.width >= 6, "more badge rect should be rendered");
    let more_inner = &buf[(more_rect.x + 1, more_rect.y)];
    assert_eq!(
        more_inner.fg,
        theme::palette().picked,
        "more badge text must use dedicated picked color"
    );
    let sticky_y = more_rect.y;
    let jump_cell = (app.last_hits.sticky_prompt.area.x..more_rect.x)
        .map(|x| &buf[(x, sticky_y)])
        .find(|c| c.symbol() == "↑")
        .expect("sticky ↑ Jump symbol");
    assert_eq!(
        jump_cell.fg,
        theme::palette().accent,
        "sticky Jump hint must use dedicated accent color"
    );
}

#[test]
fn top_right_sidebar_toggle_button_hover_and_click_roundtrip() {
    use crate::ui::HoverTarget;

    // 透明模式下右上角应展示方括号形态 `[▸]` / `[◂]` 并支持悬停与点击开合侧栏
    theme::init(ThemePreset::MiyuLavender, false);
    let mut app = App::new(None, "/tmp/agy-tui".into(), None, true, false);
    app.connecting = false;
    app.show_sidebar = true;
    app.transcript.push_notice("会话已就绪", false);
    let click_at = |a: &mut App, x: u16, y: u16| {
        for kind in [
            MouseEventKind::Down(MouseButton::Left),
            MouseEventKind::Up(MouseButton::Left),
        ] {
            a.handle_mouse(MouseEvent {
                kind,
                column: x,
                row: y,
                modifiers: KeyModifiers::NONE,
            });
        }
    };

    let mut term = Terminal::new(TestBackend::new(130, 24)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let toggle_open = app.last_hits.sticky_prompt.sidebar_toggle_area;
    assert!(toggle_open.width >= 3 && toggle_open.height == 1);
    assert!(app.last_hits.sidebar.area.width > 0);
    let open_row = buffer_to_text(term.backend().buffer(), 130, 1);
    assert!(
        open_row.contains("[▸]"),
        "open sidebar should show [▸]: {open_row:?}"
    );

    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Moved,
        column: toggle_open.x + 1,
        row: toggle_open.y,
        modifiers: KeyModifiers::NONE,
    });
    assert_eq!(app.hover, HoverTarget::SidebarToggle);
    click_at(&mut app, toggle_open.x + 1, toggle_open.y);
    assert!(!app.show_sidebar);

    term.draw(|f| app.render(f)).unwrap();
    assert_eq!(app.last_hits.sidebar.area.width, 0);
    let toggle_closed = app.last_hits.sticky_prompt.sidebar_toggle_area;
    assert!(toggle_closed.width >= 3);
    let closed_row = buffer_to_text(term.backend().buffer(), 130, 1);
    assert!(
        closed_row.contains("[◂]"),
        "closed sidebar should show [◂]: {closed_row:?}"
    );

    click_at(&mut app, toggle_closed.x + 1, toggle_closed.y);
    assert!(app.show_sidebar);
    term.draw(|f| app.render(f)).unwrap();
    assert!(app.last_hits.sidebar.area.width > 0);
}
