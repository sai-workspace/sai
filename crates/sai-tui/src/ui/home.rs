//! 启动首页渲染模块：响应式头部状态栏、圆角输入框、可点击配置/快捷项与最近会话直达列表。

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use unicode_width::UnicodeWidthStr;

use crate::acp::SessionSummary;
use crate::app::QueuedMode;
use crate::linebreak;
use super::home_logo;
use crate::theme;
use crate::transcript::short_id;

use super::format::{format_compact_time_styled, same_directory, shorten_path_left};
use super::input_box::{InputBoxLayout, InputBoxStatus, draw_input_box, image_strip_height};
use super::{
    FrameHits, HOME_INPUT_MAX_ROWS, HoverTarget, OverlayHits, ViewState, activity, elicitation,
    input_text_width, overlay,
};

/// 启动首页可点击快捷操作标识。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HomeAction {
    PersonalInbox,
    Model,
    Effort,
    Mode,
    Queue,
    Resume,
    Theme,
    Todos,
    Thought,
    Help,
}

/// 启动首页交互热区集合。
#[derive(Default, Debug, Clone)]
pub struct HomeHits {
    pub actions: Vec<(Rect, HomeAction)>,
    pub sessions: Vec<(u16, Rect, String)>,
}

/// 【启动首页】【绘制布局】渲染居中响应式首页，保证所有提示完整不截断并输出点击热区。
///
/// 参数:
/// - `frame`: 当前渲染帧
/// - `full`: 终端整屏矩形
/// - `view`: 视图只读状态快照
///
/// 返回:
/// - 包含输入框尺寸、快捷项热区与屏幕快照的 `FrameHits`
pub(super) fn draw(frame: &mut Frame, full: Rect, view: &ViewState<'_>) -> FrameHits {
    let box_w = if full.width >= 36 {
        full.width.saturating_sub(6).clamp(30, 86)
    } else {
        full.width
            .saturating_sub(2)
            .max(20.min(full.width))
            .min(full.width)
    };
    let inner_w = box_w.saturating_sub(2).max(1);
    let text_w = input_text_width(box_w);
    let max_total_inner = full
        .height
        .saturating_sub(11)
        .clamp(1, HOME_INPUT_MAX_ROWS + 4);
    let strip_h = image_strip_height(view.pending_images, box_w, max_total_inner);
    let max_text_rows = max_total_inner
        .saturating_sub(strip_h)
        .clamp(1, HOME_INPUT_MAX_ROWS);
    let text_rows = (view.editor.visual_lines(text_w).len() as u16).clamp(1, max_text_rows);
    let inner_rows = strip_h.saturating_add(text_rows);
    let box_h = inner_rows + 2;

    // 1. 预先计算快捷提示行数、抽屉实际高度与最近会话预览行数，保持垂直重心稳定且 Toast 不抖动
    let lang = view.tool_labels;
    let shortcut_chips = build_shortcut_chips(lang);
    let shortcut_rows = pack_shortcut_rows(&shortcut_chips, usize::from(inner_w));
    let hint_rows_h = shortcut_rows.len().clamp(1, 3) as u16;

    let (recent_title, recent_list, scoped_total) =
        select_home_sessions(view.recent_sessions, view.cwd, lang);
    let header_h: u16 = if full.height >= 14 { 3 } else { 2 };
    let active_center_h = if let Some((req, _)) = view.permission {
        let max_dh = full.height.saturating_sub(header_h + 2).clamp(1, 18);
        overlay::permission_drawer_height(req, box_w, max_dh)
    } else if let Some(el) = view.elicitation {
        elicitation::drawer_height(el, box_w, full.height, view.tool_labels)
            .min(full.height.saturating_sub(header_h + 2).max(1))
    } else {
        box_h
    };
    let base_h = header_h + active_center_h + 1 + 1 + hint_rows_h;
    let show_recent = !recent_list.is_empty()
        && view.permission.is_none()
        && view.elicitation.is_none()
        && full.height >= base_h + 3 + recent_list.len() as u16;
    let recent_h = if show_recent {
        2 + recent_list.len() as u16
    } else {
        0
    };
    let total_h = base_h + recent_h;

    let box_x = full.x + (full.width.saturating_sub(box_w)) / 2;
    let inner_x = box_x + 1;
    // 光学微偏上（约 40% 留白），同时保证输入框上方保留足够高度给补全菜单
    let top_slack = full.height.saturating_sub(total_h);
    let top_y = full.y + ((u32::from(top_slack) * 2) / 5) as u16;
    let box_y = top_y.saturating_add(header_h);
    let clamped_box_h = box_h.min(full.bottom().saturating_sub(box_y));
    let box_area = Rect::new(box_x, box_y, box_w, clamped_box_h);

    let mut home_hits = HomeHits::default();

    // 2. 顶部标题与工作区信息栏
    draw_header(frame, Rect::new(inner_x, top_y, inner_w, header_h), view);

    // 3. 中央圆角输入框（或权限/提问抽屉）；记录实际底部行避免下方元信息/快捷栏覆盖活动抽屉
    let mask = super::zorder::OverlayMask::from_view(view);
    let mut overlay_hits = OverlayHits::default();
    let (mut input_layout, active_box_bottom) = if let Some((req, sel)) = view.permission {
        let max_dh = full.bottom().saturating_sub(box_y).clamp(1, 18);
        let dh = overlay::permission_drawer_height(req, box_w, max_dh);
        overlay_hits.permission = overlay::draw_permission_drawer(
            frame,
            Rect::new(box_x, box_y, box_w, dh),
            req,
            sel,
            view.permission_detail_scroll,
            view.hover,
            view.tool_labels,
        );
        (InputBoxLayout::default(), box_y.saturating_add(dh))
    } else if let Some(el) = view.elicitation {
        let dh = elicitation::drawer_height(el, box_w, full.height, view.tool_labels)
            .min(full.bottom().saturating_sub(box_y).max(1));
        let (el_hits, el_cursor) = elicitation::draw_elicitation_drawer(
            frame,
            Rect::new(box_x, box_y, box_w, dh),
            el,
            view.hover,
            mask.allow_cursor,
            view.tool_labels,
        );
        overlay_hits.elicitation = el_hits;
        (
            InputBoxLayout {
                cursor_pos: el_cursor,
                ..InputBoxLayout::default()
            },
            box_y.saturating_add(dh),
        )
    } else {
        let layout = draw_input_box(
            frame,
            box_area,
            view.editor,
            mask.allow_cursor,
            true,
            InputBoxStatus {
                pending_images: view.pending_images,
                allow_native_graphics: mask.allow_composer_native,
                queued_mode: view.queued_mode,
                queued_count: view.queued_count,
                queued_head_preview: view.queued_head_preview,
                busy: view.busy,
                lang: view.tool_labels,
            },
        );
        (layout, box_area.bottom())
    };

    // 4. 输入框下方交互式模型/思考等级/模式配置行（抽屉开启时顺延到抽屉下方，绝不覆盖抽屉）
    let meta_y = active_box_bottom;
    if meta_y < full.bottom() {
        draw_meta_row(
            frame,
            Rect::new(inner_x, meta_y, inner_w, 1),
            view,
            &mut home_hits,
        );
    }

    // 5. 自适应换行快捷命令栏（或带语义前缀的 Toast 提示），高度固定为 hint_rows_h 杜绝跳动
    let hint_y = meta_y.saturating_add(2);
    if hint_y < full.bottom() {
        if let Some((msg, is_err)) = view.toast {
            let prefix = if is_err { "✕ " } else { "✓ " };
            let style = if is_err {
                theme::error()
            } else {
                theme::good()
            };
            let formatted = format!("{prefix}{msg}");
            frame.render_widget(
                Paragraph::new(Line::styled(linebreak::clip(&formatted, inner_w), style)),
                Rect::new(inner_x, hint_y, inner_w, 1),
            );
        } else {
            let max_hint_y = hint_y.saturating_add(hint_rows_h).min(full.bottom());
            draw_shortcut_rows(
                frame,
                inner_x,
                hint_y,
                inner_w,
                max_hint_y,
                &shortcut_rows,
                view.hover,
                &mut home_hits,
            );
        }
    }

    // 6. 空间充足时展示紧凑最近会话直达列表（最多 3 条，支持悬停高亮与单击恢复）
    if show_recent {
        let recent_y = hint_y.saturating_add(hint_rows_h).saturating_add(1);
        draw_recent_sessions(
            frame,
            Rect::new(
                inner_x,
                recent_y,
                inner_w,
                full.bottom().saturating_sub(recent_y),
            ),
            recent_title,
            &recent_list,
            scoped_total,
            view.recent_sessions.len(),
            view.tool_labels,
            view.hover,
            &mut home_hits,
        );
    }

    // 7. 输入框悬浮补全菜单（阻断型模态弹窗统一由 ui::modals 互斥绘制）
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

    // 若补全菜单覆盖了输入框缩略图区域，剔除被遮挡的原生放置防止穿透浮层
    let comp_rect = overlay_hits.completion.area;
    if comp_rect.width > 0 && comp_rect.height > 0 {
        input_layout
            .image_placements
            .retain(|p| !super::rects_intersect(p.rect, comp_rect));
    }

    FrameHits {
        main_area: full,
        input_area: box_area,
        input_text_area: input_layout.text_area,
        input_text_width: text_w,
        cursor_pos: if mask.allow_cursor {
            input_layout.cursor_pos
        } else {
            None
        },
        image_placements: input_layout.image_placements,
        composer_images: input_layout.image_hits,
        home: home_hits,
        overlay: overlay_hits,
        ..FrameHits::default()
    }
}

