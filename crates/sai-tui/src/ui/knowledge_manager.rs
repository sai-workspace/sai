//! 【界面层】【全屏离屏 Skills 与 Memory 管理视图】独立接管整帧画布展示技能暴露策略与
//! 跨会话持久记忆：宽屏双栏（左列表 + 右 Markdown 语法着色预览与内联编辑器），窄屏自适应单栏切换，
//! 支持鼠标点击切换档位、分栏滚轮与右侧滚动条拖拽。

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph};
use unicode_width::UnicodeWidthStr;

use crate::app::knowledge_manager::{
    KnowledgeManagerState, KnowledgeTab, SkillFilter, SkillRowItem,
};
use crate::kernel::tools::skill_policy::SkillExposure;
use crate::linebreak;
use crate::term_image::ImagePlacement;
use crate::theme;

use super::HoverTarget;
use super::codemode_config_panel::{
    codemode_header_stats, codemode_tab_badge, draw_codemode_field_editor_pane,
    render_codemode_list_row,
};
use super::jev_config_panel::{draw_jev_field_editor_pane, render_jev_list_row};
use super::knowledge_manager_detail::{draw_memory_editor_pane, draw_preview_pane};
use super::memory_manager_bar::{
    memory_header_stats, push_memory_controls_chips, render_memory_list_row,
};
use super::overlay_hits::{KnowledgeManagerAction, KnowledgeManagerHits};
use super::pulse_line::draw_scrollbar_styled;

/// 宽屏双栏与窄屏单栏切换断点（列数 >= 88 启用双栏并行视图）。
const WIDE_SPLIT_MIN_COLS: u16 = 88;

/// 计算右侧预览区纯文本可用列宽（供渲染前预热 Markdown 渲染缓存与绘制严格对齐）。
///
/// 参数:
/// - `full`: 终端整屏矩形
///
/// 返回:
/// - 预览区纯文本列宽（至少 16 列）
pub fn compute_preview_text_width(full: Rect) -> u16 {
    let (_, preview_area) = split_body_panes(full, false);
    preview_area.width.saturating_sub(4).max(16)
}

/// 根据整屏宽度计算左侧列表区与右侧预览区矩形。
fn split_body_panes(full: Rect, narrow_preview_open: bool) -> (Rect, Rect) {
    let body = Rect::new(
        full.x,
        full.y.saturating_add(3),
        full.width,
        full.height.saturating_sub(4),
    );
    if full.width >= WIDE_SPLIT_MIN_COLS {
        let left_w = ((u32::from(body.width) * 35) / 100).clamp(28, 44) as u16;
        let left = Rect::new(body.x, body.y, left_w, body.height);
        let right = Rect::new(
            body.x.saturating_add(left_w + 1),
            body.y,
            body.width.saturating_sub(left_w + 1),
            body.height,
        );
        (left, right)
    } else if narrow_preview_open {
        (Rect::default(), body)
    } else {
        (body, body)
    }
}

