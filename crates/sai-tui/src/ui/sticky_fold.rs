//! 【主视图】【超长展开块吸顶折叠标题条】参考 CSS `position: sticky` 交互：
//! - 当展开的思考、工具输出（如 `web_fetch`/`read_file`/Code Mode）、探索聚合组、工作过程（`TurnFold`）
//!   或超长用户消息高度达到阈值且原标题行滚出视口顶沿时，在顶部固定单行粘滞标题条；
//! - 有顶部黏性用户提问条时自然落位在其正下方 1 行分隔位，零占用正文高度、零滚动抖动；
//! - 嵌套展开块始终遵循最内层优先（探索组子项 > 顶层块 > 回合工作过程），点击即可一步收起并锚定回位。

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use unicode_width::UnicodeWidthStr;

use crate::linebreak;
use crate::theme;

use super::HoverTarget;
use super::rows::{RenderRow, ToolLabelStyle};

/// 触发 TUI 吸顶折叠标题条所需的最小展开块视觉行数（短块无需吸顶，避免干扰阅读）。
pub const MIN_STICKY_BLOCK_ROWS: usize = 10;

/// 吸顶折叠标题条允许激活所需的最小正文可视行数（避免超矮终端挤压正文）。
pub const MIN_BODY_ROWS_FOR_STICKY_FOLD: u16 = 5;

/// 点击 TUI 顶部吸顶折叠标题条时执行的收起目标动作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StickyFoldAction {
    /// 收起指定 ID 的思考、工具、子代理或计划条目
    Entry(u64),
    /// 收起指定 ID 的连续只读探索聚合组
    ReadGroup(u64),
    /// 收起指定锚点 ID 的已完成回合工作过程折叠段
    TurnFold(u64),
    /// 将展开的超长用户消息折回默认 8 行
    UserFold(u64),
}

/// 本帧排版记录的单个超长展开块在正文行序列中的纵向跨度。
#[derive(Debug, Clone)]
pub struct StickyFoldSpan {
    /// 点击吸顶条后执行的收起动作
    pub action: StickyFoldAction,
    /// 可直接复用其样式化片段的原标题行下标（在 `BuiltBody::rows` 中）
    pub header_row: usize,
    /// 内容块起始行下标（用于点击收起后将 `app.scroll` 平滑锚定回位）
    pub start_row: usize,
    /// 内容块结束行下标（不含）
    pub end_row: usize,
    /// 嵌套层级（`0` = 回合工作过程，`1` = 顶层块，`2` = 探索组内展开子项）
    pub depth: u8,
    /// 为 `true` 时在渲染吸顶条前剥离前导树形导轨 `│ `（供探索组内子项使用）
    pub strip_rail: bool,
    /// 可选覆盖标题（用于已展开的长用户消息，避免与上方黏性用户提问条文字重复）
    pub label_override: Option<String>,
}

/// 本帧顶部吸顶折叠标题条的鼠标命中热区与回位锚点。
#[derive(Default, Debug, Clone, PartialEq, Eq)]
pub struct StickyFoldHit {
    /// 吸顶条可点击屏幕区域（单行）
    pub area: Rect,
    /// 点击后需执行的收起动作
    pub action: Option<StickyFoldAction>,
    /// 收起后滚动位置应锚定回到的目标行下标
    pub anchor_row: usize,
}

/// 根据当前滚动偏移筛选唯一应当吸顶的最内层超长展开块。
///
/// 规则：
/// 1. 仅当块总行数不低于 `MIN_STICKY_BLOCK_ROWS`、原标题行已滚出视口上方（`header_row < scroll`）
///    且下方仍剩余至少 3 行正文（`end_row > scroll + 2`，临近块底收起按钮时自动退场避免重复）时激活；
/// 2. 多个嵌套展开块同时满足条件时，始终优先取最内层（`depth` 最大，同层取 `start_row` 更靠后的块）。
///
/// 参数:
/// - `spans`: 本帧正文排版收集的全部达标展开块跨度
/// - `scroll`: 当前正文顶部滚动行偏移
///
/// 返回:
/// - 命中时返回胜出的 `StickyFoldSpan` 引用，否则返回 `None`
pub(super) fn resolve(spans: &[StickyFoldSpan], scroll: usize) -> Option<&StickyFoldSpan> {
    if scroll == 0 || spans.is_empty() {
        return None;
    }
    let mut best: Option<&StickyFoldSpan> = None;
    for span in spans {
        if span.end_row.saturating_sub(span.start_row) < MIN_STICKY_BLOCK_ROWS {
            continue;
        }
        if span.header_row >= scroll || span.end_row <= scroll.saturating_add(2) {
            continue;
        }
        let take = match best {
            None => true,
            Some(prev) => {
                span.depth > prev.depth
                    || (span.depth == prev.depth && span.start_row >= prev.start_row)
            }
        };
        if take {
            best = Some(span);
        }
    }
    best
}

