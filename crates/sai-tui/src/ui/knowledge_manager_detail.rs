//! 【界面层】【知识管理右侧预览与内联编辑器】承载 Skills / Memory 离屏视图的右侧详情区：
//! 1. 复用 Markdown 语法着色缓存与可拖拽竖向滚动条渲染 `SKILL.md` 及 `memories/*.md` 正文；
//! 2. 渲染 Skills 4 态暴露档位快捷切换条（支持键盘 `1-4`/`0` 与鼠标点击）；
//! 3. 渲染 Memory 内联新建/编辑双字段表单（名称 + Markdown 正文）与精确硬件光标定位。
//!

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Paragraph};
use unicode_width::UnicodeWidthStr;

use crate::app::knowledge_manager::{
    KnowledgeManagerState, KnowledgeTab, MemoryEditorState, SkillRowItem,
};
use crate::kernel::tools::memory_scope::MemoryScope;
use crate::kernel::tools::skill_policy::SkillExposure;
use crate::term_image::{self, ImagePlacement};
use crate::theme;

use super::HoverTarget;
use super::codemode_config_panel::draw_codemode_field_action_bar;
use super::jev_config_panel::draw_jev_field_action_bar;
use super::web_config_panel::draw_web_field_action_bar;
use super::knowledge_manager::{chip_style, clip_tail};
use super::overlay_hits::{KnowledgeManagerAction, KnowledgeManagerHits};
use super::prompt_viewer_doc::md_line_to_ratatui_line;
use super::pulse_line::draw_scrollbar_styled;

