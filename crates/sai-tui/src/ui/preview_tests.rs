//! 【终端】【内容预览】验证真实帧的键鼠命中、源码内容、排版与图像位置。

use crate::app::App;
use crate::i18n::UiLang;
use crate::markdown::preview::{self, Kind};
use crate::term_image::{ImageProtocol, probe::test_override};
use crate::theme::{self, ThemePreset};
use crate::ui::rows::InlineAction;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::{Terminal, backend::TestBackend};

const MIXED: &str = concat!(
    "## 示例\n\n",
    "```md\n**重点** 和 `code`\n```\n\n",
    "```mermaid\nflowchart LR\nA[输入] --> B[输出]\n```\n\n",
    "$$\\frac{1}{2}$$\n\n",
    "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"80\" height=\"40\"><rect width=\"80\" height=\"40\" fill=\"red\"/></svg>\n"
);

/// 【终端】【预览夹具】将消息 text 加入会话并返回指定宽度 width 的应用和终端。
fn setup(text: &str, width: u16) -> (App, Terminal<TestBackend>) {
    theme::init(ThemePreset::MiyuLavender, true);
    let mut app = App::new(None, "workspace".into(), None, false, false);
    app.connecting = false;
    app.tool_labels = UiLang::Zh;
    app.transcript.session_id = Some("preview".into());
    app.transcript.append_assistant(text);
    (app, Terminal::new(TestBackend::new(width, 54)).unwrap())
}

/// 【终端】【预览截图】绘制 app，返回终端 term 的可见正文，保留每个宽字符一次。
fn frame(app: &mut App, term: &mut Terminal<TestBackend>) -> String {
    term.draw(|f| app.render(f)).unwrap();
    let area = app.last_hits.body_text;
    let buffer = term.backend().buffer();
    let mut lines = Vec::new();
    for y in area.y..area.bottom() {
        let mut line = String::new();
        let mut x = area.x;
        while x < area.right() {
            let s = buffer[(x, y)].symbol();
            line.push_str(s);
            x += unicode_width::UnicodeWidthStr::width(s).max(1) as u16;
        }
        lines.push(line.trim_end().to_owned());
    }
    lines.join("\n").trim_end().to_owned()
}

/// 【终端】【预览操作】发送按键 f，按 shift 指定是否选块，重绘 app 和 term 后返回正文。
fn press(app: &mut App, term: &mut Terminal<TestBackend>, f: u8, shift: bool) -> String {
    app.handle_key(KeyEvent::new(
        KeyCode::F(f),
        if shift {
            KeyModifiers::SHIFT
        } else {
            KeyModifiers::NONE
        },
    ));
    frame(app, term)
}

/// 【终端】【预览悬停】将 app 的指针移至正文屏幕行 row，返回 term 重绘后的文本。
fn hover(app: &mut App, term: &mut Terminal<TestBackend>, row: u16) -> String {
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Moved,
        column: app.last_hits.body_text.x + 2,
        row,
        modifiers: KeyModifiers::NONE,
    });
    frame(app, term)
}

/// 【终端】【切换模式】选块、全文和局部模式互不干扰，源码模式移除对应图像。
#[test]
fn mixed_blocks_keep_focus_and_restore_kitty_images() {
    test_override::set(Some(ImageProtocol::Kitty));
    let (mut app, mut term) = setup(MIXED, 86);
    let screen = frame(&mut app, &mut term);
    println!("{screen}");
    assert_eq!(app.last_hits.previews.len(), 5, "{screen}");
    assert_eq!(app.last_hits.image_placements.len(), 2);
    assert!(!screen.contains("Markdown · 全文") && !screen.contains("Markdown · Message"));
    assert!(!screen.contains("**重点**"));
    assert!(!screen.contains("复制源码") && app.last_hits.inline_buttons.is_empty());
    let row = app.last_hits.previews[2].visible.start + 1;
    let over = hover(&mut app, &mut term, row);
    assert!(over.contains("Mermaid  预览 源码 复制源码"), "{over}");
    assert_eq!(over.matches("复制源码").count(), 1);
    assert!(!hover(&mut app, &mut term, 0).contains("复制源码"));
    assert!(!screen.contains("F7") && !screen.contains("F6") && !screen.contains("F5"));
    assert!(
        app.last_hits
            .previews
            .iter()
            .all(|p| !p.failed && !p.showing_source)
    );
    // 1. 选择首块后连续切换，布局改变也应返回原块
    press(&mut app, &mut term, 6, true);
    let source = press(&mut app, &mut term, 6, false);
    assert!(
        source.contains("**重点**") && !source.contains("F6"),
        "{source}"
    );
    assert!(!press(&mut app, &mut term, 6, false).contains("**重点**"));
    press(&mut app, &mut term, 6, true);
    assert!(press(&mut app, &mut term, 6, false).contains("flowchart LR"));
    press(&mut app, &mut term, 6, true);
    press(&mut app, &mut term, 6, false);
    assert_eq!(app.last_hits.image_placements.len(), 1);
    assert!(app.last_hits.previews[2].showing_source && app.last_hits.previews[3].showing_source);
    // 2. 全文切换恢复局部状态，复制数据不带操作栏和软换行
    let raw = press(&mut app, &mut term, 7, false);
    assert!(
        raw.contains("```mermaid") && raw.contains("## 示例"),
        "{raw}"
    );
    assert_eq!(app.last_hits.previews.len(), 1);
    assert_eq!(app.last_hits.previews[0].source.as_ref(), MIXED);
    assert!(app.last_hits.image_placements.is_empty());
    press(&mut app, &mut term, 7, false);
    assert_eq!(app.last_hits.image_placements.len(), 1);
    assert!(app.last_hits.previews[2].showing_source && app.last_hits.previews[3].showing_source);
    test_override::set(None);
}

