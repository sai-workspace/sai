//! 圆角输入框、底部状态行（流光/Toast/后台任务标记）与垂直滚动条绘制。

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Paragraph};
use unicode_width::UnicodeWidthStr;

use crate::app::{PendingImage, QueuedMode};
use crate::input::{AtomKind, AtomSpan, InputEditor};
use crate::linebreak;
use crate::term_image::{
    self, COMPOSER_TILE_COLS, COMPOSER_TILE_GAP, COMPOSER_TILE_ROWS, ImagePlacement, ImageSource,
    PlacementKind,
};
use crate::theme;

use super::pulse_line::draw_scrollbar;
use super::{CHAT_INPUT_MAX_ROWS, ViewState, input_text_width};

/// 输入框顶部单张缩略图卡片的屏幕命中热区。
#[derive(Debug, Clone)]
pub struct ComposerImageHit {
    pub rect: Rect,
    pub label: String,
    pub source: ImageSource,
}

/// 输入框绘制完成后的布局与图形放置输出。
#[derive(Debug, Default)]
pub(super) struct InputBoxLayout {
    pub text_area: Rect,
    pub cursor_pos: Option<(u16, u16)>,
    pub image_placements: Vec<ImagePlacement>,
    pub image_hits: Vec<ComposerImageHit>,
}

/// 输入框边框与占位文案所需的附加上下文状态。
pub(super) struct InputBoxStatus<'a> {
    pub pending_images: &'a [&'a PendingImage],
    pub allow_native_graphics: bool,
    pub queued_mode: QueuedMode,
    pub queued_count: usize,
    pub queued_head_preview: Option<&'a str>,
    pub busy: bool,
    pub lang: crate::i18n::UiLang,
}

/// 计算输入框顶部图片缩略图条所需额外内部行数（3 行缩略图 + 1 行分隔空行；空间不足时自动折叠为 0）。
///
/// 参数:
/// - `pending_images`: 当前有效的待发图片列表
/// - `box_width`: 输入框外框总宽度
/// - `avail_inner_rows`: 输入框内部允许占用的最大总行数
///
/// 返回:
/// - 缩略图条占用的行数（`0` 或 `4`）
pub(super) fn image_strip_height(
    pending_images: &[&PendingImage],
    box_width: u16,
    avail_inner_rows: u16,
) -> u16 {
    if pending_images.is_empty() || box_width < 12 || avail_inner_rows < 5 {
        return 0;
    }
    (COMPOSER_TILE_ROWS + COMPOSER_TILE_GAP) as u16
}

fn visible_composer_tiles(avail_cols: usize, total: usize) -> (usize, usize) {
    let step = COMPOSER_TILE_COLS + COMPOSER_TILE_GAP;
    let mut visible = ((avail_cols + COMPOSER_TILE_GAP) / step).min(total).min(32);
    while visible > 0 && visible < total {
        let badge_w = (total - visible).to_string().len() + 1;
        if visible * step + badge_w <= avail_cols {
            break;
        }
        visible -= 1;
    }
    (visible, total.saturating_sub(visible))
}

fn pending_image_to_source(img: &PendingImage) -> ImageSource {
    ImageSource::Base64 {
        mime_type: img.image.mime_type.clone(),
        data: std::sync::Arc::from(img.image.base64_data.as_str()),
        path: img.image.path.clone(),
    }
}

/// 【终端界面】【测量输入区】按 view 草稿、主区域 main_area、横坐标 content_x、宽度 content_w 与底栏位置 footer_y 返回输入区、状态行与文字宽度
pub(super) fn chat_input_area(
    view: &ViewState<'_>,
    main_area: Rect,
    content_x: u16,
    content_w: u16,
    footer_y: u16,
) -> (Rect, u16, u16) {
    let text_w = input_text_width(content_w);
    let vlines = view.editor.visual_lines(text_w);
    let max_total_inner = main_area
        .height
        .saturating_sub(9)
        .clamp(1, CHAT_INPUT_MAX_ROWS + 4);
    let strip_h = image_strip_height(view.pending_images, content_w, max_total_inner);
    let max_text_rows = max_total_inner
        .saturating_sub(strip_h)
        .clamp(1, CHAT_INPUT_MAX_ROWS);
    let text_rows = (vlines.len() as u16).clamp(1, max_text_rows);
    let box_h =
        (strip_h.saturating_add(text_rows) + 2).min(footer_y.saturating_sub(main_area.y).max(1));
    let y = footer_y.saturating_sub(box_h);
    (
        Rect::new(content_x, y, content_w, box_h),
        y.saturating_sub(1),
        text_w,
    )
}

