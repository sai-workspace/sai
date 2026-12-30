//! 底部状态栏渲染模块：左侧展示模型/思考等级/模式/队列与后台计数，
//! 右侧对上下文用量、累计 Token 与缓存命中、当前工作目录及 Git 分支进行分层语义着色。

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use unicode_width::UnicodeWidthStr;

use crate::app::{GoalBadgeTone, QueuedMode};
use crate::linebreak;
use crate::paths;
use crate::theme;

use super::footer_hits::{FooterChip, FooterHits};
use super::format::format_compact_tokens;
use super::{HoverTarget, ViewState, overlay};

/// Git 分支名在底栏中的最大显示列宽（超出时尾部省略，避免挤占路径与用量）。
const MAX_BRANCH_DISPLAY_WIDTH: usize = 20;

/// 绘制底部单行状态栏并返回左侧可点击芯片与右侧上下文/用量区命中热区。
///
/// 参数:
/// - `frame`: 当前渲染帧
/// - `area`: 底部状态栏矩形
/// - `view`: 视图只读状态快照
/// - `show_cwd`: 是否允许在右侧展示工作目录与 Git 分支
///
/// 返回:
/// - 包含各可点击热区的 `FooterHits`
pub(super) fn draw(
    frame: &mut Frame,
    area: Rect,
    view: &ViewState<'_>,
    show_cwd: bool,
) -> FooterHits {
    let mut hits = FooterHits::default();
    if area.width == 0 || area.height == 0 {
        return hits;
    }

    // 1. 先预留右侧核心上下文预警的最小预算，再裁剪绘制左侧可点击芯片，防止模型名过长挤没上下文告警
    let has_ctx = view.transcript.context_window > 0 && view.transcript.context_used > 0;
    let min_right_reserve = if has_ctx && area.width >= 32 {
        8usize
    } else {
        0
    };
    let left_budget = usize::from(area.width).saturating_sub(min_right_reserve);
    let (left_spans, left_w) = build_left_spans(area, view, left_budget, &mut hits);
    frame.render_widget(Paragraph::new(Line::from(left_spans)), area);

    let avail = usize::from(area.width).saturating_sub(left_w + 2);
    if avail == 0 {
        return hits;
    }

    // 2. 分层构建右侧上下文用量与累计 Token/缓存命中着色片段（窄屏自动降级保核心上下文预警）
    let hover_usage = matches!(view.hover, HoverTarget::UsageCell);
    let (usage_spans, usage_w) = build_usage_spans(view, hover_usage, avail);
    let show_usage = usage_w > 0 && usage_w <= avail;

    // 3. 计算工作目录与 Git 分支的可用列宽预算
    let branch_label = view
        .git_branch
        .map(str::trim)
        .filter(|b| !b.is_empty())
        .map(|b| linebreak::clip(b, MAX_BRANCH_DISPLAY_WIDTH as u16));
    let branch_w = branch_label.as_ref().map_or(0, |b| b.width() + 3); // " (" + branch + ")"

    let sep_w = if show_usage { 3 } else { 0 };
    let tail_avail = if show_usage {
        avail.saturating_sub(usage_w + sep_w)
    } else {
        avail
    };

    let collapsed_cwd = if show_cwd && !view.cwd.trim().is_empty() {
        paths::collapse_home_dir(view.cwd.trim())
    } else {
        String::new()
    };

    let (cwd_text, show_branch) = if !collapsed_cwd.is_empty() && tail_avail >= 6 {
        let include_branch = branch_w > 0 && tail_avail >= branch_w + 8;
        let cwd_cap = if include_branch {
            (tail_avail - branch_w).min(36)
        } else {
            tail_avail.min(44)
        };
        let short = overlay::shorten_path_left(&collapsed_cwd, cwd_cap as u16);
        (short, include_branch)
    } else if branch_w > 0 && show_cwd && tail_avail >= branch_w {
        (String::new(), true)
    } else {
        (String::new(), false)
    };

    // 4. 组合右侧全部着色片段并记录目录+分支总列宽，精确对齐 usage_cell 点击热区
    let mut right_spans: Vec<Span<'static>> = Vec::new();
    let mut tail_w_used = 0usize;

    if show_usage {
        right_spans.extend(usage_spans);
    }

    let has_tail = !cwd_text.is_empty() || show_branch;
    if has_tail {
        if show_usage {
            right_spans.push(Span::styled(" · ", theme::faint()));
            tail_w_used += 3;
        }
        if !cwd_text.is_empty() {
            tail_w_used += cwd_text.width();
            right_spans.push(Span::styled(cwd_text.clone(), theme::md_url()));
        }
        if show_branch && let Some(branch) = branch_label {
            let p = theme::palette();
            let prefix = if cwd_text.is_empty() { "(" } else { " (" };
            tail_w_used += prefix.width() + branch.width() + 1;
            right_spans.push(Span::styled(prefix, theme::faint()));
            right_spans.push(Span::styled(branch, Style::new().fg(p.picked)));
            right_spans.push(Span::styled(")", theme::faint()));
        }
    }

    if !right_spans.is_empty() {
        frame.render_widget(
            Paragraph::new(Line::from(right_spans).right_aligned()),
            area,
        );
    }

    if show_usage {
        let w = u16::try_from(usage_w).unwrap_or(0).min(area.width);
        let right_offset = u16::try_from(tail_w_used).unwrap_or(0);
        let x = area
            .right()
            .saturating_sub(right_offset)
            .saturating_sub(w)
            .max(area.x);
        hits.usage_cell = Rect::new(x, area.y, w, 1);
    }
    hits
}

