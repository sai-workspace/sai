//! 【启动首页】【像素标识】验证三色像素块 Logo 的宽屏展示、主题配色与窄矮终端回退。

use ratatui::Terminal;
use ratatui::backend::TestBackend;

use crate::app::App;
use crate::i18n::UiLang;
use crate::theme::{self, ThemePreset};

/// 【启动首页】【测试辅助】无参数，返回已关闭连接中的首页测试 App。
fn home_app() -> App {
    let mut app = App::new(None, "/workspace/project".into(), None, true, false);
    app.connecting = false;
    app
}

/// 【启动首页】【测试辅助】按指定尺寸渲染首页并返回逐行屏幕文本。
fn render_rows(app: &mut App, w: u16, h: u16) -> Vec<String> {
    let backend = TestBackend::new(w, h);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| app.render(f)).unwrap();
    (0..h)
        .map(|row| app.last_hits.screen_snapshot.slice_row_text(row, 0, w))
        .collect()
}

/// 【启动首页】【像素标识】无参数，验证宽屏首页展示双行像素块 Logo、品牌版本、三色配色与第 3 行路径，无返回值。
#[test]
fn wide_home_renders_three_color_pixel_logo_with_brand() {
    theme::init(ThemePreset::MiyuLavender, true);
    let mut app = home_app();
    let w = 100;
    let h = 30;
    let backend = TestBackend::new(w, h);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| app.render(f)).unwrap();
    let rows: Vec<String> = (0..h)
        .map(|row| app.last_hits.screen_snapshot.slice_row_text(row, 0, w))
        .collect();
    let brand_row = rows
        .iter()
        .position(|row| row.contains("sai") && row.contains(env!("CARGO_PKG_VERSION")))
        .expect("brand row with version");

    // 1. 品牌行与下一行包含半块/整块像素字符，路径行位于 Logo 下方第 3 行
    let logo_text = format!("{}\n{}", rows[brand_row], rows[brand_row + 1]);
    assert!(
        logo_text.contains('█') && logo_text.contains('▀'),
        "missing pixel logo glyphs:\n{logo_text}"
    );
    assert!(
        rows[brand_row + 2].contains("目录") && rows[brand_row + 2].contains("project"),
        "missing path row below logo: {}",
        rows[brand_row + 2]
    );

    // 2. Logo 像素区使用主题 accent、picked、warn 三种调色板颜色
    let p = theme::palette();
    let buffer = terminal.backend().buffer();
    let mut colors = Vec::new();
    for y in brand_row as u16..=(brand_row as u16 + 1) {
        for x in 0..w {
            let cell = &buffer[(x, y)];
            if cell.symbol() == "█" || cell.symbol() == "▀" {
                colors.push(cell.fg);
                if cell.bg != ratatui::style::Color::Reset {
                    colors.push(cell.bg);
                }
            }
        }
    }
    assert!(
        colors.contains(&p.accent) && colors.contains(&p.picked) && colors.contains(&p.warn),
        "expected accent/picked/warn in logo pixels, got {colors:?}"
    );
}

/// 【启动首页】【英文语言】无参数，验证英文首页顶部品牌区域不泄漏中文字符，无返回值。
#[test]
fn wide_home_logo_header_has_no_cjk_in_english() {
    theme::init(ThemePreset::MiyuLavender, true);
    let mut app = home_app();
    app.tool_labels = UiLang::Semantic;
    let rows = render_rows(&mut app, 100, 30);
    let brand_row = rows
        .iter()
        .position(|row| row.contains("sai") && row.contains(env!("CARGO_PKG_VERSION")))
        .expect("brand row with version");
    let header = rows[brand_row..=brand_row + 1].join("\n");
    assert!(
        !header
            .chars()
            .any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c)),
        "unexpected CJK in english home header: {header}"
    );
    assert!(header.contains("sai"));
}

/// 【启动首页】【窄矮回退】无参数，验证窄屏或矮屏首页回退到单行品牌标识且不越界，无返回值。
#[test]
fn compact_home_falls_back_to_single_line_brand() {
    theme::init(ThemePreset::MiyuLavender, true);
    let mut app = home_app();
    for (w, h) in [(30u16, 10u16), (60u16, 12u16), (34u16, 20u16)] {
        let rows = render_rows(&mut app, w, h);
        let row0 = rows
            .iter()
            .find(|row| row.contains("◈ sai"))
            .unwrap_or_else(|| panic!("fallback brand missing at {w}x{h}: {rows:?}"));
        assert!(
            !row0.contains('█') && !row0.contains('▀'),
            "logo should be hidden at {w}x{h}: {row0:?}"
        );
    }
}
