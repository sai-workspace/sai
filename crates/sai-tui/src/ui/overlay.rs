//! 模态选择器（模型/思考等级/模式/历史会话/主题/状态/队列/帮助）状态与渲染模块。

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Paragraph};
use unicode_width::UnicodeWidthStr;

use super::HoverTarget;
pub use super::format::{
    format_relative_time, format_relative_time_styled, parse_timestamp_secs, same_directory,
    shorten_path_left,
};
pub use super::overlay_drawers::draw_completion_menu;
use super::overlay_hits::{OverlayFooterAction, PickerHits, build_right_hint_line};
use super::overlay_resume::draw_resume_picker;
pub use super::permission_drawer::{draw_permission_drawer, permission_drawer_height};
use crate::linebreak;
use crate::theme;

#[derive(Debug, Clone)]
pub struct PickerItem {
    pub id: String,
    pub label: String,
    pub detail: String,
    /// 右侧附加元信息（如最近时间 `3分钟前`）
    pub meta: String,
    /// 是否属于当前工作目录（供 `/resume` 筛选与徽标展示）
    pub same_cwd: bool,
    pub active: bool,
}

impl PickerItem {
    /// 【模型选择】【解析前缀】从当前模型标识返回有效供应商，忽略缺少前缀或模型名的条目。
    fn model_provider(&self) -> Option<&str> {
        let (provider, model) = self.id.split_once('/')?;
        (!provider.trim().is_empty() && !model.trim().is_empty()).then_some(provider)
    }

    pub fn simple(
        id: impl Into<String>,
        label: impl Into<String>,
        detail: impl Into<String>,
        active: bool,
    ) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            detail: detail.into(),
            meta: String::new(),
            same_cwd: false,
            active,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PickerKind {
    Model,
    Effort,
    Mode,
    /// 切入 YOLO 全自动免审批模式前的安全二次确认弹窗
    YoloConfirm,
    Quit,
    AcpBackend,
    Queue,
    ToolLabels,
    ThoughtDisplay,
    TodosDisplay,
    TitleConfig,
    TitleModel,
    Wechat,
    Resume,
    /// 会话管理面板（列表切换 + 删除历史会话）
    Sessions,
    UserMessages,
    InputHistory,
    Theme,
    Status,
    Help,
}

impl PickerKind {
    /// 【终端】【选择器】根据当前类型返回是否允许键入、粘贴或删除筛选词。
    pub(crate) fn searchable(self) -> bool {
        !matches!(
            self,
            Self::Help
                | Self::Status
                | Self::Queue
                | Self::ToolLabels
                | Self::ThoughtDisplay
                | Self::TodosDisplay
                | Self::TitleConfig
                | Self::Wechat
                | Self::Quit
                | Self::YoloConfirm
        )
    }

