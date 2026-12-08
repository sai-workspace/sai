//! 行内样式片段、原子图形占位与按显示宽度折行（参考 LiteMiyu `markdown/inline.rs`）。
//! 支持在普通段落与表格单元格内无缝混排行内公式图像，折行时作为不可拆分原子宽度块处理。

use ratatui::style::Style;
use ratatui::text::Span;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::linebreak;
use crate::term_image::ImageSource;

/// 挂载在单个 `Piece` 上的原子行内图形载荷（如单行 `$E=mc^2$` 或表格公式单元格）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InlineGraphic {
    pub kind_label: &'static str,
    pub cols: u16,
    pub rows: u16,
    pub content_hash: u64,
    pub source: ImageSource,
}

/// 折行完成后的单行内联图形放置引用（坐标相对当前 `Folded` 行起点）。
#[derive(Debug, Clone)]
pub struct InlinePlacementRef {
    pub kind_label: &'static str,
    pub col_start: u16,
    pub cols: u16,
    pub rows: u16,
    pub content_hash: u64,
    pub source: ImageSource,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Piece {
    pub text: String,
    pub style: Style,
    pub link: Option<String>,
    /// 行内原子图形载荷（存在时折行绝不拆分，按 `cols` 预留透明空格占位）
    pub graphic: Option<InlineGraphic>,
    /// 原始 LaTeX 公式源码（用于表格纯公式单元格按最终列宽重新排版为 1~3 行高清图）
    pub math_tex: Option<String>,
}

impl Piece {
    pub fn new(text: impl Into<String>, style: Style) -> Self {
        Self {
            text: text.into(),
            style,
            link: None,
            graphic: None,
            math_tex: None,
        }
    }

    pub fn linked(text: impl Into<String>, style: Style, url: &str) -> Self {
        Self {
            text: text.into(),
            style,
            link: Some(url.to_string()),
            graphic: None,
            math_tex: None,
        }
    }

    /// 构造带原始 LaTeX 源码的行内文本公式片段（用于非原生图形终端降级或表格纯公式识别）。
    pub fn math_text(text: impl Into<String>, style: Style, tex: String) -> Self {
        Self {
            text: text.into(),
            style,
            link: None,
            graphic: None,
            math_tex: Some(tex),
        }
    }