/// 绘制首页顶部品牌标识、会话启动状态与精简工作区路径行。
fn draw_header(frame: &mut Frame, area: Rect, view: &ViewState<'_>) {
    if area.height == 0 || area.width < 12 {
        return;
    }
    let ver = format!(" v{}", env!("CARGO_PKG_VERSION"));
    let row0 = Rect::new(area.x, area.y, area.width, 1);
    // 1. 高度与宽度充足时展示 2 行像素块 Logo 与品牌行，路径行顺延到第 3 行
    let logo_fit = area.height >= 3 && area.width >= 36;
    let (left_w, brand_indent) = if logo_fit {
        let logo = home_logo::logo_lines();
        let logo_w = home_logo::LOGO_COLS.min(area.width);
        frame.render_widget(
            Paragraph::new(logo[0].clone()),
            Rect::new(area.x, area.y, logo_w, 1),
        );
        frame.render_widget(
            Paragraph::new(logo[1].clone()),
            Rect::new(area.x, area.y + 1, logo_w, 1),
        );
        let indent = home_logo::LOGO_COLS + 2;
        let brand_x = area.x.saturating_add(indent);
        let brand_w = area.right().saturating_sub(brand_x);
        let left_spans = vec![
            Span::styled("sai", theme::accent_bold()),
            Span::styled(ver.clone(), theme::faint()),
        ];
        frame.render_widget(
            Paragraph::new(Line::from(left_spans)),
            Rect::new(brand_x, area.y, brand_w, 1),
        );
        ("sai".width() + ver.width(), indent)
    } else {
        let left_spans = vec![
            Span::styled("◈ ", theme::accent()),
            Span::styled("sai", theme::accent_bold()),
            Span::styled(ver.clone(), theme::faint()),
        ];
        frame.render_widget(Paragraph::new(Line::from(left_spans)), row0);
        (2 + "sai".width() + ver.width(), 0)
    };

    let lang = view.tool_labels;
    let right_room =
        usize::from(area.width).saturating_sub(usize::from(brand_indent) + left_w + 3);
    if let Some(label) = view.connection_label {
        if right_room >= 8 {
            let anim_frame = activity::frame_at(view.started_at.elapsed());
            let status_line = activity::render_status_line_clipped(
                label,
                "",
                anim_frame,
                Some(right_room as u16),
            )
            .right_aligned();
            frame.render_widget(Paragraph::new(status_line), row0);
        }
    } else if right_room >= 8 && !view.agent_banner.trim().is_empty() {
        let banner_text = crate::i18n::localize_banner(view.agent_banner, lang);
        let banner = linebreak::clip(&banner_text, right_room.saturating_sub(2) as u16);
        let right_line = Line::from(vec![
            Span::styled("● ", theme::good()),
            Span::styled(banner, theme::dim()),
        ])
        .right_aligned();
        frame.render_widget(Paragraph::new(right_line), row0);
    }

    // 2. 【终端首页】【会话信息】路径行在 Logo 布局下位于第 3 行，右侧优先显示账号等级、供应商或主题
    if area.height >= 3 {
        let meta_offset = if logo_fit { 2 } else { 1 };
        let row1 = Rect::new(area.x, area.y + meta_offset, area.width, 1);
        let right_meta = view
            .tier
            .filter(|t| !t.trim().is_empty())
            .or(view.provider_id)
            .map(String::from)
            .unwrap_or_else(|| {
                let preset = theme::current_theme_id();
                crate::i18n::ui_copy::home_theme_badge(lang, !theme::paint_bg(), &preset)
            });
        let right_w = right_meta.width();
        let show_right = usize::from(area.width) >= right_w + 22;
        let branch_label = view
            .git_branch
            .map(str::trim)
            .filter(|b| !b.is_empty())
            .map(|b| linebreak::clip(b, 20));
        let branch_w = branch_label.as_ref().map_or(0, |b| b.width() + 3);
        let base_room = if show_right {
            usize::from(area.width).saturating_sub(right_w + 8)
        } else {
            usize::from(area.width).saturating_sub(5)
        };
        let show_branch = branch_w > 0 && base_room >= branch_w + 8;
        let path_room = if show_branch {
            base_room.saturating_sub(branch_w)
        } else {
            base_room
        };
        let collapsed = crate::paths::collapse_home_dir(view.cwd);
        let short_cwd = shorten_path_left(&collapsed, path_room.max(6) as u16);
        let mut left_spans = vec![
            Span::styled(crate::i18n::t(lang, "目录 ", "Dir "), theme::faint()),
            Span::styled(short_cwd, theme::md_url()),
        ];
        if show_branch && let Some(branch) = branch_label {
            left_spans.push(Span::styled(" (", theme::faint()));
            left_spans.push(Span::styled(
                branch,
                Style::new().fg(theme::palette().picked),
            ));
            left_spans.push(Span::styled(")", theme::faint()));
        }
        frame.render_widget(Paragraph::new(Line::from(left_spans)), row1);
        if show_right {
            frame.render_widget(
                Paragraph::new(Line::styled(right_meta, theme::faint()).right_aligned()),
                row1,
            );
        }
    }
}