pub(super) fn draw_input_box(
    frame: &mut Frame,
    area: Rect,
    editor: &InputEditor,
    show_cursor: bool,
    is_home: bool,
    status: InputBoxStatus<'_>,
) -> InputBoxLayout {
    let text_w = input_text_width(area.width);
    let total_inner_h = area.height.saturating_sub(2);
    let strip_h = image_strip_height(status.pending_images, area.width, total_inner_h);
    let visible_h = usize::from(total_inner_h.saturating_sub(strip_h));
    let vlines = if editor.is_empty() {
        Vec::new()
    } else {
        editor.visual_lines(text_w)
    };
    let (cur_row, cur_col) = if editor.is_empty() {
        (0, 0)
    } else {
        editor.cursor_visual(text_w)
    };
    let total_lines = vlines.len();
    let overflowing = total_lines > visible_h && visible_h > 0;

    let is_steer_busy = status.busy && status.queued_mode == QueuedMode::SendImmediately;
    let border_style = if !show_cursor {
        theme::faint()
    } else if is_steer_busy {
        theme::warn()
    } else {
        theme::faint()
    };
    let mut block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(border_style);

    // 先确定右标题及其占宽，再按剩余宽度计算左标题预算，杜绝中窄屏左右标题重叠
    let lang = status.lang;
    let right_title: Option<(String, Style)> = if !status.pending_images.is_empty() {
        let badge = crate::i18n::ui_copy::input_images_title(
            lang,
            status.pending_images.len(),
            strip_h > 0 && area.width >= 52,
        );
        Some((badge, theme::md_image()))
    } else if status.queued_count > 1 && area.width >= 58 {
        Some((
            crate::i18n::t(
                lang,
                " Ctrl+S 立即插话 · ↑ 撤回 ",
                " Ctrl+S Steer · ↑ Recall ",
            )
            .to_string(),
            theme::dim(),
        ))
    } else {
        None
    };
    let right_w = right_title
        .as_ref()
        .map_or(0, |(t, _)| u16::try_from(t.width()).unwrap_or(0));

    let mut left_title_w: u16 = 0;
    if overflowing {
        let label = crate::i18n::ui_copy::input_lines_title(
            lang,
            cur_row + 1,
            total_lines,
            status.queued_count,
        );
        left_title_w = u16::try_from(label.width()).unwrap_or(0);
        block = block.title_top(Line::styled(label, theme::dim()).left_aligned());
    } else if status.queued_count > 0 {
        let preview_budget = area
            .width
            .saturating_sub(right_w.saturating_add(18))
            .min(36);
        let head = if preview_budget >= 6 {
            status
                .queued_head_preview
                .filter(|s| !s.is_empty())
                .map(|s| format!(": {}", linebreak::clip(s, preview_budget)))
                .unwrap_or_default()
        } else {
            String::new()
        };
        let label = crate::i18n::ui_copy::input_queued_title(lang, status.queued_count, &head);
        left_title_w = u16::try_from(label.width()).unwrap_or(0);
        block = block.title_top(Line::styled(label, theme::accent()).left_aligned());
    } else if is_steer_busy {
        let label = crate::i18n::t(lang, " ▸ 即时插话 ", " ▸ Steer ");
        left_title_w = u16::try_from(label.width()).unwrap_or(0);
        block = block.title_top(Line::styled(label, theme::warn()).left_aligned());
    }

    if let Some((badge, style)) = right_title
        && area.width >= left_title_w.saturating_add(right_w).saturating_add(4)
    {
        block = block.title_top(Line::styled(badge, style).right_aligned());
    }
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if inner.width < 4 || inner.height == 0 {
        return InputBoxLayout::default();
    }

    // 1. 顶部图片缩略图条（6x3 带边框缩略图，参考 SAI composer_frame/image_strip.rs）
    let mut image_placements = Vec::new();
    let mut image_hits = Vec::new();
    if strip_h > 0 && inner.height > strip_h {
        let strip_x = inner.x.saturating_add(1);
        let strip_avail = usize::from(inner.width.saturating_sub(2));
        let (visible, hidden) = visible_composer_tiles(strip_avail, status.pending_images.len());
        let use_native =
            status.allow_native_graphics && term_image::detect_protocol().uses_native_graphics();
        let step = (COMPOSER_TILE_COLS + COMPOSER_TILE_GAP) as u16;

        for (idx, pending) in status.pending_images.iter().take(visible).enumerate() {
            let tile_x = strip_x.saturating_add((idx as u16).saturating_mul(step));
            let tile_rect = Rect::new(
                tile_x,
                inner.y,
                COMPOSER_TILE_COLS as u16,
                COMPOSER_TILE_ROWS as u16,
            );
            let source = pending_image_to_source(pending);
            image_hits.push(ComposerImageHit {
                rect: tile_rect,
                label: pending.label.clone(),
                source: source.clone(),
            });

            if use_native {
                // 原生图形协议下先校验可解码并由同步帧提交器叠加高清缩略图，失败回退占位框
                if term_image::probe_dimensions(&source).is_some() {
                    image_placements.push(ImagePlacement {
                        slot_key: format!("composer:{idx}"),
                        rect: tile_rect,
                        content_hash: source.cache_key(),
                        source,
                        kind: PlacementKind::ComposerTile,
                        crop_top_rows: 0,
                        total_rows: tile_rect.height,
                    });
                } else {
                    draw_fallback_tile_box(frame, tile_rect);
                }
            } else if let Some(hb_rows) = term_image::composer_tile_halfblocks(&source) {
                let lines: Vec<Line<'static>> = hb_rows.iter().cloned().map(Line::from).collect();
                frame.render_widget(Paragraph::new(lines), tile_rect);
            } else {
                draw_fallback_tile_box(frame, tile_rect);
            }
        }

        if hidden > 0 {
            let badge_x = strip_x.saturating_add((visible as u16).saturating_mul(step));
            if badge_x < inner.right() {
                frame.render_widget(
                    Paragraph::new(Line::styled(format!("+{hidden}"), theme::md_image())),
                    Rect::new(
                        badge_x,
                        inner.y + 1,
                        inner.right().saturating_sub(badge_x),
                        1,
                    ),
                );
            }
        }
    }

    let text_top = inner.y.saturating_add(strip_h);
    let text_h = inner.height.saturating_sub(strip_h);
    if text_h == 0 {
        return InputBoxLayout {
            text_area: Rect::default(),
            cursor_pos: None,
            image_placements,
            image_hits,
        };
    }

    // 2. 左侧提示符 `❯ `（随失焦与即时插话态变化）与正文输入区
    let prompt_style = if !show_cursor {
        theme::faint()
    } else if is_steer_busy {
        theme::warn().add_modifier(ratatui::style::Modifier::BOLD)
    } else {
        theme::accent_bold()
    };
    frame.render_widget(
        Paragraph::new(Line::styled(" ❯ ", prompt_style)),
        Rect::new(inner.x, text_top, 3, 1),
    );

    let text_area = Rect::new(
        inner.x + 3,
        text_top,
        inner.width.saturating_sub(4).max(1),
        text_h,
    );

    if editor.is_empty() {
        let placeholder = crate::i18n::ui_copy::input_placeholder(
            lang,
            is_home,
            status.queued_count,
            status.busy,
            status.queued_mode == QueuedMode::SendImmediately,
        );
        frame.render_widget(
            Paragraph::new(Line::styled(
                linebreak::clip(placeholder, text_area.width),
                theme::faint(),
            )),
            text_area,
        );
        let cursor_pos = if show_cursor {
            frame.set_cursor_position((text_area.x, text_area.y));
            Some((text_area.x, text_area.y))
        } else {
            None
        };
        return InputBoxLayout {
            text_area,
            cursor_pos,
            image_placements,
            image_hits,
        };
    }

    let scroll = if total_lines <= visible_h {
        0
    } else {
        cur_row
            .saturating_sub(visible_h / 2)
            .min(total_lines.saturating_sub(visible_h))
    };

    let text = editor.text();
    let atoms = editor.atom_spans();
    let p = theme::palette();
    let transparent = p.surface == ratatui::style::Color::Reset;
    let image_chip_style = if transparent {
        theme::md_image()
            .add_modifier(ratatui::style::Modifier::BOLD | ratatui::style::Modifier::UNDERLINED)
    } else {
        theme::md_image().bg(p.surface)
    };
    let paste_chip_style = if transparent {
        theme::accent()
            .add_modifier(ratatui::style::Modifier::BOLD | ratatui::style::Modifier::UNDERLINED)
    } else {
        theme::accent().bg(p.surface)
    };
    let lines: Vec<Line<'static>> = vlines
        .iter()
        .skip(scroll)
        .take(visible_h)
        .map(|vl| {
            style_input_line(
                text,
                vl.start,
                vl.end,
                &atoms,
                image_chip_style,
                paste_chip_style,
                if show_cursor {
                    theme::text()
                } else {
                    theme::dim()
                },
            )
        })
        .collect();
    frame.render_widget(Paragraph::new(lines), text_area);

    // 超过最大可见行数时，在输入框右侧留白列绘制迷你滚动条提示内部滚动位置
    if overflowing && inner.width >= 5 {
        let bar_x = inner.right().saturating_sub(1);
        draw_scrollbar(
            frame,
            Rect::new(bar_x, text_top, 1, text_h),
            total_lines,
            visible_h,
            scroll,
        );
    }

    let cursor_pos = if show_cursor {
        let cy = text_area.y + (cur_row.saturating_sub(scroll)) as u16;
        let cx = text_area.x + cur_col.min(text_area.width.saturating_sub(1));
        if cy < text_area.bottom() {
            frame.set_cursor_position((cx, cy));
            Some((cx, cy))
        } else {
            None
        }
    } else {
        None
    };
    InputBoxLayout {
        text_area,
        cursor_pos,
        image_placements,
        image_hits,
    }
}