    /// 构造占据固定 `graphic.cols` 列透明空格的行内原子图形片段。
    pub fn with_graphic(
        graphic: InlineGraphic,
        link: Option<String>,
        math_tex: Option<String>,
    ) -> Self {
        let placeholder = " ".repeat(usize::from(graphic.cols.max(1)));
        Self {
            text: placeholder,
            style: Style::new(),
            link,
            graphic: Some(graphic),
            math_tex,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct Folded {
    pub spans: Vec<Span<'static>>,
    pub links: Vec<(u16, u16, String)>,
    pub graphics: Vec<InlinePlacementRef>,
    /// 当前行为同一逻辑行的软折行续行
    pub joined: bool,
    /// 续行相对外层容器前导额外缩进的装饰列宽（如窄屏卡片表格的挂起缩进）
    pub content_indent: u16,
    /// 存在后续软折行续行时，本行去除行尾空白后的正文本体显示宽度
    pub wrap_core_width: u16,
    /// 存在后续软折行续行时，本行被 `trim_end()` 剥离的精确行尾空白
    pub wrap_trailing_ws: linebreak::SoftWrapSpace,
}

impl Folded {
    fn push_with_col(&mut self, cur_w: &mut usize, text: &str, piece: &Piece) {
        let start = u16::try_from(*cur_w).unwrap_or(u16::MAX);
        if let Some(g) = &piece.graphic {
            let cols = g.cols.max(1);
            let end = start.saturating_add(cols);
            self.spans.push(Span::raw(" ".repeat(usize::from(cols))));
            *cur_w = cur_w.saturating_add(usize::from(cols));
            self.graphics.push(InlinePlacementRef {
                kind_label: g.kind_label,
                col_start: start,
                cols,
                rows: g.rows.max(1),
                content_hash: g.content_hash,
                source: g.source.clone(),
            });
            if let Some(url) = &piece.link {
                self.links.push((start, end, url.clone()));
            }
            return;
        }

        let w = text.width();
        *cur_w = cur_w.saturating_add(w);
        let end = start.saturating_add(u16::try_from(w).unwrap_or(0));
        match self.spans.last_mut() {
            Some(last) if last.style == piece.style => last.content.to_mut().push_str(text),
            _ => self.spans.push(Span::styled(text.to_string(), piece.style)),
        }
        if let Some(url) = &piece.link {
            match self.links.last_mut() {
                Some((_, to, last)) if last == url && *to == start => *to = end,
                _ => self.links.push((start, end, url.clone())),
            }
        }
    }
}

pub fn fold(pieces: &[Piece], width: u16) -> Vec<Folded> {
    let mut out = Vec::new();
    let mut para: Vec<(&str, usize)> = Vec::new();
    for (index, piece) in pieces.iter().enumerate() {
        // 原子行内图形作为一个整体单元格送入折行器，绝不被拆分成两半
        if piece.graphic.is_some() {
            para.push((piece.text.as_str(), index));
            continue;
        }
        for g in piece.text.graphemes(true) {
            if g == "\n" {
                lay(&mut out, &para, pieces, width);
                para.clear();
                continue;
            }
            para.push((g, index));
        }
    }
    lay(&mut out, &para, pieces, width);
    out
}

fn lay(out: &mut Vec<Folded>, para: &[(&str, usize)], pieces: &[Piece], width: u16) {
    let cells: Vec<&str> = para.iter().map(|(g, _)| *g).collect();
    let ranges = linebreak::lines(&cells, usize::from(width.max(1)));
    let total = ranges.len();
    for (k, range) in ranges.into_iter().enumerate() {
        let seg = &para[range];
        let (wrap_core_width, wrap_trailing_ws) =
            inline_soft_wrap_tail(seg, pieces, k + 1 < total);
        let mut line = Folded {
            joined: k > 0,
            wrap_core_width,
            wrap_trailing_ws,
            ..Folded::default()
        };
        let mut cur_w = 0usize;
        for &(g, index) in seg {
            line.push_with_col(&mut cur_w, g, &pieces[index]);
        }
        out.push(line);
    }
}

/// 计算单条富文本折行片段的行尾精确空白与主体列宽（跳过原子行内图形占位，避免将图形空格误判为行尾空白）。
fn inline_soft_wrap_tail(
    seg: &[(&str, usize)],
    pieces: &[Piece],
    has_next_wrapped_row: bool,
) -> (u16, linebreak::SoftWrapSpace) {
    if !has_next_wrapped_row {
        return (0, linebreak::SoftWrapSpace::None);
    }
    let mut split = seg.len();
    while split > 0 {
        let (g, idx) = seg[split - 1];
        if pieces[idx].graphic.is_some() || !linebreak::is_all_whitespace_cell(g) {
            break;
        }
        split -= 1;
    }
    if split == seg.len() {
        return (0, linebreak::SoftWrapSpace::None);
    }
    let core_w: usize = seg[..split]
        .iter()
        .map(|&(g, idx)| {
            pieces[idx]
                .graphic
                .as_ref()
                .map_or_else(|| g.width(), |gr| usize::from(gr.cols.max(1)))
        })
        .sum();
    let ws = if split + 1 == seg.len() && seg[split].0 == " " {
        linebreak::SoftWrapSpace::SingleAsciiSpace
    } else {
        let mut buf = String::new();
        for &(g, _) in &seg[split..] {
            buf.push_str(g);
        }
        linebreak::SoftWrapSpace::from_trailing(&buf)
    };
    (u16::try_from(core_w).unwrap_or(u16::MAX), ws)
}

pub fn plain(folded: &Folded) -> String {
    folded.spans.iter().map(|s| s.content.as_ref()).collect()
}
