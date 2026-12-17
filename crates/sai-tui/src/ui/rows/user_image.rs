//! 用户消息附带图片的打开链接与下方默认可收起小图预览渲染模块。
//!
//! 行为约定：
//! 1. 消息正文内的 `[图片 N]` 芯片保持点击调用系统看图器（`xdg-open`）打开原图。
//! 2. 附图用户消息下方默认展示紧凑小图，点击小图本身同样用系统看图器打开。
//! 3. 小图上方提供紧凑单行控制条（`▾ 收起小图` / `▸ 展开小图`），支持一键收起与再展开。

use std::path::PathBuf;

use ratatui::style::Style;
use ratatui::text::Span;
use unicode_width::UnicodeWidthStr;

use crate::term_image::{self, ImageSource};
use crate::theme;
use crate::transcript::ImageChip;

use super::fold::{InlineAction, InlineButton};
use super::{BodyImageBlock, RenderRow, RowAction, RowCopyMeta};

/// 单图默认小图最大列宽/行高（保持紧凑克制，不占满整屏）。
const USER_SINGLE_THUMB_MAX_COLS: usize = 18;
const USER_SINGLE_THUMB_MAX_ROWS: usize = 5;

/// 多图横向排布时单张小图的固定宽高与横向间隔。
const USER_MULTI_THUMB_COLS: usize = 12;
const USER_MULTI_THUMB_ROWS: usize = 4;
const USER_MULTI_THUMB_GAP: usize = 1;

type UserImageChipRender = (
    Vec<Span<'static>>,
    Vec<InlineButton>,
    Vec<(u16, u16, String)>,
);

/// 将 `ImageChip` 转换为可预览的 `ImageSource`（优先使用内存 Base64，缺失时回退本地文件路径）。
pub(super) fn chip_to_source(chip: &ImageChip) -> Option<ImageSource> {
    if let Some(data) = &chip.base64_data
        && !data.trim().is_empty()
    {
        return Some(ImageSource::Base64 {
            mime_type: chip
                .mime_type
                .clone()
                .unwrap_or_else(|| "image/png".to_string()),
            data: std::sync::Arc::from(data.as_str()),
            path: chip.path.as_deref().map(PathBuf::from),
        });
    }
    let path = chip.path.as_deref()?;
    if term_image::is_supported_image_path(path)
        && term_image::cached_is_file(std::path::Path::new(path))
    {
        return Some(ImageSource::LocalPath(PathBuf::from(path)));
    }
    None
}

/// 为用户消息单行中的 `[图片 N]` 芯片着色，并保留点击后通过系统看图器（`xdg-open`）打开原图的交互。
///
/// 参数:
/// - `line`: 已折行的单行用户消息文本
/// - `images`: 当前用户消息携带的图片芯片列表
/// - `chip_style`: 图片芯片基础样式
/// - `col_offset`: 行首前缀列宽（如 `┃ ` 为 2）
///
/// 返回:
/// - `(styled_spans, inline_buttons, open_links)`
pub(super) fn style_user_image_chips(
    line: &str,
    images: &[ImageChip],
    chip_style: Style,
    col_offset: u16,
) -> UserImageChipRender {
    let mut spans = Vec::new();
    let mut buttons = Vec::new();
    let mut links = Vec::new();
    let mut rest = line;
    let mut col = col_offset;

    while !rest.is_empty() {
        let found = rest.find("[图片").and_then(|start| {
            let tail = &rest[start..];
            let close = tail.find(']')?;
            let end = start + close + 1;
            Some((start, end))
        });
        let Some((start, end)) = found else {
            spans.push(Span::styled(rest.to_string(), theme::text()));
            break;
        };
        if start > 0 {
            let before = &rest[..start];
            col = col.saturating_add(u16::try_from(before.width()).unwrap_or(0));
            spans.push(Span::styled(before.to_string(), theme::text()));
        }
        let token = &rest[start..end];
        let w = u16::try_from(token.width()).unwrap_or(0);
        if let Some((idx, chip)) = images.iter().enumerate().find(|(_, c)| c.label == token) {
            // 1. 有本地文件路径时直接挂接链接（左键点击交由 xdg-open 打开）
            if let Some(path) = &chip.path {
                links.push((col, col.saturating_add(w), path.clone()));
            } else if chip_to_source(chip).is_some() {
                // 2. 仅有内存 Base64（如历史会话恢复）时走临时落盘 + xdg-open 打开
                buttons.push(InlineButton {
                    col_start: col,
                    col_end: col.saturating_add(w),
                    action: InlineAction::OpenUserImage { image_index: idx },
                });
            }
        }
        col = col.saturating_add(w);
        spans.push(Span::styled(token.to_string(), chip_style));
        rest = &rest[end..];
    }
    if spans.is_empty() {
        spans.push(Span::raw(""));
    }
    (spans, buttons, links)
}

