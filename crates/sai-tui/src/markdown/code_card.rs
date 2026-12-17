//! Markdown 代码块卡片渲染：统一处理富媒体代码块分发、Mermaid 框线/光栅回退与语法高亮卡片构建。

use ratatui::style::Style;
use ratatui::text::Span;
use unicode_width::UnicodeWidthStr;

use crate::linebreak;
use crate::rich_media::MediaKind;
use crate::theme;

use super::inline::{Folded, Piece, fold};
use super::{MdImageBlock, MdLine, code, diff_block, mermaid, rich_block, shell_highlight};

/// 渲染单个围栏/缩进代码块并追加到 Markdown 输出行流。
///
/// 参数:
/// - `lang`: 代码块信息串中的语言标记
/// - `body`: 代码块正文内容
/// - `is_closed`: 围栏是否已闭合（流式未闭合时跳过同步富媒体光栅化）
/// - `room`: 当前容器内可用列宽
/// - `make_lead`: 构造当前容器前缀（如引用竖线、列表项缩进）的回调
/// - `out`: Markdown 渲染行输出缓冲区
/// - `images`: 关联的内联图像锚点输出缓冲区
///
/// 返回是否成功绘制了预览，普通代码和解析失败均返回 false。
pub(super) fn render_code_block<F>(
    lang: &str,
    body: &str,
    is_closed: bool,
    room: u16,
    mut make_lead: F,
    out: &mut Vec<MdLine>,
    images: &mut Vec<MdImageBlock>,
) -> bool
where
    F: FnMut(bool) -> Vec<Span<'static>>,
{
    let p = theme::palette();
    let code_bg = p.md_code_bg;
    let is_transparent_card = code_bg == ratatui::style::Color::Reset;
    let room_usize = usize::from(room);
    // 参考 `sai`：无边框、无竖线装饰符，仅以柔和底色卡片与静谧语言标签区分代码块；
    // 透明模式无底色时在最左侧补一条极淡 `│`（位于 content_offset 之前，绝不混入划词复制）。
    let left_inset = usize::from(room_usize >= 20);
    let right_inset = usize::from(room_usize >= 20);
    let inner_pad_left = 1usize;
    let inner_pad_right = 1usize;
    let card_w = room_usize.saturating_sub(left_inset + right_inset).max(4);
    let code_w = card_w
        .saturating_sub(inner_pad_left + inner_pad_right)
        .max(2);
    let bg_style = Style::new().bg(code_bg);
    let rail_span = || -> Span<'static> {
        if is_transparent_card {
            Span::styled("│", theme::faint())
        } else {
            Span::raw(" ".repeat(left_inset))
        }
    };
    let lang_trimmed = lang.trim();

    // 1. 仅对已闭合围栏的公式与 SVG 代码块执行光栅化，流式未闭合时平滑展示源码
    if is_closed
        && rich_block::is_math_lang(lang_trimmed)
        && rich_block::try_push_rich_media(
            MediaKind::Math,
            body,
            room,
            true,
            &mut make_lead,
            out,
            images,
        )
    {
        return true;
    }
    if is_closed
        && rich_block::is_svg_lang(lang_trimmed)
        && rich_block::try_push_rich_media(
            MediaKind::Svg,
            body,
            room,
            true,
            &mut make_lead,
            out,
            images,
        )
    {
        return true;
    }

    // 2. 绘制静谧语言标签头行
    let mut is_first_row = true;
    if !lang_trimmed.is_empty() {
        let tag = linebreak::clip(lang_trimmed, code_w as u16);
        let pad = card_w.saturating_sub(inner_pad_left + tag.width());
        let mut spans = Vec::with_capacity(4);
        if left_inset > 0 {
            spans.push(rail_span());
        }
        spans.push(Span::styled(" ".repeat(inner_pad_left), bg_style));
        spans.push(Span::styled(tag, theme::dim().bg(code_bg)));
        if pad > 0 {
            spans.push(Span::styled(" ".repeat(pad), bg_style));
        }
        let lead = make_lead(is_first_row);
        let lead_w: usize = lead.iter().map(|s| s.content.width()).sum();
        is_first_row = false;
        out.push(MdLine {
            lead,
            folded: Folded {
                spans,
                links: Vec::new(),
                graphics: Vec::new(),
                joined: false,
                ..Folded::default()
            },
            content_offset: u16::try_from(lead_w + left_inset + inner_pad_left).unwrap_or(u16::MAX),
            decorative: true,
        });
    }

    // 3. 已闭合的 Mermaid 代码块优先走纯 Rust Unicode 框线渲染；暂不支持的类型回退透明高清图片或源码
    if is_closed
        && mermaid::is_mermaid_lang(lang_trimmed)
        && let Some(diagram_lines) = mermaid::render(body, code_w)
    {
        for diagram_line in diagram_lines {
            let mut used_w = 0usize;
            let mut spans = Vec::with_capacity(diagram_line.spans.len() + 3);
            if left_inset > 0 {
                spans.push(Span::raw(" ".repeat(left_inset)));
            }
            spans.push(Span::styled(" ".repeat(inner_pad_left), bg_style));
            for span in diagram_line.spans {
                used_w += span.content.width();
                spans.push(Span::styled(span.content, span.style.bg(code_bg)));
            }
            let pad = card_w.saturating_sub(inner_pad_left + used_w);
            if pad > 0 {
                spans.push(Span::styled(" ".repeat(pad), bg_style));
            }
            let lead = make_lead(is_first_row);
            let lead_w: usize = lead.iter().map(|s| s.content.width()).sum();
            is_first_row = false;
            out.push(MdLine {
                lead,
                folded: Folded {
                    spans,
                    links: Vec::new(),
                    graphics: Vec::new(),
                    joined: false,
                    ..Folded::default()
                },
                content_offset: u16::try_from(lead_w + left_inset + inner_pad_left)
                    .unwrap_or(u16::MAX),
                decorative: false,
            });
        }
        return true;
    }
    if is_closed && mermaid::is_mermaid_lang(lang_trimmed) {
        let saved_header = out
            .last()
            .is_some_and(|l| l.decorative)
            .then(|| out.pop())
            .flatten();
        if rich_block::try_push_rich_media(
            MediaKind::Mermaid,
            body,
            room,
            true,
            &mut make_lead,
            out,
            images,
        ) {
            return true;
        }
        if let Some(hdr) = saved_header {
            out.push(hdr);
        }
    }

    // 4. 逐行执行 diff / shell / 通用词法高亮并按卡片宽度折行铺底
    let is_shell_block = matches!(
        lang_trimmed.to_ascii_lowercase().as_str(),
        "sh" | "bash" | "zsh" | "shell" | "powershell" | "pwsh" | "ps1" | "cmd" | "bat"
    );
    let is_diff_block = diff_block::is_diff_lang(lang_trimmed);
    let mut diff_hl = is_diff_block.then(diff_block::DiffBlockHighlighter::new);
    let mut hl = (!is_shell_block && !is_diff_block)
        .then(|| code::Highlighter::new(code::find_language(lang_trimmed)));
    for raw_line in body.trim_end_matches('\n').split('\n') {
        let (pieces, row_bg_override) = if let Some(dhl) = &mut diff_hl {
            dhl.line(raw_line)
        } else if is_shell_block {
            (
                shell_highlight::highlight_shell_line(raw_line, Some(lang_trimmed)),
                None,
            )
        } else if let Some(code_hl) = &mut hl {
            (code_hl.line(raw_line), None)
        } else {
            (vec![Piece::new(raw_line, theme::text())], None)
        };
        let pieces = if pieces.is_empty() {
            vec![Piece::new("", theme::text())]
        } else {
            pieces
        };
        let line_bg = row_bg_override.unwrap_or(code_bg);
        let line_bg_style = Style::new().bg(line_bg);
        for folded_line in fold(&pieces, code_w as u16) {
            let mut used_w = 0usize;
            let mut spans = Vec::with_capacity(folded_line.spans.len() + 3);
            if left_inset > 0 {
                spans.push(Span::raw(" ".repeat(left_inset)));
            }
            spans.push(Span::styled(" ".repeat(inner_pad_left), line_bg_style));
            for span in folded_line.spans {
                used_w += span.content.width();
                spans.push(Span::styled(span.content, span.style.bg(line_bg)));
            }
            let pad = card_w.saturating_sub(inner_pad_left + used_w);
            if pad > 0 {
                spans.push(Span::styled(" ".repeat(pad), line_bg_style));
            }
            let lead = make_lead(is_first_row);
            let lead_w: usize = lead.iter().map(|s| s.content.width()).sum();
            is_first_row = false;
            out.push(MdLine {
                lead,
                folded: Folded {
                    spans,
                    links: Vec::new(),
                    graphics: Vec::new(),
                    joined: folded_line.joined,
                    content_indent: folded_line.content_indent,
                    wrap_core_width: folded_line.wrap_core_width,
                    wrap_trailing_ws: folded_line.wrap_trailing_ws,
                },
                content_offset: u16::try_from(lead_w + left_inset + inner_pad_left)
                    .unwrap_or(u16::MAX),
                decorative: false,
            });
        }
    }
    false
}