/// 【界面层】【绘制右侧 Markdown 预览面板】渲染元信息行、Skills 4 态暴露切换条、
/// 已着色 Markdown 正文以及右侧可点击/拖拽竖向滚动条。
///
/// 参数:
/// - `frame`: ratatui 渲染帧
/// - `area`: 右侧详情区矩形
/// - `mgr`: 当前知识与能力管理状态
/// - `hover`: 当前鼠标悬停目标
/// - `hits`: 输出本帧鼠标热区与滚动元数据
///
/// 返回:
/// - 可见原生公式/Mermaid/SVG 图像放置列表
pub(super) fn draw_preview_pane(
    frame: &mut Frame,
    area: Rect,
    mgr: &KnowledgeManagerState,
    hover: &HoverTarget,
    hits: &mut KnowledgeManagerHits,
    lang: crate::i18n::UiLang,
) -> Vec<ImagePlacement> {
    use crate::i18n::t;
    if area.width < 10 || area.height < 4 {
        return Vec::new();
    }
    let meta_row_1 = Rect::new(area.x + 1, area.y, area.width.saturating_sub(2), 1);
    let meta_row_2 = Rect::new(area.x + 1, area.y + 1, area.width.saturating_sub(2), 1);
    let sep_row = Rect::new(area.x + 1, area.y + 2, area.width.saturating_sub(2), 1);
    let body_area = Rect::new(
        area.x + 1,
        area.y + 3,
        area.width.saturating_sub(2),
        area.height.saturating_sub(3),
    );

    // 1. 顶部元信息与快捷操作行
    match mgr.tab {
        KnowledgeTab::Skills => {
            if let Some(item) = mgr.selected_skill() {
                let loc = clip_tail(
                    &item.entry.location_display(),
                    usize::from(meta_row_1.width.saturating_sub(24)),
                );
                frame.render_widget(
                    Paragraph::new(Line::from(vec![
                        Span::styled(
                            item.entry.name.clone(),
                            theme::text().add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(format!("  [{}]  ", item.entry.source_tag()), theme::dim()),
                        Span::styled(loc, theme::faint()),
                    ])),
                    meta_row_1,
                );
                draw_skill_exposure_bar(frame, meta_row_2, item, hover, &mut hits.actions, lang);
            } else {
                frame.render_widget(
                    Paragraph::new(Line::styled(
                        t(lang, "未选中技能", "No skill selected"),
                        theme::dim(),
                    )),
                    meta_row_1,
                );
            }
        }
        KnowledgeTab::Memory => {
            if let Some(item) = mgr.selected_memory() {
                let en = crate::i18n::is_en(lang);
                let scope_tag = if en {
                    format!("[{}] ", item.summary.scope.label_en())
                } else {
                    format!("[{}] ", item.summary.scope.label_zh())
                };
                let scope_style = match item.summary.scope {
                    MemoryScope::Project => theme::accent_bold(),
                    MemoryScope::Global => theme::good(),
                };
                let proj_suffix = item
                    .summary
                    .project_label
                    .as_deref()
                    .map(|p| format!(" ({p})"))
                    .unwrap_or_default();
                frame.render_widget(
                    Paragraph::new(Line::from(vec![
                        Span::styled(scope_tag, scope_style),
                        Span::styled(
                            item.summary.name.clone(),
                            theme::text().add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(
                            format!(
                                "{proj_suffix}  {} · {} B",
                                item.summary.updated_at, item.size_bytes
                            ),
                            theme::dim(),
                        ),
                    ])),
                    meta_row_1,
                );
                let path_s = clip_tail(
                    &item.summary.path.display().to_string(),
                    usize::from(meta_row_2.width),
                );
                frame.render_widget(
                    Paragraph::new(Line::styled(path_s, theme::faint())),
                    meta_row_2,
                );
            } else {
                frame.render_widget(
                    Paragraph::new(Line::styled(
                        t(lang, "未选中跨会话记忆", "No memory selected"),
                        theme::dim(),
                    )),
                    meta_row_1,
                );
            }
        }
        KnowledgeTab::Jev => {
            if let Some(field) = mgr.selected_jev_field() {
                frame.render_widget(
                    Paragraph::new(Line::from(vec![
                        Span::styled(
                            field.label_styled(lang).to_string(),
                            theme::text().add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(format!("  [{}]  ", field.json_path()), theme::dim()),
                        Span::styled(
                            field.short_value_styled(&mgr.jev.config, lang),
                            theme::accent(),
                        ),
                    ])),
                    meta_row_1,
                );
                draw_jev_field_action_bar(
                    frame,
                    meta_row_2,
                    field,
                    &mgr.jev.config,
                    hover,
                    &mut hits.actions,
                    lang,
                );
            } else {
                frame.render_widget(
                    Paragraph::new(Line::styled(
                        t(lang, "未选中 Jev 配置项", "No Jev setting selected"),
                        theme::dim(),
                    )),
                    meta_row_1,
                );
            }
        }
        KnowledgeTab::CodeMode => {
            if let Some(field) = mgr.selected_codemode_field(lang) {
                frame.render_widget(
                    Paragraph::new(Line::from(vec![
                        Span::styled(
                            field.label_styled(lang).to_string(),
                            theme::text().add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(format!("  [{}]  ", field.json_path()), theme::dim()),
                        Span::styled(
                            field.short_value_styled(&mgr.codemode.config, lang),
                            theme::accent(),
                        ),
                    ])),
                    meta_row_1,
                );
                draw_codemode_field_action_bar(
                    frame,
                    meta_row_2,
                    field,
                    &mgr.codemode.config,
                    hover,
                    &mut hits.actions,
                    lang,
                );
            } else {
                frame.render_widget(
                    Paragraph::new(Line::styled(
                        t(
                            lang,
                            "未选中 Code Mode 配置项",
                            "No Code Mode setting selected",
                        ),
                        theme::dim(),
                    )),
                    meta_row_1,
                );
            }
        }
        KnowledgeTab::Web => {
            if let Some(field) = mgr.selected_web_field(lang) {
                frame.render_widget(
                    Paragraph::new(Line::from(vec![
                        Span::styled(
                            field.label_styled(lang).to_string(),
                            theme::text().add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(format!("  [{}]  ", field.json_path()), theme::dim()),
                        Span::styled(
                            field.short_value_styled(&mgr.web.config, lang),
                            theme::accent(),
                        ),
                    ])),
                    meta_row_1,
                );
                draw_web_field_action_bar(
                    frame,
                    meta_row_2,
                    field,
                    &mgr.web.config,
                    hover,
                    &mut hits.actions,
                    lang,
                );
            } else {
                frame.render_widget(
                    Paragraph::new(Line::styled(
                        t(lang, "未选中 Web 配置项", "No web setting selected"),
                        theme::dim(),
                    )),
                    meta_row_1,
                );
            }
        }
    }

    frame.render_widget(
        Paragraph::new(Line::styled(
            "─".repeat(usize::from(sep_row.width)),
            theme::faint(),
        )),
        sep_row,
    );

    // 2. 正文区：复用已缓存的 Markdown + 代码着色行，O(visible_rows) 零重算切片绘制
    let text_w = body_area.width.saturating_sub(2).max(16);
    let text_area = Rect::new(body_area.x, body_area.y, text_w, body_area.height);
    let total_lines = mgr.cached_doc.lines.len();
    let visible_rows = usize::from(text_area.height);
    let max_scroll = total_lines.saturating_sub(visible_rows);
    let scroll = mgr.preview_scroll.min(max_scroll);

    let mut rendered: Vec<Line<'static>> = Vec::with_capacity(visible_rows);
    for (idx, md_line) in mgr
        .cached_doc
        .lines
        .iter()
        .enumerate()
        .skip(scroll)
        .take(visible_rows)
    {
        let plain = mgr
            .cached_doc
            .plain_lines
            .get(idx)
            .map(String::as_str)
            .unwrap_or("");
        rendered.push(md_line_to_ratatui_line(md_line, plain, "", false));
    }
    // 2.5 收集当前视口内可见的原生公式/Mermaid/SVG 图形放置并清除对应半块占位像素
    let allow_native = term_image::detect_protocol().uses_native_graphics();
    let image_placements = super::zorder::collect_body_image_placements(
        &mgr.cached_doc.images,
        &mut rendered,
        text_area,
        text_w,
        scroll,
        visible_rows,
        None,
        allow_native,
    );
    frame.render_widget(Paragraph::new(rendered), text_area);

    // 3. 右侧常驻可点击与拖拽竖向滚动条（注意 draw_scrollbar_styled 参数顺序为 total, visible, scroll）
    hits.preview_area = body_area;
    hits.preview_visible_rows = visible_rows.max(1);
    hits.preview_max_scroll = max_scroll;
    hits.preview_text_width = text_w;
    if total_lines > visible_rows && body_area.width >= 4 && body_area.height >= 2 {
        let bar_x = body_area.right().saturating_sub(1);
        let highlighted = matches!(hover, HoverTarget::Scrollbar) || mgr.dragging_scrollbar;
        let sb_rect = Rect::new(bar_x, body_area.y, 1, body_area.height);
        draw_scrollbar_styled(
            frame,
            sb_rect,
            total_lines,
            visible_rows,
            scroll,
            highlighted,
        );
        hits.preview_scrollbar =
            Rect::new(bar_x.saturating_sub(1), body_area.y, 2, body_area.height);
    }
    image_placements
}

fn draw_skill_exposure_bar(
    frame: &mut Frame,
    area: Rect,
    item: &SkillRowItem,
    hover: &HoverTarget,
    actions: &mut Vec<(Rect, KnowledgeManagerAction)>,
    lang: crate::i18n::UiLang,
) {
    use crate::i18n::t;
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut cur_x = area.x;
    let label = t(lang, "暴露档: ", "Exposure: ");
    spans.push(Span::styled(label, theme::dim()));
    cur_x = cur_x.saturating_add(UnicodeWidthStr::width(label) as u16);

    let choices = [
        (t(lang, "1 索引", "1 Index"), SkillExposure::Index),
        (t(lang, "2 仅名", "2 Name"), SkillExposure::NameOnly),
        (t(lang, "3 Jev路由", "3 Jev"), SkillExposure::JevRoute),
        (t(lang, "4 隐藏", "4 Hidden"), SkillExposure::Hidden),
    ];
    for (text, exp) in choices {
        let pill = format!("[{text}]");
        let w = UnicodeWidthStr::width(pill.as_str()) as u16;
        if cur_x.saturating_add(w) > area.right() {
            break;
        }
        let act = KnowledgeManagerAction::SetSkillExposure(exp);
        let active = item.exposure == exp;
        actions.push((Rect::new(cur_x, area.y, w, 1), act));
        spans.push(Span::styled(pill, chip_style(active, hover, act)));
        spans.push(Span::raw(" "));
        cur_x = cur_x.saturating_add(w + 1);
    }

    if item.has_override {
        let reset_pill = t(lang, "[0 重置默认]", "[0 Reset]");
        let w = UnicodeWidthStr::width(reset_pill) as u16;
        if cur_x.saturating_add(w) <= area.right() {
            let act = KnowledgeManagerAction::ResetSkillExposure;
            actions.push((Rect::new(cur_x, area.y, w, 1), act));
            spans.push(Span::styled(reset_pill, chip_style(false, hover, act)));
        }
    }

    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

/// 【界面层】【绘制 Memory 内联编辑表单】支持名称与 Markdown 多行正文双栏编辑、鼠标聚焦与精准光标返回。
///
/// 参数:
/// - `frame`: ratatui 渲染帧
/// - `area`: 右侧详情区矩形
/// - `ed`: 当前记忆表单编辑状态
/// - `hover`: 当前鼠标悬停目标
/// - `actions`: 输出保存/取消/聚焦按钮热区
///
/// 返回:
/// - 应设置的终端硬件光标坐标
pub(super) fn draw_memory_editor_pane(
    frame: &mut Frame,
    area: Rect,
    ed: &MemoryEditorState,
    hover: &HoverTarget,
    actions: &mut Vec<(Rect, KnowledgeManagerAction)>,
    lang: crate::i18n::UiLang,
) -> Option<(u16, u16)> {
    use crate::i18n::t;
    if area.width < 16 || area.height < 8 {
        return None;
    }
    let title_row = Rect::new(area.x + 1, area.y, area.width.saturating_sub(2), 1);
    let name_box = Rect::new(area.x + 1, area.y + 1, area.width.saturating_sub(2), 3);
    let body_box = Rect::new(
        area.x + 1,
        area.y + 4,
        area.width.saturating_sub(2),
        area.height.saturating_sub(4),
    );

    // 1. 表单标题、作用域切换芯片与保存/取消按钮
    let en = crate::i18n::is_en(lang);
    let title_text = if ed.creating {
        t(lang, "新建跨会话记忆", "New Memory")
    } else {
        t(lang, "编辑跨会话记忆", "Edit Memory")
    };
    let scope_chip = if en {
        format!("[Scope:{} Ctrl+T]", ed.scope.label_en())
    } else {
        format!("[作用域:{} Ctrl+T]", ed.scope.label_zh())
    };
    let mut header_spans = vec![Span::styled(title_text, theme::accent_bold())];
    let btns: [(&str, KnowledgeManagerAction, bool); 3] = [
        (
            scope_chip.as_str(),
            KnowledgeManagerAction::ToggleMemoryEditorScope,
            true,
        ),
        (
            t(lang, "[保存 Ctrl+S]", "[Save Ctrl+S]"),
            KnowledgeManagerAction::SaveMemory,
            false,
        ),
        (
            t(lang, "[取消 Esc]", "[Cancel Esc]"),
            KnowledgeManagerAction::CancelEditor,
            false,
        ),
    ];
    let btns_w: u16 = btns
        .iter()
        .map(|(l, _, _)| UnicodeWidthStr::width(*l) as u16 + 1)
        .sum();
    let title_w = UnicodeWidthStr::width(title_text) as u16;
    if title_row.width > title_w + btns_w + 1 {
        let gap = title_row.width.saturating_sub(title_w + btns_w);
        header_spans.push(Span::raw(" ".repeat(usize::from(gap))));
        let mut bx = title_row.right().saturating_sub(btns_w);
        for (lbl, act, active) in btns {
            let w = UnicodeWidthStr::width(lbl) as u16;
            actions.push((Rect::new(bx, title_row.y, w, 1), act));
            header_spans.push(Span::styled(
                lbl.to_string(),
                chip_style(active, hover, act),
            ));
            header_spans.push(Span::raw(" "));
            bx = bx.saturating_add(w + 1);
        }
    }
    frame.render_widget(Paragraph::new(Line::from(header_spans)), title_row);

    // 2. 名称输入框（同色系细圆角边框）
    let name_border = if !ed.focus_body {
        theme::accent()
    } else {
        theme::faint()
    };
    actions.push((
        name_box,
        KnowledgeManagerAction::FocusEditorField { body: false },
    ));
    let name_block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(name_border)
        .title(Span::styled(
            t(lang, " 名称 (slug) ", " Name (slug) "),
            name_border,
        ));
    let name_inner = name_block.inner(name_box);
    frame.render_widget(name_block, name_box);
    frame.render_widget(
        Paragraph::new(Line::styled(ed.name.text().to_string(), theme::text())),
        name_inner,
    );

    // 3. Markdown 正文多行输入框
    let body_border = if ed.focus_body {
        theme::accent()
    } else {
        theme::faint()
    };
    actions.push((
        body_box,
        KnowledgeManagerAction::FocusEditorField { body: true },
    ));
    let body_block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(body_border)
        .title(Span::styled(
            t(
                lang,
                " 正文 (Markdown · Tab 切字段 · Ctrl+S 保存) ",
                " Content (Markdown · Tab Field · Ctrl+S Save) ",
            ),
            body_border,
        ));
    let body_inner = body_block.inner(body_box);
    frame.render_widget(body_block, body_box);

    let body_w = body_inner.width.max(1);
    let body_raw = ed.body.text();
    let vlines = ed.body.visual_lines(body_w);
    let (cur_row, cur_col) = ed.body.cursor_visual(body_w);
    let vis_h = usize::from(body_inner.height.max(1));
    let scroll_y = cur_row.saturating_sub(vis_h.saturating_sub(1));
    let shown: Vec<Line<'static>> = vlines
        .iter()
        .skip(scroll_y)
        .take(vis_h)
        .map(|vl| {
            let slice = body_raw.get(vl.start..vl.end).unwrap_or("");
            Line::styled(slice.to_string(), theme::text())
        })
        .collect();
    frame.render_widget(Paragraph::new(shown), body_inner);

    // 4. 精确计算硬件光标坐标
    if !ed.focus_body {
        let (_, col) = ed.name.cursor_visual(name_inner.width.max(1));
        Some((
            name_inner
                .x
                .saturating_add(col)
                .min(name_inner.right().saturating_sub(1)),
            name_inner.y,
        ))
    } else {
        let rel_row = cur_row.saturating_sub(scroll_y) as u16;
        Some((
            body_inner
                .x
                .saturating_add(cur_col)
                .min(body_inner.right().saturating_sub(1)),
            body_inner
                .y
                .saturating_add(rel_row)
                .min(body_inner.bottom().saturating_sub(1)),
        ))
    }
}