/// 【终端】【鼠标切换】窄屏中英文操作栏均能往返切换，引用前缀不进入复制内容。
#[test]
fn narrow_nested_buttons_switch_without_copying_controls() {
    for lang in [UiLang::Zh, UiLang::Semantic] {
        let (mut app, mut term) = setup("> ```markdown\n> **说明**\n> ```", 32);
        app.tool_labels = lang;
        frame(&mut app, &mut term);
        for source in [true, false] {
            let row = app.last_hits.previews[1].visible.start;
            let screen = hover(&mut app, &mut term, row);
            println!("{screen}");
            let (x, y) = app
                .last_hits
                .inline_buttons
                .iter()
                .find_map(|(&y, (_, buttons))| {
                    buttons
                        .iter()
                        .find(|b| b.action == InlineAction::Preview { block: 1, source })
                        .map(|b| (app.last_hits.body.x + b.col_start + 1, y))
                })
                .expect("窄屏应保留切换按钮");
            assert!(x < app.last_hits.body_text.right());
            app.handle_mouse(MouseEvent {
                kind: MouseEventKind::Moved,
                column: x,
                row: y,
                modifiers: KeyModifiers::NONE,
            });
            for kind in [
                MouseEventKind::Down(MouseButton::Left),
                MouseEventKind::Up(MouseButton::Left),
            ] {
                app.handle_mouse(MouseEvent {
                    kind,
                    column: x,
                    row: y,
                    modifiers: KeyModifiers::NONE,
                });
                frame(&mut app, &mut term);
            }
            let after = frame(&mut app, &mut term);
            let block = &app.last_hits.previews[1];
            assert_eq!(block.showing_source, source, "{after}");
            assert_eq!(block.source.as_ref(), "**说明**\n");
        }
    }
}

/// 【终端】【异常回退】未闭合围栏和普通正文不产生按钮，空块保留操作栏，失败块显示源码。
#[test]
fn streaming_empty_and_invalid_blocks_keep_source_readable() {
    let render = |text: &str| preview::render(text, 66, &Default::default());
    for text in [
        "普通短消息",
        "```svg\n<svg",
        "```mermaid\nflowchart LR\n",
        "```rust\nlet a = 1;\n",
    ] {
        assert!(render(text).cards.is_empty(), "{text}");
    }
    let empty = render("```md\n```");
    assert_eq!(empty.cards.len(), 1);
    assert!(empty.cards[0].row < empty.lines.len());
    let broken = render("```svg\ninvalid\n```");
    assert!(broken.cards[0].failed && broken.cards[0].showing_source);
    assert!(broken.images.is_empty());
    assert_eq!(broken.cards[0].source.as_ref(), "invalid\n");
    for (lang, kind) in [
        ("latex", Kind::Math),
        ("tex", Kind::Math),
        ("math", Kind::Math),
        ("mdown", Kind::Markdown),
    ] {
        let result = render(&format!("```{lang}\nx^2\n```"));
        assert_eq!(result.cards[0].kind, kind);
        assert!(!result.cards[0].failed);
    }
}

