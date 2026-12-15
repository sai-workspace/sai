//! 【代理提问】【卡片导航】按终端列宽排列题号、已答标记和可点击快捷键。

use crate::acp::ElicitationFieldKind as Kind;
use crate::app::ElicitationState;
use crate::i18n::{UiLang, is_en, t};
use crate::ui::HoverTarget;
use crate::ui::elicitation_multi::multi_select_title_tag;
use crate::ui::overlay_hits::OverlayFooterAction as Action;
use crate::{linebreak, theme};
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

/// 【代理提问】【标题】按 state 当前步骤和 lang 生成标题，宽度限制为 width 扣除边框。
pub(super) fn build_drawer_title(state: &ElicitationState, width: u16, lang: UiLang) -> String {
    let count = state.req.fields.len();
    let i = state.active_field;
    let room = width.saturating_sub(4);
    if state.review_scroll.is_some() {
        let done = (0..count).filter(|&n| state.is_field_answered(n)).count();
        let title = if is_en(lang) {
            format!(" Review · {done}/{count} answered ")
        } else {
            format!(" 核对回答 · 已答 {done}/{count} ")
        };
        return linebreak::clip(&title, room).to_string();
    }
    let mut title = t(lang, "代理提问", "Agent Question").to_owned();
    if count > 1 {
        title.push_str(&format!(" ({}/{count})", i + 1));
    }
    let tag = match state.req.fields.get(i).map(|f| &f.kind) {
        Some(Kind::SingleSelect(_)) => t(lang, "单选", "Single").to_owned(),
        Some(Kind::MultiSelect { .. }) => multi_select_title_tag(state, i, lang),
        Some(Kind::Boolean { .. }) => t(lang, "确认", "Confirm").to_owned(),
        Some(Kind::Number { .. }) => t(lang, "数字", "Number").to_owned(),
        Some(Kind::Text { .. }) => t(lang, "输入", "Text").to_owned(),
        None => String::new(),
    };
    if !tag.is_empty() && title.width() + tag.width() + 5 <= usize::from(room) {
        title.push_str(" · ");
        title.push_str(&tag);
    }
    linebreak::clip(&format!(" {title} "), room).to_string()
}