/// 在用户消息正文下方绘制可收起的小图控制条与紧凑小图预览（单图居左、多图横向并排）。
///
/// 参数:
/// - `entry_id`: 用户消息条目 ID
/// - `images`: 当前用户消息附带的图片列表
/// - `bar`: 左侧用户消息竖线 `┃ `
/// - `width`: 正文总可用列宽
/// - `out`: 正文渲染行向量
/// - `inline_images`: 本帧高清图形放置块登记向量
#[allow(clippy::too_many_arguments)]
pub(super) fn push_user_image_controls_and_previews(
    entry_id: u64,
    images: &[ImageChip],
    bar: &Span<'static>,
    width: u16,
    tool_labels: super::ToolLabelStyle,
    out: &mut Vec<RenderRow>,
    inline_images: &mut Vec<BodyImageBlock>,
) {
    let previewable: Vec<(usize, &ImageChip, ImageSource, u64)> = images
        .iter()
        .enumerate()
        .filter_map(|(idx, chip)| {
            let src = chip_to_source(chip)?;
            let key = src.cache_key();
            Some((idx, chip, src, key))
        })
        .collect();
    if previewable.is_empty() {
        return;
    }

    let any_expanded = previewable.iter().any(|(_, chip, _, _)| chip.expanded);
    let inner_w = usize::from(width.saturating_sub(2)).max(4);

    // 1. 紧凑单行收起/展开控制条（统一使用 ▴ 表示收起动作，与折叠条语义一致）
    let mut bar_spans = vec![bar.clone()];
    let mut bar_buttons = Vec::new();
    let mut col = 2usize;
    let toggle_label = if previewable.len() == 1 {
        tool_labels
            .image_toggle_label(any_expanded, true)
            .to_string()
    } else if any_expanded {
        match tool_labels {
            super::ToolLabelStyle::Zh => format!("▴ 收起 {} 张小图", previewable.len()),
            super::ToolLabelStyle::Semantic => format!("▴ Hide {} previews", previewable.len()),
        }
    } else {
        match tool_labels {
            super::ToolLabelStyle::Zh => format!("▸ 展开 {} 张小图", previewable.len()),
            super::ToolLabelStyle::Semantic => format!("▸ Show {} previews", previewable.len()),
        }
    };
    let toggle_w = toggle_label.width();
    bar_spans.push(Span::styled(toggle_label, theme::dim()));
    bar_buttons.push(InlineButton {
        col_start: u16::try_from(col).unwrap_or(u16::MAX),
        col_end: u16::try_from(col + toggle_w).unwrap_or(u16::MAX),
        action: InlineAction::ToggleUserImages,
    });
    col += toggle_w;

    // 单图时在控制条右侧补充轻量格式与原图分辨率信息
    if previewable.len() == 1 {
        let source = &previewable[0].2;
        let source_key = previewable[0].3;
        let fmt = source.format_badge();
        let meta = if let Some((w, h)) = term_image::probe_dimensions_with_key(source, source_key) {
            format!(" · {fmt} {w}×{h}")
        } else {
            format!(" · {fmt}")
        };
        if col + meta.width() <= usize::from(width) {
            bar_spans.push(Span::styled(meta, theme::faint()));
        }
    }

    out.push(RenderRow {
        entry_id,
        spans: bar_spans,
        links: Vec::new(),
        buttons: bar_buttons,
        action: RowAction::None,
        copy_meta: RowCopyMeta::decorative_line(2),
    });

    if !any_expanded {
        return;
    }

    // 2. 单图：按原图宽高比绘制紧凑小图（点击小图同样由 xdg-open 打开原图）
    if previewable.len() == 1 {
        let (img_idx, chip, ref source, source_key) = previewable[0];
        let max_cols = inner_w.min(USER_SINGLE_THUMB_MAX_COLS);
        let Some(preview) = term_image::tool_image_preview_with_key(
            source,
            source_key,
            max_cols,
            USER_SINGLE_THUMB_MAX_ROWS,
        ) else {
            return;
        };
        let start_row = out.len();
        let col_offset = 2u16;
        let cols = u16::try_from(preview.cols).unwrap_or(1);
        let rows = u16::try_from(preview.rows).unwrap_or(1);

        for hb_spans in &preview.halfblock_rows {
            let mut spans = Vec::with_capacity(hb_spans.len() + 1);
            spans.push(bar.clone());
            spans.extend(hb_spans.iter().cloned());
            let (links, buttons) = image_click_target(chip, img_idx, col_offset, cols);
            out.push(RenderRow {
                entry_id,
                spans,
                links,
                buttons,
                action: RowAction::None,
                copy_meta: RowCopyMeta::decorative_line(col_offset),
            });
        }

        inline_images.push(BodyImageBlock {
            slot_key: format!("user:{entry_id}:{img_idx}"),
            row_index: start_row,
            col_offset,
            cols,
            rows,
            content_hash: source_key,
            source: source.clone(),
            clear_halfblocks: true,
            placement_kind: crate::term_image::PlacementKind::ToolInline,
        });
        return;
    }

    // 3. 多图：横向紧凑并排小图（每张固定等高，超出可用宽度自动换行）
    let tile_cols = USER_MULTI_THUMB_COLS.min(inner_w).max(4);
    let step = tile_cols + USER_MULTI_THUMB_GAP;
    let per_row = ((inner_w + USER_MULTI_THUMB_GAP) / step).max(1);
    let expanded_items: Vec<&(usize, &ImageChip, ImageSource, u64)> = previewable
        .iter()
        .filter(|(_, chip, _, _)| chip.expanded)
        .collect();

    for (chunk_idx, chunk) in expanded_items.chunks(per_row).enumerate() {
        if chunk_idx > 0 {
            out.push(RenderRow {
                entry_id,
                spans: vec![bar.clone()],
                links: Vec::new(),
                buttons: Vec::new(),
                action: RowAction::None,
                copy_meta: RowCopyMeta::decorative_line(2),
            });
        }
        let previews: Vec<_> = chunk
            .iter()
            .filter_map(|&&(img_idx, chip, ref source, source_key)| {
                let p = term_image::tool_image_preview_with_key(
                    source,
                    source_key,
                    tile_cols,
                    USER_MULTI_THUMB_ROWS,
                )?;
                Some((img_idx, chip, source, source_key, p))
            })
            .collect();
        if previews.is_empty() {
            continue;
        }
        let strip_rows = previews
            .iter()
            .map(|(_, _, _, _, p)| p.rows)
            .max()
            .unwrap_or(1);
        let start_row = out.len();

        for r in 0..strip_rows {
            let mut spans = vec![bar.clone()];
            let mut links = Vec::new();
            let mut buttons = Vec::new();
            let mut cur_col = 2u16;

            for (pos, &(img_idx, chip, _, _, ref preview)) in previews.iter().enumerate() {
                if pos > 0 {
                    spans.push(Span::raw(" ".repeat(USER_MULTI_THUMB_GAP)));
                    cur_col = cur_col.saturating_add(USER_MULTI_THUMB_GAP as u16);
                }
                let w = u16::try_from(preview.cols).unwrap_or(1);
                if let Some(hb_row) = preview.halfblock_rows.get(r) {
                    spans.extend(hb_row.iter().cloned());
                } else {
                    spans.push(Span::raw(" ".repeat(preview.cols)));
                }
                let (tile_links, tile_btns) = image_click_target(chip, img_idx, cur_col, w);
                links.extend(tile_links);
                buttons.extend(tile_btns);
                cur_col = cur_col.saturating_add(w);
            }

            out.push(RenderRow {
                entry_id,
                spans,
                links,
                buttons,
                action: RowAction::None,
                copy_meta: RowCopyMeta::decorative_line(2),
            });
        }

        let mut cur_col = 2u16;
        for (pos, &(img_idx, _, source, source_key, ref preview)) in previews.iter().enumerate() {
            if pos > 0 {
                cur_col = cur_col.saturating_add(USER_MULTI_THUMB_GAP as u16);
            }
            let w = u16::try_from(preview.cols).unwrap_or(1);
            let h = u16::try_from(preview.rows).unwrap_or(1);
            inline_images.push(BodyImageBlock {
                slot_key: format!("user:{entry_id}:{img_idx}"),
                row_index: start_row,
                col_offset: cur_col,
                cols: w,
                rows: h,
                content_hash: source_key,
                source: source.clone(),
                clear_halfblocks: true,
                placement_kind: crate::term_image::PlacementKind::ToolInline,
            });
            cur_col = cur_col.saturating_add(w);
        }
    }
}