/// 绘制输入框下方模型/思考等级/模式可点击控制条与输入键提示。
fn draw_meta_row(frame: &mut Frame, area: Rect, view: &ViewState<'_>, hits: &mut HomeHits) {
    let hover_bg = theme::palette().row_focus_bg;
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut cursor_x = area.x;

    let mut push_chip = |label: &str, base: Style, action: HomeAction| {
        if label.is_empty() {
            return;
        }
        if !spans.is_empty() {
            spans.push(Span::styled(" · ", theme::faint()));
            cursor_x = cursor_x.saturating_add(3);
        }
        let w = u16::try_from(label.width()).unwrap_or(0);
        let idx = hits.actions.len();
        let hovered =
            matches!(view.hover, HoverTarget::HomeAction(i, a) if *i == idx && *a == action);
        let style = if hovered {
            base.bg(hover_bg).add_modifier(Modifier::UNDERLINED)
        } else {
            base
        };
        if cursor_x < area.right() && w > 0 {
            let clipped_w = w.min(area.right().saturating_sub(cursor_x));
            hits.actions
                .push((Rect::new(cursor_x, area.y, clipped_w, 1), action));
        }
        spans.push(Span::styled(label.to_string(), style));
        cursor_x = cursor_x.saturating_add(w);
    };

    let lang = view.tool_labels;
    let model_shown = crate::i18n::localize_banner(view.model_label, lang);
    if view.personal_inbox_pending > 0 {
        let label = format!("Needs You ({})", view.personal_inbox_pending);
        push_chip(&label, theme::warn(), HomeAction::PersonalInbox);
    }
    push_chip(&model_shown, theme::model(), HomeAction::Model);
    push_chip(view.effort_label, theme::dim(), HomeAction::Effort);
    let mode_style = if view.mode_label.eq_ignore_ascii_case("yolo") {
        theme::warn().add_modifier(Modifier::BOLD)
    } else if view.mode_label.eq_ignore_ascii_case("plan") {
        theme::accent()
    } else {
        theme::faint()
    };
    push_chip(view.mode_label, mode_style, HomeAction::Mode);

    if view.queued_mode == QueuedMode::SendImmediately {
        push_chip(
            view.queued_mode.short_label_styled(lang),
            theme::warn(),
            HomeAction::Queue,
        );
    }

    frame.render_widget(Paragraph::new(Line::from(spans)), area);

    let left_used = usize::from(cursor_x.saturating_sub(area.x));
    let avail = usize::from(area.width).saturating_sub(left_used + 2);
    let full_hint = crate::i18n::t(
        lang,
        "Enter 发送 · Shift+Enter 换行",
        "Enter Send · Shift+Enter Newline",
    );
    let short_hint = crate::i18n::t(lang, "Enter 发送", "Enter Send");
    let right_hint = if avail >= full_hint.width() {
        Some(full_hint)
    } else if avail >= short_hint.width() {
        Some(short_hint)
    } else {
        None
    };
    if let Some(hint) = right_hint {
        frame.render_widget(
            Paragraph::new(Line::styled(hint, theme::faint()).right_aligned()),
            area,
        );
    }
}

