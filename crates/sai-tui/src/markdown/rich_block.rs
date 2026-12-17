//! Markdown 富媒体块（LaTeX 数学公式 / Mermaid 图表 / SVG 矢量图）渲染行与图形锚点构建。

use ratatui::text::Span;
use unicode_width::UnicodeWidthStr;

use crate::rich_media::{self, MediaKind};
use crate::term_image::{self, ImageSource, PlacementKind};
use crate::theme;

use super::MdLine;
use super::inline::{Folded, InlineGraphic, InlinePlacementRef, Piece};

/// 块级公式最大终端占位尺寸（保持文档阅读节奏紧凑清晰）。
const MATH_MAX_COLS: usize = 56;
const MATH_MAX_ROWS: usize = 6;

/// 行内单行公式最大列数（避免超长行内公式把整段文字顶出视口）。
const INLINE_MATH_MAX_COLS: usize = 42;

/// 表格纯公式单元格最大终端占位尺寸（支持 1~3 行清晰展示分式、积分与矩阵）。
const TABLE_MATH_MAX_COLS: usize = 36;
const TABLE_MATH_MAX_ROWS: usize = 3;

/// Mermaid 图表最大终端占位尺寸。
const MERMAID_MAX_COLS: usize = 64;
const MERMAID_MAX_ROWS: usize = 16;

/// SVG 矢量图最大终端占位尺寸。
const SVG_MAX_COLS: usize = 48;
const SVG_MAX_ROWS: usize = 12;

/// Markdown 渲染产出的正文内联图形锚点（供 `ui::rows` 映射为 `BodyImageBlock`）。
#[derive(Debug, Clone)]
pub struct MdImageBlock {
    pub kind_label: &'static str,
    pub row_index: usize,
    pub col_offset: u16,
    pub cols: u16,
    pub rows: u16,
    pub content_hash: u64,
    pub source: ImageSource,
    /// 块级图底层的半块占位行需要清空；行内/表格公式占位本身为透明空格，绝不清空同行文本与边框
    pub clear_halfblocks: bool,
    pub placement_kind: PlacementKind,
}

/// Markdown 富媒体完整渲染结果（文本行 + 关联图像块列表）。
#[derive(Debug, Clone, Default)]
pub struct MdRenderResult {
    pub document_markup: bool,
    pub lines: Vec<MdLine>,
    pub images: Vec<MdImageBlock>,
    pub cards: Vec<super::preview::Card>,
}

/// 判断代码块语言是否为数学公式块（`math` / `latex` / `tex`）。
pub(super) fn is_math_lang(lang: &str) -> bool {
    matches!(
        lang.trim().to_ascii_lowercase().as_str(),
        "math" | "latex" | "tex"
    )
}

/// 判断代码块语言是否为 SVG 块（`svg`）。
pub(super) fn is_svg_lang(lang: &str) -> bool {
    lang.trim().eq_ignore_ascii_case("svg")
}

/// 判断原始 Markdown 围栏代码块切片是否已包含匹配的闭合围栏。
///
/// 参数:
/// - `raw_block`: `pulldown_cmark` 给出的代码块字节区间原文
///
/// 返回:
/// - 已闭合或非围栏代码块返回 `true`；流式输出尚未闭合时返回 `false`
pub(super) fn is_fenced_code_block_closed(raw_block: &str) -> bool {
    fn strip_quote(line: &str) -> &str {
        let mut s = line.trim_end_matches('\r');
        loop {
            let trimmed = s.trim_start_matches([' ', '\t']);
            if let Some(rest) = trimmed.strip_prefix('>') {
                s = rest;
            } else {
                return trimmed;
            }
        }
    }
    // 1. 提取首行开围栏字符与长度
    let mut lines = raw_block.lines();
    let Some(first) = lines.next().map(strip_quote) else {
        return false;
    };
    let fence_ch = match first.bytes().next() {
        Some(b'`') => b'`',
        Some(b'~') => b'~',
        _ => return true,
    };
    let open_len = first.bytes().take_while(|&b| b == fence_ch).count();
    if open_len < 3 {
        return true;
    }
    // 2. 检查末行（忽略尾部空行）是否为同字符且不少于开围栏长度的纯闭合围栏
    let Some(last) = lines.rev().map(strip_quote).find(|l| !l.is_empty()) else {
        return false;
    };
    let close_len = last.bytes().take_while(|&b| b == fence_ch).count();
    close_len >= open_len && last[close_len..].trim().is_empty()
}