/// 【界面层】【绘制全屏离屏 Skills / Memory 管理视图】渲染顶栏标签、筛选/操作栏、双栏/窄屏主体与底栏提示。
///
/// 参数:
/// - `frame`: ratatui 渲染帧
/// - `full`: 终端整屏区域
/// - `mgr`: 当前知识与能力管理状态
/// - `hover`: 当前鼠标悬停目标
/// - `toast`: 可选底栏短暂反馈消息
///
/// 返回:
/// - `(单帧鼠标热区与滚动布局元数据, 可选硬件光标坐标, 可见原生图像/公式放置列表)`
pub fn draw(
    frame: &mut Frame,
    full: Rect,
    mgr: &KnowledgeManagerState,
    hover: &HoverTarget,
    toast: Option<(&str, bool)>,
    lang: crate::i18n::UiLang,
) -> (
    KnowledgeManagerHits,
    Option<(u16, u16)>,
    Vec<ImagePlacement>,
) {
    let p = theme::palette();
    if full.width < 16 || full.height < 6 {
        return (KnowledgeManagerHits::default(), None, Vec::new());
    }

    // 1. 铺设独立离屏背景，完全隔绝下层对话与侧栏
    if p.background != ratatui::style::Color::Reset {
        frame.render_widget(
            Block::default().style(Style::new().bg(p.background).fg(p.text)),
            full,
        );
    }

    let mut hits = KnowledgeManagerHits::default();
    let header_bar = Rect::new(full.x, full.y, full.width, 1);
    let ctrl_bar = Rect::new(full.x, full.y + 1, full.width, 1);
    let divider_row = Rect::new(full.x, full.y + 2, full.width, 1);
    let footer_row = Rect::new(full.x, full.bottom() - 1, full.width, 1);

    // 2. 顶栏第 1 行：主标题、Skills/Memory 标签页与右侧实时统计
    draw_header_row(frame, header_bar, mgr, hover, &mut hits.actions, lang);

    // 3. 顶栏第 2 行：搜索输入条 / 筛选芯片 / 操作按钮
    let mut cursor_pos = draw_controls_row(frame, ctrl_bar, mgr, hover, &mut hits.actions, lang);

    // 4. 顶部分割细线
    frame.render_widget(
        Paragraph::new(Line::styled(
            "─".repeat(usize::from(divider_row.width)),
            theme::faint(),
        )),
        divider_row,
    );

    // 5. 宽屏双栏 / 窄屏单栏主体
    let is_wide = full.width >= WIDE_SPLIT_MIN_COLS;
    let has_active_editor =
        mgr.editor.is_some() || mgr.jev.editor.is_some() || mgr.codemode.editor.is_some();
    let (left_area, right_area) =
        split_body_panes(full, mgr.narrow_preview_open || has_active_editor);
    let mut image_placements = Vec::new();

    if is_wide {
        draw_list_pane(frame, left_area, mgr, hover, &mut hits, lang);
        let div_x = left_area.right();
        if div_x < right_area.x {
            let vline: Vec<Line<'static>> = (0..left_area.height)
                .map(|_| Line::styled("│", theme::faint()))
                .collect();
            frame.render_widget(
                Paragraph::new(vline),
                Rect::new(div_x, left_area.y, 1, left_area.height),
            );
        }
        if let Some(ed) = &mgr.editor {
            if let Some(c) =
                draw_memory_editor_pane(frame, right_area, ed, hover, &mut hits.actions, lang)
            {
                cursor_pos = Some(c);
            }
        } else if let Some(jed) = &mgr.jev.editor {
            if let Some(c) =
                draw_jev_field_editor_pane(frame, right_area, jed, hover, &mut hits.actions, lang)
            {
                cursor_pos = Some(c);
            }
        } else if let Some(ced) = &mgr.codemode.editor {
            if let Some(c) = draw_codemode_field_editor_pane(
                frame,
                right_area,
                ced,
                hover,
                &mut hits.actions,
                lang,
            ) {
                cursor_pos = Some(c);
            }
        } else {
            image_placements = draw_preview_pane(frame, right_area, mgr, hover, &mut hits, lang);
        }
    } else if let Some(ed) = &mgr.editor {
        if let Some(c) =
            draw_memory_editor_pane(frame, right_area, ed, hover, &mut hits.actions, lang)
        {
            cursor_pos = Some(c);
        }
    } else if let Some(jed) = &mgr.jev.editor {
        if let Some(c) =
            draw_jev_field_editor_pane(frame, right_area, jed, hover, &mut hits.actions, lang)
        {
            cursor_pos = Some(c);
        }
    } else if let Some(ced) = &mgr.codemode.editor {
        if let Some(c) =
            draw_codemode_field_editor_pane(frame, right_area, ced, hover, &mut hits.actions, lang)
        {
            cursor_pos = Some(c);
        }
    } else if mgr.narrow_preview_open {
        image_placements = draw_preview_pane(frame, right_area, mgr, hover, &mut hits, lang);
    } else {
        draw_list_pane(frame, left_area, mgr, hover, &mut hits, lang);
    }

    // 6. 底栏提示或内联删除确认条 / Toast 反馈
    draw_footer_row(
        frame,
        footer_row,
        mgr,
        hover,
        toast,
        &mut hits.actions,
        lang,
    );

    (hits, cursor_pos, image_placements)
}