/// 首页底部可点击快捷命令条目定义。
#[derive(Clone, Copy)]
struct ShortcutChip {
    key: &'static str,
    label: &'static str,
    action: HomeAction,
}

impl ShortcutChip {
    fn width(self) -> usize {
        self.key.width() + 1 + self.label.width()
    }
}

fn build_shortcut_chips(lang: crate::i18n::UiLang) -> [ShortcutChip; 5] {
    use crate::i18n::t;
    [
        ShortcutChip {
            key: "/resume",
            label: t(lang, "恢复会话", "Resume"),
            action: HomeAction::Resume,
        },
        ShortcutChip {
            key: "/theme",
            label: t(lang, "主题", "Theme"),
            action: HomeAction::Theme,
        },
        ShortcutChip {
            key: "/todos",
            label: t(lang, "待办", "Todos"),
            action: HomeAction::Todos,
        },
        ShortcutChip {
            key: "/thought",
            label: t(lang, "思考", "Thought"),
            action: HomeAction::Thought,
        },
        ShortcutChip {
            key: "/help",
            label: t(lang, "帮助", "Help"),
            action: HomeAction::Help,
        },
    ]
}

/// 按可用列宽贪心分行，确保任何终端宽度下都不截断快捷提示文字。
fn pack_shortcut_rows(chips: &[ShortcutChip], max_width: usize) -> Vec<Vec<ShortcutChip>> {
    let mut rows: Vec<Vec<ShortcutChip>> = Vec::new();
    let mut current: Vec<ShortcutChip> = Vec::new();
    let mut used = 0usize;

    for &chip in chips {
        let w = chip.width();
        let needed = if current.is_empty() { w } else { 3 + w };
        if !current.is_empty() && used + needed > max_width {
            rows.push(std::mem::take(&mut current));
            used = 0;
        }
        used += if current.is_empty() { w } else { 3 + w };
        current.push(chip);
    }
    if !current.is_empty() {
        rows.push(current);
    }
    rows
}