/// 跨多条 CommonMark `Html` / `InlineHtml` / `Text` 事件拼接裸 `<svg>...</svg>` 片段的状态机。
#[derive(Default)]
pub(super) struct SvgHtmlBuffer {
    buf: Option<String>,
}

impl SvgHtmlBuffer {
    /// 判断当前是否正在累积未闭合的 `<svg>` 片段。
    pub(super) fn is_active(&self) -> bool {
        self.buf.is_some()
    }

    /// 放弃未闭合的半截缓冲（遇到非 SVG 块级结构事件时调用）。
    pub(super) fn clear(&mut self) {
        self.buf = None;
    }

    /// 尝试以新的 HTML 片段启动或直接闭合一个独立 `<svg>...</svg>` 文档。
    pub(super) fn start_or_complete(&mut self, html: &str) -> Option<String> {
        let trimmed = html.trim();
        let lower = trimmed.to_ascii_lowercase();
        if lower.starts_with("<svg") || (lower.starts_with("<?xml") && lower.contains("<svg")) {
            if lower.contains("</svg>") {
                return Some(trimmed.to_string());
            }
            self.buf = Some(html.to_string());
        }
        None
    }

    /// 向进行中的 `<svg>` 缓冲追加文本片段，遇到 `</svg>` 时取出完整文档。
    pub(super) fn push(&mut self, fragment: &str) -> Option<String> {
        let buf = self.buf.as_mut()?;
        buf.push_str(fragment);
        if buf.to_ascii_lowercase().contains("</svg>") {
            return self.buf.take();
        }
        None
    }

    /// 文档结束时冲刷已完整闭合的 `<svg>` 缓冲。
    pub(super) fn take_if_valid(&mut self) -> Option<String> {
        let raw = self.buf.take()?;
        crate::rich_media::svg::is_svg_markup(&raw).then_some(raw)
    }
}

