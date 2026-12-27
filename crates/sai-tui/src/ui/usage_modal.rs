//! 【TUI 额度面板】【模态弹窗渲染】绘制 `/usage` 居中额度浮层：
//! 1. 按模型分组展示每周与 5 小时余量、语义着色 `▰▱` 进度条与本地化重置倒计时；
//! 2. 彻底隐藏服务端 `1970-01-01` 纪元零点，优雅提示「满额 · 未计周期」；
//! 3. 支持首次异步加载动效、SWR 缓存零延迟秒开、静默刷新徽标、窄屏自适应换行与可点击底栏。

use std::time::Instant;

use chrono::Utc;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Paragraph};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::app::usage_modal::{UsageCacheState, UsageModalState};
use crate::i18n::{UiLang, is_en, t};
use crate::linebreak;
use crate::theme;
use crate::usage::format::{
    format_freshness, format_percent, format_reset_summary, format_source_tag, format_window_label,
};
use crate::usage::{UsageBucket, UsageGroup, UsageProvider, UsageSnapshot};

use super::HoverTarget;
use super::motion;
use super::overlay_hits::{OverlayFooterAction, UsageModalHits, build_right_hint_line};
use super::pulse_line::draw_scrollbar_styled;

/// 【TUI 额度面板】【绘制弹窗】渲染居中账号额度弹窗并返回精确点击热区与滚动边界。
///
/// 参数:
/// - `frame`: ratatui 渲染帧
/// - `area`: 终端整屏矩形
/// - `modal`: 弹窗滚动状态
/// - `cache`: 跨打开周期额度缓存与加载态
/// - `started_at`: 应用启动单调时刻（驱动萤火加载动效）
/// - `hover`: 当前鼠标悬停目标
/// - `lang`: 当前界面语言风格
///
/// 返回:
/// - 包含外框矩形、底栏按钮热区与最大滚动偏移的 [`UsageModalHits`]
pub fn draw(
    frame: &mut Frame,
    area: Rect,
    modal: &UsageModalState,
    cache: &UsageCacheState,
    started_at: Instant,
    hover: &HoverTarget,
    lang: UiLang,
) -> UsageModalHits {
    if let Some(stats) = modal.stats.as_deref() {
        return super::usage_stats::draw(frame, area, modal, stats, hover, lang);
    }
    let max_w = area.width.max(1);
    let max_h = area.height.max(1);
    let w = area
        .width
        .saturating_sub(4)
        .clamp(42.min(max_w), 78.min(max_w));

    // 1. 先按内容宽度排版全部正文行，再计算紧凑适中的弹窗高度
    let inner_w = w.saturating_sub(4).max(16);
    let elapsed_ms = motion::elapsed_ms(started_at.elapsed());
    let lines = build_body_lines(cache, inner_w, elapsed_ms, lang);
    let desired_h = (lines.len() as u16).saturating_add(4);
    let h = desired_h
        .clamp(
            9.min(max_h),
            area.height.saturating_sub(4).max(9.min(max_h)),
        )
        .min(max_h);

    let x = area.x + area.width.saturating_sub(w) / 2;
    let y = area.y + area.height.saturating_sub(h) / 2;
    let popup = Rect::new(x, y, w, h);

    let mut hits = UsageModalHits {
        popup,
        ..UsageModalHits::default()
    };

    let p = theme::palette();
    frame.render_widget(super::ClearOverlay, popup);

    // 2. 顶部标题与右侧实时状态徽标（加载中 / 缓存新鲜度）
    let title_line = build_title_line(cache, elapsed_ms, w.saturating_sub(4), lang);

    // 3. 底部可点击动作热区（R 刷新 · C 复制 · Esc 关闭）
    let bottom_y = popup.bottom().saturating_sub(1);
    let has_snap = cache.snapshot.is_some();
    let mut segs: Vec<(&str, Option<OverlayFooterAction>)> = Vec::with_capacity(6);
    segs.push((
        t(lang, "S 统计", "S Stats"),
        Some(OverlayFooterAction::UsageSwitch),
    ));
    segs.push((" · ", None));
    segs.push((
        t(lang, "R 刷新", "R Refresh"),
        Some(OverlayFooterAction::Refresh),
    ));
    if has_snap {
        segs.push((" · ", None));
        segs.push((t(lang, "C 复制", "C Copy"), Some(OverlayFooterAction::Copy)));
    }
    segs.push((" · ", None));
    segs.push((
        t(lang, "Esc 关闭", "Esc Close"),
        Some(OverlayFooterAction::Close),
    ));
    let (hint_line, footer_actions) = build_right_hint_line(popup, bottom_y, &segs, hover);
    hits.footer_actions = footer_actions;

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(theme::accent())
        .title_top(title_line)
        .title_bottom(hint_line)
        .style(Style::new().bg(p.panel_bg).fg(p.text));
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    if inner.height == 0 || inner.width < 8 {
        return hits;
    }

    // 4. 正文留白与垂直滚动窗口（超出弹窗高度时右侧自动呈现细滚动条）
    let body_area = Rect::new(
        inner.x.saturating_add(1),
        inner.y.saturating_add(1),
        inner.width.saturating_sub(2).max(1),
        inner.height.saturating_sub(1).max(1),
    );
    let visible_rows = usize::from(body_area.height);
    let total_rows = lines.len();
    let max_scroll = total_rows.saturating_sub(visible_rows);
    let scroll = modal.scroll.min(max_scroll);

    hits.visible_rows = visible_rows;
    hits.max_scroll = max_scroll;

    let text_area = if max_scroll > 0 && body_area.width > 3 {
        Rect::new(
            body_area.x,
            body_area.y,
            body_area.width.saturating_sub(2),
            body_area.height,
        )
    } else {
        body_area
    };
    let slice_end = (scroll + visible_rows).min(total_rows);
    let visible_lines: Vec<Line<'static>> = lines[scroll..slice_end].to_vec();
    frame.render_widget(Paragraph::new(visible_lines), text_area);

    if max_scroll > 0 && body_area.width > 2 {
        let sb_rect = Rect::new(
            body_area.right().saturating_sub(1),
            body_area.y,
            1,
            body_area.height,
        );
        draw_scrollbar_styled(frame, sb_rect, total_rows, visible_rows, scroll, false);
    }

    hits
}

