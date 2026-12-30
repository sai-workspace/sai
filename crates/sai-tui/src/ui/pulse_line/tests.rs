//! 【终端】【状态行回归】验证输入模式与生成信息、提示和回底按钮的布局。

use super::{Span, busy_hints};
use crate::app::App;
use crate::i18n::UiLang;
use crate::theme::{self, ThemePreset};
use crate::ui::HoverTarget;
use crossterm::event::{KeyModifiers, MouseEvent, MouseEventKind};
use ratatui::Terminal;
use ratatui::backend::TestBackend;

/// 【终端】【速度布局】无参数，验证宽屏显示速度、窄屏优先保留后台快捷键，无返回值。
#[test]
fn speed_yields_to_background_hint_on_narrow_screens() {
    let build = |width| busy_hints(width, Some(Span::raw("≈23.4 tok/s")), "Alt+B Background");
    assert_eq!(build(80).to_string(), "Alt+B Background · ≈23.4 tok/s");
    assert_eq!(build(32).to_string(), "Alt+B Background");
}

/// 【本地终端】【布局回归】无参数，验证两种语言下入口与回底、提示、鼠标悬停及补全菜单互不干扰，无返回值。
#[test]
fn shell_toggle_stays_aligned_with_composer_and_yields_to_overlays() {
    let mut app = App::new(None, "/tmp".into(), None, false, true);
    app.connecting = false;
    app.auto_follow = false;
    app.scroll = 0;
    app.toast("短提示", false);
    for (width, lang, busy) in [
        (28, UiLang::Zh, true),
        (98, UiLang::Semantic, false),
        (140, UiLang::Zh, true),
    ] {
        app.tool_labels = lang;
        app.busy = busy;
        let mut term = Terminal::new(TestBackend::new(width, 24)).unwrap();
        term.draw(|frame| app.render(frame)).unwrap();
        let hits = &app.last_hits;
        let hit = hits.shell_toggle;
        assert_eq!(hit.right(), hits.input_area.right() - 1);
        assert_eq!(hit.y + 1, hits.input_area.y);
        assert_eq!(
            hits.screen_snapshot
                .slice_row_text(hit.y, hit.x, hit.right()),
            "Shell"
        );
        assert!(!hits.bottom_button.is_empty() && hits.bottom_button.right() < hit.x);
        if width >= 98 {
            assert!(
                hits.screen_snapshot
                    .slice_row_text(hit.y, 0, hit.x)
                    .contains("短提示")
            );
        }
        let hover = |column| MouseEvent {
            kind: MouseEventKind::Moved,
            column,
            row: hit.y,
            modifiers: KeyModifiers::NONE,
        };
        app.handle_mouse(hover(hit.right() - 1));
        assert_eq!(app.hover, HoverTarget::ShellToggle);
        app.handle_mouse(hover(hit.x - 1));
        assert_ne!(app.hover, HoverTarget::ShellToggle);
    }
    app.editor.set_text("/hel");
    let mut term = Terminal::new(TestBackend::new(98, 24)).unwrap();
    term.draw(|frame| app.render(frame)).unwrap();
    assert!(!app.last_hits.overlay.completion.area.is_empty());
    assert!(app.last_hits.shell_toggle.is_empty());
}

/// 【终端】【生成状态】无参数，验证助手状态、耗时和输入框上方的 Shell 切换文字，无返回值。
#[test]
fn busy_bottom_status_renders_sai_companion_and_status_label() {
    theme::init(ThemePreset::MiyuLavender, true);
    let mut app = App::new(None, r"D:\Code\agy-tui".into(), None, true, true);
    app.busy = true;
    app.transcript.turn_started =
        Some(std::time::Instant::now() - std::time::Duration::from_secs(3));
    app.transcript.append_thought("checking animation state");

    let backend = TestBackend::new(120, 36);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| app.render(f)).unwrap();
    let view = (0..36)
        .map(|y| app.last_hits.screen_snapshot.slice_row_text(y, 0, 120))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        view.contains('‿'),
        "busy bottom pulse line should render sai companion face:\n{view}"
    );
    assert!(
        view.contains("思考中"),
        "busy bottom pulse line should reflect active thinking status:\n{view}"
    );
    assert!(
        view.contains("3s"),
        "busy bottom pulse line should show calm integer seconds:\n{view}"
    );
    assert!(
        !view.contains("Esc 中断"),
        "busy bottom pulse line should not show the old Esc hint:\n{view}"
    );
    // 验证状态行紧贴输入框上方，且正文底部与底部固定任务栏/状态行之间留有 1 行空白分隔
    let pulse_y = app.last_hits.input_area.y.saturating_sub(1);
    let chrome_top = if app.last_hits.todo_bar_toggle.height > 0 {
        app.last_hits.todo_bar_toggle.y
    } else {
        pulse_y
    };
    assert_eq!(
        app.last_hits.body.bottom() + 1,
        chrome_top,
        "body bottom should keep 1 blank row above bottom todo bar / pulse line"
    );
    let lines: Vec<&str> = view.lines().collect();
    let pulse_row = lines[usize::from(pulse_y)];
    assert!(
        pulse_row.contains("思考中") && pulse_row.contains("Shell"),
        "pulse line should sit directly above input box (row {pulse_y}): {pulse_row:?}"
    );
}
