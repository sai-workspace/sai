//! 【TUI 测试】【侧边栏改动面板】验证会话文件改动聚合、重名路径消歧、双语展示、
//! 收起/展开与超限列表切换、点击改动文件联动展开折叠回合与 Diff，以及矮视口自适应紧凑态。

use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use unicode_width::UnicodeWidthStr;

use crate::acp::{PlanItem, SessionSummary, ToolDiff};
use crate::app::App;
use crate::theme::{self, ThemePreset};
use crate::transcript::FileChangeKind;
use crate::ui::HoverTarget;
use crate::ui::rows::ToolLabelStyle;
use crate::ui::sidebar_changes::disambiguated_display_names;

/// 渲染指定尺寸终端帧并解码为多行纯文本（自动跳过宽字符占位列）。
fn render_text(app: &mut App, w: u16, h: u16) -> String {
    let backend = TestBackend::new(w, h);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| app.render(f)).unwrap();
    let buf = terminal.backend().buffer();
    let mut out = String::new();
    for y in 0..h {
        let mut x = 0;
        while x < w {
            let sym = buf[(x, y)].symbol();
            out.push_str(sym);
            x += u16::try_from(sym.width()).unwrap_or(1).max(1);
        }
        out.push('\n');
    }
    out
}

/// 从当前帧快照中仅提取右侧边栏区域的纯文本，避免主正文同名文字干扰侧栏断言。
fn sidebar_text(app: &App) -> String {
    let side = app.last_hits.sidebar.area;
    (side.y..side.bottom())
        .map(|y| {
            app.last_hits
                .screen_snapshot
                .slice_row_text(y, side.x, side.right())
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// 在指定屏幕坐标模拟左键单击（按下 + 抬起）。
fn click_at(app: &mut App, col: u16, row: u16) {
    for kind in [
        MouseEventKind::Down(MouseButton::Left),
        MouseEventKind::Up(MouseButton::Left),
    ] {
        app.handle_mouse(MouseEvent {
            kind,
            column: col,
            row,
            modifiers: KeyModifiers::NONE,
        });
    }
}

#[test]
fn aggregates_net_diffs_classifies_amd_ignores_failed_and_disambiguates_names() {
    let mut tr = crate::transcript::Transcript::new();

    // 1. 新建文件（old_text 为空）-> Added (+3 -0)
    tr.upsert_tool(
        "c_add".into(),
        Some("write_file".into()),
        Some("src/theme.rs".into()),
        Some("edit".into()),
        Some("completed".into()),
        None,
        None,
        vec![ToolDiff {
            path: "/repo/src/theme.rs".into(),
            old_text: String::new(),
            new_text: "pub const A: u8 = 1;\npub const B: u8 = 2;\npub const C: u8 = 3;\n".into(),
        }],
    );

    // 2. 连续两次整文件编辑 src/ui/mod.rs：第一次改为 v2，第二次回退部分修改 -> 必须按净差异 v1 -> v3 计算
    tr.upsert_tool(
        "c_mod_1".into(),
        Some("edit_file".into()),
        Some("src/ui/mod.rs".into()),
        Some("edit".into()),
        Some("completed".into()),
        None,
        None,
        vec![ToolDiff {
            path: "/repo/src/ui/mod.rs".into(),
            old_text: "line1\nline2\n".into(),
            new_text: "line1\nline2_tmp\nline3_tmp\n".into(),
        }],
    );
    let latest_ui_mod_id = tr.upsert_tool(
        "c_mod_2".into(),
        Some("edit_file".into()),
        Some("src/ui/mod.rs".into()),
        Some("edit".into()),
        Some("completed".into()),
        None,
        None,
        vec![ToolDiff {
            path: "/repo/src/ui/mod.rs".into(),
            old_text: "line1\nline2_tmp\nline3_tmp\n".into(),
            new_text: "line1\nline2\nline3_final\n".into(),
        }],
    );

    // 3. 同名文件位于不同子目录（src/app/mod.rs）用于验证路径自动消歧
    tr.upsert_tool(
        "c_app_mod".into(),
        Some("edit_file".into()),
        Some("src/app/mod.rs".into()),
        Some("edit".into()),
        Some("completed".into()),
        None,
        None,
        vec![ToolDiff {
            path: "/repo/src/app/mod.rs".into(),
            old_text: "old\n".into(),
            new_text: "new\n".into(),
        }],
    );

    // 4. 清空/删除文件 -> Deleted (+0 -2)
    tr.upsert_tool(
        "c_del".into(),
        Some("write_file".into()),
        Some("src/obsolete.rs".into()),
        Some("edit".into()),
        Some("completed".into()),
        None,
        None,
        vec![ToolDiff {
            path: "/repo/src/obsolete.rs".into(),
            old_text: "drop1\ndrop2\n".into(),
            new_text: String::new(),
        }],
    );

    // 5. 失败的工具改动必须被忽略，不得污染 Changes 列表
    tr.upsert_tool(
        "c_fail".into(),
        Some("edit_file".into()),
        Some("src/failed.rs".into()),
        Some("edit".into()),
        Some("failed".into()),
        None,
        None,
        vec![ToolDiff {
            path: "/repo/src/failed.rs".into(),
            old_text: "a\n".into(),
            new_text: "b\n".into(),
        }],
    );

    let changes = tr.file_changes();
    assert_eq!(
        changes.len(),
        4,
        "failed diff must be excluded: {changes:?}"
    );
    // 按最近修改倒序：obsolete.rs -> app/mod.rs -> ui/mod.rs -> theme.rs
    assert_eq!(changes[0].kind, FileChangeKind::Deleted);
    assert_eq!((changes[0].added, changes[0].removed), (0, 2));

    let ui_mod = changes
        .iter()
        .find(|c| c.norm_key.ends_with("src/ui/mod.rs"))
        .expect("ui/mod.rs present");
    assert_eq!(ui_mod.kind, FileChangeKind::Modified);
    assert_eq!(ui_mod.edit_count, 2);
    assert_eq!(ui_mod.latest_entry_id, latest_ui_mod_id);
    assert_eq!(
        (ui_mod.added, ui_mod.removed),
        (1, 0),
        "chained full-file snapshots must compute net diff (+1 -0), not sum intermediate edits"
    );

    let theme = changes
        .iter()
        .find(|c| c.norm_key.ends_with("src/theme.rs"))
        .expect("theme.rs present");
    assert_eq!(theme.kind, FileChangeKind::Added);
    assert_eq!((theme.added, theme.removed), (3, 0));

    // 重名消歧：唯一文件名保留 basename，重名的 mod.rs 自动补齐父目录
    let names = disambiguated_display_names(changes, "/repo");
    assert_eq!(
        names,
        vec!["obsolete.rs", "app/mod.rs", "ui/mod.rs", "theme.rs"]
    );
}

#[test]
fn sidebar_changes_renders_bilingual_toggles_header_and_expands_overflow_list() {
    theme::init(ThemePreset::MiyuLavender, true);
    let mut app = App::new(None, "/repo".into(), None, true, false);
    app.connecting = false;
    app.transcript.push_user("重构多个模块".into(), Vec::new());

    // 1. 注入 7 个已改动文件（超过默认 5 条上限）
    for i in 1..=7 {
        app.transcript.upsert_tool(
            format!("c_f{i}"),
            Some("edit_file".into()),
            Some(format!("src/mod_{i}.rs")),
            Some("edit".into()),
            Some("completed".into()),
            None,
            None,
            vec![ToolDiff {
                path: format!("/repo/src/mod_{i}.rs"),
                old_text: if i == 7 {
                    String::new()
                } else {
                    "old_line\n".into()
                },
                new_text: format!("new_line_{i}\nextra_{i}\n"),
            }],
        );
    }

    // 2. 常态（高度 38）中文模式：默认展示 5 条最新文件 + 「+2 更多文件」
    let _ = render_text(&mut app, 134, 38);
    let zh_side = sidebar_text(&app);
    assert!(
        zh_side.contains("改动")
            && zh_side.contains("7 · +14 -6")
            && zh_side.contains("mod_7.rs")
            && zh_side.contains("mod_3.rs")
            && !zh_side.contains("mod_1.rs")
            && zh_side.contains("+2 更多文件"),
        "Zh sidebar Changes should show top 5 files and +2 overflow row:\n{zh_side}"
    );
    assert_eq!(app.last_hits.sidebar.changes.file_rows.len(), 5);
    let more_y = app
        .last_hits
        .sidebar
        .changes
        .more_row
        .expect("more row hitbox");
    let header_y = app
        .last_hits
        .sidebar
        .changes
        .header_row
        .expect("header row hitbox");
    let side_x = app.last_hits.sidebar.area.x + 3;

    // 3. 悬停标题与「更多文件」分别命中对应 HoverTarget
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Moved,
        column: side_x,
        row: header_y,
        modifiers: KeyModifiers::NONE,
    });
    assert_eq!(app.hover, HoverTarget::SidebarChangesHeader);
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Moved,
        column: side_x,
        row: more_y,
        modifiers: KeyModifiers::NONE,
    });
    assert_eq!(app.hover, HoverTarget::SidebarChangesMore);

    // 4. 点击「+2 更多文件」原地展开全部 7 个文件，并切为英文语义风格验证文案
    click_at(&mut app, side_x, more_y);
    assert!(app.sidebar_changes.show_all);
    app.tool_labels = ToolLabelStyle::Semantic;
    let _ = render_text(&mut app, 134, 38);
    let expanded_en = sidebar_text(&app);
    assert!(
        expanded_en.contains("Changes")
            && expanded_en.contains("mod_1.rs")
            && expanded_en.contains("Show less"),
        "Semantic expanded Changes should show all 7 files and Show less:\n{expanded_en}"
    );
    assert_eq!(app.last_hits.sidebar.changes.file_rows.len(), 7);

    // 5. 点击标题行整块收起为单行摘要，再次点击恢复展开
    let header_y = app.last_hits.sidebar.changes.header_row.unwrap();
    click_at(&mut app, side_x, header_y);
    let _ = render_text(&mut app, 134, 38);
    let collapsed_en = sidebar_text(&app);
    assert!(
        collapsed_en.contains("Changes")
            && !collapsed_en.contains("mod_7.rs")
            && app.last_hits.sidebar.changes.file_rows.is_empty(),
        "clicking Changes header should collapse file rows:\n{collapsed_en}"
    );
    click_at(&mut app, side_x, header_y);
    let _ = render_text(&mut app, 134, 38);
    let reopened = sidebar_text(&app);
    assert!(
        reopened.contains("mod_7.rs") && app.last_hits.sidebar.changes.file_rows.len() == 7,
        "clicking Changes header again should restore file list:\n{reopened}"
    );
}

