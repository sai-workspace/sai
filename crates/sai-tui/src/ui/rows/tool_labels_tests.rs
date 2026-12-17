//! 工具标签风格与实时状态切换回归测试（从 `tool_labels.rs` 拆出以保持单文件精简）。

use super::tool_labels::{ToolLabelStyle, WorkStatusKind};

#[test]
fn parses_and_serializes_tool_label_styles() {
    assert_eq!(ToolLabelStyle::default(), ToolLabelStyle::Zh);
    assert_eq!(ToolLabelStyle::parse("zh"), Some(ToolLabelStyle::Zh));
    assert_eq!(ToolLabelStyle::parse("中文"), Some(ToolLabelStyle::Zh));
    assert_eq!(ToolLabelStyle::parse("en"), Some(ToolLabelStyle::Semantic));
    assert_eq!(
        ToolLabelStyle::parse("semantic"),
        Some(ToolLabelStyle::Semantic)
    );
    assert_eq!(
        ToolLabelStyle::parse("语义"),
        Some(ToolLabelStyle::Semantic)
    );
    assert_eq!(ToolLabelStyle::parse("unknown"), None);

    assert_eq!(
        serde_json::to_string(&ToolLabelStyle::Zh).unwrap(),
        "\"zh\""
    );
    assert_eq!(
        serde_json::to_string(&ToolLabelStyle::Semantic).unwrap(),
        "\"en\""
    );
    assert_eq!(
        serde_json::from_str::<ToolLabelStyle>("\"semantic\"").unwrap(),
        ToolLabelStyle::Semantic
    );
    assert_eq!(
        serde_json::from_str::<ToolLabelStyle>("\"chinese\"").unwrap(),
        ToolLabelStyle::Zh
    );
}

#[test]
fn semantic_verbs_reflect_tool_kind_and_tense() {
    let s = ToolLabelStyle::Semantic;
    assert_eq!(
        s.tool_verb("execute", "run_command", "in_progress"),
        "Running"
    );
    assert_eq!(s.tool_verb("execute", "run_command", "completed"), "Ran");
    assert_eq!(s.tool_verb("read", "read_file", "in_progress"), "Reading");
    assert_eq!(s.tool_verb("read", "read_file", "completed"), "Read");
    assert_eq!(s.tool_verb("edit", "edit_file", "in_progress"), "Editing");
    assert_eq!(s.tool_verb("edit", "edit_file", "completed"), "Edited");
    assert_eq!(s.tool_verb("edit", "write_file", "in_progress"), "Writing");
    assert_eq!(s.tool_verb("edit", "write_file", "completed"), "Wrote");
    assert_eq!(
        s.tool_verb("search", "grep_search", "completed"),
        "Searched"
    );
    assert_eq!(s.tool_verb("fetch", "web_fetch", "completed"), "Fetched");
    assert_eq!(s.tool_verb("other", "ask_question", "completed"), "Asked");
    assert_eq!(
        s.tool_verb("jev_route", "jev_route", "in_progress"),
        "Jev Routing"
    );
    assert_eq!(
        s.tool_verb("jev_route", "jev_route", "completed"),
        "Jev Route"
    );
    assert_eq!(
        s.tool_verb("jev_audit", "jev_audit", "in_progress"),
        "Jev Auditing"
    );
    assert_eq!(
        s.tool_verb("jev_audit", "jev_audit", "escalated"),
        "Jev Audit"
    );
    assert_eq!(
        ToolLabelStyle::Zh.tool_verb("jev_route", "jev_route", "completed"),
        "Jev 路由"
    );
    assert_eq!(
        ToolLabelStyle::Zh.tool_verb("jev_audit", "jev_audit", "completed"),
        "Jev 审计"
    );
    assert_eq!(
        s.tool_verb("other", "custom_mcp", "completed"),
        "custom_mcp"
    );
    assert_eq!(s.read_group_prefix(true), "Exploring ");
    assert_eq!(s.read_group_prefix(false), "Explored ");
    assert_eq!(s.read_group_expanded_header(3, false), "Explored · 3 reads");
    assert_eq!(s.thought_label(true), "Thinking");
    assert_eq!(s.thought_label(false), "Thought");
    assert_eq!(s.plan_title(), "Todos");
    assert_eq!(s.todo_bar_badge(2, 3), "Todos 2/3");
    assert_eq!(s.todo_bar_toggle_hint(true), "▴ Ctrl+T Hide");
    assert_eq!(s.todo_bar_toggle_hint(false), "▸ Ctrl+T Show");
    assert_eq!(s.work_status_label(WorkStatusKind::Thinking), "Thinking");
    assert_eq!(s.work_status_label(WorkStatusKind::Running), "Running");
    assert_eq!(
        s.work_status_label(WorkStatusKind::Generating),
        "Generating"
    );
    assert_eq!(
        s.work_status_label(WorkStatusKind::JevRouting),
        "Jev Routing"
    );
    assert_eq!(
        s.work_status_label(WorkStatusKind::JevAuditing),
        "Jev Auditing"
    );
    assert_eq!(
        ToolLabelStyle::Zh.work_status_label(WorkStatusKind::JevRouting),
        "Jev 路由评估中"
    );
    assert_eq!(
        ToolLabelStyle::Zh.work_status_label(WorkStatusKind::JevAuditing),
        "Jev 权限审计中"
    );
    assert_eq!(
        ToolLabelStyle::Zh.work_status_label(WorkStatusKind::Editing),
        "正在编辑"
    );
    assert_eq!(
        ToolLabelStyle::Zh.work_status_label(WorkStatusKind::Working),
        "正在处理"
    );
}

