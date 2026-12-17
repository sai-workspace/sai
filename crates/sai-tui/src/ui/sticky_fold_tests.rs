//! 【TUI 专项测试】【超长展开块吸顶折叠标题条】覆盖：
//! 1. 超长展开思考在黏性提问条正下方 1 行分隔位吸顶（零挤占正文高度、无滚动抖动），悬停高亮，点击收起并锚定回位；
//! 2. 超长展开工具输出（如 `web_fetch`）吸顶复用工具标题与图标，点击收起并回位；
//! 3. 嵌套展开场景：回合工作过程（`TurnFold`）内含展开思考、连续探索组（`ReadGroup`）内含展开读取子项，均遵循最内层优先；
//! 4. 展开态超长用户消息（> 8 行）展示去重吸顶收起条，点击折回默认 8 行；
//! 5. 透明主题（`transparent = true`）与英文风格（`ToolLabelStyle::Semantic`）正常渲染。

use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::{Terminal, backend::TestBackend};
use serde_json::json;

use crate::app::App;
use crate::theme::{self, ThemePreset};
use crate::transcript::{EntryKind, FoldSection, ThoughtDisplay, ToolLabelStyle};
use crate::ui::HoverTarget;
use crate::ui::sticky_fold::StickyFoldAction;

fn make_app(width: u16, height: u16, transparent: bool) -> (App, Terminal<TestBackend>) {
    theme::init(ThemePreset::MiyuLavender, !transparent);
    let mut app = App::new(None, "workspace".into(), None, true, false);
    app.connecting = false;
    app.auto_follow = false;
    app.transcript.session_id = Some("sticky-fold-test".into());
    (app, Terminal::new(TestBackend::new(width, height)).unwrap())
}

fn send_mouse(app: &mut App, kind: MouseEventKind, col: u16, row: u16) -> bool {
    app.handle_mouse(MouseEvent {
        kind,
        column: col,
        row,
        modifiers: KeyModifiers::NONE,
    })
}

fn click(app: &mut App, col: u16, row: u16) {
    send_mouse(app, MouseEventKind::Down(MouseButton::Left), col, row);
    send_mouse(app, MouseEventKind::Up(MouseButton::Left), col, row);
}

fn row_text(app: &App, y: u16, x0: u16, x1: u16) -> String {
    app.last_hits.screen_snapshot.slice_row_text(y, x0, x1)
}