fn draw_header_row(
    frame: &mut Frame,
    area: Rect,
    mgr: &KnowledgeManagerState,
    hover: &HoverTarget,
    actions: &mut Vec<(Rect, KnowledgeManagerAction)>,
    lang: crate::i18n::UiLang,
) {
    use crate::i18n::{is_en, t};
    let p = theme::palette();
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut cur_x = area.x;

    let title = t(lang, " SAI · 管理 ", " SAI · Manager ");
    spans.push(Span::styled(title, theme::accent_bold()));
    cur_x = cur_x.saturating_add(UnicodeWidthStr::width(title) as u16);

    for tab in KnowledgeTab::ALL {
        let label = match tab {
            KnowledgeTab::Skills => format!(" {} ({}) ", tab.label(), mgr.skills.len()),
            KnowledgeTab::Memory => format!(" {} ({}) ", tab.label(), mgr.memories.len()),
            KnowledgeTab::Jev => {
                let badge = match (mgr.jev.config.routing.enabled, mgr.jev.config.audit.enabled) {
                    (true, true) => t(lang, "路由+审计", "Route+Audit"),
                    (true, false) => t(lang, "路由", "Route"),
                    (false, true) => t(lang, "审计", "Audit"),
                    (false, false) => t(lang, "关闭", "Off"),
                };
                format!(" {} ({badge}) ", tab.label())
            }
            KnowledgeTab::CodeMode => {
                format!(
                    " {} ({}) ",
                    tab.label(),
                    codemode_tab_badge(mgr.codemode.config.mode, lang)
                )
            }
        };
        let w = UnicodeWidthStr::width(label.as_str()) as u16;
        let active = mgr.tab == tab;
        let hovered = matches!(
            hover,
            HoverTarget::KnowledgeAction(KnowledgeManagerAction::SelectTab(t)) if *t == tab
        );
        let style = if active {
            Style::new()
                .fg(p.background)
                .bg(p.accent)
                .add_modifier(Modifier::BOLD)
        } else if hovered {
            Style::new().fg(p.text).add_modifier(Modifier::BOLD)
        } else {
            theme::dim()
        };
        if cur_x.saturating_add(w) <= area.right() {
            actions.push((
                Rect::new(cur_x, area.y, w, 1),
                KnowledgeManagerAction::SelectTab(tab),
            ));
        }
        spans.push(Span::styled(label, style));
        cur_x = cur_x.saturating_add(w);
        spans.push(Span::raw(" "));
        cur_x = cur_x.saturating_add(1);
    }

    let stats = match mgr.tab {
        KnowledgeTab::Skills => {
            let c = mgr.skill_counts();
            if is_en(lang) {
                format!(
                    "Index {} · Name {} · Jev {} · Hidden {}",
                    c.index, c.name_only, c.jev_route, c.hidden
                )
            } else {
                format!(
                    "索引 {} · 仅名 {} · Jev {} · 隐藏 {}",
                    c.index, c.name_only, c.jev_route, c.hidden
                )
            }
        }
        KnowledgeTab::Memory => memory_header_stats(mgr, lang),
        KnowledgeTab::Jev => {
            let info = mgr.jev.config.connection_info();
            let on = t(lang, "开", "On");
            let off = t(lang, "关", "Off");
            let r_s = if mgr.jev.config.routing.enabled {
                on
            } else {
                off
            };
            let a_s = if mgr.jev.config.audit.enabled {
                on
            } else {
                off
            };
            let k_s = if info.has_api_key {
                t(lang, "就绪", "Ready")
            } else {
                t(lang, "未配", "Unset")
            };
            if is_en(lang) {
                format!("Route:{r_s} · Audit:{a_s} · Key:{k_s} · {}", info.model)
            } else {
                format!("路由:{r_s} · 审计:{a_s} · 密钥:{k_s} · {}", info.model)
            }
        }
        KnowledgeTab::CodeMode => codemode_header_stats(&mgr.codemode.config, lang),
    };
    let stats_w = UnicodeWidthStr::width(stats.as_str()) as u16 + 1;
    let used = cur_x.saturating_sub(area.x);
    if area.width > used.saturating_add(stats_w + 1) {
        let gap = area.width.saturating_sub(used + stats_w);
        spans.push(Span::raw(" ".repeat(usize::from(gap))));
        spans.push(Span::styled(stats, theme::dim()));
    }

    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn draw_controls_row(
    frame: &mut Frame,
    area: Rect,
    mgr: &KnowledgeManagerState,
    hover: &HoverTarget,
    actions: &mut Vec<(Rect, KnowledgeManagerAction)>,
    lang: crate::i18n::UiLang,
) -> Option<(u16, u16)> {
    use crate::i18n::{is_en, t};
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut cur_x = area.x;

    spans.push(Span::raw(" "));
    cur_x = cur_x.saturating_add(1);

    // 1. 搜索输入态优先显示实时筛选栏
    if mgr.search_mode {
        let prefix = t(lang, "筛选 / ", "Filter / ");
        spans.push(Span::styled(prefix, theme::accent_bold()));
        cur_x = cur_x.saturating_add(UnicodeWidthStr::width(prefix) as u16);
        let q_w = UnicodeWidthStr::width(mgr.search_query.as_str()) as u16;
        spans.push(Span::styled(mgr.search_query.clone(), theme::text()));
        let cursor_pos = (
            cur_x
                .saturating_add(q_w)
                .min(area.right().saturating_sub(1)),
            area.y,
        );
        spans.push(Span::styled(
            t(
                lang,
                "  (Enter 确认 · Esc 清空)",
                "  (Enter Confirm · Esc Clear)",
            ),
            theme::dim(),
        ));
        frame.render_widget(Paragraph::new(Line::from(spans)), area);
        return Some(cursor_pos);
    }

    // 2. 非搜索态：左侧渲染标签页专属筛选/操作按钮
    match mgr.tab {
        KnowledgeTab::Skills => {
            for flt in SkillFilter::ALL {
                let label = format!("[{}]", flt.label_styled(lang));
                let w = UnicodeWidthStr::width(label.as_str()) as u16;
                if cur_x.saturating_add(w + 16) > area.right() {
                    break;
                }
                let active = mgr.skill_filter == flt;
                let act = KnowledgeManagerAction::SetSkillFilter(flt);
                actions.push((Rect::new(cur_x, area.y, w, 1), act));
                spans.push(Span::styled(label, chip_style(active, hover, act)));
                spans.push(Span::raw(" "));
                cur_x = cur_x.saturating_add(w + 1);
            }
            let b_exp = mgr
                .skill_policy
                .builtin_default
                .unwrap_or(SkillExposure::Index);
            let e_exp = mgr
                .skill_policy
                .external_default
                .unwrap_or(SkillExposure::Index);
            let b_def = if is_en(lang) {
                b_exp.as_str()
            } else {
                b_exp.label_zh()
            };
            let e_def = if is_en(lang) {
                e_exp.as_str()
            } else {
                e_exp.label_zh()
            };
            let b_lbl = if is_en(lang) {
                format!("[Built-in:{b_def}]")
            } else {
                format!("[内置默认:{b_def}]")
            };
            let e_lbl = if is_en(lang) {
                format!("[External:{e_def}]")
            } else {
                format!("[外部默认:{e_def}]")
            };
            for (label, builtin) in [(b_lbl, true), (e_lbl, false)] {
                let w = UnicodeWidthStr::width(label.as_str()) as u16;
                if cur_x.saturating_add(w + 18) <= area.right() {
                    let act = KnowledgeManagerAction::CycleSourceDefault { builtin };
                    actions.push((Rect::new(cur_x, area.y, w, 1), act));
                    spans.push(Span::styled(label, chip_style(false, hover, act)));
                    spans.push(Span::raw(" "));
                    cur_x = cur_x.saturating_add(w + 1);
                }
            }
        }
        KnowledgeTab::Memory => {
            push_memory_controls_chips(area, mgr, hover, &mut spans, &mut cur_x, actions, lang);
        }
        KnowledgeTab::Jev | KnowledgeTab::CodeMode => {
            let is_cm = mgr.tab == KnowledgeTab::CodeMode;
            let btns = if is_cm {
                [
                    (
                        t(lang, "[切换/编辑 Space]", "[Toggle/Edit Space]"),
                        KnowledgeManagerAction::CodeModeToggleOrEdit,
                    ),
                    (
                        t(lang, "[← 上一项/减小]", "[← Prev/Dec]"),
                        KnowledgeManagerAction::CodeModeStep { delta: -1 },
                    ),
                    (
                        t(lang, "[→ 下一项/增大]", "[→ Next/Inc]"),
                        KnowledgeManagerAction::CodeModeStep { delta: 1 },
                    ),
                    (
                        t(lang, "[重置项 0]", "[Reset 0]"),
                        KnowledgeManagerAction::CodeModeResetField,
                    ),
                ]
            } else {
                [
                    (
                        t(lang, "[切换/编辑 Space]", "[Toggle/Edit Space]"),
                        KnowledgeManagerAction::JevToggleOrEdit,
                    ),
                    (
                        t(lang, "[← 减小]", "[← Dec]"),
                        KnowledgeManagerAction::JevStep { delta: -1 },
                    ),
                    (
                        t(lang, "[→ 增大]", "[→ Inc]"),
                        KnowledgeManagerAction::JevStep { delta: 1 },
                    ),
                    (
                        t(lang, "[重置项 0]", "[Reset 0]"),
                        KnowledgeManagerAction::JevResetField,
                    ),
                ]
            };
            for (label, act) in btns {
                let w = UnicodeWidthStr::width(label) as u16;
                if cur_x.saturating_add(w + 16) > area.right() {
                    break;
                }
                actions.push((Rect::new(cur_x, area.y, w, 1), act));
                spans.push(Span::styled(label, chip_style(false, hover, act)));
                spans.push(Span::raw(" "));
                cur_x = cur_x.saturating_add(w + 1);
            }
        }
    }

    if !mgr.search_query.is_empty() {
        let q_chip = format!(
            "{}\"{}\" ",
            t(lang, " 筛选:", " Filter:"),
            clip_head(&mgr.search_query, 16)
        );
        let w = UnicodeWidthStr::width(q_chip.as_str()) as u16;
        if cur_x.saturating_add(w + 14) <= area.right() {
            spans.push(Span::styled(q_chip, theme::warn()));
            cur_x = cur_x.saturating_add(w);
        }
    }

    // 3. 右侧固定按钮：刷新、关闭
    let right_btns = [
        (
            t(lang, "[刷新 r]", "[Refresh r]"),
            KnowledgeManagerAction::Refresh,
        ),
        (
            t(lang, "[关闭 Esc]", "[Close Esc]"),
            KnowledgeManagerAction::Close,
        ),
    ];
    let right_w: u16 = right_btns
        .iter()
        .map(|(l, _)| UnicodeWidthStr::width(*l) as u16 + 1)
        .sum();
    if area.right() >= cur_x.saturating_add(right_w) {
        let gap = area.right().saturating_sub(cur_x + right_w);
        spans.push(Span::raw(" ".repeat(usize::from(gap))));
        let mut rx = area.right().saturating_sub(right_w);
        for (label, act) in right_btns {
            let w = UnicodeWidthStr::width(label) as u16;
            actions.push((Rect::new(rx, area.y, w, 1), act));
            spans.push(Span::styled(label, chip_style(false, hover, act)));
            spans.push(Span::raw(" "));
            rx = rx.saturating_add(w + 1);
        }
    }

    frame.render_widget(Paragraph::new(Line::from(spans)), area);
    None
}

fn draw_list_pane(
    frame: &mut Frame,
    area: Rect,
    mgr: &KnowledgeManagerState,
    hover: &HoverTarget,
    hits: &mut KnowledgeManagerHits,
    lang: crate::i18n::UiLang,
) {
    use crate::i18n::t;
    hits.list_area = area;
    let visible = usize::from(area.height);
    hits.list_visible_rows = visible.max(1);

    let total = mgr.visible_count();
    hits.list_max_scroll = total.saturating_sub(visible);
    let scroll = mgr.list_scroll.min(hits.list_max_scroll);

    if total == 0 {
        let empty_msg = match mgr.tab {
            KnowledgeTab::Skills => t(lang, "  （无匹配的 Skill 条目）", "  (No matching skills)"),
            KnowledgeTab::Memory => t(
                lang,
                "  （暂无跨会话记忆，按 n 新建）",
                "  (No memories yet; press n to create)",
            ),
            KnowledgeTab::Jev => t(
                lang,
                "  （无匹配的 Jev 配置项）",
                "  (No matching Jev settings)",
            ),
            KnowledgeTab::CodeMode => t(
                lang,
                "  （无匹配的 Code Mode 配置项）",
                "  (No matching Code Mode settings)",
            ),
        };
        frame.render_widget(Paragraph::new(Line::styled(empty_msg, theme::dim())), area);
        return;
    }

    let text_w = area.width.saturating_sub(2).max(10);
    let mut rows: Vec<Line<'static>> = Vec::with_capacity(visible);

    match mgr.tab {
        KnowledgeTab::Skills => {
            let indices = mgr.filtered_skill_indices();
            for (vis_idx, &raw_idx) in indices.iter().enumerate().skip(scroll).take(visible) {
                let item = &mgr.skills[raw_idx];
                let selected = vis_idx == mgr.selected;
                let row_y = area.y.saturating_add((vis_idx - scroll) as u16);
                hits.list_items
                    .push((Rect::new(area.x, row_y, area.width, 1), vis_idx));
                rows.push(render_skill_list_row(item, selected, text_w, lang));
            }
        }
        KnowledgeTab::Memory => {
            let indices = mgr.filtered_memory_indices();
            for (vis_idx, &raw_idx) in indices.iter().enumerate().skip(scroll).take(visible) {
                let item = &mgr.memories[raw_idx];
                let selected = vis_idx == mgr.selected;
                let row_y = area.y.saturating_add((vis_idx - scroll) as u16);
                hits.list_items
                    .push((Rect::new(area.x, row_y, area.width, 1), vis_idx));
                rows.push(render_memory_list_row(item, selected, text_w, lang));
            }
        }
        KnowledgeTab::Jev => {
            let fields = mgr.jev.filtered_fields(&mgr.search_query);
            for (vis_idx, &field) in fields.iter().enumerate().skip(scroll).take(visible) {
                let selected = vis_idx == mgr.selected;
                let row_y = area.y.saturating_add((vis_idx - scroll) as u16);
                hits.list_items
                    .push((Rect::new(area.x, row_y, area.width, 1), vis_idx));
                rows.push(render_jev_list_row(
                    field,
                    &mgr.jev.config,
                    selected,
                    text_w,
                    lang,
                ));
            }
        }
        KnowledgeTab::CodeMode => {
            let fields = mgr.codemode.filtered_fields(&mgr.search_query, lang);
            for (vis_idx, &field) in fields.iter().enumerate().skip(scroll).take(visible) {
                let selected = vis_idx == mgr.selected;
                let row_y = area.y.saturating_add((vis_idx - scroll) as u16);
                hits.list_items
                    .push((Rect::new(area.x, row_y, area.width, 1), vis_idx));
                rows.push(render_codemode_list_row(
                    field,
                    &mgr.codemode.config,
                    selected,
                    text_w,
                    lang,
                ));
            }
        }
    }

    frame.render_widget(
        Paragraph::new(rows),
        Rect::new(area.x, area.y, area.width.saturating_sub(1), area.height),
    );

    if total > visible && area.width >= 4 && area.height >= 2 {
        let bar_x = area.right().saturating_sub(1);
        let sb_rect = Rect::new(bar_x, area.y, 1, area.height);
        let highlighted = matches!(hover, HoverTarget::Scrollbar) && mgr.dragging_list_scrollbar
            || mgr.dragging_list_scrollbar;
        draw_scrollbar_styled(frame, sb_rect, total, visible, scroll, highlighted);
        hits.list_scrollbar = Rect::new(bar_x.saturating_sub(1), area.y, 2, area.height);
    }
}

fn render_skill_list_row(
    item: &SkillRowItem,
    selected: bool,
    text_w: u16,
    lang: crate::i18n::UiLang,
) -> Line<'static> {
    use crate::i18n::{is_en, t};
    let marker = if selected { "› " } else { "  " };
    let src_tag = if item.entry.is_sai_builtin() {
        t(lang, "内置", "built-in")
    } else if item.entry.source_tag() == "workspace" {
        t(lang, "项目", "project")
    } else {
        t(lang, "用户", "user")
    };
    let mark = if item.has_override { "*" } else { "" };
    let exp_name = if is_en(lang) {
        item.exposure.as_str()
    } else {
        item.exposure.label_zh()
    };
    let exp_badge = format!("{exp_name}{mark}");
    let suffix_w = UnicodeWidthStr::width(src_tag) as u16
        + UnicodeWidthStr::width(exp_badge.as_str()) as u16
        + 3;
    let avail_name = usize::from(text_w.saturating_sub(suffix_w + 3));
    let name = clip_head(&item.entry.name, avail_name.max(6));
    let name_w = UnicodeWidthStr::width(name.as_str()) as u16;
    let pad = text_w.saturating_sub(2 + name_w + suffix_w);

    let name_style = if selected {
        theme::accent_bold()
    } else if item.exposure.is_hidden() {
        theme::dim()
    } else {
        theme::text()
    };

    Line::from(vec![
        Span::styled(marker, name_style),
        Span::styled(name, name_style),
        Span::raw(" ".repeat(usize::from(pad))),
        Span::styled(src_tag, theme::faint()),
        Span::raw(" "),
        Span::styled(exp_badge, exposure_style(item.exposure)),
    ])
}