#[allow(clippy::too_many_arguments)]
fn draw_shortcut_rows(
    frame: &mut Frame,
    x: u16,
    start_y: u16,
    width: u16,
    max_bottom: u16,
    rows: &[Vec<ShortcutChip>],
    hover: &HoverTarget,
    hits: &mut HomeHits,
) {
    let hover_bg = theme::palette().row_focus_bg;
    let transparent_hover = hover_bg == ratatui::style::Color::Reset;
    for (row_idx, chips) in rows.iter().enumerate() {
        let y = start_y.saturating_add(row_idx as u16);
        if y >= max_bottom {
            break;
        }
        let mut spans: Vec<Span<'static>> = Vec::new();
        let mut cursor_x = x;
        for (idx, chip) in chips.iter().enumerate() {
            if idx > 0 {
                spans.push(Span::styled(" · ", theme::faint()));
                cursor_x = cursor_x.saturating_add(3);
            }
            let hit_idx = hits.actions.len();
            let hovered = matches!(hover, HoverTarget::HomeAction(i, a) if *i == hit_idx && *a == chip.action);
            let bg = if hovered {
                Style::new().bg(hover_bg)
            } else {
                Style::new()
            };
            let key_style = if hovered {
                let s = theme::accent_bold().patch(bg);
                if transparent_hover {
                    s.add_modifier(Modifier::UNDERLINED)
                } else {
                    s
                }
            } else {
                theme::accent().patch(bg)
            };
            let lbl_style = if hovered {
                let s = theme::text().patch(bg);
                if transparent_hover {
                    s.add_modifier(Modifier::UNDERLINED)
                } else {
                    s
                }
            } else {
                theme::dim().patch(bg)
            };
            let w = u16::try_from(chip.width()).unwrap_or(0);
            if cursor_x < x.saturating_add(width) && w > 0 {
                let hit_w = w.min(x.saturating_add(width).saturating_sub(cursor_x));
                hits.actions
                    .push((Rect::new(cursor_x, y, hit_w, 1), chip.action));
            }
            spans.push(Span::styled(chip.key, key_style));
            spans.push(Span::styled(" ", bg));
            spans.push(Span::styled(chip.label, lbl_style));
            cursor_x = cursor_x.saturating_add(w);
        }
        frame.render_widget(Paragraph::new(Line::from(spans)), Rect::new(x, y, width, 1));
    }
}