fn draw_fallback_tile_box(frame: &mut Frame, rect: Rect) {
    let lines = vec![
        Line::styled("╭────╮", theme::faint()),
        Line::styled("│ -- │", theme::dim()),
        Line::styled("╰────╯", theme::faint()),
    ];
    frame.render_widget(Paragraph::new(lines), rect);
}

fn style_input_line(
    full_text: &str,
    line_start: usize,
    line_end: usize,
    atoms: &[AtomSpan],
    image_chip_style: Style,
    paste_chip_style: Style,
    text_style: Style,
) -> Line<'static> {
    let mut spans = Vec::new();
    let mut pos = line_start;

    for atom in atoms {
        if atom.end <= line_start {
            continue;
        }
        if atom.start >= line_end {
            break;
        }
        let seg_start = atom.start.max(line_start);
        let seg_end = atom.end.min(line_end);
        if seg_start > pos {
            let plain = full_text[pos..seg_start].replace('\t', "    ");
            spans.push(Span::styled(plain, text_style));
        }
        let chip_style = match atom.kind {
            AtomKind::Image => image_chip_style,
            AtomKind::PastedText => paste_chip_style,
        };
        let chip_text = full_text[seg_start..seg_end].replace('\t', "    ");
        spans.push(Span::styled(chip_text, chip_style));
        pos = seg_end;
    }

    if pos < line_end {
        let tail = full_text[pos..line_end].replace('\t', "    ");
        spans.push(Span::styled(tail, text_style));
    }
    if spans.is_empty() {
        spans.push(Span::raw(String::new()));
    }
    Line::from(spans)
}