/// 构造顶边框标题行（主标题 + 右侧实时刷新态或缓存新鲜度）。
fn build_title_line(
    cache: &UsageCacheState,
    elapsed_ms: u64,
    budget: u16,
    lang: UiLang,
) -> Line<'static> {
    let base = format!("{} (/usage)", cache.provider.heading(lang));
    let mut spans = vec![Span::styled(
        format!(
            " {} ",
            linebreak::clip(&base, budget.saturating_sub(12).max(12))
        ),
        theme::accent_bold(),
    )];
    if cache.loading {
        let cell = motion::tool_indicator(elapsed_ms);
        spans.push(Span::styled(format!("{} ", cell.glyph), cell.style));
        spans.push(Span::styled(
            format!("{} ", t(lang, "查询中…", "Fetching…")),
            theme::dim(),
        ));
    } else if let Some(snap) = &cache.snapshot {
        let fresh = format_freshness(snap.fetched_at.elapsed(), lang);
        spans.push(Span::styled(format!("· {fresh} "), theme::faint()));
    }
    Line::from(spans)
}

/// 按当前缓存、加载态与错误态组装弹窗正文行列表。
fn build_body_lines(
    cache: &UsageCacheState,
    width: u16,
    elapsed_ms: u64,
    lang: UiLang,
) -> Vec<Line<'static>> {
    let mut lines: Vec<Line<'static>> = Vec::new();
    let w = width.max(16);

    // 1. 首次加载尚无快照时展示居中萤火探测动效与低干扰说明
    if cache.snapshot.is_none() {
        if cache.loading {
            lines.push(Line::default());
            let mut probe = motion::probe_spans(elapsed_ms);
            probe.push(Span::raw("  "));
            probe.push(Span::styled(
                match cache.provider {
                    UsageProvider::Agy => t(
                        lang,
                        "正在查询 AGY 账号额度…",
                        "Fetching AGY account quota…",
                    ),
                    UsageProvider::Codex => t(
                        lang,
                        "正在查询 Codex 账号额度…",
                        "Fetching Codex account quota…",
                    ),
                },
                theme::text(),
            ));
            lines.push(Line::from(probe));
            lines.push(Line::default());
            lines.push(Line::from(vec![Span::styled(
                linebreak::clip(
                    match cache.provider {
                        UsageProvider::Agy => t(
                            lang,
                            "正在后台运行 agy usage，按 Esc 返回",
                            "Running agy usage in the background. Press Esc to return.",
                        ),
                        UsageProvider::Codex => t(
                            lang,
                            "使用当前 Codex ACP 连接，按 Esc 返回",
                            "Using the current Codex ACP connection. Press Esc to return.",
                        ),
                    },
                    w,
                ),
                theme::dim(),
            )]));
            return lines;
        }
        if let Some(err) = &cache.error {
            lines.push(Line::from(vec![
                Span::styled("× ", theme::error()),
                Span::styled(
                    t(lang, "额度查询失败", "Failed to fetch quota"),
                    theme::error(),
                ),
            ]));
            lines.push(Line::default());
            for raw_line in err.lines() {
                let cells: Vec<&str> = raw_line.graphemes(true).collect();
                for range in linebreak::lines(&cells, usize::from(w)) {
                    lines.push(Line::from(Span::styled(
                        cells[range].concat(),
                        theme::text(),
                    )));
                }
            }
            lines.push(Line::default());
            lines.push(Line::from(Span::styled(
                linebreak::clip(
                    match cache.provider {
                        UsageProvider::Agy => t(
                            lang,
                            "请确认已登录 agy CLI 或在 /acp config 配置入口命令，按 R 重试",
                            "Verify agy CLI login or path in /acp config, then press R to retry",
                        ),
                        UsageProvider::Codex => t(
                            lang,
                            "按 R 重试，按 Esc 返回",
                            "Press R to retry or Esc to return.",
                        ),
                    },
                    w,
                ),
                theme::dim(),
            )));
            return lines;
        }
    }

    let Some(snapshot) = &cache.snapshot else {
        return lines;
    };

    // 2. 若本次后台刷新出错但存在旧快照，在顶部保留轻量告警而不抹掉已有数据
    if let Some(err) = &cache.error {
        let prefix = t(
            lang,
            "! 刷新失败（显示上次缓存）：",
            "! Refresh failed (cached): ",
        );
        lines.push(Line::from(vec![
            Span::styled(prefix, theme::warn()),
            Span::styled(
                linebreak::clip(err, w.saturating_sub(prefix.width() as u16).max(8)),
                theme::dim(),
            ),
        ]));
        lines.push(Line::default());
    }

    // 3. 分组绘制各模型家族额度卡片与可视化进度条
    let now_utc = Utc::now();
    for (idx, group) in snapshot.groups.iter().enumerate() {
        if idx > 0 {
            lines.push(Line::default());
        }
        append_group_lines(&mut lines, group, now_utc, w, lang);
    }

    // 4. 底部元数据汇总（更新时间、查询耗时、采集来源与缓存策略）
    lines.push(Line::default());
    lines.push(build_meta_footer(snapshot, w, lang));
    lines
}

