//! 工具标签风格与语义动词映射纯单元测试。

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
        s.work_status_label(WorkStatusKind::PreparingTool),
        "Preparing tool call"
    );
    assert_eq!(
        ToolLabelStyle::Zh.work_status_label(WorkStatusKind::PreparingTool),
        "正在准备工具调用"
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
