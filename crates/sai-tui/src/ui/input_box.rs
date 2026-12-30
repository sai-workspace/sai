//! 圆角输入框、底部状态行（流光/Toast/后台任务标记）与垂直滚动条绘制。

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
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

use super::scrollbar::Scrollbar;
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
    pub scrollbar: Option<Scrollbar>,
    pub cursor_pos: Option<(u16, u16)>,
    pub image_placements: Vec<ImagePlacement>,
    pub image_hits: Vec<ComposerImageHit>,
}

/// 输入框边框与占位文案所需的附加上下文状态。
pub(super) struct InputBoxStatus<'a> {
    pub prediction: Option<&'a str>,
    pub pending_images: &'a [&'a PendingImage],
    pub allow_native_graphics: bool,
    pub queued_mode: QueuedMode,
    pub queued_count: usize,
    pub queued_head_preview: Option<&'a str>,
    pub busy: bool,
    pub lang: crate::i18n::UiLang,
}

/// 【终端界面】【输入框配色表】统一收敛聚焦与失焦态下边框、标题、提示符、占位符、正文与芯片样式。
struct InputBoxStyles {
    border: Style,
    prompt: Style,
    placeholder: Style,
    text: Style,
    image_chip: Style,
    paste_chip: Style,
    title_dim: Style,
    title_accent: Style,
    title_warn: Style,
    title_image: Style,
    hidden_badge: Style,
}