fn draw_footer_row(
    frame: &mut Frame,
    area: Rect,
    mgr: &KnowledgeManagerState,
    hover: &HoverTarget,
    toast: Option<(&str, bool)>,
    actions: &mut Vec<(Rect, KnowledgeManagerAction)>,
    lang: crate::i18n::UiLang,
) {
    use crate::i18n::{is_en, t};
    // 1. 内联删除二次确认条具有最高优先级
    if let Some((scope, target)) = &mgr.confirm_delete {
        let scope_lbl = if is_en(lang) {
            scope.label_en()
        } else {
            scope.label_zh()
        };
        let prefix = if is_en(lang) {
            format!(" Delete [{scope_lbl}] memory `{target}`? ")
        } else {
            format!(" 确认删除[{scope_lbl}]记忆 `{target}` ？ ")
        };
        let mut cur_x = area.x;
        let mut spans = vec![Span::styled(
            prefix.clone(),
            theme::warn().add_modifier(Modifier::BOLD),
        )];
        cur_x = cur_x.saturating_add(UnicodeWidthStr::width(prefix.as_str()) as u16);
        for (lbl, act) in [
            (
                t(lang, "[Enter/Y 确认删除]", "[Enter/Y Delete]"),
                KnowledgeManagerAction::ConfirmDeleteMemory,
            ),
            (
                t(lang, "[Esc/N 取消]", "[Esc/N Cancel]"),
                KnowledgeManagerAction::CancelDeleteMemory,
            ),
        ] {
            let w = UnicodeWidthStr::width(lbl) as u16;
            if cur_x.saturating_add(w) <= area.right() {
                actions.push((Rect::new(cur_x, area.y, w, 1), act));
            }
            spans.push(Span::styled(lbl, chip_style(false, hover, act)));
            spans.push(Span::raw(" "));
            cur_x = cur_x.saturating_add(w + 1);
        }
        frame.render_widget(Paragraph::new(Line::from(spans)), area);
        return;
    }

    // 2. 短暂 Toast 反馈
    if let Some((msg, is_err)) = toast {
        let style = if is_err {
            theme::error()
        } else {
            theme::good()
        };
        let clipped = linebreak::clip(msg, area.width.saturating_sub(2));
        frame.render_widget(
            Paragraph::new(Line::styled(format!(" {clipped}"), style)),
            area,
        );
        return;
    }

    // 3. 常规快捷键提示
    let hint = if mgr.editor.is_some() {
        t(
            lang,
            " Tab 切字段 · Ctrl+T 切项目/全局 · Ctrl+S 保存记忆 · Esc 取消返回 ",
            " Tab Field · Ctrl+T Scope · Ctrl+S Save · Esc Cancel ",
        )
    } else if mgr.jev.editor.is_some() || mgr.codemode.editor.is_some() {
        t(
            lang,
            " Enter/Ctrl+S 校验并保存 · Esc 取消返回 ",
            " Enter/Ctrl+S Save · Esc Cancel ",
        )
    } else {
        match mgr.tab {
            KnowledgeTab::Skills => t(
                lang,
                " ↑↓ 选择 · Space/1-4 切暴露档 · 0 重置 · b/x 切内置/外部默认 · / 筛选 · j/k 滚预览 · Tab 切标签 · q/Esc 返回 ",
                " ↑↓ Select · Space/1-4 Exposure · 0 Reset · b/x Defaults · / Filter · j/k Scroll · Tab Tabs · q/Esc Back ",
            ),
            KnowledgeTab::Memory => t(
                lang,
                " ↑↓ 选择 · 1/2/3 切作用域 · n 新建 · e 编辑 · d 删除 · a 自动提炼 · / 检索 · y 复制路径 · Tab 切标签 · q/Esc 返回 ",
                " ↑↓ Select · 1/2/3 Scope · n New · e Edit · d Delete · a Distill · / Search · y Copy Path · Tab Tabs · q/Esc Back ",
            ),
            KnowledgeTab::Jev | KnowledgeTab::CodeMode => t(
                lang,
                " ↑↓ 选择 · Space/Enter 切换或编辑 · ←→ 步进微调 · 0 恢复默认 · / 筛选 · j/k 滚预览 · Tab 切标签 · q/Esc 返回 ",
                " ↑↓ Select · Space/Enter Edit · ←→ Step · 0 Reset · / Filter · j/k Scroll · Tab Tabs · q/Esc Back ",
            ),
        }
    };
    let clipped = linebreak::clip(hint, area.width);
    frame.render_widget(Paragraph::new(Line::styled(clipped, theme::dim())), area);
}

pub(super) fn chip_style(
    active: bool,
    hover: &HoverTarget,
    action: KnowledgeManagerAction,
) -> Style {
    let p = theme::palette();
    let hovered = matches!(hover, HoverTarget::KnowledgeAction(a) if *a == action);
    if active {
        Style::new()
            .fg(p.background)
            .bg(p.accent)
            .add_modifier(Modifier::BOLD)
    } else if hovered {
        theme::accent_bold()
    } else {
        theme::dim()
    }
}

fn exposure_style(exp: SkillExposure) -> Style {
    match exp {
        SkillExposure::Index => theme::good(),
        SkillExposure::NameOnly => theme::accent(),
        SkillExposure::JevRoute => theme::warn(),
        SkillExposure::Hidden => theme::dim(),
    }
}

pub(super) fn clip_head(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let head: String = s.chars().take(max_chars.saturating_sub(1)).collect();
        format!("{head}…")
    }
}

pub(super) fn clip_tail(s: &str, max_chars: usize) -> String {
    let count = s.chars().count();
    if count <= max_chars {
        s.to_string()
    } else {
        let skip = count.saturating_sub(max_chars.saturating_sub(1));
        let tail: String = s.chars().skip(skip).collect();
        format!("…{tail}")
    }
}