    /// 【终端】【选择器】判断当前类型是否使用会话选择面板（恢复历史会话或会话管理）。
    ///
    /// 返回:
    /// - 当前选择器为 `Resume` 或 `Sessions` 时返回 `true`
    pub(crate) fn is_session_picker(self) -> bool {
        matches!(self, Self::Resume | Self::Sessions)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResumeScope {
    CurrentDir,
    All,
}

#[derive(Debug, Clone)]
pub struct PickerState {
    pub kind: PickerKind,
    pub title: String,
    pub query: String,
    pub items: Vec<PickerItem>,
    pub selected: usize,
    pub scope: ResumeScope,
    pub current_cwd: String,
    pub refreshing_models: bool,
    /// 待二次确认删除的会话 ID（为空表示未进入删除确认态）
    pub pending_delete: Option<String>,
    /// 【TUI 会话管理】【批量删除】等待确认删除的会话 ID。
    pub pending_delete_many: Vec<String>,
    /// 【TUI 会话管理】【多选】已勾选的冷历史会话 ID。
    pub selected_session_ids: std::collections::HashSet<String>,
    /// 【TUI 会话管理】【复选框】按下时记录目标行，松开后确认勾选。
    pub session_selection_armed: Option<usize>,
    /// 【TUI 会话管理】【删除校验】当前允许删除的冷历史会话 ID。
    pub deletable_session_ids: std::collections::HashSet<String>,
}

impl PickerState {
    pub fn new(
        kind: PickerKind,
        title: impl Into<String>,
        items: Vec<PickerItem>,
        selected: usize,
    ) -> Self {
        Self {
            kind,
            title: title.into(),
            query: String::new(),
            items,
            selected,
            scope: ResumeScope::All,
            current_cwd: String::new(),
            refreshing_models: false,
            pending_delete: None,
            pending_delete_many: Vec::new(),
            selected_session_ids: std::collections::HashSet::new(),
            session_selection_armed: None,
            deletable_session_ids: std::collections::HashSet::new(),
        }
    }

    /// 判断选择器是否正在等待会话删除确认。
    ///
    /// 参数:
    /// - 无。
    ///
    /// 返回:
    /// - 存在单条或批量删除确认时返回 true。
    pub fn delete_confirmation_open(&self) -> bool {
        self.pending_delete.is_some() || !self.pending_delete_many.is_empty()
    }

    /// 【终端搜索】【选择器】无参数，返回范围内按匹配程度排列的原始下标和条目引用。
    pub fn filtered(&self) -> Vec<(usize, &PickerItem)> {
        let local = self.kind.is_session_picker() && self.scope == ResumeScope::CurrentDir;
        let candidates = self
            .items
            .iter()
            .enumerate()
            .filter(|(_, item)| !local || item.same_cwd);
        // 【终端搜索】【历史隔离】历史下标和恢复用原文不是可检索字段
        if self.kind == PickerKind::InputHistory {
            crate::fuzzy::ranked(&self.query, candidates, |(_, item)| [item.label.as_str()])
        } else {
            crate::fuzzy::ranked(&self.query, candidates, |(_, item)| {
                [&item.label, &item.detail, &item.id, &item.meta]
            })
        }
    }

    pub fn current_dir_count(&self) -> usize {
        self.items.iter().filter(|i| i.same_cwd).count()
    }

    /// 【模型选择】【分组导航】按 forward 方向循环定位供应商或其渠道（source），只更新筛选视图中的高亮。
    pub(crate) fn jump_model_group(&mut self, source: bool, forward: bool) {
        let visible = self.filtered();
        let Some((_, current)) = visible.get(self.selected) else {
            return;
        };
        let Some(provider) = current.model_provider() else {
            return;
        };
        // 1. 【模型选择】【收集首行】外部后端可能交错返回多个供应商，按首次出现顺序去重
        let mut seen = std::collections::HashSet::new();
        let mut groups = Vec::new();
        for (index, (_, item)) in visible.iter().enumerate() {
            let Some(id) = item.model_provider() else {
                continue;
            };
            if source && provider != id {
                continue;
            }
            // 【模型选择】【默认渠道】空 meta 表示直连模型，与具名渠道一起循环
            let group = if source { item.meta.as_str() } else { id };
            if seen.insert(group) {
                groups.push((group, index));
            }
        }
        // 2. 【模型选择】【循环定位】仅有一组时保留当前行
        let key = if source {
            current.meta.as_str()
        } else {
            provider
        };
        if groups.len() > 1
            && let Some(pos) = groups.iter().position(|&(id, _)| id == key)
        {
            let offset = if forward { 1 } else { groups.len() - 1 };
            self.selected = groups[(pos + offset) % groups.len()].1;
        }
    }

    pub fn toggle_scope(&mut self) {
        if !self.kind.is_session_picker() {
            return;
        }
        self.scope = match self.scope {
            ResumeScope::CurrentDir => ResumeScope::All,
            ResumeScope::All => ResumeScope::CurrentDir,
        };
        self.selected = 0;
    }

    pub fn move_up(&mut self) {
        let len = self.filtered().len();
        if len == 0 {
            return;
        }
        self.selected = if self.selected == 0 {
            len - 1
        } else {
            self.selected - 1
        };
    }

    pub fn move_down(&mut self) {
        let len = self.filtered().len();
        if len == 0 {
            return;
        }
        self.selected = (self.selected + 1) % len;
    }

    pub fn page_up(&mut self, step: usize) {
        let len = self.filtered().len();
        if len == 0 {
            return;
        }
        self.selected = self.selected.saturating_sub(step);
    }

    pub fn page_down(&mut self, step: usize) {
        let len = self.filtered().len();
        if len == 0 {
            return;
        }
        self.selected = (self.selected + step).min(len - 1);
    }

    pub fn selected_item(&self) -> Option<&PickerItem> {
        let list = self.filtered();
        list.get(self.selected)
            .or_else(|| list.first())
            .map(|(_, item)| *item)
    }
}

/// 【模型选择】【居中滚动】根据选中序号 selected、候选总数 total 和可见行数 visible 返回首行序号。
pub(super) fn centered_start(selected: usize, total: usize, visible: usize) -> usize {
    selected
        .saturating_sub(visible / 2)
        .min(total.saturating_sub(visible))
}

pub fn draw_picker(
    frame: &mut Frame,
    area: Rect,
    picker: &PickerState,
    hover: &HoverTarget,
    lang: crate::i18n::UiLang,
) -> (PickerHits, Option<(u16, u16)>) {
    use crate::i18n::t;
    if picker.kind.is_session_picker() {
        return draw_resume_picker(frame, area, picker, hover, lang);
    }

    let max_w = area.width.max(1);
    let width_limit = if picker.kind == PickerKind::Model {
        80
    } else {
        82
    };
    let w = area
        .width
        .saturating_sub(6)
        .clamp(36.min(max_w), width_limit.min(max_w));
    let filtered = picker.filtered();
    let body_rows = filtered.len().clamp(3, 14) as u16;
    let max_h = area.height.max(1);
    let chrome = if picker.kind == PickerKind::Model {
        4
    } else {
        5
    };
    let h = (body_rows + chrome)
        .min(area.height.saturating_sub(4).max(1))
        .max(7.min(max_h))
        .min(max_h);
    let x = area.x + (area.width.saturating_sub(w)) / 2;
    let y = area.y + (area.height.saturating_sub(h)) / 2;
    let popup = Rect::new(x, y, w, h);
    let mut hits = PickerHits {
        popup,
        ..PickerHits::default()
    };

    let p = theme::palette();
    frame.render_widget(Clear, popup);
    let mut title_line = Line::from(Span::styled(
        format!(" {} ", picker.title),
        theme::accent_bold(),
    ));
    let updating = t(lang, "· 刷新中 ", "· Refreshing ");
    if picker.refreshing_models
        && !picker.items.is_empty()
        && title_line.width() + updating.width() + 12 < usize::from(w)
    {
        title_line.push_span(Span::styled(updating, theme::dim()));
    }
    let bottom_y = popup.bottom().saturating_sub(1);
    let (hint_line, footer_actions) = if picker.kind == PickerKind::Help {
        build_right_hint_line(
            popup,
            bottom_y,
            &[
                (t(lang, "↑↓/滚轮 浏览 · ", "↑↓/Wheel Scroll · "), None),
                (
                    t(lang, "Esc/点外部 关闭", "Esc/Outside Close"),
                    Some(OverlayFooterAction::Close),
                ),
            ],
            hover,
        )
    } else if picker.kind == PickerKind::Model {
        build_right_hint_line(
            popup,
            bottom_y,
            &[
                (t(lang, "Tab 供应商 · ", "Tab Provider · "), None),
                (t(lang, "Shift+↑↓ 渠道 · ", "Shift+↑↓ Source · "), None),
                (
                    t(lang, "Enter 确认", "Enter Confirm"),
                    Some(OverlayFooterAction::Confirm),
                ),
                (" · ", None),
                ("Esc", Some(OverlayFooterAction::Close)),
            ],
            hover,
        )
    } else if picker.kind == PickerKind::AcpBackend {
        build_right_hint_line(
            popup,
            bottom_y,
            &[
                (t(lang, "Tab 配置 · ", "Tab Edit · "), None),
                (
                    t(lang, "Enter 切换", "Enter Switch"),
                    Some(OverlayFooterAction::Confirm),
                ),
                (" · ", None),
                ("Esc", Some(OverlayFooterAction::Close)),
            ],
            hover,
        )
    } else {
        build_right_hint_line(
            popup,
            bottom_y,
            &[
                (t(lang, "↑↓/点击 选择 · ", "↑↓/Click Select · "), None),
                (
                    t(lang, "Enter 确认", "Enter Confirm"),
                    Some(OverlayFooterAction::Confirm),
                ),
                (" · ", None),
                (
                    t(lang, "Esc/点外部 关闭", "Esc/Outside Close"),
                    Some(OverlayFooterAction::Close),
                ),
            ],
            hover,
        )
    };
    hits.footer_actions = footer_actions;
    let mut block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(theme::accent())
        .title_top(title_line)
        .title_bottom(hint_line)
        .style(Style::new().bg(p.panel_bg).fg(p.text));
    if filtered.len() > 3 && picker.kind != PickerKind::Help {
        let pos = format!(
            " {}/{} ",
            picker.selected.min(filtered.len().saturating_sub(1)) + 1,
            filtered.len()
        );
        block = block.title_top(Line::styled(pos, theme::dim()).right_aligned());
    }
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    if inner.height < 2 {
        return (hits, None);
    }

    let mut cursor_pos = None;
    let list_area = if picker.kind.searchable() {
        let query_budget = inner.width.saturating_sub(4).max(1);
        let visible_query = crate::ui::format::shorten_path_left(&picker.query, query_budget);
        let search_line = if picker.query.is_empty() {
            Line::from(vec![
                Span::styled(" ❯ ", theme::accent()),
                Span::styled(
                    t(
                        lang,
                        "模糊筛选 · 空格分词 · !排除",
                        "Fuzzy filter · space for AND · !exclude",
                    ),
                    theme::faint(),
                ),
            ])
        } else {
            Line::from(vec![
                Span::styled(" ❯ ", theme::accent()),
                Span::styled(visible_query.clone(), theme::text()),
            ])
        };
        frame.render_widget(
            Paragraph::new(search_line),
            Rect::new(inner.x, inner.y, inner.width, 1),
        );
        // 带搜索输入栏的模态选择器回传硬件光标，由统一模态栈写入并供图片清理后归位
        let q_w = u16::try_from(visible_query.width()).unwrap_or(0);
        let cx = inner
            .x
            .saturating_add(3)
            .saturating_add(q_w)
            .min(inner.right().saturating_sub(1));
        cursor_pos = Some((cx, inner.y));
        frame.render_widget(
            Paragraph::new(Line::styled(
                "─".repeat(usize::from(inner.width)),
                theme::faint(),
            )),
            Rect::new(inner.x, inner.y + 1, inner.width, 1),
        );
        Rect::new(
            inner.x,
            inner.y + 2,
            inner.width,
            inner.height.saturating_sub(2),
        )
    } else {
        inner
    };

    let visible = usize::from(list_area.height);
    if visible == 0 {
        return (hits, cursor_pos);
    }
    let sel = picker.selected.min(filtered.len().saturating_sub(1));
    let start = if picker.kind == PickerKind::Model {
        centered_start(sel, filtered.len(), visible)
    } else {
        (sel + 1).saturating_sub(visible)
    };
    let max_w = usize::from(list_area.width);

    // 1. 【模型选择】【分组列宽】服务商列最多占终端可用宽度的三分之一
    let provider_width = if picker.kind == PickerKind::Model {
        filtered
            .iter()
            .filter(|(_, item)| item.id.contains('/'))
            .map(|(_, item)| item.detail.width())
            .max()
            .unwrap_or(0)
            .min(max_w / 3)
    } else {
        0
    };
    let mut lines = Vec::new();
    if filtered.is_empty() {
        let empty = if picker.kind == PickerKind::Model && picker.items.is_empty() {
            if picker.refreshing_models {
                t(lang, "  正在获取模型…", "  Loading models…")
            } else {
                t(
                    lang,
                    "  暂无可用模型，请检查 /connect",
                    "  No models available. Check /connect",
                )
            }
        } else if picker.kind == PickerKind::InputHistory && picker.items.is_empty() {
            t(
                lang,
                "  当前会话暂无输入历史",
                "  No input history in this session",
            )
        } else {
            t(lang, "  无匹配项", "  No matches")
        };
        lines.push(Line::styled(empty, theme::dim()));
    } else {
        for (row_offset, (i, (_, item))) in filtered
            .iter()
            .enumerate()
            .skip(start)
            .take(visible)
            .enumerate()
        {
            if picker.kind != PickerKind::Help {
                hits.items.push((
                    Rect::new(
                        list_area.x,
                        list_area.y + row_offset as u16,
                        list_area.width,
                        1,
                    ),
                    i,
                ));
            }
            let is_sel = i == sel && picker.kind != PickerKind::Help;
            let mark = if item.active {
                "● "
            } else if is_sel {
                "▸ "
            } else {
                "  "
            };
            if picker.kind == PickerKind::Model && item.id.contains('/') {
                // 2. 【模型选择】【分组首行】滚动或筛选后在首个可见行重显服务商，保持鼠标索引与模型一一对应
                let show_provider = row_offset == 0 || item.detail != filtered[i - 1].1.detail;
                lines.push(model_row(
                    item,
                    show_provider,
                    provider_width,
                    mark,
                    is_sel,
                    max_w,
                ));
                continue;
            }
            let swatches = if picker.kind == PickerKind::Theme {
                theme::swatches_for_id(&item.id)
            } else {
                None
            };
            // 主题选择器在右侧绘制 5 色代表色块（宽屏留间隔 11 列，窄屏紧凑 7 列）
            let (swatch_w, spaced_swatches) = if swatches.is_some() && max_w >= 44 {
                (11usize, true)
            } else if swatches.is_some() && max_w >= 26 {
                (7usize, false)
            } else {
                (0usize, false)
            };
            let text_max_w = max_w.saturating_sub(swatch_w);
            let left = format!(" {mark}{}", item.label);
            let detail_room = text_max_w.saturating_sub(left.width() + 3);
            let detail = if detail_room >= 6 && !item.detail.is_empty() {
                format!("  {}", linebreak::clip(&item.detail, detail_room as u16))
            } else {
                String::new()
            };
            let full = format!("{left}{detail}");
            let clipped = linebreak::clip(&full, text_max_w as u16);
            let pad_to_swatch = text_max_w.saturating_sub(clipped.width());
            if is_sel {
                let bar = theme::picked_bar();
                let mut spans = vec![Span::styled(
                    format!("{clipped}{}", " ".repeat(pad_to_swatch)),
                    bar,
                )];
                if let Some(colors) = swatches.filter(|_| swatch_w > 0) {
                    // 选中行色板垫上主题面板底色，避免强调色色块与选中行背景同色隐身
                    let swatch_bg = theme::palette().panel_bg;
                    spans.push(Span::styled(" ", Style::new().bg(swatch_bg)));
                    for (idx_c, color) in colors.into_iter().enumerate() {
                        if spaced_swatches && idx_c > 0 {
                            spans.push(Span::styled(" ", Style::new().bg(swatch_bg)));
                        }
                        spans.push(Span::styled("■", Style::new().fg(color).bg(swatch_bg)));
                    }
                    spans.push(Span::styled(" ", Style::new().bg(swatch_bg)));
                }
                lines.push(Line::from(spans));
            } else {
                let clipped_label =
                    linebreak::clip(&item.label, text_max_w.saturating_sub(3) as u16);
                let used_w = 1 + mark.width() + clipped_label.width() + detail.width();
                let mut spans = vec![
                    Span::styled(" ", Style::new()),
                    Span::styled(
                        mark,
                        if item.active {
                            theme::good()
                        } else {
                            theme::faint()
                        },
                    ),
                    Span::styled(
                        clipped_label,
                        if item.active {
                            theme::accent_bold()
                        } else {
                            theme::text()
                        },
                    ),
                    Span::styled(detail, theme::dim()),
                ];
                if let Some(colors) = swatches.filter(|_| swatch_w > 0) {
                    let gap = text_max_w.saturating_sub(used_w) + 1;
                    spans.push(Span::styled(" ".repeat(gap), Style::new()));
                    for (idx_c, color) in colors.into_iter().enumerate() {
                        if spaced_swatches && idx_c > 0 {
                            spans.push(Span::styled(" ", Style::new()));
                        }
                        spans.push(Span::styled("■", Style::new().fg(color)));
                    }
                    spans.push(Span::styled(" ", Style::new()));
                }
                lines.push(Line::from(spans));
            }
        }
    }
    if !filtered.is_empty() {
        super::search_highlight::highlight_rows(&mut lines, &picker.query);
    }
    frame.render_widget(Paragraph::new(lines), list_area);
    (hits, cursor_pos)
}

/// 【模型选择】【组合名称】将渠道 group 和模型 name 组合成不超过 width 列的名称，空间不足时优先保留模型名。
pub(super) fn model_label(group: &str, name: &str, width: usize) -> String {
    if group.is_empty() || width < 6 {
        return linebreak::clip(name, width as u16);
    }
    let name = name
        .strip_prefix(group)
        .and_then(|s| s.strip_prefix('/'))
        .unwrap_or(name);
    let available = width - 1;
    let budget = available.saturating_sub(name.width()).max(available / 3);
    let group = linebreak::clip(group, budget as u16);
    let name = linebreak::clip(name, (available - group.width()) as u16);
    format!("{group}/{name}")
}

/// 【模型选择】【绘制行】根据候选、分组首行标识、列宽、标记、焦点和总宽度生成单行文本。
fn model_row(
    item: &PickerItem,
    show_provider: bool,
    provider_width: usize,
    mark: &'static str,
    focused: bool,
    width: usize,
) -> Line<'static> {
    let mut left = String::from(" ");
    if provider_width > 0 {
        let text = if show_provider {
            linebreak::clip(&item.detail, provider_width as u16)
        } else {
            String::new()
        };
        left.push_str(&text);
        left.push_str(&" ".repeat(provider_width.saturating_sub(text.width()) + 2));
    }
    let room = width.saturating_sub(left.width() + mark.width());
    let label = model_label(&item.meta, &item.label, room);
    if focused {
        let trail = " ".repeat(room.saturating_sub(label.width()));
        return Line::styled(format!("{left}{mark}{label}{trail}"), theme::picked_bar());
    }
    Line::from(vec![
        Span::styled(left, theme::dim()),
        Span::styled(
            mark,
            if item.active {
                theme::good()
            } else {
                theme::faint()
            },
        ),
        Span::styled(
            label,
            if item.active {
                theme::accent_bold()
            } else {
                theme::text()
            },
        ),
    ])
}
