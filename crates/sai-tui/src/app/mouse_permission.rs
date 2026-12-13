//! 【终端】【审批交互】主会话和子会话共用抽屉点击与滚动规则。
use super::{App, mouse::rect_contains};
use crate::ui::{HoverTarget, OverlayFooterAction};
use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
impl App {
    /// 处理底部权限审批抽屉的鼠标悬停、底栏按钮、单击确认与抽屉内滚轮切换。
    pub(super) fn handle_permission_mouse(&mut self, mouse: MouseEvent) -> Option<bool> {
        let col = mouse.column;
        let row = mouse.row;
        let hits = self.last_hits.overlay.permission.clone();
        let in_drawer = rect_contains(hits.area, col, row);

        if !in_drawer
            && (rect_contains(self.last_hits.sidebar.area, col, row)
                || matches!(
                    mouse.kind,
                    MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
                ))
        {
            return None;
        }

        let footer_hit = hits
            .footer_actions
            .iter()
            .find(|(rect, _)| rect_contains(*rect, col, row))
            .map(|(_, a)| *a);

        let in_detail = rect_contains(hits.detail_area, col, row);

        let redraw = match mouse.kind {
            MouseEventKind::ScrollUp => {
                self.hover = HoverTarget::None;
                if in_detail && hits.detail_max_scroll > 0 {
                    let next = self.permission_detail_scroll.saturating_sub(2);
                    let changed = next != self.permission_detail_scroll;
                    self.permission_detail_scroll = next;
                    return Some(changed);
                }
                if let Some((req, sel)) = &mut self.permission
                    && !req.options.is_empty()
                {
                    let len = req.options.len();
                    *sel = if *sel == 0 { len - 1 } else { *sel - 1 };
                    return Some(true);
                }
                false
            }
            MouseEventKind::ScrollDown => {
                self.hover = HoverTarget::None;
                if in_detail && hits.detail_max_scroll > 0 {
                    let next = self
                        .permission_detail_scroll
                        .saturating_add(2)
                        .min(hits.detail_max_scroll);
                    let changed = next != self.permission_detail_scroll;
                    self.permission_detail_scroll = next;
                    return Some(changed);
                }
                if let Some((req, sel)) = &mut self.permission
                    && !req.options.is_empty()
                {
                    *sel = (*sel + 1) % req.options.len();
                    return Some(true);
                }
                false
            }
            MouseEventKind::Moved | MouseEventKind::Down(MouseButton::Left) => {
                let next_hover = footer_hit.map_or(HoverTarget::None, HoverTarget::OverlayAction);
                let hover_changed = next_hover != self.hover;
                self.hover = next_hover;
                let mut sel_changed = false;
                if let Some((_, idx)) = hits
                    .options
                    .iter()
                    .find(|(rect, _)| rect_contains(*rect, col, row))
                    && let Some((_, sel)) = &mut self.permission
                    && *sel != *idx
                {
                    *sel = *idx;
                    sel_changed = true;
                }
                hover_changed || sel_changed
            }
            MouseEventKind::Up(MouseButton::Left) => {
                let cleared_drag =
                    self.dragging || self.dragging_scrollbar || self.selection.take().is_some();
                self.dragging = false;
                self.dragging_scrollbar = false;
                self.hover = HoverTarget::None;
                if let Some(action) = footer_hit {
                    match action {
                        OverlayFooterAction::Confirm => {
                            let opt_id = self
                                .permission
                                .as_ref()
                                .and_then(|(req, sel)| req.options.get(*sel))
                                .map(|o| o.option_id.clone());
                            self.answer_permission(opt_id);
                        }
                        OverlayFooterAction::Close => {
                            let opt_id = self
                                .permission
                                .as_ref()
                                .and_then(|(req, _)| {
                                    req.options.iter().find(|o| o.kind.contains("reject"))
                                })
                                .map(|o| o.option_id.clone());
                            self.answer_permission(opt_id);
                        }
                        _ => {}
                    }
                    return Some(true);
                }
                if let Some((_, idx)) = hits
                    .options
                    .iter()
                    .find(|(rect, _)| rect_contains(*rect, col, row))
                {
                    let opt_id = self
                        .permission
                        .as_ref()
                        .and_then(|(req, _)| req.options.get(*idx))
                        .map(|o| o.option_id.clone());
                    self.answer_permission(opt_id);
                    return Some(true);
                }
                cleared_drag
            }
            _ => false,
        };
        Some(redraw)
    }
}