#[test]
fn switching_tool_labels_updates_thought_bottom_pulse_and_tasks_live() {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use unicode_width::UnicodeWidthStr;

    use crate::acp::PlanItem;
    use crate::app::App;
    use crate::theme::{self, ThemePreset};

    fn screen_text(term: &Terminal<TestBackend>) -> String {
        let buf = term.backend().buffer();
        let mut out = String::new();
        for y in 0..buf.area.height {
            let mut x = 0u16;
            while x < buf.area.width {
                let sym = buf[(x, y)].symbol();
                out.push_str(sym);
                x += u16::try_from(sym.width()).unwrap_or(1).max(1);
            }
            out.push('\n');
        }
        out
    }

    theme::init(ThemePreset::CatppuccinMocha, true);
    let mut app = App::new(None, "/tmp/agy-tui".into(), None, true, false);
    app.connecting = false;
    app.busy = true;
    app.transcript
        .push_user("分析并推进任务".into(), Vec::new());
    app.transcript.update_plan(vec![
        PlanItem {
            content: "检查思考渲染".into(),
            status: "completed".into(),
        },
        PlanItem {
            content: "检查任务条渲染".into(),
            status: "in_progress".into(),
        },
    ]);
    app.transcript.append_thought("正在排查标签状态");

    let mut term = Terminal::new(TestBackend::new(120, 32)).unwrap();

    // 1. 中文风格下应显示「思考中」「待办」（Todos 默认单行收起）
    term.draw(|f| app.render(f)).unwrap();
    let zh = screen_text(&term);
    assert!(zh.contains("思考中"), "expected zh thought/pulse:\n{zh}");
    assert!(
        zh.contains("待办 · 1/2"),
        "expected zh timeline todos card:\n{zh}"
    );
    assert!(
        zh.lines()
            .any(|l| l.contains("待办") && l.trim_end().ends_with("1/2")),
        "expected zh sidebar todos:\n{zh}"
    );

    // 2. 切换 /lang en 后，思考块、底部流光动效、时间线待办卡与侧边栏同步切换为英文 Todos
    app.submit_text("/lang en".into());
    term.draw(|f| app.render(f)).unwrap();
    let en = screen_text(&term);
    assert!(
        en.contains("Thinking"),
        "expected en Thinking thought & pulse:\n{en}"
    );
    assert!(
        !en.contains("思考中"),
        "unexpected zh 思考中 in en mode:\n{en}"
    );
    assert!(
        en.contains("Todos · 1/2"),
        "expected en timeline todos card:\n{en}"
    );
    assert!(
        en.lines()
            .any(|l| l.contains("Todos") && l.trim_end().ends_with("1/2")),
        "expected en sidebar todos:\n{en}"
    );
    assert!(!en.contains("待办"), "unexpected zh 待办 in en mode:\n{en}");

    // 2.5 手动展开底栏 Todos（Ctrl+T / /todos expand）后应显示底部 Todos 条与英文切换提示
    app.todo_bar_expanded = true;
    term.draw(|f| app.render(f)).unwrap();
    let en_exp = screen_text(&term);
    assert!(
        en_exp.contains("Todos 1/2"),
        "expected en bottom todo bar:\n{en_exp}"
    );
    assert!(
        en_exp.contains("Ctrl+T Hide"),
        "expected en todo bar toggle hint:\n{en_exp}"
    );

    // 3. 思考完成后应由 Thinking 切换为 Thought
    app.transcript.append_assistant("已完成排查。");
    app.busy = false;
    term.draw(|f| app.render(f)).unwrap();
    let done_en = screen_text(&term);
    assert!(
        done_en.contains("Thought"),
        "expected completed en Thought:\n{done_en}"
    );
}