/// 在指定单行区域内绘制吸顶折叠标题条（复用原标题行语义图标与着色 + 右侧 `▴ 收起` 交互徽标）。
///
/// 参数:
/// - `frame`: 当前终端渲染帧
/// - `area`: 吸顶折叠条所在单行矩形
/// - `span`: 本帧胜出的超长展开块跨度
/// - `header_row`: 对应的原始标题 `RenderRow`（可选）
/// - `tool_labels`: 双语界面标签风格
/// - `hover`: 当前鼠标悬停目标
///
/// 返回:
/// - 供鼠标悬停高亮与左键收起回位消费的 `StickyFoldHit`
pub(super) fn draw(
    frame: &mut Frame,
    area: Rect,
    span: &StickyFoldSpan,
    header_row: Option<&RenderRow>,
    tool_labels: ToolLabelStyle,
    hover: &HoverTarget,
) -> StickyFoldHit {
    if area.width < 12 || area.height == 0 {
        return StickyFoldHit::default();
    }

    let p = theme::palette();
    let transparent = p.surface == Color::Reset;
    let is_hover = matches!(hover, HoverTarget::StickyFold);
    let total_w = usize::from(area.width);

    // 1. 确定底色与右侧「▴ 收起」胶囊样式（与 sticky_prompt 保持一致：悬停态采用聚焦底色，常态透明无底 / 实体表层底）
    let base_bg = if is_hover {
        Style::new().bg(p.row_focus_bg)
    } else if transparent {
        Style::new()
    } else {
        Style::new().bg(p.surface)
    };
    let collapse_text = if total_w < 26 {
        "▴"
    } else if crate::i18n::is_en(tool_labels) {
        "▴ Collapse"
    } else {
        "▴ 收起"
    };
    let (badge_spans, badge_w) = build_collapse_badge(collapse_text, is_hover, transparent, &p);

    // 2. 预留右侧收起徽标与呼吸留白后，裁剪左侧标题片段（剥离尾部冗余 ` ▾`/` ▸` 与可选树形导轨 `│ `）
    let right_reserved = badge_w + 2;
    let title_budget = total_w.saturating_sub(right_reserved).max(4);
    let mut spans = if let Some(override_text) = span.label_override.as_deref() {
        let lead_style = if is_hover {
            theme::accent_bold().patch(base_bg)
        } else {
            theme::user_bar().patch(base_bg)
        };
        let text_style = if is_hover {
            theme::text().patch(base_bg)
        } else {
            theme::dim().patch(base_bg)
        };
        let clipped = linebreak::clip(
            override_text,
            u16::try_from(title_budget.saturating_sub(2).max(2)).unwrap_or(u16::MAX),
        );
        vec![
            Span::styled("┃ ", lead_style),
            Span::styled(clipped, text_style),
        ]
    } else if let Some(row) = header_row {
        extract_header_spans(&row.spans, span.strip_rail, title_budget, base_bg, is_hover)
    } else {
        let fallback = crate::i18n::t(tool_labels, "展开内容", "Expanded block");
        vec![Span::styled(
            linebreak::clip(fallback, u16::try_from(title_budget).unwrap_or(u16::MAX)),
            theme::dim().patch(base_bg),
        )]
    };

    // 3. 补齐中间空格并拼接右侧「▴ 收起」徽标
    let left_used: usize = spans.iter().map(|s| s.content.width()).sum();
    let gap = total_w.saturating_sub(left_used + badge_w);
    if gap > 0 {
        spans.push(Span::styled(" ".repeat(gap), base_bg));
    }
    spans.extend(badge_spans);

    frame.render_widget(Paragraph::new(Line::from(spans)), area);

    StickyFoldHit {
        area,
        action: Some(span.action),
        anchor_row: span.start_row,
    }
}

/// 构建右侧「▴ 收起」紧凑交互徽标片段及其显示宽度。
fn build_collapse_badge(
    label: &str,
    hovered: bool,
    transparent: bool,
    p: &theme::Palette,
) -> (Vec<Span<'static>>, usize) {
    if transparent {
        let total = label.width() + 2;
        if hovered {
            return (
                vec![Span::styled(format!("[{label}]"), theme::picked_bar())],
                total,
            );
        }
        return (
            vec![
                Span::styled("[", theme::faint()),
                Span::styled(label.to_owned(), theme::accent()),
                Span::styled("]", theme::faint()),
            ],
            total,
        );
    }
    let padded = format!(" {label} ");
    let total = padded.width();
    let style = if hovered {
        theme::picked_bar()
    } else {
        theme::accent().bg(p.row_focus_bg)
    };
    (vec![Span::styled(padded, style)], total)
}