/// 追加单个模型分组的标题、包含模型副标题与各额度桶进度条行。
fn append_group_lines(
    lines: &mut Vec<Line<'static>>,
    group: &UsageGroup,
    now_utc: chrono::DateTime<Utc>,
    width: u16,
    lang: UiLang,
) {
    // 1. 分组标题行
    lines.push(Line::from(vec![
        Span::styled("◆ ", theme::accent()),
        Span::styled(
            linebreak::clip(
                crate::usage::format::group_title(&group.name, lang),
                width.saturating_sub(2).max(8),
            ),
            theme::accent_bold(),
        ),
    ]));

    // 2. 该组涵盖的模型清单（若 JSON 提供则紧凑折一行展示，超宽优雅省略）
    if !group.models.is_empty() {
        let joined = group.models.join(" · ");
        lines.push(Line::from(vec![
            Span::raw("  "),
            Span::styled(
                linebreak::clip(&joined, width.saturating_sub(2).max(8)),
                theme::faint(),
            ),
        ]));
    }

    // 3. 每个周期额度桶：自适应宽窄终端排布进度条、百分比与重置倒计时
    for bucket in &group.buckets {
        append_bucket_lines(lines, bucket, now_utc, width, lang);
    }
    for detail in &group.details {
        let text = crate::usage::format::format_detail(detail, lang);
        lines.push(Line::from(vec![
            Span::raw("  "),
            Span::styled(
                linebreak::clip(&text, width.saturating_sub(2)),
                theme::dim(),
            ),
        ]));
    }
}

