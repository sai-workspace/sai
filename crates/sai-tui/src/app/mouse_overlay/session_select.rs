//! 【TUI 会话管理】【复选框鼠标交互】负责按下、松开与勾选状态。

use crate::app::App;
use crate::app::mouse::rect_contains;
use crate::ui::overlay_hits::PickerHits;

impl App {
    /// 【TUI 会话管理】【复选框按下】定位勾选框并记录待确认行。
    ///
    /// 参数:
    /// - hits: 最近一帧绘制的选择器命中区域
    /// - col: 鼠标列坐标
    /// - row: 鼠标行坐标
    ///
    /// 返回:
    /// - 命中复选框时返回 true
    pub(super) fn session_selection_mouse_down(
        &mut self,
        hits: &PickerHits,
        col: u16,
        row: u16,
    ) -> bool {
        let Some((_, idx)) = hits
            .session_selections
            .iter()
            .find(|(rect, _)| rect_contains(*rect, col, row))
        else {
            return false;
        };
        if self
            .picker
            .as_ref()
            .is_some_and(|picker| picker.delete_confirmation_open())
        {
            return true;
        }
        if let Some(picker) = &mut self.picker {
            picker.selected = *idx;
            picker.session_selection_armed = Some(*idx);
        }
        true
    }

    /// 【TUI 会话管理】【复选框松开】仅在同一复选框上松开时切换勾选状态。
    ///
    /// 参数:
    /// - hits: 最近一帧绘制的选择器命中区域
    /// - col: 鼠标列坐标
    /// - row: 鼠标行坐标
    ///
    /// 返回:
    /// - 已消费待确认复选框时返回 true
    pub(super) fn session_selection_mouse_up(
        &mut self,
        hits: &PickerHits,
        col: u16,
        row: u16,
    ) -> bool {
        let armed = self
            .picker
            .as_mut()
            .and_then(|picker| picker.session_selection_armed.take());
        let Some(idx) = armed else {
            return false;
        };

        // 1. 【TUI 会话管理】【复选框松开】拖出复选框区域时只清除按下状态
        let released_on_same_checkbox = hits
            .session_selections
            .iter()
            .any(|(rect, hit_idx)| *hit_idx == idx && rect_contains(*rect, col, row));
        if released_on_same_checkbox
            && !self
                .picker
                .as_ref()
                .is_some_and(|picker| picker.delete_confirmation_open())
        {
            if let Some(picker) = &mut self.picker {
                picker.selected = idx;
            }
            self.toggle_picker_session_selection();
        }
        true
    }
}
