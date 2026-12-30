//! 【界面层】【统一阻断模态栈】按唯一优先级互斥绘制最顶层阻断弹窗，
//! 同步首页与对话页的 Z-Order、原生图片遮蔽与硬件光标归位，消除多层叠画与下层光标泄漏。

use ratatui::Frame;
use ratatui::layout::Rect;

use crate::term_image::ImagePlacement;

use super::overlay_hits::OverlayHits;
use super::{
    ViewState, acp_config_modal, btw_modal, connect_modal, goal_modal, model_config_modal, overlay,
    prompt_config_modal, usage_modal, wechat_qr,
};

/// 按全局唯一优先级绘制最顶层阻断型模态弹窗。
///
/// 优先级（与 `keyboard.rs` / `mouse_overlay.rs` 严格一致）：
/// `wechat_login` > `connect_modal` > `goal_modal` > `model_config_modal` > `picker`。
///
/// 参数:
/// - `frame`: ratatui 渲染帧
/// - `full`: 终端整屏矩形
/// - `view`: 当前渲染帧只读状态快照
/// - `overlay_hits`: 写入当前活跃弹窗鼠标热区的目标结构
/// - `image_placements`: 底层原生图片放置列表（存在阻断弹窗时统一清空）
/// - `cursor_pos`: 本帧硬件光标输出槽位（存在阻断弹窗时由顶层弹窗独占接管）
///
/// 返回:
/// - 本帧绘制了阻断弹窗时返回 `true`，否则返回 `false`
pub(super) fn draw_blocking_modal(
    frame: &mut Frame,
    full: Rect,
    view: &ViewState<'_>,
    overlay_hits: &mut OverlayHits,
    image_placements: &mut Vec<ImagePlacement>,
    cursor_pos: &mut Option<(u16, u16)>,
) -> bool {
    // 1. 严格互斥选取最高优先级的阻断弹窗，避免下层弹窗残留光标或热区穿透
    let lang = view.tool_labels;
    let modal_cursor = if let Some(wx) = view.wechat_login {
        wechat_qr::draw(frame, full, wx, lang)
    } else if let Some(cm) = view.connect_modal {
        let (cm_hits, cur) = connect_modal::draw(frame, full, cm, view.hover, lang);
        overlay_hits.connect_modal = cm_hits;
        cur
    } else if let Some(gm) = view.goal_modal {
        let (gm_hits, cur) = goal_modal::draw(
            frame,
            full,
            gm,
            view.current_goal,
            view.transcript
                .turn_started
                .filter(|_| view.busy && !view.mode_label.eq_ignore_ascii_case("plan")),
            view.hover,
            lang,
        );
        overlay_hits.goal_modal = gm_hits;
        cur
    } else if let Some(mc) = view.model_config_modal {
        let (mc_hits, cur) = model_config_modal::draw(frame, full, mc, view.hover, lang);
        overlay_hits.model_config = mc_hits;
        cur
    } else if let Some(acp_cfg) = view.acp_config_modal {
        let (acp_hits, cur) = acp_config_modal::draw(frame, full, acp_cfg, view.hover, lang);
        overlay_hits.acp_config = acp_hits;
        cur
    } else if let Some(prompt_cfg) = view.prompt_config_modal {
        let (pc_hits, cur) = prompt_config_modal::draw(frame, full, prompt_cfg, view.hover, lang);
        overlay_hits.prompt_config = pc_hits;
        cur
    } else if let Some((um, uc)) = view.usage_modal {
        overlay_hits.usage_modal =
            usage_modal::draw(frame, full, um, uc, view.started_at, view.hover, lang);
        None
    } else if let Some(btw) = view.btw_modal {
        let (btw_hits, cur) = btw_modal::draw(frame, full, btw, view.started_at, view.hover, lang);
        overlay_hits.btw_modal = btw_hits;
        cur
    } else if let Some(picker) = view.picker {
        let (pk_hits, cur) = overlay::draw_picker(frame, full, picker, view.hover, lang);
        overlay_hits.picker = pk_hits;
        cur
    } else {
        return false;
    };

    // 2. 阻断弹窗开启时清空底层原生图形并由顶层弹窗统一接管硬件光标（终端失焦时抑制光标）
    image_placements.clear();
    *cursor_pos = if view.terminal_focused {
        modal_cursor.filter(|&(cx, cy)| {
            cx >= full.x && cx < full.right() && cy >= full.y && cy < full.bottom()
        })
    } else {
        None
    };
    if let Some((cx, cy)) = *cursor_pos {
        frame.set_cursor_position((cx, cy));
    }
    true
}
