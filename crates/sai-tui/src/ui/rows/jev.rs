//! 【界面层】【Jev 时间线卡片渲染器】专门渲染 Jev System One 路由预选（`jev_route`）、
//! 权限自动审计（`jev_audit`）与能力申请（`request_capability`）条目，提供紧凑单行摘要、
//! 进行中余烬呼吸动效、清晰裁决着色及点击展开得分明细面板。

use ratatui::text::Span;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::linebreak;
use crate::theme;

use super::{RenderRow, RowAction, RowCopyMeta, ToolLabelStyle};

/// 判断一条工具调用是否属于 Jev 路由/审计/能力申请专属卡片族。
///
/// 参数:
/// - `name`: 工具名称
/// - `kind`: ACP 工具类别
///
/// 返回:
/// - 命中 Jev 专属类型返回 `true`
pub(super) fn is_jev_tool(name: &str, kind: &str) -> bool {
    matches!(kind, "jev_route" | "jev_audit")
        || matches!(
            name.trim().to_ascii_lowercase().as_str(),
            "jev_route" | "jev_audit" | "request_capability"
        )
}

/// 构建 Jev 路由、审计或能力申请时间线卡片（折叠态单行紧凑展示，展开态展示得分与裁决细则）。
///
/// 参数:
/// - `entry_id`: 时间线条目唯一 ID
/// - `name`: 工具名称
/// - `title`: 折叠态单行摘要文案
/// - `kind`: 工具类别（`jev_route` / `jev_audit` / `other`）
/// - `status`: 当前执行状态（`in_progress` / `completed` / `failed` / `escalated` / `degraded`）
/// - `output`: 展开态多行结构化明细文本
/// - `expanded`: 当前是否已点击展开
/// - `width`: 正文区可用列宽
/// - `busy`: 当前会话是否处于活跃回合
/// - `elapsed_ms`: 动画驱动毫秒时间戳
/// - `tool_labels`: 中英文工具动词风格
/// - `out`: 追加渲染结果的行缓冲
#[allow(clippy::too_many_arguments)]
pub(super) fn build_jev_tool(
    entry_id: u64,
    name: &str,
    title: &str,
    kind: &str,
    status: &str,
    output: &str,
    expanded: bool,
    width: u16,
    busy: bool,
    elapsed_ms: u64,
    tool_labels: ToolLabelStyle,
    out: &mut Vec<RenderRow>,
) {
    // 1. 解析状态图标与语义色（放行/命中为绿、拦截为红、降级/转人工为琥珀黄、评估中为余烬动效）
    let st_lower = status.trim().to_ascii_lowercase();
    let (icon, icon_style, badge_style) = match st_lower.as_str() {
        "completed" | "done" | "succeeded" => ("✓", theme::good(), theme::accent()),
        "failed" | "error" | "cancelled" | "canceled" => ("✕", theme::error(), theme::error()),
        "escalated" | "degraded" => ("△", theme::warn(), theme::warn()),
        "pending" => ("◌", theme::warn(), theme::warn()),
        _ => {
            let cell = if busy {
                crate::ui::motion::tool_indicator(elapsed_ms)
            } else {
                crate::ui::motion::background_indicator(elapsed_ms)
            };
            (cell.glyph, cell.style, theme::accent())
        }
    };

    let verb = tool_labels.tool_verb(kind, name, status);
    let clean_title = crate::sanitize::sanitize_inline(title);
    let summary = clean_title
        .strip_prefix("request_capability:")
        .map(str::trim)
        .unwrap_or(clean_title.as_str());
    let has_detail = !output.trim().is_empty();
    let fold_mark = if !has_detail {
        ""
    } else if expanded {
        " ▾"
    } else {
        " ▸"
    };

    // 2. 构造单行紧凑标题：`<图标> <Jev 路由/审计/能力> · <摘要> ▸`
    let prefix_w = icon.width() + 1 + verb.width();
    let fold_w = fold_mark.width();
    let mut header_spans = vec![
        Span::styled(format!("{icon} "), icon_style),
        Span::styled(verb.to_string(), badge_style),
    ];
    if !summary.is_empty() && !summary.eq_ignore_ascii_case(name) {
        let rest_room = usize::from(width)
            .saturating_sub(prefix_w + 3 + fold_w)
            .max(6);
        let summary_style = match st_lower.as_str() {
            "failed" | "error" => theme::error(),
            "escalated" | "degraded" => theme::warn(),
            _ => theme::dim(),
        };
        header_spans.push(Span::styled(" · ", theme::faint()));
        header_spans.push(Span::styled(
            linebreak::clip(summary, rest_room as u16),
            summary_style,
        ));
    }
    if !fold_mark.is_empty() {
        header_spans.push(Span::styled(fold_mark, theme::faint()));
    }

    out.push(RenderRow {
        entry_id,
        spans: header_spans,
        links: Vec::new(),
        buttons: Vec::new(),
        action: if has_detail {
            RowAction::Toggle
        } else {
            RowAction::None
        },
        copy_meta: RowCopyMeta::default(),
    });

    if !expanded || !has_detail {
        return;
    }

    // 3. 展开态逐行呈现得分明细与裁决依据，使用克制缩进与柔和语义色避免视觉噪声
    let body_w = usize::from(width.saturating_sub(4).max(12));
    for raw_line in output.lines() {
        let sanitized = crate::sanitize::sanitize_inline(raw_line);
        if sanitized.trim().is_empty() {
            continue;
        }
        let cells: Vec<&str> = sanitized.graphemes(true).collect();
        let ranges = linebreak::lines(&cells, body_w);
        let total_wraps = ranges.len();
        for (line_idx, range) in ranges.into_iter().enumerate() {
            let (wrap_core_width, wrap_trailing_ws) =
                linebreak::soft_wrap_tail(&cells[range.clone()], line_idx + 1 < total_wraps);
            let seg: String = cells[range].concat();
            let mut spans = vec![Span::styled("  ", theme::faint())];
            spans.extend(style_jev_detail_segment(&seg, line_idx == 0, tool_labels));
            out.push(RenderRow {
                entry_id,
                spans,
                links: Vec::new(),
                buttons: Vec::new(),
                action: RowAction::Toggle,
                copy_meta: RowCopyMeta::wrapped(
                    2,
                    line_idx > 0,
                    wrap_core_width,
                    wrap_trailing_ws,
                ),
            });
        }
    }
}