/// 从原标题行的 `Span` 列表提取适用于吸顶栏的清洗切片：
/// 1. 按需剥离探索组子项前导树形导轨 `│ `；
/// 2. 剥离尾部自带的折展箭头（` ▾` / ` ▸` / `▾` / `▸`），避免与右侧 `▴ 收起` 冲突；
/// 3. 按 `budget` 宽度安全截断并叠加统一底色。
fn extract_header_spans(
    raw_spans: &[Span<'static>],
    strip_rail: bool,
    budget: usize,
    base_bg: Style,
    hovered: bool,
) -> Vec<Span<'static>> {
    // 1. 先复制并剥离可选前导 `│ ` 与尾部冗余折展箭头
    let mut cleaned: Vec<(String, Style)> = raw_spans
        .iter()
        .map(|s| (s.content.to_string(), s.style))
        .collect();
    if strip_rail
        && let Some((first, _)) = cleaned.first_mut()
        && let Some(rest) = first.strip_prefix("│ ")
    {
        *first = rest.to_owned();
        if first.is_empty() {
            cleaned.remove(0);
        }
    }
    while let Some((last, _)) = cleaned.last_mut() {
        let trimmed_end = last.trim_end();
        if trimmed_end.is_empty() || trimmed_end == "▾" || trimmed_end == "▸" {
            cleaned.pop();
            continue;
        }
        if let Some(stripped) = trimmed_end
            .strip_suffix(" ▾")
            .or_else(|| trimmed_end.strip_suffix(" ▸"))
        {
            *last = stripped.to_owned();
        }
        break;
    }

    // 2. 按目标显示宽度逐段拼接，悬停态略微提亮暗色正文提高可读性
    let mut out = Vec::with_capacity(cleaned.len() + 1);
    let mut used = 0usize;
    let dim_fg = theme::dim().fg;
    let faint_fg = theme::faint().fg;
    for (text, style) in cleaned {
        if text.is_empty() {
            continue;
        }
        let rem = budget.saturating_sub(used);
        if rem == 0 {
            break;
        }
        let patched = if hovered && (style.fg == dim_fg || style.fg == faint_fg) {
            theme::text().patch(base_bg)
        } else {
            style.patch(base_bg)
        };
        let w = text.width();
        if w <= rem {
            out.push(Span::styled(text, patched));
            used += w;
        } else {
            let clipped = linebreak::clip(&text, u16::try_from(rem).unwrap_or(u16::MAX));
            out.push(Span::styled(clipped, patched));
            break;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_span(action: StickyFoldAction, start: usize, end: usize, depth: u8) -> StickyFoldSpan {
        StickyFoldSpan {
            action,
            header_row: start,
            start_row: start,
            end_row: end,
            depth,
            strip_rail: depth == 2,
            label_override: None,
        }
    }

    #[test]
    fn resolve_suppresses_short_blocks_exits_near_bottom_and_prefers_innermost() {
        let spans = vec![
            mk_span(StickyFoldAction::Entry(1), 2, 9, 1), // 仅 7 行，低于阈值
            mk_span(StickyFoldAction::TurnFold(10), 10, 60, 0),
            mk_span(StickyFoldAction::ReadGroup(20), 20, 48, 1),
            mk_span(StickyFoldAction::Entry(21), 22, 38, 2),
        ];

        // 1. 短于 10 行的展开块不激活
        assert!(resolve(&spans, 4).is_none());

        // 2. 位于外层 TurnFold 但未进入探索组 -> 外层 TurnFold 胜出
        assert_eq!(
            resolve(&spans, 14).map(|s| s.action),
            Some(StickyFoldAction::TurnFold(10))
        );

        // 3. 进入探索组内展开子项 -> 最内层 depth=2 胜出
        assert_eq!(
            resolve(&spans, 26).map(|s| s.action),
            Some(StickyFoldAction::Entry(21))
        );

        // 4. 滑至子项末尾剩余不足 3 行时自动退场回落到外层探索组
        assert_eq!(
            resolve(&spans, 36).map(|s| s.action),
            Some(StickyFoldAction::ReadGroup(20))
        );

        // 5. 滑出探索组后回落到外层 TurnFold，临近 TurnFold 底部 2 行内退场
        assert_eq!(
            resolve(&spans, 50).map(|s| s.action),
            Some(StickyFoldAction::TurnFold(10))
        );
        assert!(resolve(&spans, 58).is_none());
    }
}