#[test]
fn clicking_changed_file_inside_collapsed_turn_expands_turn_opens_diff_and_scrolls() {
    theme::init(ThemePreset::MiyuLavender, true);
    let mut app = App::new(None, "/repo".into(), None, true, false);
    app.connecting = false;

    // 1. 构造完整回合：思考 + 编辑 engine.rs + 长最终答复 -> finish_turn 后自动折叠前置过程
    app.transcript
        .push_user("优化引擎执行路径".into(), Vec::new());
    app.transcript.append_thought("分析 engine.rs 热点");
    app.transcript.finish_open_thoughts();
    let edit_entry_id = app.transcript.upsert_tool(
        "c_eng".into(),
        Some("edit_file".into()),
        Some("src/engine.rs".into()),
        Some("edit".into()),
        Some("completed".into()),
        None,
        None,
        vec![ToolDiff {
            path: "/repo/src/engine.rs".into(),
            old_text: "fn run() {\n    old_path();\n}\n".into(),
            new_text: "fn run() {\n    fast_path();\n    verify_fast();\n}\n".into(),
        }],
    );
    let long_reply = (1..=35)
        .map(|n| format!("最终答复说明第 {n} 段内容。"))
        .collect::<Vec<_>>()
        .join("\n");
    app.transcript.append_assistant(&long_reply);
    app.transcript.finish_turn("Gemini 4", "end_turn", None);
    let anchor_id = app.transcript.entries.last().unwrap().id;
    assert!(app.transcript.is_turn_fold_collapsed(anchor_id));

    // 2. 初始滚在底部：主正文看不到被折叠的 engine.rs Diff，但右侧边栏 Changes 清晰展示
    let before_view = render_text(&mut app, 134, 36);
    assert!(
        before_view.contains("改动") && before_view.contains("engine.rs"),
        "sidebar Changes must display engine.rs even when turn process is collapsed:\n{before_view}"
    );
    assert!(
        !before_view.contains("fast_path()"),
        "diff line should stay hidden inside collapsed turn before clicking:\n{before_view}"
    );

    // 3. 点击侧栏 engine.rs 行：自动展开折叠回合 + 展开 Diff + 单帧精准滚动到该条目
    let hit = app
        .last_hits
        .sidebar
        .changes
        .file_rows
        .iter()
        .find(|h| h.entry_id == Some(edit_entry_id))
        .cloned()
        .expect("engine.rs row hitbox");
    assert_eq!(hit.entry_id, Some(edit_entry_id));
    let side_x = app.last_hits.sidebar.area.x + 3;
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Moved,
        column: side_x,
        row: hit.row,
        modifiers: KeyModifiers::NONE,
    });
    assert_eq!(app.hover, HoverTarget::SidebarChangeFile(hit.index));

    click_at(&mut app, side_x, hit.row);
    assert!(
        !app.transcript.is_turn_fold_collapsed(anchor_id),
        "clicking sidebar change file must auto-expand its collapsed turn"
    );
    assert!(!app.auto_follow);

    let after_view = render_text(&mut app, 134, 36);
    assert!(
        after_view.contains("fast_path()") && after_view.contains("verify_fast()"),
        "next frame after clicking sidebar change file must scroll directly to opened diff:\n{after_view}"
    );
}

