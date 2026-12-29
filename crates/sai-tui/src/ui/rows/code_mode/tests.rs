use super::*;
use crate::theme::{self, ThemePreset};
use serde_json::json;

/// 【正文渲染】【Code Mode 配色】无参数，验证 exec 头部动词、右侧命令片段、元徽标、pragma 行与失败输出使用主题语义色，无返回值。
#[test]
fn colors_exec_header_pragma_and_error_output() {
    theme::init(ThemePreset::MiyuLavender, true);
    let mut tr = Transcript::new();
    let input = json!({ "code": "const a = 1;", "yield_time_ms": 5000 });
    let output = "cell-1\nScript completed\nWall time 10ms";
    let id = tr.upsert_tool(
        "cm1".into(),
        Some("exec".into()),
        Some("exec".into()),
        Some("code_mode".into()),
        Some("completed".into()),
        Some(input.clone()),
        Some(output.into()),
        Vec::new(),
    );
    let mut rows = Vec::new();
    build_code_mode_tool(
        id,
        &tr,
        "exec",
        "exec",
        "code_mode",
        "completed",
        Some(&input),
        output,
        true,
        80,
        false,
        0,
        ToolLabelStyle::Zh,
        &mut rows,
    );
    let header = &rows[0];
    assert_eq!(header.spans[0].style, theme::good());
    let verb = header
        .spans
        .iter()
        .find(|s| s.style == theme::code_keyword().add_modifier(Modifier::BOLD))
        .expect("exec verb should use code keyword bold style");
    assert!(!verb.content.trim().is_empty());
    assert!(
        header
            .spans
            .contains(&Span::styled("const", theme::code_keyword()))
    );
    assert!(
        header
            .spans
            .contains(&Span::styled("1", theme::code_number()))
    );
    let badge = header
        .spans
        .iter()
        .find(|s| s.content.contains("JS"))
        .expect("JS meta badge");
    assert_eq!(badge.style, theme::accent());
    let pragma = rows
        .iter()
        .find(|r| r.spans.iter().any(|s| s.content.as_ref() == "@exec"))
        .expect("pragma row");
    let pragma_head = pragma
        .spans
        .iter()
        .find(|s| s.content.as_ref() == "@exec")
        .expect("pragma head");
    assert_eq!(pragma_head.style, theme::code_macro());

    let fail_input = json!({ "code": "throw new Error('boom');" });
    let fid = tr.upsert_tool(
        "cm2".into(),
        Some("exec".into()),
        Some("exec".into()),
        Some("code_mode".into()),
        Some("failed".into()),
        Some(fail_input.clone()),
        Some("boom".into()),
        Vec::new(),
    );
    rows.clear();
    build_code_mode_tool(
        fid,
        &tr,
        "exec",
        "exec",
        "code_mode",
        "failed",
        Some(&fail_input),
        "boom",
        true,
        80,
        false,
        0,
        ToolLabelStyle::Zh,
        &mut rows,
    );
    let failed_header = &rows[0];
    assert_eq!(failed_header.spans[0].style, theme::error());
    let failed_verb = failed_header
        .spans
        .iter()
        .find(|s| s.content.as_ref() != "✕ " && s.style == theme::error())
        .expect("failed verb should use error style");
    assert!(!failed_verb.content.trim().is_empty());
    assert!(
        failed_header
            .spans
            .contains(&Span::styled("throw", theme::code_keyword()))
    );
    assert!(
        failed_header
            .spans
            .contains(&Span::styled("'boom'", theme::code_string()))
    );
    let output_span = rows
        .iter()
        .flat_map(|r| r.spans.iter())
        .find(|s| s.content.as_ref() == "boom")
        .expect("error output span");
    assert_eq!(output_span.style, theme::error());
}

/// 【正文渲染】【Code Mode 配色】无参数，验证 wait 终止卡动词与徽标使用告警色且参数行首段使用强调色，无返回值。
#[test]
fn colors_terminate_wait_header_and_params() {
    theme::init(ThemePreset::MiyuLavender, true);
    let mut tr = Transcript::new();
    let input = json!({ "cell_id": "cell-9", "terminate": true });
    let id = tr.upsert_tool(
        "cm3".into(),
        Some("wait".into()),
        Some("wait".into()),
        Some("code_mode".into()),
        Some("completed".into()),
        Some(input.clone()),
        Some("terminated".into()),
        Vec::new(),
    );
    let mut rows = Vec::new();
    build_code_mode_tool(
        id,
        &tr,
        "wait",
        "wait",
        "code_mode",
        "completed",
        Some(&input),
        "terminated",
        true,
        80,
        false,
        0,
        ToolLabelStyle::Zh,
        &mut rows,
    );
    let header = &rows[0];
    assert!(
        header
            .spans
            .contains(&Span::styled("cell-9", theme::md_code()))
    );
    let verb = header
        .spans
        .iter()
        .find(|s| s.style == theme::warn().add_modifier(Modifier::BOLD))
        .expect("terminate verb should use warn bold style");
    assert!(verb.content.contains("Cell"));
    let badge = header
        .spans
        .iter()
        .find(|s| s.content.contains("已终止"))
        .expect("terminated badge");
    assert_eq!(badge.style, theme::warn());
    let meta = rows
        .iter()
        .find(|r| r.spans.iter().any(|s| s.content.as_ref() == "cell=cell-9"))
        .expect("wait params row");
    let head = meta
        .spans
        .iter()
        .find(|s| s.content.as_ref() == "cell=cell-9")
        .expect("wait param head");
    assert_eq!(head.style, theme::accent());
}

