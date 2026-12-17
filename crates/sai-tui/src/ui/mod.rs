//! 主 TUI 渲染协调器（复刻 LiteMiyu 首页 + 对话双栏视图 + 流光状态行 + 圆角输入框 + 极简底栏）。

mod acp_config_form;
mod acp_config_modal;
pub mod activity;
#[cfg(test)]
mod audit_regression_tests;
mod btw_modal;
pub(crate) mod child_tabs;
mod codemode_config_panel;
mod connect_modal;
mod connect_modal_catalog;
mod connect_modal_form;
mod connect_modal_models;
pub(crate) mod context_inspector;
mod display_width;
mod elicitation;
mod elicitation_choices;
mod elicitation_layout;
mod elicitation_multi;
#[cfg(test)]
mod fold_tests;
mod footer;
pub mod footer_hits;
pub mod format;
mod goal_modal;
pub mod home;
mod input_box;
#[cfg(test)]
mod interaction_tests;
mod jev_config_panel;
pub mod knowledge_manager;
mod knowledge_manager_detail;
mod memory_manager_bar;
pub(crate) mod message_overview;
#[cfg(test)]
mod message_overview_tests;
mod modals;
mod model_config_modal;
pub mod motion;
pub mod overlay;
mod overlay_drawers;
pub mod overlay_hits;
mod overlay_resume;
mod permission_drawer;
#[cfg(test)]
mod preview_tests;
mod prompt_config_modal;
pub mod prompt_viewer;
mod prompt_viewer_doc;
mod pulse_line;
#[cfg(test)]
mod render_audit_tests;
pub mod rows;
pub mod selection;
#[cfg(test)]
mod selection_tests;
pub mod sidebar;
mod sidebar_bots;
pub mod sidebar_changes;
#[cfg(test)]
mod sidebar_changes_tests;
mod sidebar_telemetry;
mod sidebar_workers;
pub mod sticky_fold;
#[cfg(test)]
mod sticky_fold_tests;
mod sticky_prompt;
#[cfg(test)]
mod tests;
mod todo_bar;
pub mod tree_viewer;
#[cfg(test)]
mod turn_fold_tests;
pub mod types;
mod usage_modal;
mod wechat_qr;
mod zorder;

use std::collections::HashMap;

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::Line;
use ratatui::widgets::{Block, Paragraph};

use crate::theme;

pub use footer_hits::FooterChip;
pub use home::{HomeAction, HomeHits};
pub use overlay_hits::{OverlayFooterAction, OverlayHits};
pub use selection::TextSelection;
pub use types::{FrameHits, HoverTarget, ViewState};

/// 对话界面（非开始界面）输入框最大可见行数（内容增加时自动增高，超过后内部滚动）。
pub const CHAT_INPUT_MAX_ROWS: u16 = 8;
/// 居中启动首页输入框最大可见行数。
pub const HOME_INPUT_MAX_ROWS: u16 = 6;

/// 统一计算圆角输入框内文字区的净列宽（扣除左右边框 2 + 左侧 ` ❯ ` 3 + 右侧留白/滚动条 1 = 6）。
pub fn input_text_width(box_w: u16) -> u16 {
    box_w.saturating_sub(6).max(1)
}

use input_box::{InputBoxLayout, InputBoxStatus, draw_input_box};
use pulse_line::{draw_pulse_line, draw_scrollbar};
use rows::{MdCache, build_body};
use selection::{ScreenSnapshot, apply_selection_highlight};
use sidebar::{SidebarData, SidebarHits};

