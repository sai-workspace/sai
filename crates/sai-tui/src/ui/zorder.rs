//! 【界面层】【统一 Z-Order 与模态遮挡策略】集中计算模态弹窗、底部抽屉与补全菜单
//! 对硬件光标、正文悬停、划词高亮及原生终端图像放置的遮挡边界，消除跨层穿透与图像空洞。

use std::collections::HashMap;

use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Modifier;
use ratatui::text::Line;
use unicode_width::UnicodeWidthStr;

use crate::term_image::{self, ImagePlacement};
use crate::theme;

use super::rows::{BodyImageBlock, RowCopyMeta};
use super::selection::{ScreenSnapshot, TextSelection, apply_selection_highlight};
use super::{FrameHits, HoverTarget, ViewState};

/// 当前帧各叠层的统一可见性与隔离掩码。
#[derive(Debug, Clone, Copy)]
pub(super) struct OverlayMask {
    /// 是否存在全屏/居中阻断型模态弹窗（Picker 或微信扫码登录）
    pub has_blocking_modal: bool,
    /// 输入框或表单是否允许显示硬件光标
    pub allow_cursor: bool,
    /// 是否允许对正文区域叠加行内按钮/链接悬停高亮
    pub allow_body_hover: bool,
    /// 是否允许对底层缓冲区叠加划词反白高亮
    pub allow_selection_highlight: bool,
    /// 是否允许正文内联图片采用原生图形协议绘制
    pub allow_body_native: bool,
    /// 是否允许输入框缩略图采用原生图形协议绘制
    pub allow_composer_native: bool,
}

impl OverlayMask {
    /// 根据当前 `ViewState` 推导全帧一致的 Z-Order 隔离掩码。
    ///
    /// 参数:
    /// - `view`: 当前渲染帧只读视图状态
    ///
    /// 返回:
    /// - 统一的 `OverlayMask`
    pub(super) fn from_view(view: &ViewState<'_>) -> Self {
        let has_blocking_modal = view.prompt_viewer.is_some()
            || view.knowledge_manager.is_some()
            || view.tree_viewer.is_some()
            || view.personal_hub.is_some()
            || view.picker.is_some()
            || view.model_config_modal.is_some()
            || view.acp_config_modal.is_some()
            || view.prompt_config_modal.is_some()
            || view.usage_modal.is_some()
            || view.btw_modal.is_some()
            || view.goal_modal.is_some()
            || view.wechat_login.is_some()
            || view.connect_modal.is_some();
        let has_completion = view.permission.is_none()
            && view.elicitation.is_none()
            && !has_blocking_modal
            && view.completion_menu.is_some_and(|m| !m.items.is_empty());
        let has_drawer = view.permission.is_some() || view.elicitation.is_some();
        let native_proto = term_image::detect_protocol().uses_native_graphics();
        Self {
            has_blocking_modal,
            allow_cursor: view.terminal_focused && !has_blocking_modal,
            allow_body_hover: view.selection.is_none()
                && !has_blocking_modal
                && !has_drawer
                && !has_completion,
            allow_selection_highlight: !has_blocking_modal && !has_drawer && !has_completion,
            allow_body_native: !has_blocking_modal && native_proto,
            allow_composer_native: !has_blocking_modal,
        }
    }
}

