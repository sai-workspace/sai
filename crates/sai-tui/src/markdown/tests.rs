//! Markdown 排版与富媒体（公式 / Mermaid / SVG）端到端单元测试。

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use unicode_width::UnicodeWidthStr;

use crate::app::App;
use crate::term_image::{self, ImageProtocol, ImageSource, PlacementKind};
use crate::theme::{self, ThemePreset};

use super::{render, render_rich};

#[test]
fn complex_report_table_and_code_render_cleanly() {
    let sample = "## 修复方案输出\n\n\
        | 字段 | 内容 |\n\
        | --- | --- |\n\
        | **方案属性** | 切中根因方案 — 从源头补齐 `OFF -> LOCKSCREEN` 终态输出 |\n\
        | **改动点** | [OffToLockscreenTransitionViewModel.kt:45-51](file:///D:/Code/Systemui-dev/OffToLockscreenTransitionViewModel.kt) 补充 `onFinish = { 1f }` |\n\n\
        ```kotlin\n\
        val alpha = flowOf(1f) // comment\n\
        ```\n";
    let lines = render(sample, 72);
    let texts: Vec<String> = lines
        .iter()
        .map(|l| {
            l.to_spans()
                .iter()
                .map(|s| s.content.as_ref())
                .collect::<String>()
        })
        .collect();
    let table_lines: Vec<&String> = texts
        .iter()
        .filter(|l| {
            l.starts_with('┌') || l.starts_with('│') || l.starts_with('├') || l.starts_with('└')
        })
        .collect();
    assert!(
        table_lines.len() >= 5,
        "should render full boxed table: {texts:#?}"
    );
    let w0 = table_lines[0].width();
    assert!(
        table_lines.iter().all(|l| l.width() == w0),
        "all table borders must align: {table_lines:#?}"
    );
    assert!(!texts.iter().any(|l| l.contains("file:///")));
    assert!(
        lines
            .iter()
            .any(|l| l.decorative && l.to_spans().iter().any(|s| s.content.contains("kotlin"))),
        "missing decorative kotlin header: {texts:#?}"
    );
    assert!(
        !texts
            .iter()
            .any(|l| l.contains("╭─ code") || l.contains('▎'))
    );
}