/// 追加单个额度桶的可视化进度条与重置倒计时行（窄屏自动将重置时间换至缩进次行避免截断）。
fn append_bucket_lines(
    lines: &mut Vec<Line<'static>>,
    bucket: &UsageBucket,
    now_utc: chrono::DateTime<Utc>,
    width: u16,
    lang: UiLang,
) {
    let win_raw = format_window_label(bucket, lang);
    let label_col = if is_en(lang) { 8usize } else { 10usize };
    let win_padded = pad_to_width(&win_raw, label_col);

    let pct_str = format_percent(bucket.remaining_fraction);
    let pct_padded = format!("{pct_str:>5}");
    let (reset_str, is_idle) = format_reset_summary(bucket, now_utc, lang);

    let bar_style = quota_style(bucket.remaining_fraction);
    let reset_style = if is_idle {
        theme::faint()
    } else {
        theme::dim()
    };

    let wide_bar = 16usize;
    let inline_need = 2 + label_col + 2 + wide_bar + 1 + 5 + 3 + reset_str.width();

    if usize::from(width) >= inline_need {
        let (filled, empty) = progress_bar_parts(bucket.remaining_fraction, wide_bar);
        lines.push(Line::from(vec![
            Span::raw("  "),
            Span::styled(win_padded, theme::text()),
            Span::raw("  "),
            Span::styled("▰".repeat(filled), bar_style),
            Span::styled("▱".repeat(empty), theme::faint()),
            Span::raw(" "),
            Span::styled(pct_padded, bar_style),
            Span::styled(" · ", theme::faint()),
            Span::styled(reset_str, reset_style),
        ]));
    } else {
        // 窄终端将进度条放在主行、重置时间放在对齐次行，保证百分比与重置倒计时均完整可读
        let bar_w = usize::from(width)
            .saturating_sub(2 + label_col + 2 + 1 + 5)
            .clamp(6, 16);
        let (filled, empty) = progress_bar_parts(bucket.remaining_fraction, bar_w);
        lines.push(Line::from(vec![
            Span::raw("  "),
            Span::styled(win_padded, theme::text()),
            Span::raw("  "),
            Span::styled("▰".repeat(filled), bar_style),
            Span::styled("▱".repeat(empty), theme::faint()),
            Span::raw(" "),
            Span::styled(pct_padded, bar_style),
        ]));
        lines.push(Line::from(vec![
            Span::raw("    "),
            Span::styled(
                linebreak::clip(&reset_str, width.saturating_sub(4).max(8)),
                reset_style,
            ),
        ]));
    }
}

/// 根据剩余额度比例返回分级语义配色（充足绿、偏低黄、告急红）。
fn quota_style(remaining_fraction: f64) -> Style {
    if remaining_fraction < 0.20 {
        theme::error()
    } else if remaining_fraction < 0.50 {
        theme::warn()
    } else {
        theme::good()
    }
}

/// 按剩余比例计算实心/空心进度格数量（非零时至少亮 1 格；未满 100% 时保留 1 格空槽区分满额）。
fn progress_bar_parts(remaining_fraction: f64, bar_w: usize) -> (usize, usize) {
    let clamped = remaining_fraction.clamp(0.0, 1.0);
    let raw = (clamped * bar_w as f64).round() as usize;
    let mut filled = if clamped > 0.0 { raw.max(1) } else { 0 }.min(bar_w);
    if clamped < 0.995 && bar_w >= 2 && filled == bar_w {
        filled = bar_w - 1;
    }
    (filled, bar_w.saturating_sub(filled))
}

/// 将字符串按终端显示宽度右补空格对齐到 `target_w` 列。
fn pad_to_width(s: &str, target_w: usize) -> String {
    let w = s.width();
    if w >= target_w {
        s.to_string()
    } else {
        format!("{s}{}", " ".repeat(target_w - w))
    }
}

/// 构造底部紧凑采集元数据行（更新时间、耗时与数据源）。
fn build_meta_footer(snapshot: &UsageSnapshot, width: u16, lang: UiLang) -> Line<'static> {
    let time_s = snapshot.fetched_wall.format("%H:%M:%S");
    let latency = format!("{:.1}s", snapshot.elapsed_ms as f64 / 1000.0);
    let src = format_source_tag(snapshot.source);
    let text = if is_en(lang) {
        format!("Updated {time_s} ({latency}) · {src} · 60s cache")
    } else {
        format!("更新于 {time_s}（耗时 {latency}）· {src} · 缓存 60s")
    };
    Line::from(Span::styled(linebreak::clip(&text, width), theme::faint()))
}