#[test]
fn short_terminal_auto_compacts_changes_to_keep_sessions_visible_and_allows_manual_expand() {
    theme::init(ThemePreset::MiyuLavender, true);
    let mut app = App::new(None, "/repo".into(), None, true, false);
    app.connecting = false;
    app.transcript.context_used = 12_000;
    app.transcript.context_window = 100_000;
    app.transcript.total_input = 8_000;
    app.transcript.total_output = 2_000;
    app.transcript.push_user("排查紧凑高度".into(), Vec::new());
    app.transcript.update_plan(
        (1..=4)
            .map(|i| PlanItem {
                content: format!("步骤 {i}"),
                status: "completed".into(),
            })
            .collect(),
    );
    app.transcript.upsert_tool(
        "c_short".into(),
        Some("edit_file".into()),
        Some("src/compact.rs".into()),
        Some("edit".into()),
        Some("completed".into()),
        None,
        None,
        vec![ToolDiff {
            path: "/repo/src/compact.rs".into(),
            old_text: "a\n".into(),
            new_text: "a\nb\n".into(),
        }],
    );
    app.recent_sessions = (1..=6)
        .map(|i| SessionSummary {
            session_id: format!("s-{i}"),
            cwd: "/repo".into(),
            title: format!("最近会话 {i}"),
            updated_at: "2026-12-06T12:00:00Z".into(),
            backend: String::new(),
            parent_session_id: None,
        })
        .collect();

    // 1. 在 130x26 矮终端下 Changes 默认以单行摘要呈现，且首屏依然保留最近会话可点热区
    let short_view = render_text(&mut app, 130, 26);
    assert!(
        short_view.contains("改动") && short_view.contains("+1"),
        "short terminal must still show compact Changes summary header:\n{short_view}"
    );
    assert!(
        app.last_hits.sidebar.changes.effectively_collapsed,
        "Changes should auto-compact on short 26-row terminal when not manually toggled"
    );
    assert!(
        !app.last_hits.sidebar.session_rows.is_empty(),
        "auto-compacting Changes on 26-row terminal must keep recent sessions visible on first screen"
    );

    // 2. 手动点击 Changes 标题行后仍可展开查看具体改动文件
    let header_y = app.last_hits.sidebar.changes.header_row.unwrap();
    let side_x = app.last_hits.sidebar.area.x + 3;
    click_at(&mut app, side_x, header_y);
    let manual_view = render_text(&mut app, 130, 26);
    assert!(
        manual_view.contains("compact.rs") && !app.last_hits.sidebar.changes.effectively_collapsed,
        "manual click must expand Changes even on short terminal:\n{manual_view}"
    );
}