/// 组装底栏左侧模型、思考等级、模式与运行态片段（静态配置收为中性色，瞬态保留强调色并登记可点击热区）。
fn build_left_spans(
    area: Rect,
    view: &ViewState<'_>,
    max_w: usize,
    hits: &mut FooterHits,
) -> (Vec<Span<'static>>, usize) {
    let hover_bg = theme::palette().row_focus_bg;
    let mut left_spans: Vec<Span<'static>> = Vec::new();
    let mut used = 0usize;

    let mut push_item = |text: &str, base: Style, chip: Option<FooterChip>| {
        if text.is_empty() {
            return;
        }
        let sep_w = if left_spans.is_empty() { 0 } else { 3 };
        let avail = max_w.saturating_sub(used + sep_w);
        if avail < 2 {
            return;
        }
        let shown = if text.width() > avail {
            if matches!(
                chip,
                Some(
                    FooterChip::Goal
                        | FooterChip::Model
                        | FooterChip::PersonalInbox
                        | FooterChip::PersonalBots
                )
            ) {
                linebreak::clip(text, avail as u16)
            } else {
                return;
            }
        } else {
            text.to_string()
        };
        if sep_w > 0 {
            left_spans.push(Span::styled(" · ", theme::faint()));
            used += sep_w;
        }
        let w = shown.width();
        let hovered =
            chip.is_some_and(|c| matches!(view.hover, HoverTarget::FooterChip(h) if *h == c));
        let style = if hovered {
            base.bg(hover_bg).add_modifier(Modifier::UNDERLINED)
        } else {
            base
        };
        if let Some(c) = chip {
            let rect = Rect::new(
                area.x.saturating_add(u16::try_from(used).unwrap_or(0)),
                area.y,
                u16::try_from(w).unwrap_or(0),
                1,
            );
            match c {
                FooterChip::Model => hits.model = rect,
                FooterChip::Effort => hits.effort = rect,
                FooterChip::Mode => hits.mode = rect,
                FooterChip::QueueMode => hits.queue_mode = rect,
                FooterChip::Queue => hits.queue = rect,
                FooterChip::Goal => hits.goal = rect,
                FooterChip::PersonalInbox => hits.personal_inbox = rect,
                FooterChip::PersonalBots => hits.personal_bots = rect,
            }
        }
        left_spans.push(Span::styled(shown, style));
        used += w;
    };

    let lang = view.tool_labels;
    if view.personal_inbox_pending > 0 || view.active_bot_label.is_some() {
        let (label, style) = inbox_label(view.personal_inbox_pending);
        push_item(&label, style, Some(FooterChip::PersonalInbox));
    }
    if let Some(tab) = view.child_tabs.current() {
        // 【子会话】【底栏】共用普通会话的排版、悬停和点击区域，配置来自当前 Worker
        for (key, chip) in [
            ("model", FooterChip::Model),
            ("thought_level", FooterChip::Effort),
        ] {
            if let Some(opt) = tab.controls.option(key).filter(|o| !o.options.is_empty()) {
                let text = opt
                    .options
                    .iter()
                    .find(|o| o.value == opt.current_value && !o.name.is_empty())
                    .map_or(opt.current_value.as_str(), |o| o.name.as_str());
                let label = if text.is_empty() {
                    opt.name.as_str()
                } else {
                    text
                };
                let budget = if chip == FooterChip::Model {
                    (area.width / 2).max(8)
                } else {
                    16
                };
                push_item(&linebreak::clip(label, budget), theme::model(), Some(chip));
            } else if chip == FooterChip::Model {
                push_item(
                    &linebreak::clip(&tab.controls.model, area.width / 2),
                    theme::model(),
                    None,
                );
            }
        }
        let hint = if view.permission.is_some() {
            "等待审批"
        } else if tab.pending_send.is_some() {
            "正在发送"
        } else if tab.kind == crate::app::child_tabs::ChildKind::Interactive {
            "Enter 发送给 Worker"
        } else {
            "只读"
        };
        push_item(
            &format!("{hint} {}", tab.worker_id.as_deref().unwrap_or_default()),
            theme::dim(),
            None,
        );
        if let Some(name) = view.active_bot_label {
            push_item(
                &format!("Bot {}", linebreak::clip(name, 18)),
                theme::accent_bold(),
                Some(FooterChip::PersonalBots),
            );
        }
        push_item("Esc 返回", theme::faint(), None);
        return (left_spans, used);
    }
    if let Some(bot_name) = view.active_bot_label {
        let label = format!("Bot {}", linebreak::clip(bot_name, 18));
        push_item(&label, theme::accent_bold(), Some(FooterChip::PersonalBots));
    }
    // 1. 【终端】【目标优先】在模型名称之前分配目标热区，窄屏时保留状态与上下文余量
    if let Some(gv) = view.current_goal {
        let started = view
            .transcript
            .turn_started
            .filter(|_| view.busy && !view.mode_label.eq_ignore_ascii_case("plan"));
        let (label, tone) = gv.footer_badge(started, lang, view.persistent);
        let style = match tone {
            GoalBadgeTone::Active => theme::accent_bold(),
            GoalBadgeTone::Paused => theme::dim(),
            GoalBadgeTone::Warning => theme::warn().add_modifier(Modifier::BOLD),
            GoalBadgeTone::Complete => theme::good().add_modifier(Modifier::BOLD),
        };
        push_item(&label, style, Some(FooterChip::Goal));
    } else if view.persistent {
        let label = crate::i18n::t(lang, "持续 · 待命", "Persistent · idle");
        push_item(label, theme::accent_bold(), Some(FooterChip::Goal));
    }
    let model_shown = crate::i18n::localize_banner(view.model_label, lang);
    push_item(&model_shown, theme::model(), Some(FooterChip::Model));
    push_item(view.effort_label, theme::dim(), Some(FooterChip::Effort));
    let mode_style = if view.mode_label.eq_ignore_ascii_case("yolo") {
        theme::warn().add_modifier(Modifier::BOLD)
    } else if view.mode_label.eq_ignore_ascii_case("plan") {
        theme::accent()
    } else {
        theme::faint()
    };
    push_item(view.mode_label, mode_style, Some(FooterChip::Mode));
    if view.queued_mode == QueuedMode::SendImmediately {
        push_item(
            view.queued_mode.short_label_styled(lang),
            theme::warn(),
            Some(FooterChip::QueueMode),
        );
    }
    if view.queued_count > 0 {
        let q_label = crate::i18n::ui_copy::footer_queue_chip(lang, view.queued_count);
        push_item(&q_label, theme::accent(), Some(FooterChip::Queue));
    }
    if !view.background_tasks.is_empty() {
        let bg_label = format!(
            "{} {}",
            view.tool_labels.background_short_label(),
            view.background_tasks.len()
        );
        push_item(&bg_label, theme::accent(), None);
    }
    (left_spans, used)
}