/// 生成小图区域的点击打开目标（有本地路径直接走 `links` / `xdg-open`，无路径走 `OpenUserImage`）。
fn image_click_target(
    chip: &ImageChip,
    img_idx: usize,
    col_start: u16,
    width: u16,
) -> (Vec<(u16, u16, String)>, Vec<InlineButton>) {
    let col_end = col_start.saturating_add(width);
    if let Some(path) = &chip.path {
        (vec![(col_start, col_end, path.clone())], Vec::new())
    } else {
        (
            Vec::new(),
            vec![InlineButton {
                col_start,
                col_end,
                action: InlineAction::OpenUserImage {
                    image_index: img_idx,
                },
            }],
        )
    }
}

#[cfg(test)]
mod tests {
    use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use unicode_width::UnicodeWidthStr;

    use crate::acp::{AcpEvent, SessionUpdate, ToolImage};
    use crate::app::App;
    use crate::term_image::{self, ImageProtocol, PlacementKind};
    use crate::theme::{self, ThemePreset};
    use crate::transcript::ImageChip;

    fn read_screen(term: &Terminal<TestBackend>) -> String {
        let buf = term.backend().buffer();
        let mut s = String::new();
        for y in 0..buf.area.height {
            let mut x = 0u16;
            while x < buf.area.width {
                let sym = buf[(x, y)].symbol();
                s.push_str(sym);
                x += u16::try_from(sym.width()).unwrap_or(1).max(1);
            }
            s.push('\n');
        }
        s
    }