/// 【终端】【代码预览】无参数，核对标签右侧按钮位置、首行、源文本和切换状态，无返回值。
#[test]
fn ordinary_code_places_controls_after_label_and_preserves_body() {
    for (message, label) in [
        ("```rust\nlet a = 1;\n```", "rust"),
        ("```\nlet a = 1;\n```", "Code"),
        ("    let a = 1;\n", "Code"),
    ] {
        let (mut app, mut term) = setup(message, 62);
        app.tool_labels = UiLang::Semantic;
        for source in [false, true, false] {
            let idle = frame(&mut app, &mut term);
            assert!(idle.lines().any(|line| line.trim() == label), "{idle}");
            assert!(app.last_hits.inline_buttons.is_empty());
            let row = app.last_hits.previews[0].visible.start + 1;
            let screen = hover(&mut app, &mut term, row);
            assert!(
                screen
                    .lines()
                    .any(|line| line.trim() == format!("{label}  Preview Source Copy source")),
                "{screen}"
            );
            assert!(screen.contains("let a = 1;"), "{screen}");
            let target = &app.last_hits.previews[0];
            assert_eq!(target.source.as_ref(), "let a = 1;\n");
            assert!(!target.failed && target.showing_source == source);
            let (y, copy) = app
                .last_hits
                .inline_buttons
                .iter()
                .find_map(|(&y, (_, buttons))| {
                    buttons
                        .iter()
                        .find(|b| b.action == InlineAction::CopySource { block: 1 })
                        .map(|b| (y, b))
                })
                .unwrap();
            assert_eq!(
                term.backend().buffer()[(app.last_hits.body.x + copy.col_start + 1, y)].symbol(),
                "C"
            );
            press(&mut app, &mut term, 6, false);
        }
    }
}

/// 【终端】【正文分割线】验证过程折叠与正文间仅以单行半屏分割线分隔，悬停时左侧切换为操作栏。
#[test]
fn document_divider_replaces_double_gap_and_reveals_controls_on_hover() {
    theme::init(ThemePreset::MiyuLavender, false);
    let mut app = App::new(None, "workspace".into(), None, false, false);
    app.connecting = false;
    app.tool_labels = UiLang::Semantic;
    app.transcript.session_id = Some("divider".into());
    app.transcript.push_user("搜索资料".into(), Vec::new());
    app.transcript.append_thought("先检索");
    app.transcript.upsert_tool(
        "call-1".into(),
        Some("web_search".into()),
        Some("搜索 browse-use".into()),
        Some("search".into()),
        Some("completed".into()),
        None,
        Some("ok".into()),
        Vec::new(),
    );
    app.transcript
        .append_assistant("这里有 `browse-use` 的说明：\n\n- 条目一");
    app.transcript.finish_turn("test-model", "end_turn", None);

    let mut term = Terminal::new(TestBackend::new(86, 30)).unwrap();
    let idle = frame(&mut app, &mut term);
    let lines: Vec<&str> = idle.lines().collect();
    let fold_idx = lines
        .iter()
        .position(|line| line.contains("Collapsed process"))
        .expect("collapsed process row");
    let body_idx = lines
        .iter()
        .position(|line| line.contains("browse-use"))
        .expect("assistant body row");
    assert_eq!(body_idx, fold_idx + 2, "{idle}");
    let divider = lines[fold_idx + 1];
    assert!(
        !divider.is_empty() && divider.chars().all(|ch| ch == '─'),
        "{idle}"
    );

    let doc_row = app.last_hits.previews[0].visible.start;
    let hovered = hover(&mut app, &mut term, doc_row);
    let hovered_line = hovered.lines().nth(fold_idx + 1).expect("hovered divider");
    assert!(
        hovered_line.starts_with("Preview Source Copy source ─"),
        "{hovered}"
    );
}

/// 【终端】【会话隔离】不同会话复用消息编号时不共享模式，切回原会话恢复原模式。
#[test]
fn source_mode_is_local_to_session_and_worker() {
    let mut cache = super::rows::MdCache::new();
    let body = "```md\n# Hi\n```";
    cache.set_scope(Some("one"), None);
    cache.set_source(1, 1, true);
    assert!(cache.render(1, body, 48).cards[0].showing_source);
    for (session, worker) in [("one", Some("child")), ("two", None)] {
        cache.set_scope(Some(session), worker);
        assert!(!cache.render(1, body, 48).cards[0].showing_source);
        assert_eq!(cache.preview_focus(), None);
    }
    cache.set_scope(Some("one"), None);
    assert!(cache.render(1, body, 80).cards[0].showing_source);
}