/// 预先计算输入补全菜单即将占据的屏幕矩形，用于在清除正文半块占位前判定原生图像遮挡。
///
/// 参数:
/// - `input_frame`: 输入框外框矩形
/// - `view`: 当前渲染帧只读视图状态
///
/// 返回:
/// - 若本帧会绘制补全菜单则返回其精确矩形，否则返回 `None`
pub(super) fn predict_completion_rect(input_frame: Rect, view: &ViewState<'_>) -> Option<Rect> {
    if view.prompt_viewer.is_some()
        || view.knowledge_manager.is_some()
        || view.tree_viewer.is_some()
        || view.permission.is_some()
        || view.elicitation.is_some()
        || view.picker.is_some()
        || view.model_config_modal.is_some()
        || view.acp_config_modal.is_some()
        || view.prompt_config_modal.is_some()
        || view.usage_modal.is_some()
        || view.btw_modal.is_some()
        || view.goal_modal.is_some()
        || view.wechat_login.is_some()
        || view.connect_modal.is_some()
        || input_frame.y < 3
    {
        return None;
    }
    let menu = view.completion_menu?;
    let loading_empty = menu.items.is_empty() && menu.loading;
    if menu.items.is_empty() && !menu.loading {
        return None;
    }
    let max_visible = usize::from(input_frame.y.saturating_sub(2)).min(8);
    if max_visible == 0 {
        return None;
    }
    let visible = if loading_empty {
        1
    } else {
        menu.items.len().min(max_visible)
    };
    let height = visible as u16 + 2;
    let y = input_frame.y.saturating_sub(height);
    Some(Rect::new(input_frame.x, y, input_frame.width, height))
}

/// 在遵守模态隔离与正文右边界的前提下，叠加行内按钮悬停、链接悬停与划词反白高亮。
///
/// 参数:
/// - `buf`: ratatui 渲染帧缓冲区
/// - `full`: 终端整屏矩形
/// - `body_text`: 正文文本区（不含滚动条与侧边栏）
/// - `mask`: 当前帧统一 Z-Order 掩码
/// - `hover`: 当前悬停目标
/// - `selection`: 当前划词选区
/// - `row_copy_meta`: 正文行复制元信息
pub(super) fn apply_hover_and_selection(
    buf: &mut Buffer,
    full: Rect,
    body_text: Rect,
    mask: OverlayMask,
    hover: &HoverTarget,
    selection: Option<TextSelection>,
    row_copy_meta: &HashMap<u16, RowCopyMeta>,
) {
    let p = theme::palette();
    let max_x = body_text.right().min(full.right());

    if mask.allow_body_hover {
        // 1. 折叠展开/完整文件/收起按钮：悬停仅高亮前景文字，严格限定在正文列范围内
        if let HoverTarget::InlineButton {
            row,
            col_start,
            col_end,
            ..
        } = *hover
            && row >= body_text.y
            && row < body_text.bottom().min(full.bottom())
        {
            let hi_fg = theme::accent_bold().fg.unwrap_or(p.accent);
            for x in col_start.max(body_text.x)..col_end.min(max_x) {
                let cell = &mut buf[(x, row)];
                cell.set_style(cell.style().fg(hi_fg).add_modifier(Modifier::BOLD));
            }
        }
        // 2. 紧凑行内链接：悬停叠加下划线与微底色，严格限定在正文列范围内
        if let HoverTarget::BodyLink {
            row,
            col_start,
            col_end,
        } = *hover
            && row >= body_text.y
            && row < body_text.bottom().min(full.bottom())
        {
            let hover_bg = p.row_focus_bg;
            let transparent_hover = hover_bg == ratatui::style::Color::Reset;
            for x in col_start.max(body_text.x)..col_end.min(max_x) {
                let cell = &mut buf[(x, row)];
                let style = if transparent_hover {
                    cell.style()
                        .add_modifier(Modifier::UNDERLINED | Modifier::BOLD)
                } else {
                    cell.style().bg(hover_bg).add_modifier(Modifier::UNDERLINED)
                };
                cell.set_style(style);
            }
        }
    }

    if mask.allow_selection_highlight
        && let Some(sel) = selection
    {
        apply_selection_highlight(buf, full, sel, body_text, row_copy_meta);
    }
}

