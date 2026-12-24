//! 【终端交互】【侧栏拖拽】验证侧栏宽度计算、分隔线拖动调整、最小宽度限制与选区隔离。

use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::Terminal;
use ratatui::backend::TestBackend;

use crate::app::App;
use crate::theme::{self, ThemePreset};
use crate::ui::{HoverTarget, clamp_sidebar_width, sidebar_width};

/// 【测试辅助】【鼠标事件】构造无修饰键的鼠标事件。
fn mouse(kind: MouseEventKind, column: u16, row: u16) -> MouseEvent {
    MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    }
}

/// 【测试辅助】【界面渲染】按指定尺寸渲染 app 并刷新 last_hits。
fn render(app: &mut App, w: u16, h: u16) {
    let backend = TestBackend::new(w, h);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| app.render(f)).unwrap();
}

/// 【终端界面】【宽度计算】无参数，验证默认断点、比例缩放、非法比例回退与边界钳制，无返回值。
#[test]
fn sidebar_width_defaults_ratios_and_clamps() {
    assert_eq!(sidebar_width(114, None), 0);
    assert_eq!(sidebar_width(115, None), 30);
    assert_eq!(sidebar_width(129, None), 30);
    assert_eq!(sidebar_width(130, None), 36);
    assert_eq!(sidebar_width(140, Some(0.01)), 22);
    assert_eq!(sidebar_width(140, Some(0.3)), 42);
    assert_eq!(sidebar_width(140, Some(0.5)), 70);
    assert_eq!(sidebar_width(140, Some(0.9)), 70);
    assert_eq!(sidebar_width(140, Some(f32::NAN)), 36);
    assert_eq!(sidebar_width(140, Some(f32::INFINITY)), 36);
    assert_eq!(clamp_sidebar_width(140, 1), 22);
    assert_eq!(clamp_sidebar_width(140, 200), 70);
    assert_eq!(clamp_sidebar_width(115, 1), 22);
    assert_eq!(clamp_sidebar_width(115, 200), 58);
}

/// 【终端交互】【拖动分隔线】无参数，验证按住分隔线拖动可调整左右比例、不产生选区并遵守最小宽度，无返回值。
#[test]
fn dragging_sidebar_divider_resizes_panes_and_clamps_bounds() {
    theme::init(ThemePreset::MiyuLavender, true);
    let mut app = App::new(None, "/workspace/project".into(), None, true, true);
    render(&mut app, 140, 40);
    let divider_col = app.last_hits.sidebar_divider_col.expect("sidebar divider");
    assert_eq!(app.last_hits.sidebar.area.width, 36);
    let row = 6;

    // 1. 悬停分隔线时识别为可拖拽目标
    app.handle_mouse(mouse(MouseEventKind::Moved, divider_col, row));
    assert_eq!(app.hover, HoverTarget::SidebarDivider);

    // 2. 按下并拖到 col=80：右侧宽度 60、左侧 80，且不建立文本选区
    app.handle_mouse(mouse(
        MouseEventKind::Down(MouseButton::Left),
        divider_col,
        row,
    ));
    assert!(app.dragging_sidebar);
    assert!(app.selection.is_none());
    app.handle_mouse(mouse(MouseEventKind::Drag(MouseButton::Left), 80, row));
    assert!(app.selection.is_none());
    let expected = clamp_sidebar_width(140, 140 - 80);
    assert_eq!(expected, 60);
    assert_eq!(
        app.sidebar_ratio.map(|r| (r * 140.0).round() as u16),
        Some(expected)
    );
    render(&mut app, 140, 40);
    assert_eq!(app.last_hits.sidebar.area.width, 60);
    assert_eq!(app.last_hits.main_area.width, 80);
    app.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), 80, row));
    assert!(!app.dragging_sidebar);
    assert_eq!(app.last_hits.sidebar_divider_col, Some(80));

    // 3. 向右拖到极窄：侧栏保底 22 列
    app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 80, row));
    app.handle_mouse(mouse(MouseEventKind::Drag(MouseButton::Left), 139, row));
    app.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), 139, row));
    render(&mut app, 140, 40);
    assert_eq!(app.last_hits.sidebar.area.width, 22);
    assert_eq!(app.last_hits.main_area.width, 118);

    // 4. 向左拖到极宽：侧栏最多占一半（70 列）
    let divider_col = app.last_hits.sidebar_divider_col.unwrap();
    app.handle_mouse(mouse(
        MouseEventKind::Down(MouseButton::Left),
        divider_col,
        row,
    ));
    app.handle_mouse(mouse(MouseEventKind::Drag(MouseButton::Left), 1, row));
    app.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), 1, row));
    render(&mut app, 140, 40);
    assert_eq!(app.last_hits.sidebar.area.width, 70);
    assert_eq!(app.last_hits.main_area.width, 70);

    // 5. 持久化比例随终端宽度缩放，窄屏仍满足最小侧栏与最小主栏约束
    assert_eq!(sidebar_width(200, app.sidebar_ratio), 100);
    assert_eq!(sidebar_width(115, Some(0.5)), 58);
}

/// 【终端交互】【单击分隔线】无参数，验证未拖动时松开不会改变宽度或建立选区，无返回值。
#[test]
fn clicking_divider_without_drag_keeps_width_and_selection_empty() {
    theme::init(ThemePreset::MiyuLavender, true);
    let mut app = App::new(None, "/workspace/project".into(), None, true, true);
    render(&mut app, 140, 40);
    let divider_col = app.last_hits.sidebar_divider_col.expect("sidebar divider");
    let before = app.last_hits.sidebar.area.width;

    app.handle_mouse(mouse(
        MouseEventKind::Down(MouseButton::Left),
        divider_col,
        5,
    ));
    assert!(app.dragging_sidebar);
    assert!(app.selection.is_none());
    app.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), divider_col, 5));
    assert!(!app.dragging_sidebar);
    assert!(app.selection.is_none());
    assert_eq!(app.sidebar_ratio, None);
    render(&mut app, 140, 40);
    assert_eq!(app.last_hits.sidebar.area.width, before);
}

/// 【终端交互】【窄屏保护】无参数，验证终端宽度不足 115 列时不绘制侧栏分隔线且不响应拖拽，无返回值。
#[test]
fn narrow_terminal_has_no_sidebar_divider() {
    theme::init(ThemePreset::MiyuLavender, true);
    let mut app = App::new(None, "/workspace/project".into(), None, true, true);
    render(&mut app, 100, 32);
    assert_eq!(app.last_hits.sidebar_divider_col, None);
    assert_eq!(app.last_hits.sidebar.area.width, 0);
    app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 90, 5));
    assert!(!app.dragging_sidebar);
}