#[test]
fn sticky_fold_pins_long_thought_below_sticky_prompt_and_collapses_on_click() {
    let (mut app, mut term) = make_app(100, 26, false);

    // 1. 构造：用户提问 + 短思考（<10 行不吸顶）+ 超长展开思考（36 行）+ 末尾回复
    app.transcript
        .push_user("请分析 TUI 超长思考块的吸顶折叠交互细节".into(), Vec::new());
    app.transcript
        .append_thought("短思考第 1 行\n短思考第 2 行");
    app.transcript.finish_open_thoughts();
    let short_id = app.transcript.entries.last().unwrap().id;
    app.transcript.set_entry_expanded(short_id, true);

    let long_thought: String = (1..=36)
        .map(|i| format!("长思考推理步骤 {i:02}：检查滚动边界与收起回位行为"))
        .collect::<Vec<_>>()
        .join("\n");
    app.transcript.append_thought(&long_thought);
    app.transcript.finish_open_thoughts();
    let long_id = app.transcript.entries.last().unwrap().id;
    app.transcript.set_entry_expanded(long_id, true);

    let tail: String = (1..=16)
        .map(|i| format!("结论补充第 {i:02} 段"))
        .collect::<Vec<_>>()
        .join("\n\n");
    app.transcript.append_assistant(&tail);

    // 2. 顶部时无吸顶折叠条
    app.scroll = 0;
    term.draw(|f| app.render(f)).unwrap();
    assert!(app.last_hits.sticky_fold.action.is_none());

    // 3. 滚入超长思考中部：黏性提问条在第 1 行，吸顶折叠条紧贴其下方第 2 行，且不挤压 body.y=3
    let thought_start = app.last_hits.entry_starts[&long_id];
    app.scroll = thought_start + 12;
    term.draw(|f| app.render(f)).unwrap();

    assert!(app.last_hits.sticky_prompt.entry_id.is_some());
    assert_eq!(app.last_hits.sticky_prompt.area.y, 1);
    assert_eq!(
        app.last_hits.sticky_fold.action,
        Some(StickyFoldAction::Entry(long_id))
    );
    let fold_area = app.last_hits.sticky_fold.area;
    assert_eq!(
        fold_area.y, 2,
        "有黏性提问条时吸顶折叠栏应自然落在第 2 行空位"
    );
    assert_eq!(app.last_hits.body.y, 3, "正文起点保持第 3 行零跳变");

    let text = row_text(&app, fold_area.y, fold_area.x, fold_area.right());
    assert!(
        text.contains("思考") && text.contains("▴ 收起"),
        "吸顶折叠栏应展示思考标题与收起徽标：{text:?}"
    );
    assert!(
        !text.contains('▾'),
        "吸顶折叠栏应剥离原标题尾部向下箭头避免重复：{text:?}"
    );

    // 4. 悬停高亮验证（取主单元格 `x` 与宽字首格 `x+2`，避开宽字尾随占位格）
    assert!(send_mouse(
        &mut app,
        MouseEventKind::Moved,
        fold_area.x + 2,
        fold_area.y
    ));
    assert_eq!(app.hover, HoverTarget::StickyFold);
    term.draw(|f| app.render(f)).unwrap();
    assert_eq!(
        term.backend().buffer()[(fold_area.x, fold_area.y)].bg,
        theme::palette().row_focus_bg
    );
    assert_eq!(
        term.backend().buffer()[(fold_area.x + 2, fold_area.y)].bg,
        theme::palette().row_focus_bg
    );

    // 5. 点击吸顶折叠栏：立即收起该超长思考并将滚动位置锚定回原标题行
    click(&mut app, fold_area.x + 3, fold_area.y);
    assert_eq!(app.scroll, thought_start);
    assert!(!app.auto_follow);
    let collapsed = app.transcript.entries.iter().any(|e| {
        e.id == long_id
            && matches!(
                e.kind,
                EntryKind::Thought {
                    display: ThoughtDisplay::Collapsed,
                    ..
                }
            )
    });
    assert!(collapsed, "点击吸顶折叠栏后思考块应立即收起");

    term.draw(|f| app.render(f)).unwrap();
    assert!(
        app.last_hits.sticky_fold.action.is_none(),
        "思考块收起后吸顶折叠栏应立即消失"
    );
}