/// 计算同步帧末尾需物理擦拭的正文右侧空白槽（排除阻断弹窗、补全菜单与当前可见滚动条）。
///
/// 参数:
/// - `body_area`: 正文总区域（含右槽与滚动条列）
/// - `text_room`: 正文纯文本列宽
/// - `scrollbar_visible`: 本帧是否实际绘制了滚动条
/// - `comp_rect`: 本帧补全菜单矩形
/// - `mask`: 当前帧统一 Z-Order 掩码
///
/// 返回:
/// - 若存在可安全擦拭的右侧空槽则返回其 `Rect`，否则返回 `None`
pub(super) fn compute_right_gutter_scrub(
    body_area: Rect,
    text_room: u16,
    scrollbar_visible: bool,
    comp_rect: Rect,
    mask: OverlayMask,
) -> Option<Rect> {
    if mask.has_blocking_modal || body_area.height == 0 {
        return None;
    }
    let gutter_x = body_area.x.saturating_add(text_room);
    let gutter_right = if scrollbar_visible {
        body_area.right().saturating_sub(1)
    } else {
        body_area.right()
    };
    let gutter_w = gutter_right.saturating_sub(gutter_x);
    let gutter_bottom = if comp_rect.width > 0 && comp_rect.height > 0 {
        body_area.bottom().min(comp_rect.y)
    } else {
        body_area.bottom()
    };
    let gutter_h = gutter_bottom.saturating_sub(body_area.y);
    (gutter_w > 0 && gutter_h > 0).then_some(Rect::new(gutter_x, body_area.y, gutter_w, gutter_h))
}

