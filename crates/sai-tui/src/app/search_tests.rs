//! 【终端搜索】【交互回归】覆盖模糊评分、跨字段组合、选择确认与作用域隔离。

use super::App;
use crate::fuzzy::{Query, ranked};
use crate::ui::overlay::{PickerItem, PickerKind, PickerState, ResumeScope};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::{Terminal, backend::TestBackend, style::Modifier};

/// 【终端搜索】【有序子序列】无参数，验证连续优先、跳字、大小写、同分稳定与空查询，不返回值。
#[test]
fn fuzzy_ranking_is_stable_and_supports_unicode() {
    let items = ["a---b---c", "abc-1", "abc", "abc-2", "acb", "ABc"];
    let filter = |q| ranked(q, items, |&s| [s]);
    assert_eq!(filter("abc"), ["abc", "ABc", "abc-1", "abc-2", "a---b---c"]);
    assert_eq!(filter("   "), items);
    assert_eq!(filter("^abc !2"), ["abc", "ABc", "abc-1"]);
    assert_eq!(filter("'abc 2$"), ["abc-2"]);
    assert_eq!(filter("!abc"), ["a---b---c", "acb"]);
    assert!(Query::new("工配 sr").matches(&["配置/src", "工作区配置"]));
    assert!(!Query::new("工配 sr !src").matches(&["配置/src", "工作区配置"]));
    assert!(!Query::new("工配").matches(&["工作区", "配置"]));
    assert_eq!(Query::new("'脚本").indices("测试脚本"), [2, 3]);
    assert!(Query::new("éco").matches(&["ÉCOLE"]));
    let long = "a".repeat(5000);
    assert!(Query::new(&long).matches(&[&long]));
}

/// 【终端搜索】【会话范围】无参数，验证分词跨字段、作用域限制、排序后原始下标与导航，不返回值。
#[test]
fn resume_scope_is_applied_before_fuzzy_matching() {
    let mut rows = vec![
        PickerItem::simple("one", "测试脚本", "/work/demo", false),
        PickerItem::simple("two", "测本", "/work/demo", false),
        PickerItem::simple("three", "测本", "/work/another", false),
    ];
    rows[0].same_cwd = true;
    let mut picker = PickerState::new(PickerKind::Resume, "", rows, 0);
    picker.scope = ResumeScope::CurrentDir;
    picker.query = "dm 测本".into();
    assert_eq!(picker.filtered().len(), 1);
    assert_eq!(picker.selected_item().unwrap().id, "one");
    picker.toggle_scope();
    assert_eq!(
        picker
            .filtered()
            .iter()
            .map(|(i, _)| *i)
            .collect::<Vec<_>>(),
        [1, 0]
    );
    assert_eq!(picker.selected_item().unwrap().id, "two");
    picker.move_down();
    assert_eq!(picker.selected_item().unwrap().id, "one");
    picker.query = "dm 测本 !脚本".into();
    assert_eq!(picker.filtered().len(), 1);
    picker.toggle_scope();
    assert!(picker.selected_item().is_none());
}

/// 【终端搜索】【斜杠命令】无参数，验证缩写只补全不执行，完整命令优先且不改写自由参数，无返回值。
#[test]
fn slash_fuzzy_completion_keeps_arguments_and_submit_semantics() {
    let mut app = App::new(None, "/tmp/sai-search".into(), None, true, false);
    app.tool_labels = crate::i18n::UiLang::Semantic;
    app.editor.set_text("/mdl");
    assert_eq!(
        app.active_completion_menu().unwrap().items[0].label,
        "/model"
    );
    app.handle_key(KeyCode::Enter.into());
    assert_eq!(app.editor.text().trim(), "/model");
    assert!(app.picker.is_none());
    app.editor.set_text("/resume");
    assert_eq!(
        app.active_completion_menu().unwrap().items[0].label,
        "/resume"
    );
    app.editor.set_text("/goal rsm");
    assert!(app.active_completion_menu().is_none());
}

/// 【终端搜索】【历史样本】无参数，返回含多行历史和未发草稿的搜索界面。
fn history() -> App {
    let mut app = App::new(None, "/tmp/sai-search".into(), None, true, false);
    app.connecting = false;
    for text in ["Cargo Test\n核心模块", "Cargo Tools 试验", "其他正文"] {
        app.editor.set_text(text);
        app.editor.take_and_record();
    }
    app.editor.set_text("原始草稿");
    app.handle_key(KeyEvent::new(KeyCode::Char('h'), KeyModifiers::CONTROL));
    app
}

/// 【终端搜索】【历史回填】无参数，验证输入、粘贴、快捷键、隐藏下标与回车恢复原文，不返回值。
#[test]
fn history_uses_visible_text_and_recalls_original() {
    let mut app = history();
    let ctrl = |c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL);
    app.handle_paste("0".into());
    assert!(app.picker.as_ref().unwrap().filtered().is_empty());
    app.handle_key(ctrl('u'));
    app.handle_key(KeyCode::Char('c').into());
    app.handle_paste("rg".into());
    assert_eq!(app.picker.as_ref().unwrap().filtered().len(), 2);
    app.handle_key(ctrl('n'));
    assert_eq!(app.picker.as_ref().unwrap().selected, 1);
    app.handle_key(ctrl('p'));
    assert_eq!(app.picker.as_ref().unwrap().selected, 0);
    app.handle_paste("\n核块".into());
    assert_eq!(app.editor.text(), "原始草稿");
    assert_eq!(app.picker.as_ref().unwrap().filtered().len(), 1);
    app.handle_key(KeyCode::Enter.into());
    assert_eq!(app.editor.text(), "Cargo Test\n核心模块");
    assert!(app.transcript.entries.is_empty());
}

/// 【终端搜索】【点击回填】无参数，验证首行高亮和鼠标热区指向排序后的记录，不返回值。
#[test]
fn mouse_accepts_visible_fuzzy_result_and_marks_matched_characters() {
    let mut app = history();
    app.handle_paste("tst".into());
    let mut term = Terminal::new(TestBackend::new(80, 24)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let (rect, idx) = app.last_hits.overlay.picker.items[0];
    assert_eq!(idx, 0);
    let marked: String = (rect.x..rect.right())
        .filter_map(|x| {
            let cell = &term.backend().buffer()[(x, rect.y)];
            cell.modifier
                .contains(Modifier::UNDERLINED)
                .then_some(cell.symbol())
        })
        .collect();
    assert_eq!(marked, "Tst");
    for kind in [
        MouseEventKind::Down(MouseButton::Left),
        MouseEventKind::Up(MouseButton::Left),
    ] {
        app.handle_mouse(MouseEvent {
            kind,
            column: rect.x + 2,
            row: rect.y,
            modifiers: KeyModifiers::NONE,
        });
    }
    assert!(app.picker.is_none());
    assert_eq!(app.editor.text(), "Cargo Test\n核心模块");
}