    #[test]
    fn user_message_shows_thumbnail_by_default_keeps_open_link_and_collapses() {
        theme::init(ThemePreset::CatppuccinMocha, true);
        term_image::probe::test_override::set(Some(ImageProtocol::Halfblock));

        let mut app = App::new(None, "/tmp/agy-tui".into(), None, false, false);
        app.connecting = false;
        app.transcript.push_user(
            "[图片 #4] 这是啥".into(),
            vec![ImageChip {
                label: "[图片 #4]".into(),
                path: Some("/tmp/demo-screenshot.png".into()),
                mime_type: Some("image/png".into()),
                base64_data: Some(term_image::generate_demo_png_base64()),
                expanded: true,
            }],
        );

        let mut term = Terminal::new(TestBackend::new(90, 28)).unwrap();

        // 1. 默认展开态：消息正文保留 [图片 #4] 打开原图链接，下方直接展示紧凑小图与收起按钮
        term.draw(|f| app.render(f)).unwrap();
        let initial = read_screen(&term);
        assert!(
            initial.contains("[图片 #4] 这是啥"),
            "missing user text:\n{initial}"
        );
        assert!(
            initial.contains("▴ 收起小图"),
            "missing collapse button:\n{initial}"
        );
        assert!(
            initial.contains("PNG 160×96"),
            "missing image size:\n{initial}"
        );
        assert!(
            initial.contains('▀'),
            "default expanded state should show small thumbnail:\n{initial}"
        );

        let chip_has_open_link = app.last_hits.body_rows.iter().any(|(_, _, _, links)| {
            links
                .iter()
                .any(|(_, _, url)| url == "/tmp/demo-screenshot.png")
        });
        assert!(
            chip_has_open_link,
            "[图片 #4] chip must preserve clickable path link for xdg-open"
        );

        // 2. Kitty 协议下：默认小图产出 ToolInline 放置，并保留左侧 `┃ ` 竖线不中断
        term_image::probe::test_override::set(Some(ImageProtocol::Kitty));
        term.draw(|f| app.render(f)).unwrap();
        let placement = app
            .last_hits
            .image_placements
            .iter()
            .find(|p| p.slot_key.starts_with("user:") && p.kind == PlacementKind::ToolInline)
            .expect("expanded user thumbnail should emit Kitty placement");
        assert!(placement.rect.width <= 18 && placement.rect.height <= 5);
        assert_eq!(
            term.backend().buffer()[(app.last_hits.body.x, placement.rect.y)].symbol(),
            "┃",
            "user left bar must stay intact next to native image placement"
        );

        // 3. 点击「▾ 收起小图」按钮：收起小图并清空图形放置
        let (&btn_row, (_, btns)) = app
            .last_hits
            .inline_buttons
            .iter()
            .find(|(_, (_, bs))| {
                bs.iter()
                    .any(|b| matches!(b.action, super::InlineAction::ToggleUserImages))
            })
            .expect("find collapse button row");
        let btn_col = app.last_hits.body.x + btns[0].col_start + 1;
        app.handle_mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: btn_col,
            row: btn_row,
            modifiers: KeyModifiers::NONE,
        });
        app.handle_mouse(MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left),
            column: btn_col,
            row: btn_row,
            modifiers: KeyModifiers::NONE,
        });

        term_image::probe::test_override::set(Some(ImageProtocol::Halfblock));
        term.draw(|f| app.render(f)).unwrap();
        let collapsed = read_screen(&term);
        assert!(
            collapsed.contains("▸ 展开小图"),
            "should switch to expand label:\n{collapsed}"
        );
        assert!(
            !collapsed.contains('▀'),
            "collapsed state must hide thumbnail pixels:\n{collapsed}"
        );
        assert!(app.last_hits.image_placements.is_empty());

        // 4. 再次点击「▸ 展开小图」恢复显示
        app.handle_mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: btn_col,
            row: btn_row,
            modifiers: KeyModifiers::NONE,
        });
        app.handle_mouse(MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left),
            column: btn_col,
            row: btn_row,
            modifiers: KeyModifiers::NONE,
        });
        term.draw(|f| app.render(f)).unwrap();
        let reopened = read_screen(&term);
        assert!(
            reopened.contains('▀'),
            "re-expanded thumbnail should render again:\n{reopened}"
        );

        term_image::probe::test_override::set(None);
    }

    #[test]
    fn resumed_session_user_message_chunk_preserves_image_and_renders_thumbnail() {
        theme::init(ThemePreset::CatppuccinMocha, true);
        term_image::probe::test_override::set(Some(ImageProtocol::Halfblock));

        let mut app = App::new(None, "/tmp/agy-tui".into(), None, false, false);
        app.connecting = false;
        app.handle_acp_event(AcpEvent::Update {
            session_id: String::new(),
            update: SessionUpdate::UserMessageChunk {
                sent_at_ms: None,
                text: "[图片 #4] 这是啥".into(),
                images: Vec::new(),
            },
        });
        app.handle_acp_event(AcpEvent::Update {
            session_id: String::new(),
            update: SessionUpdate::UserMessageChunk {
                sent_at_ms: None,
                text: String::new(),
                images: vec![ToolImage {
                    path: None,
                    mime_type: Some("image/png".into()),
                    base64_data: Some(term_image::generate_demo_png_base64()),
                }],
            },
        });

        let mut term = Terminal::new(TestBackend::new(90, 28)).unwrap();
        term.draw(|f| app.render(f)).unwrap();
        let screen = read_screen(&term);
        assert!(
            screen.contains("[图片 #4] 这是啥"),
            "resumed text missing:\n{screen}"
        );
        assert!(
            screen.contains("▴ 收起小图"),
            "resumed thumbnail control missing:\n{screen}"
        );
        assert!(
            screen.contains('▀'),
            "resumed thumbnail should render by default:\n{screen}"
        );

        term_image::probe::test_override::set(None);
    }
}