/// 【终端界面】【解析输入框样式】按聚焦状态与即时插话态计算整套输入框配色，失焦时统一降暗并附加 `Modifier::DIM`。
///
/// 参数:
/// - `focused`: 输入框当前是否持有输入焦点
/// - `is_steer_busy`: 当前是否处于生成中即时插话模式
///
/// 返回:
/// - 完整的 `InputBoxStyles` 配色表
fn resolve_input_box_styles(focused: bool, is_steer_busy: bool) -> InputBoxStyles {
    let p = theme::palette();
    let transparent = p.surface == Color::Reset;
    // 1. 失焦态统一叠加 Modifier::DIM 并下调高饱和前景色，兼顾支持 SGR 2 与对比度增强的终端
    if !focused {
        let chrome = theme::faint().add_modifier(Modifier::DIM);
        let chip = if transparent {
            theme::dim().add_modifier(Modifier::DIM | Modifier::UNDERLINED)
        } else {
            theme::dim().bg(p.surface).add_modifier(Modifier::DIM)
        };
        return InputBoxStyles {
            border: chrome,
            prompt: chrome,
            placeholder: chrome,
            text: theme::dim().add_modifier(Modifier::DIM),
            image_chip: chip,
            paste_chip: chip,
            title_dim: chrome,
            title_accent: chrome,
            title_warn: chrome,
            title_image: chrome,
            hidden_badge: chrome,
        };
    }

    // 2. 聚焦态保留既有主题层次与即时插话高亮提示
    let image_chip = if transparent {
        theme::md_image().add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
    } else {
        theme::md_image().bg(p.surface)
    };
    let paste_chip = if transparent {
        theme::accent().add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
    } else {
        theme::accent().bg(p.surface)
    };
    InputBoxStyles {
        border: if is_steer_busy {
            theme::warn()
        } else {
            theme::faint()
        },
        prompt: if is_steer_busy {
            theme::warn().add_modifier(Modifier::BOLD)
        } else {
            theme::accent_bold()
        },
        placeholder: theme::faint(),
        text: theme::text(),
        image_chip,
        paste_chip,
        title_dim: theme::dim(),
        title_accent: theme::accent(),
        title_warn: theme::warn(),
        title_image: theme::md_image(),
        hidden_badge: theme::md_image(),
    }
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

/// 【输入框】【计算尺寸】根据 view、外框宽度 width 和可用高度 height 返回文字列宽与外框行数，home 表示首页布局。
pub(super) fn composer_size(
    view: &ViewState<'_>,
    width: u16,
    height: u16,
    home: bool,
) -> (u16, u16) {
    if view.shell.is_some() {
        let rows = (height / 3).clamp(3, 12);
        return (
            width.saturating_sub(4).max(2),
            (rows + 2).min(height.saturating_sub(3).max(3)),
        );
    }
    let text_w = input_text_width(width);
    let (reserved, max_rows) = if home {
        (11, super::HOME_INPUT_MAX_ROWS)
    } else {
        (9, CHAT_INPUT_MAX_ROWS)
    };
    let inner = height.saturating_sub(reserved).clamp(1, max_rows + 4);
    let images = image_strip_height(view.pending_images, width, inner);
    let rows = inner.saturating_sub(images).clamp(1, max_rows);
    let text = (view.editor.visual_lines(text_w).len() as u16).clamp(1, rows);
    (text_w, images + text + 2)
}

/// 【输入框】【选择输入模式】在 frame 的 area 内按 view 绘制终端或对话草稿，mask 控制遮挡，home 表示首页，返回布局信息。
pub(super) fn draw_composer(
    frame: &mut Frame,
    area: Rect,
    view: &ViewState<'_>,
    mask: super::zorder::OverlayMask,
    home: bool,
) -> InputBoxLayout {
    if let Some(shell) = view.shell {
        return super::shell::draw(frame, area, shell, mask.allow_cursor, view.tool_labels);
    }
    draw_input_box(
        frame,
        area,
        view.editor,
        mask.allow_cursor,
        home,
        InputBoxStatus {
            prediction: view.prediction,
            pending_images: view.pending_images,
            allow_native_graphics: mask.allow_composer_native,
            queued_mode: view.queued_mode,
            queued_count: view.queued_count,
            queued_head_preview: view.queued_head_preview,
            busy: view.busy,
            lang: view.tool_labels,
        },
    )
}

/// 【终端界面】【测量输入区】按 view 草稿、主区域 main_area、横坐标 content_x、宽度 content_w 与底栏位置 footer_y 返回输入区、状态行与文字宽度
pub(super) fn chat_input_area(
    view: &ViewState<'_>,
    main_area: Rect,
    content_x: u16,
    content_w: u16,
    footer_y: u16,
) -> (Rect, u16, u16) {
    let (text_w, measured) = composer_size(view, content_w, main_area.height, false);
    let box_h = measured.min(footer_y.saturating_sub(main_area.y).max(1));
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
    let (cur_row, cur_col) = editor.cursor_visual_in(&vlines);
    let total_lines = vlines.len();
    let scroll = editor.viewport_start(&vlines, visible_h, cur_row);
    let cursor_visible = (scroll..scroll + visible_h).contains(&cur_row);
    let overflowing = total_lines > visible_h && visible_h > 0;

    let is_steer_busy = status.busy && status.queued_mode == QueuedMode::SendImmediately;
    let styles = resolve_input_box_styles(show_cursor, is_steer_busy);
    let mut block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(styles.border);

    // 先确定右标题及其占宽，再按剩余宽度计算左标题预算，杜绝中窄屏左右标题重叠
    let lang = status.lang;
    let right_title: Option<(String, Style)> = if !status.pending_images.is_empty() {
        let badge = crate::i18n::ui_copy::input_images_title(
            lang,
            status.pending_images.len(),
            strip_h > 0 && area.width >= 52,
        );
        Some((badge, styles.title_image))
    } else if status.queued_count > 1 && area.width >= 58 {
        Some((
            crate::i18n::t(
                lang,
                " Ctrl+S 立即插话 · ↑ 撤回 ",
                " Ctrl+S Steer · ↑ Recall ",
            )
            .to_string(),
            styles.title_dim,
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
            if cursor_visible { cur_row } else { scroll } + 1,
            total_lines,
            status.queued_count,
        );
        left_title_w = u16::try_from(label.width()).unwrap_or(0);
        block = block.title_top(Line::styled(label, styles.title_dim).left_aligned());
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
        block = block.title_top(Line::styled(label, styles.title_accent).left_aligned());
    } else if is_steer_busy {
        let label = crate::i18n::t(lang, " ▸ 即时插话 ", " ▸ Steer ");
        left_title_w = u16::try_from(label.width()).unwrap_or(0);
        block = block.title_top(Line::styled(label, styles.title_warn).left_aligned());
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
                    draw_fallback_tile_box(frame, tile_rect, show_cursor);
                }
            } else if let Some(hb_rows) = term_image::composer_tile_halfblocks(&source) {
                let lines: Vec<Line<'static>> = hb_rows.iter().cloned().map(Line::from).collect();
                frame.render_widget(Paragraph::new(lines), tile_rect);
            } else {
                draw_fallback_tile_box(frame, tile_rect, show_cursor);
            }
        }

        if hidden > 0 {
            let badge_x = strip_x.saturating_add((visible as u16).saturating_mul(step));
            if badge_x < inner.right() {
                frame.render_widget(
                    Paragraph::new(Line::styled(format!("+{hidden}"), styles.hidden_badge)),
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
            image_placements,
            image_hits,
            ..Default::default()
        };
    }

    // 2. 左侧提示符 `❯ `（随失焦与即时插话态变化）与正文输入区
    frame.render_widget(
        Paragraph::new(Line::styled(" ❯ ", styles.prompt)),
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
        let line = if let Some(text) = status.prediction.filter(|_| show_cursor) {
            // 1. 【输入预测】【窄屏显示】优先保留按键提示，仅裁剪预览，接受时仍写入完整建议
            let hint = match text_area.width {
                0..=8 => "",
                9..=30 => "  Tab",
                _ => crate::i18n::t(lang, "  Tab 接受", "  Tab to accept"),
            };
            let width = text_area.width.saturating_sub(hint.width() as u16);
            Line::from(vec![
                Span::styled(linebreak::clip(text, width), theme::faint()),
                Span::styled(hint, theme::faint().add_modifier(Modifier::BOLD)),
            ])
        } else {
            Line::styled(
                linebreak::clip(placeholder, text_area.width),
                styles.placeholder,
            )
        };
        frame.render_widget(Paragraph::new(line), text_area);
        let cursor_pos = if show_cursor {
            frame.set_cursor_position((text_area.x, text_area.y));
            Some((text_area.x, text_area.y))
        } else {
            None
        };
        return InputBoxLayout {
            text_area,
            scrollbar: None,
            cursor_pos,
            image_placements,
            image_hits,
        };
    }

    let text = editor.text();
    let atoms = editor.atom_spans();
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
                styles.image_chip,
                styles.paste_chip,
                styles.text,
            )
        })
        .collect();
    frame.render_widget(Paragraph::new(lines), text_area);

    let scrollbar = draw_input_scrollbar(frame, inner, text_area, total_lines, scroll, show_cursor);
    // 3. 【输入框】【回看草稿】仅在真实插入位置可见时设置硬件光标
    let cursor_pos = (show_cursor && cursor_visible).then(|| {
        let cy = text_area.y + (cur_row - scroll) as u16;
        let cx = text_area.x + cur_col.min(text_area.width.saturating_sub(1));
        frame.set_cursor_position((cx, cy));
        (cx, cy)
    });
    InputBoxLayout {
        text_area,
        scrollbar,
        cursor_pos,
        image_placements,
        image_hits,
    }
}