#[test]
fn git_changes_tracks_real_repo_modifications_untracked_deletions_commits_and_click_links() {
    use std::process::Command;

    theme::init(ThemePreset::MiyuLavender, true);
    let root = std::env::temp_dir().join(format!(
        "sai-tui-git-changes-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    let src_dir = root.join("src");
    std::fs::create_dir_all(&src_dir).unwrap();
    let run_git = |args: &[&str]| {
        let out = Command::new("git")
            .arg("-C")
            .arg(&root)
            .args(args)
            .output()
            .expect("run git");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    };

    // 1. 初始化真实 Git 仓库并创建基线提交
    run_git(&["init"]);
    run_git(&["config", "user.email", "dev@example.com"]);
    run_git(&["config", "user.name", "Dev"]);
    std::fs::write(src_dir.join("lib.rs"), "pub fn a() {}\npub fn b() {}\n").unwrap();
    std::fs::write(src_dir.join("obsolete.rs"), "fn old1() {}\nfn old2() {}\n").unwrap();
    run_git(&["add", "-A"]);
    run_git(&["commit", "-m", "init"]);

    // 2. 在工作区制造真实 Git 改动：修改 lib.rs (+2 -1)、删除 obsolete.rs (-2)、新增未跟踪 new_mod.rs (+3)
    std::fs::write(
        src_dir.join("lib.rs"),
        "pub fn a() {}\npub fn b_new() {}\npub fn c() {}\n",
    )
    .unwrap();
    std::fs::remove_file(src_dir.join("obsolete.rs")).unwrap();
    std::fs::write(
        src_dir.join("new_mod.rs"),
        "pub const X: u32 = 1;\npub const Y: u32 = 2;\npub const Z: u32 = 3;\n",
    )
    .unwrap();

    // 3. 仅依赖 Git 识别（未注入任何 ToolDiff）即可在侧边栏准确展示 3 个文件的状态与行统计
    let mut app = App::new(None, root.display().to_string(), None, true, false);
    app.connecting = false;
    app.transcript.push_user("检查 Git 改动".into(), Vec::new());

    let _ = render_text(&mut app, 136, 38);
    let side = sidebar_text(&app);
    assert!(
        side.contains("改动")
            && side.contains("3 · +5 -3")
            && side.contains("lib.rs")
            && side.contains("obsolete.rs")
            && side.contains("new_mod.rs"),
        "sidebar Changes must reflect real git working-tree changes:\n{side}"
    );
    assert_eq!(app.last_hits.sidebar.changes.file_rows.len(), 3);

    // 4. 点击无会话 Diff 条目的纯 Git 改动文件：不崩溃且弹出复制路径提示
    let pure_git_hit = app
        .last_hits
        .sidebar
        .changes
        .file_rows
        .iter()
        .find(|h| h.path == "src/new_mod.rs")
        .cloned()
        .expect("new_mod.rs hitbox");
    assert_eq!(pure_git_hit.entry_id, None);
    let side_x = app.last_hits.sidebar.area.x + 3;
    click_at(&mut app, side_x, pure_git_hit.row);
    assert!(
        app.toast
            .as_ref()
            .is_some_and(|(m, err, _)| !*err && m.contains("src/new_mod.rs")),
        "clicking pure-git file should copy path and show toast: {:?}",
        app.toast
    );

    // 5. 若会话中同时存在 lib.rs 的 ToolDiff，Git 列表自动交联 entry_id 以支持点击跳回 Diff
    let lib_eid = app.transcript.upsert_tool(
        "c_lib".into(),
        Some("edit_file".into()),
        Some("src/lib.rs".into()),
        Some("edit".into()),
        Some("completed".into()),
        None,
        None,
        vec![ToolDiff {
            path: src_dir.join("lib.rs").display().to_string(),
            old_text: "pub fn b() {}\n".into(),
            new_text: "pub fn b_new() {}\npub fn c() {}\n".into(),
        }],
    );
    let _ = render_text(&mut app, 136, 38);
    let linked_hit = app
        .last_hits
        .sidebar
        .changes
        .file_rows
        .iter()
        .find(|h| h.path == "src/lib.rs")
        .cloned()
        .expect("lib.rs hitbox");
    assert_eq!(linked_hit.entry_id, Some(lib_eid));

    // 6. 执行 git commit 清空工作区并刷新后，Changes 立即消失（不再展示已提交的旧会话 Diff）
    run_git(&["add", "-A"]);
    run_git(&["commit", "-m", "apply changes"]);
    app.refresh_git_changes_sync();
    let _ = render_text(&mut app, 136, 38);
    let clean_side = sidebar_text(&app);
    assert!(
        !clean_side.contains("改动") && app.last_hits.sidebar.changes.file_rows.is_empty(),
        "clean git repo must hide Changes section even if old transcript diffs exist:\n{clean_side}"
    );

    let _ = std::fs::remove_dir_all(&root);
}