#[cfg(test)]
mod tests {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use unicode_width::UnicodeWidthStr;

    use crate::app::{App, QueuedMode};
    use crate::theme::{self, ThemePreset};

    fn buffer_text(buf: &ratatui::buffer::Buffer, width: u16, height: u16) -> String {
        let mut out = String::new();
        for y in 0..height {
            let mut x = 0;
            while x < width {
                let sym = buf[(x, y)].symbol();
                out.push_str(sym);
                x += u16::try_from(sym.width()).unwrap_or(1).max(1);
            }
            out.push('\n');
        }
        out
    }

    #[test]
    fn queued_message_and_steer_mode_render_in_input_box_and_footer() {
        theme::init(ThemePreset::MiyuLavender, true);
        let mut app = App::new(None, "/tmp/demo".into(), None, false, true);
        app.connecting = false;
        app.transcript.session_id = Some("sess-1".into());
        app.busy = true;
        app.queued_mode = QueuedMode::Queue;
        app.submit_text("后续再排查测试".into());

        let backend = TestBackend::new(100, 30);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|f| app.render(f)).unwrap();
        let single_queued_screen = buffer_text(terminal.backend().buffer(), 100, 30);
        assert!(
            single_queued_screen.contains("待发 1 条: 后续再排查测试"),
            "input border should show queued preview:\n{single_queued_screen}"
        );
        assert!(
            !single_queued_screen.contains("Ctrl+S 立即插话 · ↑ 撤回"),
            "single queued message should not show top-right hint:\n{single_queued_screen}"
        );
        assert!(
            single_queued_screen.contains("队列 1"),
            "footer should show queued count:\n{single_queued_screen}"
        );

        // 存在多条队列时，输入框右上角才展示快捷操作提示
        app.submit_text("第二条排队消息".into());
        terminal.draw(|f| app.render(f)).unwrap();
        let multi_queued_screen = buffer_text(terminal.backend().buffer(), 100, 30);
        assert!(
            multi_queued_screen.contains("待发 2 条: 后续再排查测试"),
            "input border should update queued count:\n{multi_queued_screen}"
        );
        assert!(
            multi_queued_screen.contains("Ctrl+S 立即插话 · ↑ 撤回"),
            "multiple queued messages should show top-right hint:\n{multi_queued_screen}"
        );

        app.queued_mode = QueuedMode::SendImmediately;
        terminal.draw(|f| app.render(f)).unwrap();
        let steer_screen = buffer_text(terminal.backend().buffer(), 100, 30);
        assert!(
            steer_screen.contains("即时插话"),
            "footer should show steer mode badge:\n{steer_screen}"
        );
    }
}