/// 【输入框】【滚动条】将 total 行中从 first 开始的可见范围画到 frame，使用 inner 内 text 右侧留白列，按 focused 调整亮度，返回实际绘制的滚动条。
pub(super) fn draw_input_scrollbar(
    frame: &mut Frame,
    inner: Rect,
    text: Rect,
    total: usize,
    first: usize,
    focused: bool,
) -> Option<Scrollbar> {
    if text.right() >= inner.right() {
        return None;
    }
    let rail = Rect::new(inner.right() - 1, text.y, 1, text.height);
    let bar = Scrollbar::new(rail, total, usize::from(text.height), first)?;
    bar.draw(frame, false, !focused);
    Some(bar)
}

/// 绘制待发图片解码失败时的字符占位框（失焦态同步施加 `Modifier::DIM`）。
///
/// 参数:
/// - `frame`: 当前渲染帧
/// - `rect`: 缩略图占位矩形
/// - `focused`: 输入框当前是否持有输入焦点
fn draw_fallback_tile_box(frame: &mut Frame, rect: Rect, focused: bool) {
    let (border, label) = if focused {
        (theme::faint(), theme::dim())
    } else {
        let dimmed = theme::faint().add_modifier(Modifier::DIM);
        (dimmed, dimmed)
    };
    let lines = vec![
        Line::styled("╭────╮", border),
        Line::styled("│ -- │", label),
        Line::styled("╰────╯", border),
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