#[test]
fn mermaid_prefers_unicode_box_and_falls_back_to_image_for_unsupported_charts() {
    theme::init(ThemePreset::CatppuccinMocha, true);
    term_image::probe::test_override::set(Some(ImageProtocol::Kitty));

    // 1. 即便在 Kitty 原生图形终端下，flowchart 依然优先走原有清晰 Unicode 框线绘制
    let flow =
        "```mermaid\nflowchart LR\n    A[用户输入] --> B[ACP Client]\n    B --> C{响应类型}\n```\n";
    let flow_rich = render_rich(flow, 80);
    assert!(
        flow_rich.images.is_empty(),
        "supported flowchart should prefer Unicode box diagram over raster image"
    );
    let joined: String = flow_rich
        .lines
        .iter()
        .map(|l| {
            l.to_spans()
                .iter()
                .map(|s| s.content.as_ref())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(joined.contains("用户输入"));
    assert!(joined.contains("ACP Client"));
    assert!(joined.contains("◇ 响应类型"));
    assert!(joined.contains('▶'));

    // 2. Unicode 框线不支持的图表（如 pie）自动转为透明高清图片渲染
    let pie = "```mermaid\npie title Share\n    \"A\" : 60\n    \"B\" : 40\n```\n";
    let pie_rich = render_rich(pie, 80);
    assert_eq!(
        pie_rich.images.len(),
        1,
        "pie chart should render via mermaid-rs-renderer"
    );
    assert_eq!(pie_rich.images[0].kind_label, "mermaid");

    // 3. 非法 Mermaid 语法平滑回退高亮源码
    let invalid = "```mermaid\nnot_a_diagram_kind ::: ???\n```\n";
    let invalid_rich = render_rich(invalid, 80);
    assert!(
        invalid_rich.images.is_empty(),
        "invalid mermaid should fall back to code"
    );
    let invalid_text: String = invalid_rich
        .lines
        .iter()
        .map(|l| {
            l.to_spans()
                .iter()
                .map(|s| s.content.as_ref())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(invalid_text.contains("not_a_diagram_kind"));

    term_image::probe::test_override::set(None);
}

#[test]
fn assistant_markdown_renders_math_mermaid_and_svg_end_to_end() {
    theme::init(ThemePreset::CatppuccinMocha, true);
    term_image::probe::test_override::set(Some(ImageProtocol::Kitty));

    let markdown = concat!(
        "核心公式：\n\n",
        "$$\\int_0^\\infty e^{-x^2}\\,dx = \\frac{\\sqrt{\\pi}}{2}$$\n\n",
        "饼图（Unicode 不支持时自动转图）：\n\n",
        "```mermaid\n",
        "pie title Share\n",
        "    \"Math\" : 60\n",
        "    \"SVG\" : 40\n",
        "```\n\n",
        "矢量图：\n\n",
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"120\" height=\"48\"><rect width=\"120\" height=\"48\" rx=\"8\" fill=\"#89b4fa\"/></svg>\n"
    );

    let rich = render_rich(markdown, 80);
    let kinds: Vec<&str> = rich.images.iter().map(|b| b.kind_label).collect();
    assert_eq!(kinds, vec!["math", "mermaid", "svg"]);

    let mut app = App::new(None, "/tmp/agy-tui".into(), None, false, false);
    app.connecting = false;
    app.transcript
        .push_user("展示公式、图表和 SVG".into(), Vec::new());
    app.transcript.append_assistant(markdown);

    let mut term = Terminal::new(TestBackend::new(100, 48)).unwrap();
    term.draw(|f| app.render(f)).unwrap();

    let md_placements: Vec<_> = app
        .last_hits
        .image_placements
        .iter()
        .filter(|p| p.slot_key.starts_with("md:") && p.kind == PlacementKind::ToolInline)
        .collect();
    assert_eq!(
        md_placements.len(),
        3,
        "all 3 rich media blocks (math, mermaid, svg) should produce Kitty placements"
    );

    // 验证 term_image 解码器同样原生支持本地 .svg 文件预览
    let svg_tmp = std::env::temp_dir().join(format!("agy-tui-test-{}.svg", std::process::id()));
    std::fs::write(
        &svg_tmp,
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="80" height="40"><rect width="80" height="40" fill="#a6e3a1"/></svg>"##,
    )
    .unwrap();
    let svg_path_str = svg_tmp.to_string_lossy().into_owned();
    assert!(term_image::is_supported_image_path(&svg_path_str));
    let svg_src = ImageSource::LocalPath(svg_tmp.clone());
    assert_eq!(term_image::probe_dimensions(&svg_src), Some((80, 40)));
    assert!(term_image::tool_image_preview(&svg_src, 16, 4).is_some());
    let _ = std::fs::remove_file(svg_tmp);

    // 验证正文图形保持原生高分辨率与透明背景（不降采样到 8x16 且边缘 Alpha=0）
    let sample_rgba =
        image::DynamicImage::ImageRgba8(image::RgbaImage::from_fn(400, 100, |x, y| {
            if x > 40 && x < 360 && y > 20 && y < 80 {
                image::Rgba([220, 230, 255, 255])
            } else {
                image::Rgba([0, 0, 0, 0])
            }
        }));
    let canvas = term_image::encode::rasterize_inline_rgba(&sample_rgba, 20, 3, (8, 16), false);
    assert!(
        canvas.width() >= 400,
        "should preserve native crisp width, got {}",
        canvas.width()
    );
    assert_eq!(
        canvas.get_pixel(0, 0)[3],
        0,
        "corner pixel must stay transparent"
    );

    term_image::probe::test_override::set(None);
}

#[test]
fn inline_math_and_table_math_render_without_breaking_prose_or_table_borders() {
    theme::init(ThemePreset::CatppuccinMocha, true);
    term_image::probe::test_override::set(Some(ImageProtocol::Kitty));

    let sample = concat!(
        "设 $E = mc^2$ 与 $e^{i\\pi} + 1 = 0$，再看一次 $E = mc^2$。\n\n",
        "| 类别 | 表达式 | 说明 |\n",
        "| --- | :---: | --- |\n",
        "| 高斯积分 | $\\int_0^\\infty e^{-x^2}\\,dx = \\frac{\\sqrt{\\pi}}{2}$ | 纯公式多行单元格 |\n",
        "| 欧拉恒等式 | 满足 $e^{i\\pi}+1=0$ 且 $\\lvert z \\rvert = 1$ | 图文混排单元格 |\n",
    );

    // 1. Kitty 下：3 处行内公式 + 1 处纯公式表格单元格 + 2 处混排表格行内公式全部产出放置，且文字与框线完整无损
    let rich = render_rich(sample, 84);
    assert!(
        rich.images.len() >= 6,
        "expected >= 6 inline/table math image blocks, got {}",
        rich.images.len()
    );
    assert!(
        rich.images
            .iter()
            .all(|b| !b.clear_halfblocks && b.placement_kind == PlacementKind::InlineGraphic),
        "inline & table math blocks must never wipe surrounding text or borders"
    );

    let table_lines: Vec<String> = rich
        .lines
        .iter()
        .map(|l| {
            l.to_spans()
                .iter()
                .map(|s| s.content.as_ref())
                .collect::<String>()
        })
        .filter(|s| {
            s.starts_with('┌') || s.starts_with('│') || s.starts_with('├') || s.starts_with('└')
        })
        .collect();
    assert!(
        table_lines.len() >= 6,
        "table should render boxed lines: {table_lines:#?}"
    );
    let w0 = table_lines[0].width();
    assert!(
        table_lines.iter().all(|l| l.width() == w0),
        "all table rows with math formulas must stay strictly aligned: {table_lines:#?}"
    );

    // 2. App 端到端渲染：验证所有公式放置均独立生成，且同行文字与表格右侧竖线未被清掉
    let mut app = App::new(None, "/tmp/agy-tui".into(), None, false, false);
    app.connecting = false;
    app.transcript
        .push_user("测试行内公式和表格公式".into(), Vec::new());
    app.transcript.append_assistant(sample);

    let mut term = Terminal::new(TestBackend::new(100, 40)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let buf = term.backend().buffer();
    let mut screen = String::new();
    for y in 0..40u16 {
        let mut x = 0u16;
        while x < 100 {
            let sym = buf[(x, y)].symbol();
            screen.push_str(sym);
            x += u16::try_from(sym.width()).unwrap_or(1).max(1);
        }
        screen.push('\n');
    }
    assert!(
        screen.contains("设 "),
        "prose before inline math missing:\n{screen}"
    );
    assert!(
        screen.contains("再看一次"),
        "prose between inline math missing:\n{screen}"
    );
    assert!(
        screen.contains("纯公式多行单元格"),
        "right-hand table cell missing:\n{screen}"
    );
    assert!(
        screen.contains("图文混排单元格"),
        "mixed table cell text missing:\n{screen}"
    );

    let inline_placements: Vec<_> = app
        .last_hits
        .image_placements
        .iter()
        .filter(|p| p.kind == PlacementKind::InlineGraphic)
        .collect();
    assert_eq!(
        inline_placements.len(),
        6,
        "expected 6 distinct Kitty inline/table placements"
    );

    // 3. Halfblock 降级环境：保留可读 `$...$` 公式源码而非模糊 2 像素半块
    term_image::probe::test_override::set(Some(ImageProtocol::Halfblock));
    let fallback = render_rich(sample, 84);
    assert!(
        fallback.images.is_empty(),
        "halfblock mode should keep readable math source"
    );
    let fb_text: String = fallback
        .lines
        .iter()
        .map(|l| {
            l.to_spans()
                .iter()
                .map(|s| s.content.as_ref())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(fb_text.contains("$E = mc^2$"));

    term_image::probe::test_override::set(None);
}

#[test]
fn partially_scrolled_image_stays_native_cropped_without_halfblock_fallback() {
    theme::init(ThemePreset::CatppuccinMocha, true);
    term_image::probe::test_override::set(Some(ImageProtocol::Kitty));

    // 构造足够高的大图（上方 10 行文字 + 10 行高 SVG 图 + 下方 10 行文字），测试顶部与底部边缘裁切
    let mut md = String::new();
    for i in 1..=10 {
        md.push_str(&format!("前置段落第 {i} 行\n\n"));
    }
    md.push_str(
        "```svg\n<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"240\" height=\"240\"><rect width=\"240\" height=\"240\" fill=\"#89b4fa\"/></svg>\n```\n\n",
    );
    for i in 1..=10 {
        md.push_str(&format!("后置段落第 {i} 行\n\n"));
    }

    let mut app = App::new(None, "/tmp/agy-tui".into(), None, false, false);
    app.connecting = false;
    app.auto_follow = false;
    app.transcript
        .push_user("测试视口边缘滚动裁切".into(), Vec::new());
    app.transcript.append_assistant(&md);

    let mut term = Terminal::new(TestBackend::new(90, 24)).unwrap();
    let read_screen = |term: &Terminal<TestBackend>| -> String {
        let buf = term.backend().buffer();
        let mut s = String::new();
        for y in 0..24u16 {
            let mut x = 0u16;
            while x < 90 {
                let sym = buf[(x, y)].symbol();
                s.push_str(sym);
                x += u16::try_from(sym.width()).unwrap_or(1).max(1);
            }
            s.push('\n');
        }
        s
    };

    // 1. 逐步滚动查找「底部被视口截断」和「顶部被视口截断」两种边缘态
    let mut saw_bottom_clipped = false;
    let mut saw_top_clipped = false;
    let mut presenter = term_image::TerminalImagePresenter::new();

    for scroll in 0..50usize {
        app.scroll = scroll;
        term.draw(|f| app.render(f)).unwrap();
        let screen = read_screen(&term);
        assert!(
            !screen.contains('▀') && !screen.contains('▄'),
            "scroll={scroll}: Kitty mode must never fall back to halfblock mosaic:\n{screen}"
        );
        if let Some(p) = app
            .last_hits
            .image_placements
            .iter()
            .find(|p| p.slot_key.starts_with("md:svg:") || p.slot_key.contains(":svg:"))
        {
            assert!(
                p.rect.y >= app.last_hits.body.y && p.rect.bottom() <= app.last_hits.body.bottom(),
                "cropped placement must stay strictly inside body viewport"
            );
            let mut out = Vec::new();
            presenter
                .present(&mut out, std::slice::from_ref(p), app.last_hits.cursor_pos)
                .unwrap();
            if p.crop_top_rows == 0 && p.rect.height < p.total_rows {
                saw_bottom_clipped = true;
            }
            if p.crop_top_rows > 0 && p.rect.height < p.total_rows {
                saw_top_clipped = true;
            }
        }
    }
    assert!(
        saw_bottom_clipped,
        "expected to exercise bottom-edge cropped HD placement"
    );
    assert!(
        saw_top_clipped,
        "expected to exercise top-edge cropped HD placement"
    );

    term_image::probe::test_override::set(None);
}

#[test]
fn unclosed_streaming_mermaid_and_math_fences_stay_source_until_closed() {
    theme::init(ThemePreset::MiyuLavender, true);
    term_image::probe::test_override::set(Some(ImageProtocol::Kitty));

    // 1. 未闭合的 mermaid 与 math 围栏代码块在流式阶段不得触发同步光栅化或框线替换
    let streaming_mermaid = "```mermaid\npie title Demo\n  \"A\" : 60\n  \"B\" : 40\n";
    let res_unclosed = render_rich(streaming_mermaid, 72);
    assert!(
        res_unclosed.images.is_empty(),
        "unclosed streaming mermaid fence must not rasterize prematurely"
    );

    let streaming_math = "```math\n\\frac{1}{2} + \\sqrt{x}\n";
    let math_unclosed = render_rich(streaming_math, 72);
    assert!(
        math_unclosed.images.is_empty(),
        "unclosed streaming math fence must not rasterize prematurely"
    );

    // 2. 围栏闭合后立即渲染对应富媒体图像
    let closed_math = format!("{streaming_math}```\n");
    let math_closed = render_rich(&closed_math, 72);
    assert_eq!(
        math_closed.images.len(),
        1,
        "closed math fence should rasterize into an inline image"
    );

    term_image::probe::test_override::set(None);
}

#[test]
fn diff_block_removed_unclosed_comment_does_not_corrupt_added_line() {
    theme::init(ThemePreset::MiyuNight, true);
    let mut dhl = super::diff_block::DiffBlockHighlighter::new();
    let _ = dhl.line("diff --git a/demo.rs b/demo.rs");
    let _ = dhl.line("@@ -1,1 +1,1 @@");
    let _ = dhl.line("-/* unclosed comment in deleted code");
    let (added_pieces, _) = dhl.line("+let answer = 42;");
    let kw = added_pieces
        .iter()
        .find(|p| p.text == "let")
        .expect("added line should contain `let` token");
    assert_eq!(
        kw.style.fg,
        Some(theme::palette().code_keyword),
        "added line syntax highlighting must stay independent from removed line block comments"
    );
}

#[test]
fn path_style_rejects_slash_separated_acronyms() {
    assert!(!super::path_style::looks_like_file_path("TCP/UDP/HTTP"));
    assert!(!super::path_style::looks_like_file_path("GET/POST/PUT"));
    assert!(super::path_style::looks_like_file_path("src/ui/mod.rs"));
    assert!(super::path_style::looks_like_file_path(
        "./scripts/build.sh"
    ));
}

#[test]
fn cjk_bold_with_adjacent_punctuation_renders_bold_instead_of_literal_asterisks() {
    use ratatui::style::Modifier;

    theme::init(ThemePreset::MiyuNight, true);

    // 1. 复现截图原句：闭合 `**` 前为全角右括号 `）`、后紧接汉字 `就`
    let sample = "- **具体场景**：在平板模式下**手指刚按住状态栏（还没往下滑超过滑动阈值，或在 400ms 长按判定窗口内）**就插入键盘进入经典工作台。";
    let lines = render(sample, 160);
    let plain_all: String = lines
        .iter()
        .map(|l| super::inline::plain(&l.folded))
        .collect::<Vec<_>>()
        .join("");
    assert!(
        !plain_all.contains("**"),
        "中文括号紧邻闭合 ** 时不得退化为原文星号:\n{plain_all}"
    );
    assert_eq!(
        plain_all,
        "具体场景：在平板模式下手指刚按住状态栏（还没往下滑超过滑动阈值，或在 400ms 长按判定窗口内）就插入键盘进入经典工作台。"
    );
    let has_bold_phrase = lines.iter().any(|l| {
        l.folded.spans.iter().any(|s| {
            s.style.add_modifier.contains(Modifier::BOLD)
                && s.content.contains("手指刚按住状态栏")
                && s.content.contains("400ms 长按判定窗口内）")
        })
    });
    assert!(has_bold_phrase, "目标中文加粗段应携带 BOLD 样式: {lines:?}");

    // 2. 覆盖对称开闭中文标点、行内代码、链接、表格单元格、删除线与不应误伤的常规组合
    let cases = [
        ("在**（核心场景）**下", "在（核心场景）下", "（核心场景）"),
        ("在**「核心模块」**里", "在「核心模块」里", "「核心模块」"),
        ("按**“默认”**走", "按“默认”走", "“默认”"),
        ("达到**50%**的概率", "达到50%的概率", "50%"),
        (
            "当**`ACTION_CANCEL`**被吞掉时",
            "当ACTION_CANCEL被吞掉时",
            "ACTION_CANCEL",
        ),
        (
            "看**[设计文档](https://example.com)**后",
            "看设计文档后",
            "设计文档",
        ),
        ("**重点**（补充说明）", "重点（补充说明）", "重点"),
        ("（说明）**重点**", "（说明）重点", "重点"),
    ];
    for (md, expected_plain, expected_bold) in cases {
        let rendered = render(md, 120);
        let text: String = rendered
            .iter()
            .map(|l| super::inline::plain(&l.folded))
            .collect::<Vec<_>>()
            .join("");
        assert_eq!(text, expected_plain, "输入 `{md}` 渲染纯文本不符");
        let bold_ok = rendered.iter().any(|l| {
            l.folded.spans.iter().any(|s| {
                s.style.add_modifier.contains(Modifier::BOLD) && s.content.contains(expected_bold)
            })
        });
        assert!(bold_ok, "输入 `{md}` 未正确套用 BOLD 样式: {rendered:?}");
    }

    // 3. 删除线在全角标点后紧接汉字时也应正常闭合
    let strike_lines = render("把~~（旧方案）~~新方案替换掉", 120);
    let strike_plain: String = strike_lines
        .iter()
        .map(|l| super::inline::plain(&l.folded))
        .collect::<Vec<_>>()
        .join("");
    assert_eq!(strike_plain, "把（旧方案）新方案替换掉");
    assert!(strike_lines.iter().any(|l| {
        l.folded.spans.iter().any(|s| {
            s.style.add_modifier.contains(Modifier::CROSSED_OUT) && s.content.contains("（旧方案）")
        })
    }));

    // 4. 表格单元格内的 CJK 标点加粗应正确渲染
    let table_md = "| 列一 | 列二 |\n| --- | --- |\n| **（方案一）**推荐 | **50%**概率 |\n";
    let table_lines = render(table_md, 100);
    let table_text: String = table_lines
        .iter()
        .map(|l| super::inline::plain(&l.folded))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        !table_text.contains("**"),
        "表格单元格内不得残留原文 **:\n{table_text}"
    );
    assert!(table_text.contains("（方案一）推荐"));
    assert!(table_text.contains("50%概率"));

    // 5. 围栏代码块、行内代码、空格乘法与未闭合流式加粗不得被误改写
    assert!(
        super::cjk_emphasis::prepare("2*3*4").sentinel.is_none(),
        "普通 ASCII 乘号不应注入任何哨兵"
    );
    let code_md = "```\n在**（代码块内保持原文）**里\n```\n\n行内代码 `在**（保持原文）**里` 与 2 * 3 * 4 及 下**流式未闭合";
    let code_lines = render(code_md, 120);
    let code_text: String = code_lines
        .iter()
        .map(|l| super::inline::plain(&l.folded))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(code_text.contains("在**（代码块内保持原文）**里"));
    assert!(code_text.contains("在**（保持原文）**里"));
    assert!(code_text.contains("2 * 3 * 4"));
    assert!(code_text.contains("下**流式未闭合"));
}