/// 分层组装右侧紧凑上下文与缓存命中率片段：统一格式 `414k/1M(39.5%,Σ95%)`，窄屏逐级降级保上下文占比。
fn build_usage_spans(
    view: &ViewState<'_>,
    hovered: bool,
    avail: usize,
) -> (Vec<Span<'static>>, usize) {
    let p = theme::palette();
    let style_with_hover = |base: Style| {
        if hovered {
            base.bg(p.row_focus_bg).add_modifier(Modifier::UNDERLINED)
        } else {
            base
        }
    };

    let ctx_part = if view.transcript.context_window > 0 && view.transcript.context_used > 0 {
        let pct =
            (view.transcript.context_used as f64 / view.transcript.context_window as f64) * 100.0;
        let base_ctx_style = if pct >= 85.0 {
            theme::error()
        } else if pct >= 60.0 {
            theme::warn()
        } else {
            theme::thought()
        };
        let pct_style = if pct >= 60.0 {
            base_ctx_style.add_modifier(Modifier::BOLD)
        } else {
            base_ctx_style
        };
        let ratio = format!(
            "{}/{}",
            format_compact_tokens(view.transcript.context_used),
            format_compact_tokens(view.transcript.context_window),
        );
        let pct_text = format!("{pct:.1}%");
        Some((ratio, pct_text, base_ctx_style, pct_style))
    } else {
        None
    };

    let denom = view.transcript.total_input + view.transcript.total_cached_read;
    let cache_part = if denom > 0 && view.transcript.total_cached_read > 0 {
        let hit_pct = (view.transcript.total_cached_read * 100) / denom;
        let hit_style = if hit_pct >= 50 {
            theme::good()
        } else {
            theme::dim()
        };
        Some((format!("Σ{hit_pct}%"), hit_style))
    } else {
        None
    };

    // 3 级紧凑退化：`414k/1M(39.5%,Σ95%)` -> `39.5%,Σ95%` -> `39.5%`
    let build = |include_ratio: bool, include_cache: bool| {
        let mut spans: Vec<Span<'static>> = Vec::new();
        let mut width = 0usize;
        let push =
            |spans: &mut Vec<Span<'static>>, width: &mut usize, text: String, style: Style| {
                *width += text.width();
                spans.push(Span::styled(text, style_with_hover(style)));
            };

        if let Some((ratio, pct_text, ratio_style, pct_style)) = &ctx_part {
            if include_ratio {
                push(&mut spans, &mut width, ratio.clone(), *ratio_style);
                push(&mut spans, &mut width, "(".to_string(), theme::faint());
                push(&mut spans, &mut width, pct_text.clone(), *pct_style);
                if include_cache && let Some((hit_text, hit_style)) = &cache_part {
                    push(&mut spans, &mut width, ",".to_string(), theme::faint());
                    push(&mut spans, &mut width, hit_text.clone(), *hit_style);
                }
                push(&mut spans, &mut width, ")".to_string(), theme::faint());
            } else {
                push(&mut spans, &mut width, pct_text.clone(), *pct_style);
                if include_cache && let Some((hit_text, hit_style)) = &cache_part {
                    push(&mut spans, &mut width, ",".to_string(), theme::faint());
                    push(&mut spans, &mut width, hit_text.clone(), *hit_style);
                }
            }
        } else if include_cache && let Some((hit_text, hit_style)) = &cache_part {
            push(&mut spans, &mut width, hit_text.clone(), *hit_style);
        }
        (spans, width)
    };

    for (inc_ratio, inc_cache) in [(true, true), (false, true), (false, false)] {
        let (spans, w) = build(inc_ratio, inc_cache);
        if w > 0 && w <= avail {
            return (spans, w);
        }
    }
    (Vec::new(), 0)
}