#[test]
fn sticky_fold_handles_long_tool_and_nested_turn_fold_and_read_group() {
    let (mut app, mut term) = make_app(100, 26, false);

    // 1. 构造含连续 12 次读取（第 2 条展开 45 行源码）、长 web_fetch 与多条独立工具的已完成回合
    app.transcript
        .push_user("读取源码并抓取网页后总结".into(), Vec::new());
    let long_code: String = (1..=45)
        .map(|i| format!("{i:>3} | pub fn line_{i:02}() -> usize {{ {i} }}"))
        .collect::<Vec<_>>()
        .join("\n");
    app.transcript.upsert_tool(
        "r1".into(),
        Some("read_file".into()),
        Some("read_file src/a.rs".into()),
        Some("read".into()),
        Some("completed".into()),
        Some(json!({ "path": "src/a.rs" })),
        Some("1 | fn a() {}\n".into()),
        Vec::new(),
    );
    let group_id = app.transcript.entries.last().unwrap().id;
    app.transcript.upsert_tool(
        "r2".into(),
        Some("read_file".into()),
        Some("read_file src/b.rs".into()),
        Some("read".into()),
        Some("completed".into()),
        Some(json!({ "path": "src/b.rs" })),
        Some(long_code),
        Vec::new(),
    );
    let child_id = app.transcript.entries.last().unwrap().id;
    for i in 3..=12 {
        app.transcript.upsert_tool(
            format!("r{i}"),
            Some("read_file".into()),
            Some(format!("read_file src/f{i:02}.rs")),
            Some("read".into()),
            Some("completed".into()),
            Some(json!({ "path": format!("src/f{i:02}.rs") })),
            Some("1 | fn f() {}\n".into()),
            Vec::new(),
        );
    }
    let long_web: String = (1..=35)
        .map(|i| format!("Web paragraph #{i:02}: Gemini documentation details"))
        .collect::<Vec<_>>()
        .join("\n");
    app.transcript.upsert_tool(
        "wf1".into(),
        Some("web_fetch".into()),
        Some("web_fetch: https://deepmind.google/models/gemini/".into()),
        Some("fetch".into()),
        Some("completed".into()),
        Some(json!({ "url": "https://deepmind.google/models/gemini/" })),
        Some(long_web),
        Vec::new(),
    );
    let web_id = app.transcript.entries.last().unwrap().id;
    for i in 1..=10 {
        app.transcript.upsert_tool(
            format!("cmd{i}"),
            Some("bash".into()),
            Some(format!("echo step-{i:02}")),
            Some("execute".into()),
            Some("completed".into()),
            Some(json!({ "command": format!("echo step-{i:02}") })),
            Some(format!("step-{i:02}\n")),
            Vec::new(),
        );
    }
    let final_reply: String = (1..=14)
        .map(|i| format!("最终结论第 {i:02} 段"))
        .collect::<Vec<_>>()
        .join("\n\n");
    app.transcript.append_assistant(&final_reply);
    app.transcript.finish_turn("DeepSeek", "end_turn", None);
    let anchor_id = app.transcript.entries.last().unwrap().id;

    // 2. 展开工作过程 TurnFold、展开 ReadGroup、展开子读取 r2（全量）以及展开 web_fetch（全量）
    app.transcript.toggle_turn_fold(anchor_id);
    app.transcript.toggle_read_group(group_id);
    app.transcript.set_entry_expanded(child_id, true);
    app.transcript
        .reveal_fold(child_id, FoldSection::ToolOutput, true);
    app.transcript.set_entry_expanded(web_id, true);
    app.transcript
        .reveal_fold(web_id, FoldSection::ToolOutput, true);
    term.draw(|f| app.render(f)).unwrap();

    // 3. 滚入探索组内展开子文件 r2 中部：最内层 depth=2 优先，且剥离前导 `│ ` 树轨
    let child_start = app.last_hits.entry_starts[&child_id];
    app.scroll = child_start + 10;
    term.draw(|f| app.render(f)).unwrap();
    assert_eq!(
        app.last_hits.sticky_fold.action,
        Some(StickyFoldAction::Entry(child_id)),
        "探索组内展开子读取应以 depth=2 优先于外层探索组与 TurnFold"
    );
    let child_bar = row_text(
        &app,
        app.last_hits.sticky_fold.area.y,
        app.last_hits.sticky_fold.area.x,
        app.last_hits.sticky_fold.area.right(),
    );
    assert!(
        !child_bar.trim_start().starts_with('│'),
        "子读取吸顶栏应剥离前导树形导轨 `│ `：{child_bar:?}"
    );
    assert!(child_bar.contains("src/b.rs") || child_bar.contains("b.rs"));

    // 4. 点击吸顶栏仅收起子读取 r2，探索组与 TurnFold 保持展开
    let area = app.last_hits.sticky_fold.area;
    click(&mut app, area.x + 2, area.y);
    assert!(app.transcript.is_read_group_expanded(group_id));
    assert!(!app.transcript.is_turn_fold_collapsed(anchor_id));

    // 5. 滚入已展开的 12 项探索组中部：回落到 depth=1 的 ReadGroup，点击即收起探索组
    term.draw(|f| app.render(f)).unwrap();
    let group_start = app.last_hits.entry_starts[&group_id];
    app.scroll = group_start + 4;
    term.draw(|f| app.render(f)).unwrap();
    assert_eq!(
        app.last_hits.sticky_fold.action,
        Some(StickyFoldAction::ReadGroup(group_id)),
        "子项收起后应平滑回落到外层超长探索组吸顶条"
    );
    let area = app.last_hits.sticky_fold.area;
    click(&mut app, area.x + 2, area.y);
    assert!(!app.transcript.is_read_group_expanded(group_id));
    assert!(!app.transcript.is_turn_fold_collapsed(anchor_id));

    // 6. 滚入展开的 web_fetch 中部：应吸顶展示 web_fetch 标题，点击收起后锚定回原位
    term.draw(|f| app.render(f)).unwrap();
    let web_start = app.last_hits.entry_starts[&web_id];
    app.scroll = web_start + 10;
    term.draw(|f| app.render(f)).unwrap();
    assert_eq!(
        app.last_hits.sticky_fold.action,
        Some(StickyFoldAction::Entry(web_id))
    );
    let web_bar = row_text(
        &app,
        app.last_hits.sticky_fold.area.y,
        app.last_hits.sticky_fold.area.x,
        app.last_hits.sticky_fold.area.right(),
    );
    assert!(
        web_bar.contains("deepmind.google") && web_bar.contains("▴ 收起"),
        "web_fetch 吸顶栏应保留目标标题与收起徽标：{web_bar:?}"
    );
    let area = app.last_hits.sticky_fold.area;
    click(&mut app, area.x + 2, area.y);
    assert_eq!(app.scroll, web_start);

    // 7. 此时 web_fetch 已收起，继续滚动在工作过程内部其余步骤中：外层 TurnFold 吸顶，点击即收起整段工作过程
    term.draw(|f| app.render(f)).unwrap();
    app.scroll = web_start + 3;
    term.draw(|f| app.render(f)).unwrap();
    assert_eq!(
        app.last_hits.sticky_fold.action,
        Some(StickyFoldAction::TurnFold(anchor_id)),
        "工作过程内部无内层长展开块时应吸顶展示外层 TurnFold"
    );
    let area = app.last_hits.sticky_fold.area;
    click(&mut app, area.x + 2, area.y);
    assert!(app.transcript.is_turn_fold_collapsed(anchor_id));
}