type Tabs = (Option<Line<'static>>, Vec<(u16, u16, usize)>);

/// 【代理提问】【题号栏】根据 state、可用区域 area 和语言 lang 返回可见页签与对应列区间。
pub(super) fn build_tabs_line(state: &ElicitationState, area: Rect, lang: UiLang) -> Tabs {
    let count = state.req.fields.len();
    let review = t(lang, " 核对 ", " Review ");
    let available = usize::from(area.width).saturating_sub(review.width() + 2);
    let digits = count.to_string().len();
    let long_slot = digits + if is_en(lang) { 6 } else { 9 };
    let long = count * long_slot <= available;
    let slot = if long { long_slot } else { digits + 5 };
    let shown = (available / slot).min(count);
    let current = if state.review_scroll.is_some() {
        count
    } else {
        state.active_field
    };
    let start = current.saturating_sub(shown / 2).min(count - shown);
    let mut spans = vec![Span::raw(" ")];
    let mut hits = Vec::new();
    let mut x = area.x + 1;
    for idx in (start..start + shown).chain(std::iter::once(count)) {
        let done = idx < count && state.is_field_answered(idx);
        let mark = if done { "✓" } else { "·" };
        let label = if idx == count {
            review.to_owned()
        } else if long && !is_en(lang) {
            format!(" {mark} 第{}题 ", idx + 1)
        } else if long {
            format!(" {mark} Q{} ", idx + 1)
        } else {
            format!(" {mark} {} ", idx + 1)
        };
        let w = label.width() as u16;
        if x.saturating_add(w) > area.right() {
            break;
        }
        let style = if idx == current {
            let surface = theme::palette().surface;
            if surface == Color::Reset {
                theme::accent_bold().add_modifier(Modifier::UNDERLINED)
            } else {
                theme::accent_bold().bg(surface)
            }
        } else if done {
            theme::good()
        } else {
            theme::dim()
        };
        hits.push((x, w, idx));
        spans.push(Span::styled(label, style));
        spans.push(Span::raw(" "));
        x += w + 1;
    }
    if hits.is_empty() {
        (None, hits)
    } else {
        (Some(Line::from(spans)), hits)
    }
}

/// 【代理提问】【操作栏】按 state 与 lang 选择提示，返回 area 底边 y 上的文案和点击区域，hover 指示当前悬停动作。
pub(super) fn build_footer_hints(
    area: Rect,
    y: u16,
    state: &ElicitationState,
    hover: &HoverTarget,
    lang: UiLang,
) -> (Line<'static>, Vec<(Rect, Action)>) {
    let i = state.active_field;
    let count = state.req.fields.len();
    let review = state.review_scroll.is_some();
    let url = state.req.mode == "url" || count == 0;
    let editing = state.answers.get(i).is_some_and(|a| a.editing_text);
    let field = state.req.fields.get(i);
    let custom = field.is_some_and(|f| f.other_key.is_some());
    let multi = field.is_some_and(|f| matches!(f.kind, Kind::MultiSelect { .. }));
    let next = !url && !review && i + 1 < count;
    let confirm = if url {
        t(lang, "Enter 确认", "Enter Confirm")
    } else if next {
        t(lang, "Enter 下一题", "Enter Next")
    } else {
        t(lang, "Enter 提交", "Enter Submit")
    };
    let close = if review || (custom && editing) {
        t(lang, "Esc 返回", "Esc Back")
    } else {
        t(lang, "Esc 取消", "Esc Cancel")
    };
    let mut actions = vec![(confirm, Action::Confirm), (close, Action::Close)];
    if url && state.req.url.is_some() {
        actions.insert(1, (t(lang, "O 打开链接", "O Open URL"), Action::OpenUrl));
    }
    let mut hints = Vec::new();
    if review {
        hints.push(t(lang, "1–9 修改", "1–9 Edit"));
    } else if !url {
        if !editing {
            hints.push(if multi {
                t(lang, "Space 勾选", "Space Toggle")
            } else {
                t(lang, "↑↓ 选择", "↑↓ Pick")
            });
            if custom {
                hints.push(t(lang, "i 自填", "i Write in"));
            }
        }
        if count > 1 {
            hints.push(t(lang, "Tab 切题", "Tab Switch"));
        }
        if count > 1 && !editing {
            hints.push(t(lang, "r 核对", "r Review"));
        }
    }
    // 1. 优先保留确认和返回，窄屏逐步省略说明和动作副标题
    let room = usize::from(area.width.saturating_sub(4));
    let mut used = actions
        .iter()
        .map(|(label, _)| label.width() + 2)
        .sum::<usize>();
    if used > room {
        for (label, action) in &mut actions {
            *label = match action {
                Action::Confirm => "Enter",
                Action::OpenUrl => "O",
                _ => "Esc",
            };
        }
        used = actions.iter().map(|(label, _)| label.width() + 2).sum();
    }
    while used > room {
        let Some((label, _)) = actions.pop() else {
            break;
        };
        used -= label.width() + 2;
    }
    let mut spans = Vec::new();
    for hint in hints {
        if used + hint.width() + 2 <= room {
            spans.push(Span::styled(format!(" {hint} "), theme::dim()));
            used += hint.width() + 2;
        }
    }
    // 2. 热区与实际输出使用同一列宽，避免中文字符导致鼠标错位
    let mut x = area.right().saturating_sub(used as u16 + 2).max(area.x + 1);
    let mut hits = Vec::new();
    x += spans.iter().map(|s| s.width() as u16).sum::<u16>();
    for (label, action) in actions {
        let w = label.width() as u16 + 2;
        if x.saturating_add(w) >= area.right() {
            break;
        }
        let style = if *hover == HoverTarget::OverlayAction(action) {
            theme::picked_bar()
        } else if action == Action::Confirm {
            theme::accent_bold()
        } else {
            theme::text()
        };
        spans.push(Span::styled(format!(" {label} "), style));
        hits.push((Rect::new(x, y, w, 1), action));
        x += w;
    }
    spans.push(Span::raw(" "));
    (Line::from(spans).right_aligned(), hits)
}
