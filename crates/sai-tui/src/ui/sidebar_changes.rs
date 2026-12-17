//! 【侧边栏】【改动面板】在右侧边栏当前会话区渲染紧凑的「改动（Changes）」文件清单：
//! - 统一 2 列瑞士网格：0 列状态徽标（`A` 绿 / `M` 琥珀 / `D` 红）、2 列智能消歧文件名、右侧对齐 `+新增 -删除`；
//! - 支持点击标题整块收起/展开、超过 5 个文件时原地切换展开全部、点击任意文件跳转并展开对应 Diff；
//! - 在较矮视口下自动以单行摘要起步，不挤占首屏「最近会话」。

use std::collections::HashMap;

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use crate::linebreak;
use crate::theme;
use crate::transcript::{FileChangeKind, FileChangeSummary};

use super::HoverTarget;
use super::sidebar::{SidebarData, build_section_header, pad_hover_line};

/// 默认展示的文件条数上限（超出时底部显示可点击的 `+N 更多文件`）。
const MAX_DEFAULT_CHANGES: usize = 5;

/// 侧栏净高低于该阈值且用户未手动切换时，Changes 默认以单行摘要起步，保留首屏最近会话可见。
const AUTO_COMPACT_INNER_HEIGHT: u16 = 26;

/// 侧边栏「改动」面板的交互折展状态。
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct SidebarChangesState {
    /// `None` 表示按侧栏高度自适应（>= 26 行默认展开，< 26 行默认单行摘要）；`Some` 表示用户显式设定
    pub collapsed: Option<bool>,
    /// 当改动文件超过 5 个时，是否已展开显示完整文件列表
    pub show_all: bool,
}

impl SidebarChangesState {
    /// 结合当前侧栏内容净高解析生效中的收起状态。
    ///
    /// 参数:
    /// - `inner_height`: 侧栏内部可用高度（行）
    ///
    /// 返回:
    /// - 当前帧应渲染为单行收起态时返回 `true`
    pub fn is_collapsed(self, inner_height: u16) -> bool {
        self.collapsed
            .unwrap_or(inner_height < AUTO_COMPACT_INNER_HEIGHT)
    }
}

/// 侧边栏单条改动文件命中目标。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SidebarChangeHit {
    /// 屏幕 Y 坐标
    pub row: u16,
    /// 在当前改动列表中的展示索引（供悬停精准高亮）
    pub index: usize,
    /// 关联的会话内工具 Diff 条目 ID（无会话条目时为 `None`）
    pub entry_id: Option<u64>,
    /// 相对路径或原始文件路径（用于无 Diff 条目时一键复制）
    pub path: String,
}

/// 侧边栏「改动」面板单帧可见屏幕命中热区。
#[derive(Default, Debug, Clone)]
pub struct SidebarChangesHits {
    /// 「改动」标题行所在屏幕行（点击切换收起/展开）
    pub header_row: Option<u16>,
    /// 可见改动文件行命中列表
    pub file_rows: Vec<SidebarChangeHit>,
    /// 「+N 更多文件 / ▴ 收起列表」控制行所在屏幕行
    pub more_row: Option<u16>,
    /// 本帧实际生效的收起状态（供点击标题时准确翻转）
    pub effectively_collapsed: bool,
}

/// 侧边栏构建阶段收集的逻辑行索引（待裁剪滚动偏移后映射为屏幕行热区）。
#[derive(Default)]
pub(super) struct ChangesLineMarks {
    pub header_row: Option<usize>,
    pub file_rows: Vec<(usize, usize, Option<u64>, String)>,
    pub more_row: Option<usize>,
    pub effectively_collapsed: bool,
}

impl ChangesLineMarks {
    /// 根据侧栏滚动窗口将逻辑行号投影为屏幕坐标热区。
    ///
    /// 参数:
    /// - `scroll`: 当前侧栏滚动起始行
    /// - `visible_end`: 当前侧栏可见截止行（不含）
    /// - `inner_y`: 侧栏内容区顶部屏幕 Y 坐标
    ///
    /// 返回:
    /// - 屏幕坐标形式的 `SidebarChangesHits`
    pub(super) fn project_to_hits(
        self,
        scroll: usize,
        visible_end: usize,
        inner_y: u16,
    ) -> SidebarChangesHits {
        let project = |row: usize| -> Option<u16> {
            (row >= scroll && row < visible_end).then(|| inner_y + (row - scroll) as u16)
        };
        SidebarChangesHits {
            header_row: self.header_row.and_then(project),
            file_rows: self
                .file_rows
                .into_iter()
                .filter_map(|(r, index, entry_id, path)| {
                    project(r).map(|row| SidebarChangeHit {
                        row,
                        index,
                        entry_id,
                        path,
                    })
                })
                .collect(),
            more_row: self.more_row.and_then(project),
            effectively_collapsed: self.effectively_collapsed,
        }
    }
}