#[test]
fn sticky_fold_collapses_expanded_long_user_message_and_supports_transparent_english() {
    let (mut app, mut term) = make_app(96, 24, true);
    app.tool_labels = ToolLabelStyle::Semantic;

    // 1. 构造 32 行超长用户消息并手动展开全部
    let long_user: String = (1..=32)
        .map(|i| format!("Long user requirement line #{i:02} for sticky fold test"))
        .collect::<Vec<_>>()
        .join("\n");
    app.transcript.push_user(long_user, Vec::new());
    let uid = app.transcript.entries[0].id;
    app.transcript.reveal_fold(uid, FoldSection::UserText, true);
    app.transcript
        .append_assistant("Short ack reply.\n\nSecond paragraph.");

    // 2. 滚入超长用户消息中部：透明主题 + 英文风格下显示 `[▴ Collapse]` 且不重复用户消息首行
    app.scroll = 12;
    term.draw(|f| app.render(f)).unwrap();
    assert_eq!(
        app.last_hits.sticky_fold.action,
        Some(StickyFoldAction::UserFold(uid))
    );
    let area = app.last_hits.sticky_fold.area;
    let bar = row_text(&app, area.y, area.x, area.right());
    assert!(
        bar.contains("Expanded user message") && bar.contains("[▴ Collapse]"),
        "透明英文主题下展开长用户消息吸顶栏渲染不符：{bar:?}"
    );

    // 3. 点击吸顶栏：折回默认 8 行并锚定回顶部
    click(&mut app, area.x + 4, area.y);
    assert_eq!(app.scroll, 0);
    term.draw(|f| app.render(f)).unwrap();
    assert!(
        app.last_hits.sticky_fold.action.is_none(),
        "折回 8 行后吸顶折叠栏应自动隐去"
    );
}