/// 为展开态明细行按语义前缀赋予克制高亮（不堆叠色块）。
fn style_jev_detail_segment(
    text: &str,
    is_first_line: bool,
    lang: ToolLabelStyle,
) -> Vec<Span<'static>> {
    if !is_first_line {
        return vec![Span::styled(text.to_string(), theme::dim())];
    }
    let en = crate::i18n::is_en(lang);
    let trimmed = text.trim_start();
    if let Some(rest) = trimmed.strip_prefix("裁决: ") {
        let val_style = if rest.contains("放行") {
            theme::good()
        } else if rest.contains("拦截") {
            theme::error()
        } else {
            theme::warn()
        };
        let shown_rest = if en {
            rest.replace("自动放行", "Auto-allow")
                .replace("自动拦截", "Auto-block")
                .replace("放行", "Allow")
                .replace("拦截", "Block")
                .replace("转人工审批", "Escalate to human")
        } else {
            rest.to_string()
        };
        return vec![
            Span::styled(if en { "Verdict: " } else { "裁决: " }, theme::faint()),
            Span::styled(shown_rest, val_style),
        ];
    }
    for (tag, en_label) in [
        ("[工具] ", "[Tool] "),
        ("[技能] ", "[Skill] "),
        ("[记忆] ", "[Memory] "),
    ] {
        if let Some(rest) = trimmed.strip_prefix(tag) {
            let indent_len = text.len().saturating_sub(trimmed.len());
            let mut spans = Vec::new();
            if indent_len > 0 {
                spans.push(Span::raw(text[..indent_len].to_string()));
            }
            spans.push(Span::styled(
                if en { en_label } else { tag }.to_string(),
                theme::accent(),
            ));
            if let Some((item_name, score)) = rest.rsplit_once("  p=") {
                spans.push(Span::styled(item_name.to_string(), theme::text()));
                spans.push(Span::styled(format!("  p={score}"), theme::good()));
            } else {
                spans.push(Span::styled(rest.to_string(), theme::text()));
            }
            return spans;
        }
    }
    if let Some((k, v)) = trimmed.split_once(": ")
        && k.chars().count() <= 8
    {
        return vec![
            Span::styled(format!("{k}: "), theme::faint()),
            Span::styled(v.to_string(), theme::dim()),
        ];
    }
    vec![Span::styled(text.to_string(), theme::dim())]
}