/// 尝试将公式 / Mermaid / SVG 源码渲染为图像行与高清放置锚点并追加到 Markdown 行流。
///
/// 参数:
/// - `kind`: 富媒体资产类型
/// - `source`: 原始源码
/// - `room`: 当前容器内可用文本列宽
/// - `show_header`: 是否在图像上方显示轻量元信息标签行（如 `mermaid · 640×320 · 点击打开原图`）
/// - `make_lead`: 为每行生成当前容器前缀（如引用 `│ ` 或列表缩进）的回调
/// - `out_lines`: Markdown 行输出向量
/// - `out_images`: Markdown 图像锚点输出向量
///
/// 返回:
/// - 渲染并写入成功返回 `true`，解析/光栅化失败返回 `false`（由调用方平滑回退源码显示）
#[allow(clippy::too_many_arguments)]
pub(super) fn try_push_rich_media(
    kind: MediaKind,
    source: &str,
    room: u16,
    show_header: bool,
    mut make_lead: impl FnMut(bool) -> Vec<Span<'static>>,
    out_lines: &mut Vec<MdLine>,
    out_images: &mut Vec<MdImageBlock>,
) -> bool {
    // 1. 走进程内有界缓存光栅化为透明底 PNG
    let Some(rendered) = rich_media::render_cached(kind, source) else {
        return false;
    };

    let (cap_cols, cap_rows) = match kind {
        MediaKind::Math => (MATH_MAX_COLS, MATH_MAX_ROWS),
        MediaKind::InlineMath => (INLINE_MATH_MAX_COLS, 1),
        MediaKind::TableMath => (TABLE_MATH_MAX_COLS, TABLE_MATH_MAX_ROWS),
        MediaKind::Mermaid => (MERMAID_MAX_COLS, MERMAID_MAX_ROWS),
        MediaKind::Svg => (SVG_MAX_COLS, SVG_MAX_ROWS),
    };
    let room_usize = usize::from(room).max(4);
    let left_pad = usize::from(room_usize >= 16);
    let max_cols = room_usize.saturating_sub(left_pad).min(cap_cols).max(4);

    // 2. 计算精确终端单元格宽高与通用真彩半块兜底行
    let Some(preview) = term_image::tool_image_preview(&rendered.source, max_cols, cap_rows) else {
        return false;
    };

    let mut is_first_row = true;

    // 3. 可选轻量标签行（无重色底框，标记为 decorative 防止多行划词混入）
    if show_header {
        let lead = make_lead(is_first_row);
        let lead_w: usize = lead.iter().map(|s| s.content.width()).sum();
        is_first_row = false;

        let mut spans = Vec::new();
        let mut links = Vec::new();
        let mut col = left_pad;
        if left_pad > 0 {
            spans.push(Span::raw(" ".repeat(left_pad)));
        }
        let meta = format!(
            "{} · {}×{}",
            kind.label(),
            rendered.width_px,
            rendered.height_px
        );
        spans.push(Span::styled(meta.clone(), theme::faint()));
        col += meta.width();

        if let Some(open_path) = &rendered.open_path {
            let sep = " · ";
            let open_lbl = "打开原图";
            if col + sep.width() + open_lbl.width() <= room_usize {
                spans.push(Span::styled(sep, theme::faint()));
                col += sep.width();
                let start = u16::try_from(col).unwrap_or(u16::MAX);
                let end = u16::try_from(col + open_lbl.width()).unwrap_or(u16::MAX);
                spans.push(Span::styled(open_lbl, theme::md_url()));
                links.push((start, end, open_path.clone()));
            }
        }

        out_lines.push(MdLine {
            lead,
            folded: Folded {
                spans,
                links,
                graphics: Vec::new(),
                joined: false,
                ..Folded::default()
            },
            content_offset: u16::try_from(lead_w + left_pad).unwrap_or(u16::MAX),
            decorative: true,
        });
    }

    // 4. 写入半块兜底行（同时为整块图像区域绑定点击打开高清 PNG 的链接）
    let start_row = out_lines.len();
    let cols = u16::try_from(preview.cols).unwrap_or(1);
    let rows = u16::try_from(preview.rows).unwrap_or(1);
    let mut anchor_col_offset = u16::try_from(left_pad).unwrap_or(0);

    for (idx, hb_spans) in preview.halfblock_rows.iter().enumerate() {
        let lead = make_lead(is_first_row);
        let lead_w: usize = lead.iter().map(|s| s.content.width()).sum();
        is_first_row = false;
        if idx == 0 {
            anchor_col_offset = u16::try_from(lead_w + left_pad).unwrap_or(u16::MAX);
        }

        let mut spans = Vec::with_capacity(hb_spans.len() + 1);
        if left_pad > 0 {
            spans.push(Span::raw(" ".repeat(left_pad)));
        }
        spans.extend(hb_spans.iter().cloned());

        let links = rendered
            .open_path
            .as_ref()
            .map(|p| {
                let s = u16::try_from(left_pad).unwrap_or(0);
                vec![(s, s.saturating_add(cols), p.clone())]
            })
            .unwrap_or_default();

        out_lines.push(MdLine {
            lead,
            folded: Folded {
                spans,
                links,
                graphics: Vec::new(),
                joined: false,
                ..Folded::default()
            },
            content_offset: u16::try_from(lead_w + left_pad).unwrap_or(u16::MAX),
            decorative: true,
        });
    }

    // 5. 登记高清图形放置锚点，在 Kitty / Herdr / iTerm2 / Sixel 下由同步帧叠绘无损原图
    out_images.push(MdImageBlock {
        kind_label: kind.label(),
        row_index: start_row,
        col_offset: anchor_col_offset,
        cols,
        rows,
        content_hash: rendered.source.cache_key(),
        source: rendered.source.clone(),
        clear_halfblocks: true,
        placement_kind: PlacementKind::ToolInline,
    });

    true
}

/// 在支持原生图形协议的终端中，将行内公式 `$...$` 构造为 1 行高的透明原子图形 `Piece`。
/// 非原生图形终端或 RaTeX 解析失败时自动回退为着色源码 `$...$`，保证句子完整可读。
///
/// 参数:
/// - `tex`: 原始 LaTeX 公式源码
/// - `max_cols`: 当前容器允许的最大列宽
///
/// 返回:
/// - 带原子图形或着色回退文本的 `Piece`
pub(super) fn build_inline_math_piece(tex: &str, max_cols: u16) -> Piece {
    let trimmed = tex.trim();
    let fallback = || {
        Piece::math_text(
            format!("${trimmed}$"),
            theme::md_math(),
            trimmed.to_string(),
        )
    };
    if trimmed.is_empty() || !term_image::detect_protocol().uses_native_graphics() {
        return fallback();
    }
    let Some(rendered) = rich_media::render_cached(MediaKind::InlineMath, trimmed) else {
        return fallback();
    };
    let (cell_pw, cell_ph) = term_image::probe::cell_pixel_size();
    let cap = usize::from(max_cols).clamp(1, INLINE_MATH_MAX_COLS);
    let cols = inline_one_row_cols(rendered.width_px, rendered.height_px, cell_pw, cell_ph, cap);
    let graphic = InlineGraphic {
        kind_label: MediaKind::InlineMath.label(),
        cols: u16::try_from(cols).unwrap_or(1),
        rows: 1,
        content_hash: rendered.source.cache_key(),
        source: rendered.source.clone(),
    };
    Piece::with_graphic(
        graphic,
        rendered.open_path.clone(),
        Some(trimmed.to_string()),
    )
}