/// 【正文渲染】【脚本预览】用可选源码 code 和终端列宽 width 构建运行中的折叠工具，返回唯一的标题行。
fn exec_header(code: Option<&str>, width: u16) -> RenderRow {
    let input = code.map(|source| json!({ "code": source }));
    let mut rows = Vec::new();
    build_code_mode_tool(
        1,
        &Transcript::new(),
        "exec",
        "exec: inspect()",
        "code_mode",
        "in_progress",
        input.as_ref(),
        "",
        false,
        width,
        true,
        0,
        ToolLabelStyle::Zh,
        &mut rows,
    );
    assert_eq!(rows.len(), 1);
    rows.remove(0)
}

/// 【正文渲染】【脚本预览】核对明暗主题下调用、关键字、模板字符串与截断位置，无参数和返回值。
#[test]
fn collapsed_exec_colors_javascript_and_preserves_clipped_text() {
    let code = "text(await tools.bash({command:`rustfmt --edition 2024 && git diff --check`}));";
    for preset in [ThemePreset::MiyuNight, ThemePreset::MiyuDay] {
        theme::init(preset, true);
        // 1. 【正文渲染】【脚本预览】忽略首行注释，保留脚本行数和折叠操作
        let source = format!("// check\n{code}");
        let row = exec_header(Some(&source), 72);
        let text: String = row.spans.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(text.width(), 72);
        assert!(text.ends_with("… · JS · 2L ▸"), "{text}");
        assert_eq!(row.action, RowAction::Toggle);
        assert_eq!(row.copy_meta.content_left, 2);

        // 2. 【正文渲染】【脚本预览】截断发生在模板字符串内，省略号单独使用次要色
        for (word, color) in [
            ("text", theme::code_function()),
            ("await", theme::code_keyword()),
            ("bash", theme::code_function()),
            ("…", theme::faint()),
        ] {
            assert!(row.spans.contains(&Span::styled(word, color)), "{word}");
        }
        assert!(row.spans.iter().any(|span| {
            span.content.starts_with("`rustfmt") && span.style == theme::code_string()
        }));
    }
}

/// 【正文渲染】【脚本预览】检查中文和组合字符的截断结果，确认缺少脚本时标题沿用原色，无参数和返回值。
#[test]
fn exec_preview_keeps_graphemes_and_plain_fallback() {
    theme::init(ThemePreset::MiyuLavender, true);
    let code = "text('中文e\u{301}测试'); // preview";
    let prefix = "Code Mode · ";
    let suffix = " · JS · 1L ▸";
    for width in 32..=60 {
        let row = exec_header(Some(code), width);
        let text: String = row
            .spans
            .iter()
            .skip(1)
            .map(|s| s.content.as_ref())
            .collect();
        let room = usize::from(width) - 2 - prefix.width() - suffix.width();
        let expected = linebreak::clip(code, room as u16);
        assert_eq!(text, format!("{prefix}{expected}{suffix}"));
    }
    let fallback = exec_header(None, 60);
    assert!(
        fallback
            .spans
            .contains(&Span::styled("inspect()", theme::md_code()))
    );
}

/// 【正文渲染】【吸顶标题】在离屏终端展开长输出并滚动，检查脚本语法颜色，无参数和返回值。
#[test]
fn sticky_exec_header_retains_javascript_colors() {
    use crate::app::App;
    use crate::ui::sticky_fold::StickyFoldAction;
    use ratatui::{Terminal, backend::TestBackend};

    // 1. 【正文渲染】【吸顶标题】展开工具输出，将原标题滚出视口
    theme::init(ThemePreset::MiyuNight, true);
    let mut app = App::new(None, "workspace".into(), None, true, false);
    app.connecting = false;
    app.auto_follow = false;
    app.transcript.session_id = Some("exec-header".into());
    app.transcript.push_user("检查文件".into(), Vec::new());
    let id = app.transcript.upsert_tool(
        "cm4".into(),
        Some("exec".into()),
        Some("exec".into()),
        Some("code_mode".into()),
        Some("completed".into()),
        Some(json!({"code": "text(await tools.read({path:'main.rs'}));"})),
        Some("line\n".repeat(45)),
        Vec::new(),
    );
    app.transcript.set_entry_expanded(id, true);
    app.transcript
        .reveal_fold(id, FoldSection::ToolOutput, true);
    let mut term = Terminal::new(TestBackend::new(108, 24)).unwrap();
    term.draw(|frame| app.render(frame)).unwrap();
    app.scroll = app.last_hits.entry_starts[&id] + 8;
    term.draw(|frame| app.render(frame)).unwrap();

    // 2. 【正文渲染】【吸顶标题】检查实际终端单元格，确认吸顶背景保留原有前景色
    let hit = &app.last_hits.sticky_fold;
    assert_eq!(hit.action, Some(StickyFoldAction::Entry(id)));
    let area = hit.area;
    let title = app
        .last_hits
        .screen_snapshot
        .slice_row_text(area.y, area.x, area.right());
    for (word, style) in [
        ("await", theme::code_keyword()),
        ("read", theme::code_function()),
        ("'main.rs'", theme::code_string()),
    ] {
        let start = title.find(word).expect("missing JavaScript token");
        let x = area.x + title[..start].width() as u16;
        assert_eq!(
            Some(term.backend().buffer()[(x, area.y)].fg),
            style.fg,
            "{word}"
        );
    }
}