/// 【侧边栏】【渲染改动面板】将当前会话的受改动文件列表追加至侧栏行缓冲。
///
/// 参数:
/// - `lines`: 侧栏逻辑行缓冲
/// - `data`: 侧栏只读视图快照
/// - `w`: 侧栏内容区净宽
/// - `inner_height`: 侧栏内容区净高
/// - `hover_bg`: 悬停行高亮背景色
///
/// 返回:
/// - 用于热区投影的 `ChangesLineMarks`（无改动文件时为空默认结构）
pub(super) fn append_changes_section(
    lines: &mut Vec<Line<'static>>,
    data: &SidebarData<'_>,
    w: u16,
    inner_height: u16,
    hover_bg: Color,
) -> ChangesLineMarks {
    let changes = data.changes_items;
    if changes.is_empty() {
        return ChangesLineMarks::default();
    }

    let collapsed = data.changes_state.is_collapsed(inner_height);
    let transparent_hover = hover_bg == Color::Reset;
    let mut marks = ChangesLineMarks {
        effectively_collapsed: collapsed,
        ..ChangesLineMarks::default()
    };

    // 1. 构造「改动」标题行：左侧标题 + 右侧总文件数、总增删行与折展箭头
    lines.push(Line::default());
    marks.header_row = Some(lines.len());
    let header_hover = matches!(data.hover, HoverTarget::SidebarChangesHeader);
    let header_bg = if header_hover {
        Style::new().bg(hover_bg)
    } else {
        Style::new()
    };
    let title_style = if header_hover {
        let s = theme::accent_bold().patch(header_bg);
        if transparent_hover {
            s.add_modifier(Modifier::UNDERLINED)
        } else {
            s
        }
    } else {
        theme::side_title()
    };
    let title = data.tool_labels.sidebar_changes_title();
    let total_added: usize = changes.iter().map(|c| c.added).sum();
    let total_removed: usize = changes.iter().map(|c| c.removed).sum();
    let right_spans = build_header_summary_spans(
        changes.len(),
        total_added,
        total_removed,
        collapsed,
        title.width(),
        w,
        header_bg,
    );
    lines.push(build_section_header(
        title,
        title_style,
        right_spans,
        w,
        header_hover,
        hover_bg,
    ));

    if collapsed {
        return marks;
    }

    // 2. 展开态渲染受改动文件行（默认最多 5 条，支持展开全部）
    let display_names = disambiguated_display_names(changes, data.cwd);
    let show_count = if data.changes_state.show_all {
        changes.len()
    } else {
        changes.len().min(MAX_DEFAULT_CHANGES)
    };
    let content_room = usize::from(w.saturating_sub(2));

    for (idx, (change, label)) in changes
        .iter()
        .zip(display_names.iter())
        .take(show_count)
        .enumerate()
    {
        let entry_id = (change.latest_entry_id > 0).then_some(change.latest_entry_id);
        marks
            .file_rows
            .push((lines.len(), idx, entry_id, change.path.clone()));
        let hovered = matches!(
            data.hover,
            HoverTarget::SidebarChangeFile(i) if *i == idx
        );
        let row_bg = if hovered {
            Style::new().bg(hover_bg)
        } else {
            Style::new()
        };
        let (badge, badge_style) = match change.kind {
            FileChangeKind::Added => ("A ", theme::good().patch(row_bg)),
            FileChangeKind::Modified => ("M ", theme::warn().patch(row_bg)),
            FileChangeKind::Deleted => ("D ", theme::error().patch(row_bg)),
        };
        let name_style = if hovered {
            let s = theme::text().add_modifier(Modifier::BOLD).patch(row_bg);
            if transparent_hover {
                s.add_modifier(Modifier::UNDERLINED)
            } else {
                s
            }
        } else {
            theme::text().patch(row_bg)
        };
        let stat_spans = build_file_stat_spans(change.added, change.removed, row_bg);
        let stat_w: usize = stat_spans.iter().map(|s| s.content.width()).sum();

        let spans = if stat_w > 0 && content_room > stat_w + 4 {
            let name_room = (content_room - stat_w - 1) as u16;
            let clipped = linebreak::clip(label, name_room);
            let pad = content_room.saturating_sub(clipped.width() + stat_w).max(1);
            let mut row_spans = vec![
                Span::styled(badge, badge_style),
                Span::styled(clipped, name_style),
                Span::styled(" ".repeat(pad), row_bg),
            ];
            row_spans.extend(stat_spans);
            row_spans
        } else {
            vec![
                Span::styled(badge, badge_style),
                Span::styled(linebreak::clip(label, w.saturating_sub(2)), name_style),
            ]
        };
        lines.push(pad_hover_line(spans, w, hovered, hover_bg));
    }

    // 3. 文件数超出默认上限时提供可点击的展开全部 / 收起列表控制行
    if changes.len() > MAX_DEFAULT_CHANGES {
        marks.more_row = Some(lines.len());
        let more_hover = matches!(data.hover, HoverTarget::SidebarChangesMore);
        let more_bg = if more_hover {
            Style::new().bg(hover_bg)
        } else {
            Style::new()
        };
        let more_text = if data.changes_state.show_all {
            data.tool_labels.sidebar_changes_less().to_string()
        } else {
            data.tool_labels
                .sidebar_more_files(changes.len() - MAX_DEFAULT_CHANGES)
        };
        let more_style = if more_hover {
            let s = theme::accent().patch(more_bg);
            if transparent_hover {
                s.add_modifier(Modifier::UNDERLINED)
            } else {
                s
            }
        } else {
            theme::faint().patch(more_bg)
        };
        lines.push(pad_hover_line(
            vec![Span::styled(linebreak::clip(&more_text, w), more_style)],
            w,
            more_hover,
            hover_bg,
        ));
    }

    marks
}