pub fn draw(frame: &mut Frame, view: &ViewState<'_>, cache: &mut MdCache) -> FrameHits {
    let full = frame.area();
    let p = theme::palette();

    // 全局背景铺底
    if p.background != ratatui::style::Color::Reset {
        frame.render_widget(
            Block::default().style(Style::new().bg(p.background).fg(p.text)),
            full,
        );
    }

    // 0. 全屏离屏独占视图（/system-prompt、/skills、/memory、/jev、/bots、/tree）
    if let Some(viewer) = view.prompt_viewer {
        let (pv_hits, cursor_pos, imgs) = prompt_viewer::draw(
            frame,
            full,
            viewer,
            view.hover,
            view.toast,
            view.tool_labels,
        );
        let mut hits = finish_fullscreen_overlay(frame, full, cursor_pos, imgs);
        hits.overlay.prompt_viewer = pv_hits;
        return hits;
    }
    if let Some(mgr) = view.knowledge_manager {
        let (km_hits, cursor_pos, imgs) =
            knowledge_manager::draw(frame, full, mgr, view.hover, view.toast, view.tool_labels);
        let mut hits = finish_fullscreen_overlay(frame, full, cursor_pos, imgs);
        hits.overlay.knowledge_manager = km_hits;
        return hits;
    }
    if let Some(hub) = view.personal_hub {
        let panel = crate::personal::view::draw(frame, full, hub, view.sidebar_bots);
        let mut hits = finish_fullscreen_overlay(frame, full, panel.cursor, Vec::new());
        hits.personal_hub = panel;
        if let Some(picker) = view.picker.filter(|p| p.kind == overlay::PickerKind::Quit) {
            hits.overlay.picker =
                overlay::draw_picker(frame, full, picker, view.hover, view.tool_labels).0;
        }
        return hits;
    }
    if let Some(tree) = view.tree_viewer {
        let (tv_hits, cursor_pos, imgs) =
            tree_viewer::draw(frame, full, tree, view.hover, view.toast, view.tool_labels);
        let mut hits = finish_fullscreen_overlay(frame, full, cursor_pos, imgs);
        hits.overlay.tree_viewer = tv_hits;
        return hits;
    }

    // 多并行会话或常驻 Bot 视图始终保留双栏对话区与侧栏
    let is_home = view.child_tabs.tabs.is_empty()
        && view.transcript.entries.is_empty()
        && !view.busy
        && view.parallel_count <= 1
        && view.active_worker_header.is_none()
        && view.active_bot_label.is_none();
    if is_home {
        let mut hits = home::draw(frame, full, view);
        modals::draw_blocking_modal(
            frame,
            full,
            view,
            &mut hits.overlay,
            &mut hits.image_placements,
            &mut hits.cursor_pos,
        );
        crate::sanitize::sanitize_buffer(frame.buffer_mut());
        hits.screen_snapshot = ScreenSnapshot::capture(frame.buffer_mut(), full);
        let mask = zorder::OverlayMask::from_view(view);
        if mask.allow_selection_highlight
            && let Some(sel) = view.selection
        {
            let empty_meta = HashMap::new();
            apply_selection_highlight(frame.buffer_mut(), full, sel, Rect::default(), &empty_meta);
        }
        return hits;
    }

    // 宽屏双栏拆分（115~129 列采用 30 列弹性侧栏，>= 130 列采用 36 列标准侧栏，缓解断点跳变）
    let side_w: u16 = if view.show_sidebar && full.width >= 130 {
        36
    } else if view.show_sidebar && full.width >= 115 {
        30
    } else {
        0
    };
    let main_area = Rect::new(
        full.x,
        full.y,
        full.width.saturating_sub(side_w),
        full.height,
    );
    let side_area = Rect::new(
        full.right().saturating_sub(side_w),
        full.y,
        side_w,
        full.height,
    );

    // 【终端界面】【子会话】侧栏保留主会话归属，正文复用同一个 Markdown 与工具卡片渲染器
    let (main_area, child_tab_hits) = child_tabs::draw_tabs(frame, main_area, view.child_tabs);
    let child = view.child_tabs.current();
    let transcript = child.map_or(view.transcript, |t| t.transcript.as_ref());
    let (content_x, content_w) =
        display_width::column(main_area, view.display_width, view.show_message_overview);

    // 底部区域：footer (1) + input/drawer + pulse (1) + gap
    let footer_h = 1u16;
    let footer_y = main_area.bottom().saturating_sub(footer_h);

    let read_only = view.permission.is_none()
        && child.is_some_and(|tab| tab.kind == crate::app::child_tabs::ChildKind::ReadOnly);
    let (box_area, pulse_y, input_text_w) = if read_only {
        (Rect::default(), footer_y, input_text_width(content_w))
    } else if let Some((req, _)) = view.permission {
        let max_dh = ((u32::from(main_area.height) * 3) / 5)
            .min(u32::from(main_area.height.saturating_sub(3)))
            .max(1) as u16;
        let drawer_h = overlay::permission_drawer_height(req, content_w, max_dh);
        let y = footer_y.saturating_sub(drawer_h);
        (
            Rect::new(content_x, y, content_w, drawer_h),
            y.saturating_sub(1),
            input_text_width(content_w),
        )
    } else if let Some(el) = view.elicitation.filter(|_| child.is_none()) {
        let drawer_h =
            elicitation::drawer_height(el, content_w, main_area.height, view.tool_labels)
                .min(main_area.height.saturating_sub(1).max(1));
        let y = footer_y.saturating_sub(drawer_h);
        (
            Rect::new(content_x, y, content_w, drawer_h),
            y.saturating_sub(1),
            input_text_width(content_w),
        )
    } else {
        input_box::chat_input_area(view, main_area, content_x, content_w, footer_y)
    };

    let body_top = main_area.y + 1;
    // 至少为正文区保底 3 行可读空间 + 1 行呼吸空白，防止矮屏下 todo_bar 将正文压没至 0 行
    let avail_for_todo = pulse_y.saturating_sub(body_top.saturating_add(4));
    let raw_todo_h = todo_bar::measure_height(
        &transcript.latest_plan,
        view.todo_bar_expanded,
        main_area.height,
    );
    // 剩余高度不足以展开完整任务栏时自动降级为 1 行紧凑条，避免整栏凭空消失
    let todo_bar_h = if raw_todo_h == 0 || avail_for_todo == 0 {
        0
    } else if raw_todo_h <= avail_for_todo {
        raw_todo_h
    } else {
        1
    };
    let todo_area = if todo_bar_h > 0 {
        Rect::new(
            content_x + 1,
            pulse_y.saturating_sub(todo_bar_h),
            content_w.saturating_sub(2),
            todo_bar_h,
        )
    } else {
        Rect::default()
    };
    // 正文底部与停靠任务栏/状态行之间留 1 行呼吸空白，状态行紧贴输入框/抽屉上方
    let chrome_top = if todo_area.height > 0 {
        todo_area.y
    } else {
        pulse_y
    };
    let body_bottom = chrome_top.saturating_sub(1).max(body_top);
    let text_room = content_w.saturating_sub(2).max(1);

    // 1. 构建正文时间线，并根据当前滚动位置决定是否在主视图顶部黏住上条用户消息
    let elapsed_ms = motion::elapsed_ms(view.started_at.elapsed());
    cache.set_scope(
        transcript.session_id.as_deref(),
        child.and_then(|tab| tab.worker_id.as_deref()),
    );
    let mut built = build_body(
        transcript,
        if child.is_some() { &[] } else { view.subagents },
        text_room,
        child.map_or(view.busy, |t| t.busy),
        elapsed_ms,
        view.tool_labels,
        cache,
    );
    let total_rows = built.rows.len();
    let base_visible = usize::from(body_bottom.saturating_sub(body_top));
    let sticky_body_top = main_area.y.saturating_add(3);
    let sticky_visible = usize::from(body_bottom.saturating_sub(sticky_body_top));
    let sticky_max_scroll = total_rows.saturating_sub(sticky_visible);
    // 仅当内容超过一屏可滚动且高度足够时启用顶部黏性条，并用实际滚动偏移判定避免底部临界闪烁
    let sticky_data = if body_bottom >= main_area.y.saturating_add(6) && total_rows > base_visible {
        let probe_scroll = if view.auto_follow {
            sticky_max_scroll
        } else {
            view.scroll.min(sticky_max_scroll)
        };
        sticky_prompt::resolve(transcript, &built.entry_starts, probe_scroll)
    } else {
        None
    };

    let user_prompt_count = transcript
        .entries
        .iter()
        .filter(|e| {
            matches!(e.kind, crate::transcript::EntryKind::User { .. }) && !e.text.trim().is_empty()
        })
        .count();

    // 宽屏（>= 115 列）在正文顶部最右侧提供侧边栏显隐切换小按钮 `[◂]` / `[▸]`
    let sidebar_toggle = (full.width >= 115).then_some(side_w > 0);
    let (actual_body_top, sticky_hit) = if let Some((eid, raw_text)) = sticky_data {
        // 顶部保留 1 行呼吸上边距（与右侧边栏顶沿齐平），黏性条下方再留 1 行空白分隔正文
        let sticky_area = Rect::new(content_x, main_area.y.saturating_add(1), content_w, 1);
        let hit = sticky_prompt::draw(
            frame,
            sticky_area,
            eid,
            raw_text,
            user_prompt_count,
            sidebar_toggle,
            view.tool_labels,
            view.hover,
        );
        (sticky_body_top, hit)
    } else {
        // 无黏性条时在主对话顶部最右侧渲染独立 `more` 与侧栏开关按钮
        let hit = sticky_prompt::draw_top_controls(
            frame,
            Rect::new(content_x, main_area.y, content_w, 1),
            user_prompt_count,
            sidebar_toggle,
            view.tool_labels,
            view.hover,
        );
        (body_top, hit)
    };
    let body_area = Rect::new(
        content_x,
        actual_body_top,
        content_w,
        body_bottom.saturating_sub(actual_body_top),
    );
    let visible_rows = usize::from(body_area.height);
    let max_scroll = total_rows.saturating_sub(visible_rows);
    let scroll = if let Some(target_row) = view
        .scroll_target_entry
        .and_then(|eid| built.entry_starts.get(&eid).copied())
    {
        target_row.min(max_scroll)
    } else if view.auto_follow {
        max_scroll
    } else {
        view.scroll.min(max_scroll)
    };

    let mask = zorder::OverlayMask::from_view(view);
    rows::preview::place_headers(
        &mut built,
        scroll,
        body_area,
        text_room,
        view,
        mask.allow_selection_highlight,
    );

    // 1.0 解析当前处于视口上方的最内层超长展开块，并在消费 `built.rows` 前提取原标题行片段
    let sticky_fold_span =
        if body_area.height >= sticky_fold::MIN_BODY_ROWS_FOR_STICKY_FOLD && max_scroll > 0 {
            sticky_fold::resolve(&built.sticky_folds, scroll).cloned()
        } else {
            None
        };
    let sticky_fold_header_row = sticky_fold_span.as_ref().and_then(|span| {
        span.label_override
            .is_none()
            .then(|| built.rows.get(span.header_row).cloned())
            .flatten()
    });
    let sticky_fold_area = if sticky_fold_span.is_some() {
        if sticky_data.is_some() {
            Rect::new(content_x, main_area.y.saturating_add(2), content_w, 1)
        } else {
            Rect::new(content_x, body_area.y, text_room, 1)
        }
    } else {
        Rect::default()
    };
    let overlaid_body_y =
        (sticky_fold_span.is_some() && sticky_data.is_none()).then_some(body_area.y);

    let mut body_hits = Vec::new();
    let mut fold_rows = HashMap::new();
    let mut read_group_rows = HashMap::new();
    let mut turn_fold_rows = HashMap::new();
    let mut inline_buttons = HashMap::new();
    let mut row_copy_meta = HashMap::new();
    let mut render_lines = Vec::with_capacity(visible_rows);
    // 直接消费 built.rows 移动可见行所有权，避免 32ms 刷新期对整屏 Span/Links/Buttons 二次克隆
    for (offset, row) in built
        .rows
        .into_iter()
        .skip(scroll)
        .take(visible_rows)
        .enumerate()
    {
        let screen_y = body_area.y + offset as u16;
        if overlaid_body_y == Some(screen_y) {
            row_copy_meta.insert(screen_y, rows::RowCopyMeta::decorative_line(0));
            render_lines.push(Line::default());
            continue;
        }
        body_hits.push((
            screen_y,
            row.entry_id,
            row.action == rows::RowAction::Toggle,
            row.links,
        ));
        row_copy_meta.insert(screen_y, row.copy_meta);
        match row.action {
            rows::RowAction::Fold(section) => {
                fold_rows.insert(screen_y, (row.entry_id, section));
            }
            rows::RowAction::ToggleReadGroup => {
                read_group_rows.insert(screen_y, row.entry_id);
            }
            rows::RowAction::ToggleTurnFold => {
                turn_fold_rows.insert(screen_y, row.entry_id);
            }
            rows::RowAction::None | rows::RowAction::Toggle => {}
        }
        if !row.buttons.is_empty() {
            inline_buttons.insert(screen_y, (row.entry_id, row.buttons));
        }
        render_lines.push(Line::from(row.spans));
    }
    // 1.1 统一 Z-Order 掩码与补全菜单矩形预判：被补全菜单遮挡的图片保留半块回退，避免出现空白空洞
    let predicted_comp_rect = zorder::predict_completion_rect(box_area, view);
    let overview = message_overview::layout(
        view,
        main_area,
        body_area,
        scroll,
        &built.entry_starts,
        mask,
    );
    let mut image_placements = zorder::collect_body_image_placements(
        &built.inline_images,
        &mut render_lines,
        body_area,
        text_room,
        scroll,
        visible_rows,
        predicted_comp_rect.or(overview.popup),
        mask.allow_body_native,
    );

    frame.render_widget(
        Paragraph::new(render_lines),
        Rect::new(body_area.x, body_area.y, text_room, body_area.height),
    );
    let sticky_fold_hit = if let Some(span) = sticky_fold_span.as_ref() {
        let hit = sticky_fold::draw(
            frame,
            sticky_fold_area,
            span,
            sticky_fold_header_row.as_ref(),
            view.tool_labels,
            view.hover,
        );
        if overlaid_body_y.is_some() && hit.area.height > 0 {
            image_placements.retain(|p| !rects_intersect(p.rect, hit.area));
        }
        hit
    } else {
        sticky_fold::StickyFoldHit::default()
    };

    // 细腻滚动条：仅在鼠标悬停或拖拽滚动条时展示，其余时段自动隐藏保持正文纯净（热区常驻以便悬停即显）
    let mut scrollbar_hit = Rect::default();
    let mut scrollbar_col = None;
    let scrollbar_visible = total_rows > visible_rows
        && body_area.height >= 3
        && (matches!(view.hover, HoverTarget::Scrollbar) || view.dragging_scrollbar);
    if total_rows > visible_rows && body_area.height >= 3 {
        let bar_x = body_area.right().saturating_sub(1);
        scrollbar_col = Some(bar_x);
        if scrollbar_visible {
            draw_scrollbar(
                frame,
                Rect::new(bar_x, body_area.y, 1, body_area.height),
                total_rows,
                visible_rows,
                scroll,
            );
        }
        let hit_x = bar_x.saturating_sub(1).max(body_area.x);
        scrollbar_hit = Rect::new(
            hit_x,
            body_area.y,
            body_area.right().saturating_sub(hit_x),
            body_area.height,
        );
    }

    // 1.5 底部停靠任务清单条（窄屏/隐藏侧栏/手动展开时展示，点击或按 Ctrl+T 切换展开）
    let todo_bar_toggle = if todo_area.height > 0 {
        todo_bar::draw(
            frame,
            todo_area,
            &view.transcript.latest_plan,
            view.todo_bar_expanded,
            view.busy,
            elapsed_ms,
            view.tool_labels,
            view.hover,
        )
    } else {
        Rect::default()
    };

    // 2. 流光运行状态行 / Toast / 可点击的「回到底部」按钮（与输入框内沿、底栏左右对齐）
    let mut bottom_button = Rect::default();
    if pulse_y >= body_top && pulse_y < box_area.y {
        let pulse_area = Rect::new(content_x + 1, pulse_y, content_w.saturating_sub(2), 1);
        bottom_button = draw_pulse_line(
            frame,
            pulse_area,
            view,
            !view.auto_follow && scroll < max_scroll,
        );
    }

    // 3. 权限审批抽屉 / 代理提问抽屉 / 圆角输入框
    let mut overlay_hits = OverlayHits::default();
    let mut input_layout = if read_only {
        InputBoxLayout::default()
    } else if let Some((req, sel)) = view.permission {
        overlay_hits.permission = overlay::draw_permission_drawer(
            frame,
            box_area,
            req,
            sel,
            view.permission_detail_scroll,
            view.hover,
            view.tool_labels,
        );
        InputBoxLayout::default()
    } else if let Some(el) = view.elicitation.filter(|_| child.is_none()) {
        let (el_hits, el_cursor) = elicitation::draw_elicitation_drawer(
            frame,
            box_area,
            el,
            view.hover,
            mask.allow_cursor,
            view.tool_labels,
        );
        overlay_hits.elicitation = el_hits;
        InputBoxLayout {
            cursor_pos: el_cursor,
            ..InputBoxLayout::default()
        }
    } else {
        draw_input_box(
            frame,
            box_area,
            view.editor,
            mask.allow_cursor,
            false,
            InputBoxStatus {
                pending_images: if child.is_some() {
                    &[]
                } else {
                    view.pending_images
                },
                allow_native_graphics: mask.allow_composer_native,
                queued_mode: view.queued_mode,
                queued_count: if child.is_some() {
                    0
                } else {
                    view.queued_count
                },
                queued_head_preview: view.queued_head_preview,
                busy: view.busy,
                lang: view.tool_labels,
            },
        )
    };
    image_placements.extend(input_layout.image_placements);

    // 4. 极简底栏（左侧可点击配置芯片，右下角分层着色展示用量、工作目录与 Git 分支）
    let footer_area = Rect::new(content_x + 1, footer_y, content_w.saturating_sub(2), 1);
    let footer_hits = footer::draw(frame, footer_area, view, true);

    // 5. 右侧边栏
    let sidebar_hits = if side_w > 0 {
        sidebar::draw(
            frame,
            side_area,
            &SidebarData {
                transcript: view.transcript,
                cwd: view.cwd,
                mode_label: view.mode_label,
                code_mode_badge: view.code_mode_badge,
                tier: view.tier,
                busy: view.busy,
                background_tasks: view.background_tasks,
                subagents: view.subagents,
                started_at: view.started_at,
                sidebar_bots: view.sidebar_bots,
                sidebar_workers: view.sidebar_workers,
                sidebar_sessions: view.sidebar_sessions,
                active_worker_header: view.active_worker_header,
                tool_labels: view.tool_labels,
                hover: view.hover,
                sidebar_scroll: view.sidebar_scroll,
                changes_state: view.sidebar_changes,
                changes_items: view.sidebar_changes_items,
                current_goal: view.current_goal,
            },
        )
    } else {
        SidebarHits::default()
    };

    overview.draw(frame, view);
    // 6. 统一输入补全悬浮菜单（/ 命令 · # Skills · @ 文件） & 顶层互斥阻断模态栈
    if view.permission.is_none()
        && view.elicitation.is_none()
        && !mask.has_blocking_modal
        && let Some(menu) = view.completion_menu
    {
        overlay_hits.completion = overlay::draw_completion_menu(
            frame,
            box_area,
            menu,
            view.completion_selected,
            view.hover,
            view.tool_labels,
        );
    }
    modals::draw_blocking_modal(
        frame,
        full,
        view,
        &mut overlay_hits,
        &mut image_placements,
        &mut input_layout.cursor_pos,
    );

    // 帧缓冲兜底清洗控制字符，防止任何来源的裸 \r / ESC / C0 / C1 造成终端光标错位与残影
    crate::sanitize::sanitize_buffer(frame.buffer_mut());
    // 抓取扁平屏幕纯文本快照（整屏单块连续内存），再按统一 Z-Order 掩码叠加悬停与选区高亮
    let body_text = Rect::new(
        body_area.x,
        body_area.y,
        text_room.min(body_area.width.saturating_sub(2).max(1)),
        body_area.height,
    );
    let screen_snapshot = ScreenSnapshot::capture(frame.buffer_mut(), full);
    zorder::apply_hover_and_selection(
        frame.buffer_mut(),
        full,
        body_text,
        mask,
        view.hover,
        view.selection,
        &row_copy_meta,
    );

    // 若输入补全菜单或模态弹窗覆盖了某张原生图片，剔除被遮挡的放置防止图形穿透浮层
    let comp_rect = overlay_hits.completion.area;
    if comp_rect.width > 0 && comp_rect.height > 0 {
        image_placements.retain(|p| !rects_intersect(p.rect, comp_rect));
    }

    let right_gutter_scrub = zorder::compute_right_gutter_scrub(
        body_area,
        text_room,
        scrollbar_visible,
        comp_rect,
        mask,
    );

    FrameHits {
        overview,
        previews: built
            .previews
            .into_iter()
            .filter(|item| item.start < scroll + visible_rows && item.end > scroll)
            .collect(),
        personal_hub: Default::default(),
        child_tab_hits,
        main_area,
        body: body_area,
        body_text,
        scrollbar: scrollbar_hit,
        scrollbar_col,
        right_gutter_scrub,
        sidebar_divider_col: (side_w > 0).then_some(side_area.x),
        bottom_button,
        todo_bar_toggle,
        sticky_prompt: sticky_hit,
        sticky_fold: sticky_fold_hit,
        home: HomeHits::default(),
        overlay: overlay_hits,
        footer: footer_hits,
        input_area: box_area,
        input_text_area: input_layout.text_area,
        input_text_width: input_text_w,
        cursor_pos: input_layout.cursor_pos,
        image_placements,
        composer_images: input_layout.image_hits,
        sidebar: sidebar_hits,
        body_rows: body_hits,
        fold_rows,
        read_group_rows,
        turn_fold_rows,
        inline_buttons,
        total_body_rows: total_rows,
        visible_body_rows: visible_rows,
        entry_starts: built.entry_starts,
        row_copy_meta,
        screen_snapshot,
    }
}

fn rects_intersect(a: Rect, b: Rect) -> bool {
    a.x < b.right() && b.x < a.right() && a.y < b.bottom() && b.y < a.bottom()
}

/// 统一完成全屏离屏视图的光标钳制、宽字符清理与屏幕快照采集。
fn finish_fullscreen_overlay(
    frame: &mut Frame,
    full: Rect,
    cursor_pos: Option<(u16, u16)>,
    image_placements: Vec<crate::term_image::ImagePlacement>,
) -> FrameHits {
    let clamped_cursor = cursor_pos.filter(|&(cx, cy)| {
        cx >= full.x && cx < full.right() && cy >= full.y && cy < full.bottom()
    });
    if let Some((cx, cy)) = clamped_cursor {
        frame.set_cursor_position((cx, cy));
    }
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