/// 按统一 Z-Order 掩码与补全菜单矩形收集正文可见原生图形放置，并清除对应行内半块回退像素。
#[allow(clippy::too_many_arguments)]
pub(super) fn collect_body_image_placements(
    inline_images: &[BodyImageBlock],
    render_lines: &mut [Line<'static>],
    body_area: Rect,
    text_room: u16,
    scroll: usize,
    visible_rows: usize,
    predicted_comp_rect: Option<Rect>,
    allow_body_native: bool,
) -> Vec<ImagePlacement> {
    let mut placements = Vec::new();
    if !allow_body_native {
        return placements;
    }
    let vis_end = scroll.saturating_add(visible_rows);
    for blk in inline_images {
        let blk_end = blk.row_index.saturating_add(usize::from(blk.rows));
        let vis_start = blk.row_index.max(scroll);
        let vis_stop = blk_end.min(vis_end);
        if vis_start >= vis_stop {
            continue;
        }
        let rel_y = vis_start - scroll;
        let crop_top_rows = u16::try_from(vis_start - blk.row_index).unwrap_or(0);
        let slice_rows = u16::try_from(vis_stop - vis_start).unwrap_or(0);
        let max_cols = text_room.saturating_sub(blk.col_offset);
        let cols = blk.cols.min(max_cols);
        if cols == 0 || slice_rows == 0 {
            continue;
        }
        let candidate_rect = Rect::new(
            body_area.x.saturating_add(blk.col_offset),
            body_area.y.saturating_add(rel_y as u16),
            cols,
            slice_rows,
        );
        if predicted_comp_rect.is_some_and(|cr| super::rects_intersect(candidate_rect, cr)) {
            continue;
        }
        if blk.clear_halfblocks {
            for dr in 0..usize::from(slice_rows) {
                if let Some(line) = render_lines.get_mut(rel_y + dr) {
                    // 保留图像左侧的前缀跨度（如用户消息 `┃ ` 或引用块 `│ `），仅清空半块像素避免原生图边缘透色
                    let mut kept = Vec::new();
                    let mut used = 0u16;
                    for span in &line.spans {
                        let w = u16::try_from(span.content.width()).unwrap_or(0);
                        if used.saturating_add(w) <= blk.col_offset
                            && !span.content.contains(['▀', '▄'])
                        {
                            kept.push(span.clone());
                            used = used.saturating_add(w);
                        } else {
                            break;
                        }
                    }
                    *line = if kept.is_empty() {
                        Line::raw("")
                    } else {
                        Line::from(kept)
                    };
                }
            }
        }
        placements.push(ImagePlacement {
            slot_key: blk.slot_key.clone(),
            rect: candidate_rect,
            source: blk.source.clone(),
            kind: blk.placement_kind,
            content_hash: blk.content_hash,
            crop_top_rows,
            total_rows: blk.rows,
        });
    }
    placements
}

/// 【界面层】【全屏视图分发】按优先级绘制全屏离屏独占视图并应用统一终端焦点光标策略。
///
/// 参数:
/// - `frame`: 当前渲染帧
/// - `full`: 终端整屏矩形
/// - `view`: 当前渲染帧只读视图状态
///
/// 返回:
/// - 命中全屏独占视图时返回 `Some(FrameHits)`，否则返回 `None`
pub(super) fn try_draw_fullscreen_overlay(
    frame: &mut Frame,
    full: Rect,
    view: &ViewState<'_>,
) -> Option<FrameHits> {
    if let Some(viewer) = view.prompt_viewer {
        let (pv_hits, cursor_pos, imgs) = super::prompt_viewer::draw(
            frame,
            full,
            viewer,
            view.hover,
            view.toast,
            view.tool_labels,
        );
        let mut hits =
            finish_fullscreen_overlay(frame, full, cursor_pos, imgs, view.terminal_focused);
        hits.overlay.prompt_viewer = pv_hits;
        return Some(hits);
    }
    if let Some(mgr) = view.knowledge_manager {
        let (km_hits, cursor_pos, imgs) = super::knowledge_manager::draw(
            frame,
            full,
            mgr,
            view.hover,
            view.toast,
            view.tool_labels,
        );
        let mut hits =
            finish_fullscreen_overlay(frame, full, cursor_pos, imgs, view.terminal_focused);
        hits.overlay.knowledge_manager = km_hits;
        return Some(hits);
    }
    if let Some(hub) = view.personal_hub {
        let panel = crate::personal::view::draw(frame, full, hub, view.sidebar_bots);
        let mut hits =
            finish_fullscreen_overlay(frame, full, panel.cursor, Vec::new(), view.terminal_focused);
        hits.personal_hub = panel;
        if let Some(picker) = view
            .picker
            .filter(|p| p.kind == super::overlay::PickerKind::Quit)
        {
            hits.overlay.picker =
                super::overlay::draw_picker(frame, full, picker, view.hover, view.tool_labels).0;
        }
        return Some(hits);
    }
    if let Some(tree) = view.tree_viewer {
        let (tv_hits, cursor_pos, imgs) =
            super::tree_viewer::draw(frame, full, tree, view.hover, view.toast, view.tool_labels);
        let mut hits =
            finish_fullscreen_overlay(frame, full, cursor_pos, imgs, view.terminal_focused);
        hits.overlay.tree_viewer = tv_hits;
        return Some(hits);
    }
    None
}

/// 【界面层】【全屏视图收口】统一完成全屏离屏视图的光标钳制、失焦抑制、宽字符清洗与屏幕快照采集。
///
/// 参数:
/// - `frame`: 当前渲染帧
/// - `full`: 终端整屏矩形
/// - `cursor_pos`: 全屏视图期望的硬件光标坐标
/// - `image_placements`: 全屏视图收集的原生图形放置列表
/// - `allow_cursor`: 当前宿主终端是否持有输入焦点
///
/// 返回:
/// - 组装完成的全屏视图 `FrameHits`
fn finish_fullscreen_overlay(
    frame: &mut Frame,
    full: Rect,
    cursor_pos: Option<(u16, u16)>,
    image_placements: Vec<ImagePlacement>,
    allow_cursor: bool,
) -> FrameHits {
    // 1. 宿主终端失焦时统一抑制硬件光标，聚焦时钳制至可见屏幕边界内
    let clamped_cursor = if allow_cursor {
        cursor_pos.filter(|&(cx, cy)| {
            cx >= full.x && cx < full.right() && cy >= full.y && cy < full.bottom()
        })
    } else {
        None
    };
    if let Some((cx, cy)) = clamped_cursor {
        frame.set_cursor_position((cx, cy));
    }
    // 2. 清洗控制字符并捕获整屏纯文本快照供划词复制使用
    crate::sanitize::sanitize_buffer(frame.buffer_mut());
    let screen_snapshot = ScreenSnapshot::capture(frame.buffer_mut(), full);
    FrameHits {
        main_area: full,
        body: full,
        cursor_pos: clamped_cursor,
        image_placements,
        screen_snapshot,
        ..FrameHits::default()
    }
}