/// 组装标题行右侧汇总片段（文件数 + 净增删行 + 折展箭头），宽度紧张时自动降级为紧凑计数。
fn build_header_summary_spans(
    file_count: usize,
    total_added: usize,
    total_removed: usize,
    collapsed: bool,
    title_w: usize,
    width: u16,
    row_bg: Style,
) -> Vec<Span<'static>> {
    let chevron = if collapsed { " ▸" } else { " ▾" };
    let mut full = vec![Span::styled(
        file_count.to_string(),
        theme::dim().patch(row_bg),
    )];
    if total_added > 0 || total_removed > 0 {
        full.push(Span::styled(" · ", theme::faint().patch(row_bg)));
        if total_added > 0 {
            full.push(Span::styled(
                format!("+{total_added}"),
                theme::good().patch(row_bg),
            ));
        }
        if total_removed > 0 {
            if total_added > 0 {
                full.push(Span::styled(" ", row_bg));
            }
            full.push(Span::styled(
                format!("-{total_removed}"),
                theme::error().patch(row_bg),
            ));
        }
    }
    full.push(Span::styled(chevron, theme::faint().patch(row_bg)));

    let full_w: usize = full.iter().map(|s| s.content.width()).sum();
    if title_w + 1 + full_w <= usize::from(width) {
        return full;
    }
    vec![
        Span::styled(file_count.to_string(), theme::dim().patch(row_bg)),
        Span::styled(chevron, theme::faint().patch(row_bg)),
    ]
}

/// 组装单行文件的右侧 `+新增 -删除` 统计片段。
fn build_file_stat_spans(added: usize, removed: usize, row_bg: Style) -> Vec<Span<'static>> {
    if added == 0 && removed == 0 {
        return vec![Span::styled("0", theme::faint().patch(row_bg))];
    }
    let mut spans = Vec::with_capacity(3);
    if added > 0 {
        spans.push(Span::styled(
            format!("+{added}"),
            theme::good().patch(row_bg),
        ));
    }
    if removed > 0 {
        if added > 0 {
            spans.push(Span::styled(" ", row_bg));
        }
        spans.push(Span::styled(
            format!("-{removed}"),
            theme::error().patch(row_bg),
        ));
    }
    spans
}

/// 【侧边栏】【重名文件消歧】为变动文件生成最短且无歧义的展示名称（唯一时仅显示文件名，重名时补齐父目录）。
///
/// 参数:
/// - `changes`: 受改动文件汇总切片
/// - `cwd`: 当前工作区路径（用于剔除公共工作区前缀）
///
/// 返回:
/// - 与 `changes` 一一对应的短展示名称列表
pub(crate) fn disambiguated_display_names(changes: &[FileChangeSummary], cwd: &str) -> Vec<String> {
    let norm_cwd = cwd.trim().replace('\\', "/");
    let norm_cwd = norm_cwd.trim_end_matches('/');

    // 1. 去除工作区前缀并拆分为路径段
    let segs_list: Vec<Vec<String>> = changes
        .iter()
        .map(|c| {
            let rel = if !norm_cwd.is_empty() {
                c.norm_key
                    .strip_prefix(norm_cwd)
                    .and_then(|rest| rest.strip_prefix('/'))
                    .unwrap_or(&c.norm_key)
            } else {
                &c.norm_key
            };
            let parts: Vec<String> = rel
                .split('/')
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .collect();
            if parts.is_empty() {
                vec![c.path.clone()]
            } else {
                parts
            }
        })
        .collect();

    // 2. 初始均取末段文件名；凡存在重名且仍有父目录可展开的分组逐层递增后缀深度
    let mut depths = vec![1usize; segs_list.len()];
    loop {
        let mut groups: HashMap<String, Vec<usize>> = HashMap::new();
        for (idx, segs) in segs_list.iter().enumerate() {
            let d = depths[idx].min(segs.len());
            let key = segs[segs.len() - d..].join("/");
            groups.entry(key).or_default().push(idx);
        }
        let mut progressed = false;
        for indices in groups.values() {
            if indices.len() > 1 {
                for &idx in indices {
                    if depths[idx] < segs_list[idx].len() {
                        depths[idx] += 1;
                        progressed = true;
                    }
                }
            }
        }
        if !progressed {
            break;
        }
    }

    segs_list
        .iter()
        .enumerate()
        .map(|(idx, segs)| {
            let d = depths[idx].min(segs.len());
            segs[segs.len() - d..].join("/")
        })
        .collect()
}
