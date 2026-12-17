//! 【Personal Agent】【右侧边栏独立 Bots 分区】在 TUI 右侧边栏单独呈现已配置的常驻 Personal Bots：
//! 显示名称、实时在线/运行/待输入状态点与活跃 Worker 数，支持鼠标悬停高亮与左键一键切入常驻会话。

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use crate::app::{SessionLiveStatus, SidebarBotItem};
use crate::linebreak;
use crate::theme;
use crate::ui::HoverTarget;
use crate::ui::rows::ToolLabelStyle;

/// 将 Bots 列表渲染为侧边栏独立分区，并记录每一行对应的 `(行索引, bot_id)` 点击热区。
///
/// 参数:
/// - `lines`: 侧边栏待输出行缓冲
/// - `bot_marks`: `(行索引, bot_id)` 点击热区集合
/// - `bots`: 汇总后的侧边栏 Bot 快照列表
/// - `w`: 侧边栏内容区净列宽
/// - `bg_cell`: 当前帧后台呼吸指示单元格
/// - `tool_labels`: 界面语言风格
/// - `hover`: 当前鼠标悬停目标
/// - `hover_bg`: 悬停行底色
#[allow(clippy::too_many_arguments)]
pub(super) fn append_bots_section(
    lines: &mut Vec<Line<'static>>,
    bot_marks: &mut Vec<(usize, String)>,
    bots: &[SidebarBotItem],
    w: u16,
    bg_cell: crate::ui::motion::MotionCell,
    tool_labels: ToolLabelStyle,
    hover: &HoverTarget,
    hover_bg: Color,
) {
    if bots.is_empty() {
        return;
    }

    // 1. 分区双列标题：左侧 `Bots`，右侧对齐在线计数/总数
    lines.push(Line::default());
    let online_cnt = bots.iter().filter(|b| b.online).count();
    let en = crate::i18n::is_en(tool_labels);
    let right_spans = if online_cnt > 0 {
        vec![
            Span::styled(
                if en {
                    format!("{online_cnt} live")
                } else {
                    format!("{online_cnt}在线")
                },
                theme::good(),
            ),
            Span::styled(format!(" · {}", bots.len()), theme::faint()),
        ]
    } else {
        vec![Span::styled(bots.len().to_string(), theme::dim())]
    };
    lines.push(super::sidebar::build_section_header(
        "Bots",
        theme::side_title(),
        right_spans,
        w,
        false,
        hover_bg,
    ));

    // 2. 逐条渲染 Bot 行（统一 2 列图标槽 + 名称 + 右对齐在线/Worker 状态标签）
    let transparent_hover = hover_bg == Color::Reset;
    let bg_sym_padded = if bg_cell.glyph == "•" {
        "• "
    } else {
        "∙ "
    };
    let content_room = usize::from(w.saturating_sub(2));
    for bot in bots.iter().take(8) {
        let row_idx = lines.len();
        bot_marks.push((row_idx, bot.bot_id.clone()));
        let is_cur = bot.is_current;
        let is_hover = matches!(hover, HoverTarget::SidebarBot(id) if id == &bot.bot_id);
        let row_bg = if is_hover {
            Style::new().bg(hover_bg)
        } else {
            Style::new()
        };

        let (sym, sym_style, right_tag, right_style) = match bot.status {
            SessionLiveStatus::WaitingInput => (
                "◈ ",
                theme::warn().add_modifier(Modifier::BOLD).patch(row_bg),
                if en {
                    "Wait".into()
                } else {
                    "待输入".into()
                },
                theme::warn().add_modifier(Modifier::BOLD).patch(row_bg),
            ),
            SessionLiveStatus::Running => (
                bg_sym_padded,
                bg_cell.style.add_modifier(Modifier::BOLD).patch(row_bg),
                if en { "Run".into() } else { "运行中".into() },
                theme::accent().patch(row_bg),
            ),
            _ if is_cur => (
                "❱ ",
                theme::accent_bold().patch(row_bg),
                bot_idle_badge(bot.online, bot.active_workers, en),
                if bot.online {
                    theme::good().patch(row_bg)
                } else {
                    theme::dim().patch(row_bg)
                },
            ),
            _ if bot.online => (
                if is_hover { "› " } else { "● " },
                if is_hover {
                    theme::accent().patch(row_bg)
                } else {
                    theme::good().patch(row_bg)
                },
                bot_idle_badge(true, bot.active_workers, en),
                theme::good().patch(row_bg),
            ),
            _ => (
                if is_hover { "› " } else { "○ " },
                if is_hover {
                    theme::accent().patch(row_bg)
                } else {
                    theme::faint().patch(row_bg)
                },
                bot_idle_badge(false, 0, en),
                if is_hover {
                    theme::dim().patch(row_bg)
                } else {
                    theme::faint().patch(row_bg)
                },
            ),
        };

        let title_style = if is_hover {
            let s = theme::text().add_modifier(Modifier::BOLD).patch(row_bg);
            if transparent_hover {
                s.add_modifier(Modifier::UNDERLINED)
            } else {
                s
            }
        } else if is_cur {
            theme::text().add_modifier(Modifier::BOLD).patch(row_bg)
        } else if bot.online {
            theme::text().patch(row_bg)
        } else {
            theme::dim().patch(row_bg)
        };

        let label = if bot.name.trim().is_empty() {
            bot.bot_id.as_str()
        } else {
            bot.name.as_str()
        };
        let tag_w = right_tag.width();
        let spans = if !right_tag.is_empty() && content_room > tag_w + 4 {
            let title_room = (content_room - tag_w - 1) as u16;
            let clipped = linebreak::clip(label, title_room);
            let pad = content_room.saturating_sub(clipped.width() + tag_w).max(1);
            vec![
                Span::styled(sym, sym_style),
                Span::styled(clipped, title_style),
                Span::styled(" ".repeat(pad), row_bg),
                Span::styled(right_tag, right_style),
            ]
        } else {
            vec![
                Span::styled(sym, sym_style),
                Span::styled(linebreak::clip(label, w.saturating_sub(2)), title_style),
            ]
        };
        lines.push(super::sidebar::pad_hover_line(spans, w, is_hover, hover_bg));
    }

    if bots.len() > 8 {
        lines.push(Line::styled(
            tool_labels.sidebar_more_count(bots.len() - 8),
            theme::faint(),
        ));
    }
}

fn bot_idle_badge(online: bool, active_workers: usize, en: bool) -> String {
    if active_workers > 0 {
        return format!("W:{active_workers}");
    }
    if online {
        if en { "Live".into() } else { "在线".into() }
    } else if en {
        "Off".into()
    } else {
        "离线".into()
    }
}