/// 估算表格纯公式单元格在列宽分配阶段期望占用的自然列宽（避免超宽公式挤垮其余列）。
pub(super) fn table_math_natural_width(tex: &str) -> Option<usize> {
    if !term_image::detect_protocol().uses_native_graphics() {
        return None;
    }
    let rendered = rich_media::render_cached(MediaKind::TableMath, tex.trim())?;
    let cell_px = term_image::probe::cell_pixel_size();
    let (cols, _) = term_image::decode::fit_inline_cells(
        rendered.width_px,
        rendered.height_px,
        TABLE_MATH_MAX_COLS.min(28),
        TABLE_MATH_MAX_ROWS,
        cell_px,
    );
    Some(cols.max(2))
}

/// 将表格纯公式单元格按最终列宽 `cell_width` 渲染为 `1..=3` 行高透明高清公式行。
///
/// 参数:
/// - `tex`: 单元格内的纯 LaTeX 公式源码
/// - `cell_width`: 表格布局最终分配给该列的可见列宽
///
/// 返回:
/// - 渲染成功返回按 `rows` 展开的 `Vec<Folded>`（首行挂接跨行图形放置锚点，所有行均支持点击打开原图）
pub(super) fn render_table_math_rows(tex: &str, cell_width: usize) -> Option<Vec<Folded>> {
    if !term_image::detect_protocol().uses_native_graphics() || cell_width == 0 {
        return None;
    }
    let rendered = rich_media::render_cached(MediaKind::TableMath, tex.trim())?;
    let cell_px = term_image::probe::cell_pixel_size();
    let max_cols = cell_width.clamp(1, TABLE_MATH_MAX_COLS);
    let (cols, rows) = term_image::decode::fit_inline_cells(
        rendered.width_px,
        rendered.height_px,
        max_cols,
        TABLE_MATH_MAX_ROWS,
        cell_px,
    );
    let cols_u16 = u16::try_from(cols).unwrap_or(1);
    let rows_u16 = u16::try_from(rows).unwrap_or(1);
    let blank = " ".repeat(cols);

    let mut out = Vec::with_capacity(rows);
    for r in 0..rows {
        let mut graphics = Vec::new();
        if r == 0 {
            graphics.push(InlinePlacementRef {
                kind_label: MediaKind::TableMath.label(),
                col_start: 0,
                cols: cols_u16,
                rows: rows_u16,
                content_hash: rendered.source.cache_key(),
                source: rendered.source.clone(),
            });
        }
        let links = rendered
            .open_path
            .as_ref()
            .map(|p| vec![(0, cols_u16, p.clone())])
            .unwrap_or_default();
        out.push(Folded {
            spans: vec![Span::raw(blank.clone())],
            links,
            graphics,
            joined: false,
            ..Folded::default()
        });
    }
    Some(out)
}

/// 将单行内已有的 `InlinePlacementRef` 转为正文级 `MdImageBlock` 并登记。
pub(super) fn collect_inline_graphics(
    folded: &Folded,
    row_index: usize,
    lead_w: u16,
    out_images: &mut Vec<MdImageBlock>,
) {
    for g in &folded.graphics {
        out_images.push(MdImageBlock {
            kind_label: g.kind_label,
            row_index,
            col_offset: lead_w.saturating_add(g.col_start),
            cols: g.cols,
            rows: g.rows,
            content_hash: g.content_hash,
            source: g.source.clone(),
            clear_halfblocks: false,
            placement_kind: PlacementKind::InlineGraphic,
        });
    }
}

/// 按单行单元格高度等比计算行内公式所需列数（与 SAI `inline_line.rs` 一致）。
fn inline_one_row_cols(
    width_px: u32,
    height_px: u32,
    cell_pw: usize,
    cell_ph: usize,
    max_cols: usize,
) -> usize {
    let w = (width_px as usize).max(1);
    let h = (height_px as usize).max(1);
    let num = w.saturating_mul(cell_ph.max(1));
    let den = h.saturating_mul(cell_pw.max(1)).max(1);
    num.div_ceil(den).clamp(1, max_cols.max(1))
}