#[test]
fn switching_tool_labels_command_and_picker_updates_rendered_rows_live() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use unicode_width::UnicodeWidthStr;

    use crate::app::{App, UserPrefs};
    use crate::theme::{self, ThemePreset};
    use crate::ui::overlay::PickerKind;

    fn screen_text(term: &Terminal<TestBackend>) -> String {
        let buf = term.backend().buffer();
        let mut out = String::new();
        for y in 0..buf.area.height {
            let mut x = 0u16;
            while x < buf.area.width {
                let sym = buf[(x, y)].symbol();
                out.push_str(sym);
                x += u16::try_from(sym.width()).unwrap_or(1).max(1);
            }
            out.push('\n');
        }
        out
    }

    theme::init(ThemePreset::CatppuccinMocha, true);
    let mut app = App::new(None, "/tmp/agy-tui".into(), None, false, false);
    app.connecting = false;
    app.transcript
        .push_user("检查并修复代码".into(), Vec::new());

    // 1. 构造连续读取组、命令执行与编辑工具
    for (cid, path) in [("r1", "src/a.rs"), ("r2", "src/b.rs")] {
        app.transcript.upsert_tool(
            cid.into(),
            Some("read_file".into()),
            Some(path.into()),
            Some("read".into()),
            Some("completed".into()),
            Some(serde_json::json!({ "Path": path })),
            Some("1: fn demo() {}".into()),
            Vec::new(),
        );
    }
    app.transcript.upsert_tool(
        "c_run".into(),
        Some("run_command".into()),
        Some("cargo test".into()),
        Some("execute".into()),
        Some("completed".into()),
        Some(serde_json::json!({ "CommandLine": "cargo test" })),
        Some("ok".into()),
        Vec::new(),
    );
    app.transcript.upsert_tool(
        "c_edit".into(),
        Some("edit_file".into()),
        Some("src/a.rs".into()),
        Some("edit".into()),
        Some("completed".into()),
        None,
        None,
        Vec::new(),
    );

    let mut term = Terminal::new(TestBackend::new(90, 26)).unwrap();

    // 2. 默认中文风格渲染
    term.draw(|f| app.render(f)).unwrap();
    let zh = screen_text(&term);
    assert!(
        zh.contains("探索 a.rs b.rs ▸"),
        "expected zh explore group:\n{zh}"
    );
    assert!(
        zh.contains("执行 · $ cargo test"),
        "expected zh execute row:\n{zh}"
    );
    assert!(
        zh.contains("编辑 · src/a.rs"),
        "expected zh edit row:\n{zh}"
    );

    // 3. 通过统一开关 /lang en 实时切换为英文界面与语义英文工具标签
    app.submit_text("/lang en".into());
    assert_eq!(app.tool_labels, ToolLabelStyle::Semantic);
    term.draw(|f| app.render(f)).unwrap();
    let en = screen_text(&term);
    assert!(
        en.contains("Explored a.rs b.rs ▸"),
        "expected en explored group:\n{en}"
    );
    assert!(
        en.contains("Ran · $ cargo test"),
        "expected en ran row:\n{en}"
    );
    assert!(
        en.contains("Edited · src/a.rs"),
        "expected en edited row:\n{en}"
    );

    // 4. 通过无参 /lang 打开统一语言选择器并回车切回中文
    app.submit_text("/lang".into());
    assert!(
        app.picker
            .as_ref()
            .is_some_and(|p| p.kind == PickerKind::ToolLabels)
    );
    app.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(app.picker.is_none());
    assert_eq!(app.tool_labels, ToolLabelStyle::Zh);

    // 5. `/tools` 不再被本地语言开关劫持（留给内置内核展示工具暴露状态）
    app.submit_text("/tools".into());
    assert!(
        app.picker.is_none(),
        "/tools must not open language picker after unifying on /lang"
    );

    // 6. prefs.json 统一序列化为 "lang"，同时向后兼容读取旧版 "tool_labels" / "language" 与缺省回退
    let legacy: UserPrefs = serde_json::from_str(r#"{"theme":"nord"}"#).unwrap();
    assert_eq!(legacy.tool_labels, ToolLabelStyle::Zh);
    let legacy_key: UserPrefs =
        serde_json::from_str(r#"{"theme":"nord","tool_labels":"en"}"#).unwrap();
    assert_eq!(legacy_key.tool_labels, ToolLabelStyle::Semantic);
    let serialized = serde_json::to_value(&legacy_key).unwrap();
    assert_eq!(serialized["lang"], "en");
    assert!(
        serialized.get("tool_labels").is_none(),
        "prefs.json should serialize unified `lang` key instead of `tool_labels`"
    );
    let roundtrip: UserPrefs = serde_json::from_value(serialized).unwrap();
    assert_eq!(roundtrip.tool_labels, ToolLabelStyle::Semantic);
}