/// 【终端界面】【收件箱入口】按待处理数 count 返回底栏标签与强调样式
pub(super) fn inbox_label(count: usize) -> (String, Style) {
    if count == 0 {
        ("Needs You".into(), theme::dim())
    } else {
        (
            format!("Needs You ({count})"),
            theme::warn().add_modifier(Modifier::BOLD),
        )
    }
}

#[cfg(test)]
mod tests {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use unicode_width::UnicodeWidthStr;

    use crate::app::App;
    use crate::theme::{self, ThemePreset};
    use crate::ui::rows::ToolLabelStyle;

    #[test]
    fn footer_colors_usage_cache_cwd_and_branch_distinctly_and_aligns_usage_hitbox() {
        theme::init(ThemePreset::CatppuccinMocha, true);
        let p = theme::palette();

        let dir = std::env::temp_dir().join(format!("agy_tui_footer_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join(".git")).unwrap();
        std::fs::write(dir.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();

        let mut app = App::new(None, dir.to_string_lossy().into_owned(), None, false, true);
        app.transcript.context_used = 414_000;
        app.transcript.context_window = 1_000_000;
        app.transcript.total_input = 190_000;
        app.transcript.total_output = 60_000;
        app.transcript.total_cached_read = 3_610_000;

        let mut term = Terminal::new(TestBackend::new(120, 30)).unwrap();
        term.draw(|f| app.render(f)).unwrap();

        let buf = term.backend().buffer();
        let footer_y = 29u16;
        let mut row_text = String::new();
        let mut x = 0u16;
        while x < 120 {
            let sym = buf[(x, footer_y)].symbol();
            row_text.push_str(sym);
            x += u16::try_from(sym.width()).unwrap_or(1).max(1);
        }

        // 1. 验证右侧统一采用 `414k/1M(41.4%,Σ95%)` 格式，不展示累计缓存数量
        assert!(
            row_text.contains("414k/1M(41.4%,Σ95%)"),
            "expected unified compact usage: {row_text:?}"
        );
        assert!(
            row_text.contains("(main)"),
            "missing git branch: {row_text:?}"
        );

        // 2. 验证各段采用不同的语义前景色
        let find_col = |needle: &str| -> u16 {
            let byte_idx = row_text.find(needle).expect("needle in footer");
            row_text[..byte_idx].width() as u16
        };
        let ratio_col = find_col("414k/1M");
        let pct_col = find_col("41.4%");
        let cache_col = find_col("Σ95%");
        let branch_col = find_col("main");

        assert_eq!(buf[(ratio_col, footer_y)].fg, p.thought);
        assert_eq!(buf[(pct_col, footer_y)].fg, p.thought);
        assert_eq!(buf[(cache_col, footer_y)].fg, p.good);
        assert_eq!(buf[(branch_col, footer_y)].fg, p.picked);

        // 3. 验证 usage_cell 热区严格覆盖紧凑用量段，不偏移到路径/分支上
        let hit = app.last_hits.footer.usage_cell;
        assert_eq!(hit.y, footer_y);
        assert_eq!(hit.x, ratio_col);
        assert!(hit.right() <= find_col("(main)"));
        assert!(
            app.last_hits.footer.model.width > 0,
            "footer model chip should be clickable"
        );

        // 4. 英文语义风格下同样统一保持 `414k/1M(41.4%,Σ95%)`
        app.tool_labels = ToolLabelStyle::Semantic;
        term.draw(|f| app.render(f)).unwrap();
        let en_buf = term.backend().buffer();
        let mut en_row = String::new();
        let mut ex = 0u16;
        while ex < 120 {
            let sym = en_buf[(ex, footer_y)].symbol();
            en_row.push_str(sym);
            ex += u16::try_from(sym.width()).unwrap_or(1).max(1);
        }
        assert!(
            en_row.contains("414k/1M(41.4%,Σ95%)"),
            "expected unified en compact usage: {en_row:?}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