/// 挑选首页展示的最多 3 条最近会话（优先匹配当前工作目录并返回精确匹配总数）。
fn select_home_sessions<'a>(
    sessions: &'a [SessionSummary],
    cwd: &str,
    lang: crate::i18n::UiLang,
) -> (&'static str, Vec<&'a SessionSummary>, usize) {
    let same_dir_all: Vec<&SessionSummary> = sessions
        .iter()
        .filter(|s| same_directory(&s.cwd, cwd))
        .collect();
    if !same_dir_all.is_empty() {
        let count = same_dir_all.len();
        return (
            crate::i18n::t(lang, "最近会话 · 当前目录", "Recent Sessions · This Folder"),
            same_dir_all.into_iter().take(3).collect(),
            count,
        );
    }
    (
        crate::i18n::t(lang, "最近会话", "Recent Sessions"),
        sessions.iter().take(3).collect(),
        sessions.len(),
    )
}

#[allow(clippy::too_many_arguments)]
fn draw_recent_sessions(
    frame: &mut Frame,
    area: Rect,
    heading: &str,
    sessions: &[&SessionSummary],
    scoped_total: usize,
    all_total: usize,
    lang: crate::i18n::UiLang,
    hover: &HoverTarget,
    hits: &mut HomeHits,
) {
    if area.height < 2 || area.width < 20 || sessions.is_empty() {
        return;
    }
    let header_area = Rect::new(area.x, area.y, area.width, 1);
    let right_meta = crate::i18n::ui_copy::home_recent_count(
        lang,
        if scoped_total < all_total {
            scoped_total
        } else {
            0
        },
        all_total,
    );
    frame.render_widget(
        Paragraph::new(Line::styled(heading.to_string(), theme::side_title())),
        header_area,
    );
    if usize::from(area.width) > heading.width() + right_meta.width() + 2 {
        frame.render_widget(
            Paragraph::new(Line::styled(right_meta, theme::faint()).right_aligned()),
            header_area,
        );
    }

    let hover_bg = theme::palette().row_focus_bg;
    let transparent_hover = hover_bg == ratatui::style::Color::Reset;
    let max_w = usize::from(area.width);
    for (idx, sess) in sessions.iter().enumerate() {
        let y = area.y + 1 + idx as u16;
        if y >= area.bottom() {
            break;
        }
        let is_hover = matches!(hover, HoverTarget::HomeSession(sid) if sid == &sess.session_id);
        let row_bg = if is_hover {
            Style::new().bg(hover_bg)
        } else {
            Style::new()
        };
        let lead = if is_hover {
            Span::styled("› ", theme::accent_bold().patch(row_bg))
        } else {
            Span::styled("› ", theme::faint().patch(row_bg))
        };
        let label = if sess.title.trim().is_empty() {
            crate::i18n::ui_copy::untitled_session_with_id(lang, &short_id(&sess.session_id))
        } else {
            sess.title.clone()
        };
        let time_str = format_compact_time_styled(&sess.updated_at, lang);
        let time_w = time_str.width();
        let text_style = if is_hover {
            let s = theme::text().add_modifier(Modifier::BOLD).patch(row_bg);
            if transparent_hover {
                s.add_modifier(Modifier::UNDERLINED)
            } else {
                s
            }
        } else {
            theme::dim().patch(row_bg)
        };
        let time_style = if is_hover {
            theme::accent().patch(row_bg)
        } else {
            theme::faint().patch(row_bg)
        };

        let spans = if !time_str.is_empty() && max_w > time_w + 8 {
            let title_room = (max_w - 2 - time_w - 2) as u16;
            let clipped = linebreak::clip(&label, title_room);
            let pad = max_w.saturating_sub(2 + clipped.width() + time_w).max(1);
            vec![
                lead,
                Span::styled(clipped, text_style),
                Span::styled(" ".repeat(pad), row_bg),
                Span::styled(time_str, time_style),
            ]
        } else {
            let clipped = linebreak::clip(&label, area.width.saturating_sub(2));
            let mut s = vec![lead, Span::styled(clipped.clone(), text_style)];
            if is_hover {
                let pad = max_w.saturating_sub(2 + clipped.width());
                if pad > 0 {
                    s.push(Span::styled(" ".repeat(pad), row_bg));
                }
            }
            s
        };

        let row_rect = Rect::new(area.x, y, area.width, 1);
        frame.render_widget(Paragraph::new(Line::from(spans)), row_rect);
        hits.sessions.push((y, row_rect, sess.session_id.clone()));
    }
}
