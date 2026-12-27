//! 【权限确认抽屉】负责工具权限审批卡的去重排版、多行 Shell 语法高亮折行、
//! 动态高度计算与超长命令/参数滚动预览，确保用户在批准执行前能完整核对全部命令内容。

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Paragraph};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::acp::PermissionRequest;
use crate::linebreak;
use crate::markdown;
use crate::sanitize;
use crate::theme;

use super::HoverTarget;
use super::overlay_hits::{OverlayFooterAction, PermissionHits, build_right_hint_line};

/// 权限详情的结构化载体。
enum PermissionDetail {
    Shell(String),
    Path(String),
    RawJson(String),
    None,
}

/// 经过去重解析后的抽屉头部与详情载荷。
struct ResolvedPermissionContent {
    /// 紧凑工具名徽标（嵌入顶边框如 `△ 权限确认 · bash`，避免正文重复占行）
    badge: Option<String>,
    /// 可选 Jev 审计超时或降级归因行（置顶展示，自动计入抽屉高度）
    audit_note: Option<String>,
    /// 非重复的独立描述标题行（仅当 `req.title` 与命令/路径语义不同时保留）
    title_line: Option<String>,
    /// 完整命令/路径/参数明细
    detail: PermissionDetail,
}

/// 计算抽屉内框可用文本区（宽屏下左右各留 1 列呼吸空白，极窄屏自动退让）。
fn content_inner_rect(area: Rect) -> Rect {
    let raw = Rect::new(
        area.x.saturating_add(1),
        area.y.saturating_add(1),
        area.width.saturating_sub(2),
        area.height.saturating_sub(2),
    );
    if raw.width >= 10 {
        Rect::new(raw.x + 1, raw.y, raw.width - 2, raw.height)
    } else {
        raw
    }
}

/// 计算权限审批抽屉的自适应高度（含上下边框、完整折行命令明细、分隔空白与选项列表）。
///
/// 参数:
/// - `req`: 当前权限审批请求
/// - `width`: 抽屉外框总宽度（含左右边框）
/// - `max_height`: 当前终端允许分配给抽屉的最大高度
///
/// 返回:
/// - 夹紧在 `[1.min(max_height), max_height]` 范围内的抽屉外框高度
pub fn permission_drawer_height(req: &PermissionRequest, width: u16, max_height: u16) -> u16 {
    if max_height == 0 {
        return 0;
    }
    let raw_w = width.saturating_sub(2);
    let inner_w = if raw_w >= 10 { raw_w - 2 } else { raw_w }.max(1);
    let resolved = resolve_header_and_detail(req);
    let detail_lines = build_detail_lines(&resolved, inner_w);
    let detail_rows = detail_lines.len() as u16;
    let opt_rows = (req.options.len() as u16).max(1);
    let sep_rows = u16::from(detail_rows > 0);
    let ideal = 2u16
        .saturating_add(detail_rows)
        .saturating_add(sep_rows)
        .saturating_add(opt_rows);
    ideal.clamp(1u16.min(max_height), max_height)
}

/// 绘制底部权限审批抽屉，并返回选项热区、详情滚动区与最大可滚动行数。
///
/// 参数:
/// - `frame`: 当前渲染帧
/// - `area`: 抽屉外框区域
/// - `req`: 服务端发起的权限请求
/// - `selected`: 当前高亮选项索引
/// - `detail_scroll`: 超长命令/详情预览区的垂直滚动偏移（行）
/// - `hover`: 当前悬停目标
///
/// 返回:
/// - 含外框、详情滚动区、各可见选项行与底栏按钮的 `PermissionHits`
pub fn draw_permission_drawer(
    frame: &mut Frame,
    area: Rect,
    req: &PermissionRequest,
    selected: usize,
    detail_scroll: usize,
    hover: &HoverTarget,
    lang: crate::i18n::UiLang,
) -> PermissionHits {
    let mut hits = PermissionHits {
        area,
        detail_area: Rect::default(),
        detail_max_scroll: 0,
        options: Vec::with_capacity(req.options.len()),
        footer_actions: Vec::new(),
    };
    let p = theme::palette();
    frame.render_widget(super::ClearOverlay, area);

    // 1. 解析去重后的工具徽标与完整折行明细
    let resolved = resolve_header_and_detail(req);
    let inner = content_inner_rect(area);
    let inner_w = inner.width.max(1);
    let inner_h = usize::from(inner.height);
    let detail_lines = build_detail_lines(&resolved, inner_w);
    let detail_total = detail_lines.len();
    let opt_total = req.options.len();

    // 2. 在有限高度内平衡详情区与选项区：保障至少可见关键选项，长命令尽量展开完整展示
    let min_opt_rows = if inner_h >= 6 {
        opt_total.min(3)
    } else {
        opt_total.min(1)
    };
    let (visible_detail_rows, add_blank_sep) = if detail_total == 0 {
        (0, false)
    } else if detail_total + 1 + opt_total <= inner_h || detail_total + min_opt_rows < inner_h {
        (detail_total, true)
    } else {
        let cap = inner_h.saturating_sub(min_opt_rows);
        (detail_total.min(cap), false)
    };
    let max_detail_scroll = detail_total.saturating_sub(visible_detail_rows);
    let eff_scroll = detail_scroll.min(max_detail_scroll);
    hits.detail_max_scroll = max_detail_scroll;

    // 3. 构造顶栏标题（融合去重后的工具徽标、可选 Jev 审计降级标签与长命令滚动进度）及底栏交互提示
    use crate::i18n::{is_en, t};
    let audit_badge = req
        .audit_escalation
        .as_ref()
        .map(|esc| esc.kind.drawer_badge());
    let head = t(lang, "△ 权限确认", "△ Permission Required");
    let title_text = match (
        resolved.badge.as_deref().filter(|s| !s.is_empty()),
        audit_badge,
    ) {
        (Some(tag), Some(ab)) => format!(" {head} · {tag} · {ab} "),
        (Some(tag), None) => format!(" {head} · {tag} "),
        (None, Some(ab)) => format!(" {head} · {ab} "),
        (None, None) => format!(" {head} "),
    };
    let bottom_y = area.bottom().saturating_sub(1);
    let mut footer_segs: Vec<(&str, Option<OverlayFooterAction>)> = Vec::with_capacity(5);
    if max_detail_scroll > 0 && area.width >= 68 {
        footer_segs.push((t(lang, "PgUp/PgDn 滚览 · ", "PgUp/PgDn Scroll · "), None));
    }
    footer_segs.push((t(lang, "↑↓/点击 选择 · ", "↑↓/Click Select · "), None));
    footer_segs.push((
        t(lang, "Enter 确认", "Enter Confirm"),
        Some(OverlayFooterAction::Confirm),
    ));
    footer_segs.push((" · ", None));
    footer_segs.push((
        t(lang, "Esc 拒绝", "Esc Deny"),
        Some(OverlayFooterAction::Close),
    ));
    let (hint_line, footer_actions) = build_right_hint_line(area, bottom_y, &footer_segs, hover);
    hits.footer_actions = footer_actions;

    let mut block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(theme::warn())
        .title_top(Line::styled(
            title_text,
            theme::warn().add_modifier(Modifier::BOLD),
        ))
        .title_bottom(hint_line)
        .style(Style::new().bg(p.panel_bg).fg(p.text));

    if max_detail_scroll > 0 {
        let first_row = eff_scroll + 1;
        let last_row = (eff_scroll + visible_detail_rows).min(detail_total);
        let range_lbl = if is_en(lang) {
            format!(" Command {first_row}-{last_row}/{detail_total} ")
        } else {
            format!(" 命令 {first_row}-{last_row}/{detail_total} 行 ")
        };
        block = block.title_top(Line::styled(range_lbl, theme::dim()).right_aligned());
    } else if opt_total > 3 {
        block = block.title_top(
            Line::styled(
                format!(
                    " {}/{} ",
                    selected.min(opt_total.saturating_sub(1)) + 1,
                    opt_total
                ),
                theme::dim(),
            )
            .right_aligned(),
        );
    }

    frame.render_widget(block, area);
    if inner.height == 0 || inner.width == 0 {
        return hits;
    }

    // 4. 组装可视详情区行与可选分隔空行，并记录详情鼠标滚动热区
    let mut lines: Vec<Line<'static>> = Vec::with_capacity(usize::from(inner.height));
    if visible_detail_rows > 0 {
        hits.detail_area = Rect::new(inner.x, inner.y, inner.width, visible_detail_rows as u16);
        for line in detail_lines
            .into_iter()
            .skip(eff_scroll)
            .take(visible_detail_rows)
        {
            lines.push(line);
        }
        if add_blank_sep && lines.len() < usize::from(inner.height) {
            lines.push(Line::default());
        }
    }

    // 5. 渲染审批选项列表并记录每行精确点击热区
    let max_w = usize::from(inner.width);
    let header_rows = lines.len();
    let avail_opt_rows = usize::from(inner.height).saturating_sub(header_rows);
    let opt_start = if avail_opt_rows > 0 && selected >= avail_opt_rows {
        selected + 1 - avail_opt_rows
    } else {
        0
    };
    for (idx, opt) in req
        .options
        .iter()
        .enumerate()
        .skip(opt_start)
        .take(avail_opt_rows)
    {
        let row_offset = lines.len();
        hits.options.push((
            Rect::new(inner.x, inner.y + row_offset as u16, inner.width, 1),
            idx,
        ));
        let is_sel = idx == selected;
        let (sem_sym, sem_style) = if opt.kind.contains("reject") {
            ("✕", theme::error())
        } else if opt.kind.contains("allow") {
            ("✓", theme::good())
        } else {
            ("•", theme::text())
        };
        let lead_mark = if is_sel { "▸" } else { " " };
        let raw_label = format!("{lead_mark} {sem_sym} [{}] {}", idx + 1, opt.name);
        let label = linebreak::clip(&raw_label, inner.width);
        if is_sel {
            let sel_style = if p.row_focus_bg == Color::Reset {
                sem_style.add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
            } else {
                sem_style.bg(p.row_focus_bg).add_modifier(Modifier::BOLD)
            };
            let pad = max_w.saturating_sub(label.width());
            lines.push(Line::styled(
                format!("{label}{}", " ".repeat(pad)),
                sel_style,
            ));
        } else {
            lines.push(Line::styled(label, sem_style));
        }
    }

    frame.render_widget(Paragraph::new(lines), inner);
    hits
}

/// 解析 `PermissionRequest` 的标题与详情载荷，自动消除 `bash: <cmd>` / `edit: <path>` / `Run <cmd>` 等重复文字。
fn resolve_header_and_detail(req: &PermissionRequest) -> ResolvedPermissionContent {
    let audit_note = req
        .audit_escalation
        .as_ref()
        .map(|esc| esc.summary.trim().to_string())
        .filter(|s| !s.is_empty());
    let detail = extract_permission_detail(req);
    let title = req.title.trim();

    let detail_norm = match &detail {
        PermissionDetail::Shell(s) | PermissionDetail::Path(s) => collapse_ws(s),
        _ => String::new(),
    };

    if !detail_norm.is_empty() {
        // 1. 匹配 `<tool>: <rest>`（如内核 `bash: cd ...`、`edit: src/a.rs`）
        if let Some((prefix, rest)) = title.split_once(':') {
            let prefix_clean = prefix.trim();
            let rest_stem = normalize_stem(rest);
            if !rest_stem.is_empty() && stems_overlap(&detail_norm, &rest_stem) {
                return ResolvedPermissionContent {
                    badge: (!prefix_clean.is_empty()).then(|| prefix_clean.to_string()),
                    audit_note,
                    title_line: None,
                    detail,
                };
            }
        }
        // 2. 匹配常见动宾前缀（如外部 ACP `Run cargo test`、`Edit src/a.rs`）
        if let Some((head, rest)) = split_first_word(title) {
            let head_lower = head.to_ascii_lowercase();
            if matches!(
                head_lower.as_str(),
                "run"
                    | "execute"
                    | "exec"
                    | "shell"
                    | "bash"
                    | "edit"
                    | "write"
                    | "delete"
                    | "read"
            ) {
                let rest_stem = normalize_stem(rest);
                if !rest_stem.is_empty() && stems_overlap(&detail_norm, &rest_stem) {
                    return ResolvedPermissionContent {
                        badge: Some(head.to_string()),
                        audit_note,
                        title_line: None,
                        detail,
                    };
                }
            }
        }
        // 3. 标题本身就是命令或路径前缀的直接重复
        let title_stem = normalize_stem(title);
        if !title_stem.is_empty() && stems_overlap(&detail_norm, &title_stem) {
            let fallback_badge = (!req.kind.trim().is_empty()).then(|| req.kind.trim().to_string());
            return ResolvedPermissionContent {
                badge: fallback_badge,
                audit_note,
                title_line: None,
                detail,
            };
        }
        // 4. 标题与详情互不重复：保留描述性标题行（若仅是短工具名则收入顶栏徽标）
        if !title.is_empty() && is_compact_tool_badge(title) {
            return ResolvedPermissionContent {
                badge: Some(title.to_string()),
                audit_note,
                title_line: None,
                detail,
            };
        }
        return ResolvedPermissionContent {
            badge: None,
            audit_note,
            title_line: (!title.is_empty()).then(|| title.to_string()),
            detail,
        };
    }

    // 无 Shell/Path 详情时（仅有 RawJson 或纯文本标题）
    if matches!(detail, PermissionDetail::RawJson(_))
        && !title.is_empty()
        && is_compact_tool_badge(title)
    {
        return ResolvedPermissionContent {
            badge: Some(title.to_string()),
            audit_note,
            title_line: None,
            detail,
        };
    }
    ResolvedPermissionContent {
        badge: title
            .is_empty()
            .then(|| req.kind.trim())
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        audit_note,
        title_line: (!title.is_empty()).then(|| title.to_string()),
        detail,
    }
}

/// 从 `req.raw_input` 提取结构化命令、目标路径或紧凑 JSON 预览。
fn extract_permission_detail(req: &PermissionRequest) -> PermissionDetail {
    let Some(raw) = &req.raw_input else {
        return PermissionDetail::None;
    };
    if let Some(cmd) = raw["CommandLine"]
        .as_str()
        .or_else(|| raw["command"].as_str())
        .map(str::trim_end)
        .filter(|s| !s.trim().is_empty())
    {
        return PermissionDetail::Shell(cmd.to_string());
    }
    if let Some(path) = raw["Path"]
        .as_str()
        .or_else(|| raw["path"].as_str())
        .or_else(|| raw["file_path"].as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return PermissionDetail::Path(path.to_string());
    }
    if raw.is_null() || raw.as_object().is_some_and(|m| m.is_empty()) {
        return PermissionDetail::None;
    }
    PermissionDetail::RawJson(raw.to_string())
}

/// 将解析后的标题与详情按 `inner_width` 折行为完整视觉行列表（保留多行 Shell 换行与语法高亮）。
fn build_detail_lines(
    resolved: &ResolvedPermissionContent,
    inner_width: u16,
) -> Vec<Line<'static>> {
    let mut out = Vec::new();
    let max_w = usize::from(inner_width.max(1));

    // 0. 可选 Jev 审计超时或降级归因说明（紧凑单行/自动折行置顶提示）
    if let Some(note) = &resolved.audit_note {
        let clean = sanitize::sanitize_inline(note);
        for seg in wrap_plain_text(&clean, max_w) {
            out.push(Line::from(Span::styled(seg, theme::warn())));
        }
    }

    // 1. 非重复描述标题行（自动折行不截断）
    if let Some(title) = &resolved.title_line {
        let clean = sanitize::sanitize_inline(title);
        for seg in wrap_plain_text(&clean, max_w) {
            out.push(Line::from(Span::styled(seg, theme::accent_bold())));
        }
    }

    // 2. 完整命令 / 路径 / JSON 明细（逐行折行，不以单行省略号截断）
    match &resolved.detail {
        PermissionDetail::Shell(cmd) => {
            let clean_cmd = sanitize::sanitize_multiline(cmd, 4);
            let lang = markdown::code::detect_shell_language(&clean_cmd);
            let body_w = inner_width.saturating_sub(2).max(4);
            for (line_idx, raw_line) in clean_cmd.lines().enumerate() {
                let pieces = markdown::code::highlight_shell_line(raw_line, Some(lang));
                let folded = markdown::inline::fold(&pieces, body_w);
                if folded.is_empty() {
                    let prefix = if line_idx == 0 {
                        Span::styled("$ ", theme::picked())
                    } else {
                        Span::raw("  ")
                    };
                    out.push(Line::from(vec![prefix]));
                    continue;
                }
                for (wrap_idx, fl) in folded.into_iter().enumerate() {
                    let mut spans = Vec::with_capacity(fl.spans.len() + 1);
                    if line_idx == 0 && wrap_idx == 0 {
                        spans.push(Span::styled("$ ", theme::picked()));
                    } else {
                        spans.push(Span::raw("  "));
                    }
                    spans.extend(fl.spans);
                    out.push(Line::from(spans));
                }
            }
        }
        PermissionDetail::Path(path) => {
            let clean = sanitize::sanitize_inline(path);
            for seg in wrap_plain_text(&clean, max_w) {
                out.push(Line::styled(seg, theme::md_code()));
            }
        }
        PermissionDetail::RawJson(raw) => {
            let clean = sanitize::sanitize_inline(raw);
            for seg in wrap_plain_text(&clean, max_w) {
                out.push(Line::styled(seg, theme::md_code()));
            }
        }
        PermissionDetail::None => {}
    }

    out
}

fn wrap_plain_text(text: &str, width: usize) -> Vec<String> {
    let cells: Vec<&str> = text.graphemes(true).collect();
    if cells.is_empty() {
        return Vec::new();
    }
    linebreak::lines(&cells, width.max(1))
        .into_iter()
        .map(|r| cells[r].concat())
        .collect()
}

fn collapse_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn normalize_stem(s: &str) -> String {
    let trimmed = s
        .trim()
        .trim_end_matches("...")
        .trim_end_matches('…')
        .trim();
    collapse_ws(trimmed)
}

fn stems_overlap(detail_norm: &str, stem: &str) -> bool {
    if stem.is_empty() || detail_norm.is_empty() {
        return false;
    }
    detail_norm == stem
        || detail_norm.starts_with(stem)
        || (stem.len() >= 8 && detail_norm.contains(stem))
}

fn split_first_word(s: &str) -> Option<(&str, &str)> {
    let idx = s.find(char::is_whitespace)?;
    let (head, rest) = s.split_at(idx);
    let rest = rest.trim_start();
    (!head.is_empty() && !rest.is_empty()).then_some((head, rest))
}

fn is_compact_tool_badge(s: &str) -> bool {
    !s.chars().any(char::is_whitespace) && s.width() <= 18
}

#[cfg(test)]
mod tests {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEvent, MouseEventKind};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use serde_json::json;

    use crate::acp::{PermissionOption, PermissionRequest};
    use crate::app::App;
    use crate::theme::{self, ThemePreset};

    fn render_text(app: &mut App, w: u16, h: u16) -> String {
        use unicode_width::UnicodeWidthStr;
        let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
        terminal.draw(|f| app.render(f)).unwrap();
        let buf = terminal.backend().buffer();
        let mut out = String::new();
        for y in 0..h {
            let mut x = 0u16;
            while x < w {
                let sym = buf[(x, y)].symbol();
                out.push_str(sym);
                x = x.saturating_add(sym.width().max(1) as u16);
            }
            out.push('\n');
        }
        out
    }

    fn standard_options() -> Vec<PermissionOption> {
        vec![
            PermissionOption {
                option_id: "allow_once".into(),
                name: "本次允许".into(),
                kind: "allow_once".into(),
            },
            PermissionOption {
                option_id: "allow_always".into(),
                name: "本会话始终允许 execute 类操作".into(),
                kind: "allow_always".into(),
            },
            PermissionOption {
                option_id: "reject_once".into(),
                name: "拒绝".into(),
                kind: "reject_once".into(),
            },
        ]
    }

    #[test]
    fn bash_permission_deduplicates_title_and_wraps_full_long_command() {
        theme::init(ThemePreset::MiyuNight, true);
        let mut app = App::new(None, "/tmp/sai".into(), None, false, true);
        app.connecting = false;
        let full_cmd = "cd /home/snemc/workspace/tmp/sandbox && for d in demo-weather settings-prototype sai-composer-demos sai-context-demo; do echo \"=== $d ===\"; ls -la \"$d\"; done";
        app.permission = Some((
            PermissionRequest {
                rpc_id: json!("perm_1"),
                session_id: "s1".into(),
                tool_call_id: "tc1".into(),
                title: "bash: cd /home/snemc/workspace/tmp/sandbox && for d in demo-weather settings-p…"
                    .into(),
                kind: "execute".into(),
                raw_input: Some(json!({ "command": full_cmd })),
                options: standard_options(),
                audit_escalation: None,
            },
            0,
        ));

        let screen = render_text(&mut app, 96, 26);
        assert!(
            screen.contains("权限确认 · bash"),
            "工具名应收入顶栏徽标:\n{screen}"
        );
        assert_eq!(
            screen
                .matches("cd /home/snemc/workspace/tmp/sandbox")
                .count(),
            1,
            "命令前缀只能出现一次，严禁标题行与命令行双份重复:\n{screen}"
        );
        assert!(
            screen.contains("sai-context-demo")
                && screen.contains("ls -la")
                && screen.contains("done"),
            "长命令必须完整折行显示至结尾，不得单行截断:\n{screen}"
        );
        assert!(
            screen.contains("本次允许") && screen.contains("拒绝"),
            "全部审批选项必须保持可见:\n{screen}"
        );
        assert_eq!(
            app.last_hits.overlay.permission.detail_max_scroll, 0,
            "3 行内长命令应一次完整展开无需滚动"
        );
    }

    #[test]
    fn edit_path_deduplicates_and_descriptive_title_is_preserved() {
        theme::init(ThemePreset::MiyuLavender, true);
        let mut app = App::new(None, "/tmp/sai".into(), None, false, true);
        app.connecting = false;

        // 1. edit: <path> 去重
        app.permission = Some((
            PermissionRequest {
                rpc_id: json!("perm_edit"),
                session_id: "s1".into(),
                tool_call_id: "tc2".into(),
                title: "edit: src/kernel/agent/loop_runner.rs".into(),
                kind: "edit".into(),
                raw_input: Some(json!({ "path": "src/kernel/agent/loop_runner.rs" })),
                options: standard_options(),
                audit_escalation: None,
            },
            0,
        ));
        let edit_screen = render_text(&mut app, 88, 22);
        assert!(edit_screen.contains("权限确认 · edit"));
        assert_eq!(
            edit_screen
                .matches("src/kernel/agent/loop_runner.rs")
                .count(),
            1,
            "编辑路径不得在标题与正文重复:\n{edit_screen}"
        );

        // 2. 与命令语义不同的独立描述标题应完整保留
        app.permission = Some((
            PermissionRequest {
                rpc_id: json!("perm_desc"),
                session_id: "s1".into(),
                tool_call_id: "tc3".into(),
                title: "执行高风险清理操作".into(),
                kind: "execute".into(),
                raw_input: Some(json!({ "CommandLine": "rm -rf /tmp/demo_build" })),
                options: standard_options(),
                audit_escalation: None,
            },
            0,
        ));
        let desc_screen = render_text(&mut app, 88, 22);
        assert!(desc_screen.contains("执行高风险清理操作"));
        assert!(desc_screen.contains("rm -rf /tmp/demo_build"));
    }

    #[test]
    fn multiline_long_script_supports_pgdn_and_mouse_wheel_scroll() {
        theme::init(ThemePreset::MiyuNight, true);
        let mut app = App::new(None, "/tmp/sai".into(), None, false, true);
        app.connecting = false;
        let script = (1..=24)
            .map(|i| format!("echo \"STEP_{i:02}_COMMAND_PAYLOAD\""))
            .collect::<Vec<_>>()
            .join("\n");
        app.permission = Some((
            PermissionRequest {
                rpc_id: json!("perm_script"),
                session_id: "s1".into(),
                tool_call_id: "tc4".into(),
                title: "bash: echo \"STEP_01_COMMAND_PAYLOAD\"…".into(),
                kind: "execute".into(),
                raw_input: Some(json!({ "command": script })),
                options: standard_options(),
                audit_escalation: None,
            },
            0,
        ));

        let screen_top = render_text(&mut app, 96, 24);
        assert!(screen_top.contains("STEP_01_COMMAND_PAYLOAD"));
        assert!(screen_top.contains("PgUp/PgDn 滚览"));
        assert!(app.last_hits.overlay.permission.detail_max_scroll > 0);
        assert!(screen_top.contains("本次允许") && screen_top.contains("拒绝"));

        // 1. 鼠标在详情预览区向下滚轮应滚动命令而非切走审批选项
        let detail_rect = app.last_hits.overlay.permission.detail_area;
        app.handle_mouse(MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column: detail_rect.x + 2,
            row: detail_rect.y + 1,
            modifiers: KeyModifiers::NONE,
        });
        assert!(app.permission_detail_scroll > 0);
        assert_eq!(app.permission.as_ref().unwrap().1, 0);

        // 2. 连续按 PageDown 可滚至脚本末行核对全部内容
        for _ in 0..8 {
            app.handle_key(KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE));
            let _ = render_text(&mut app, 96, 24);
        }
        let screen_bottom = render_text(&mut app, 96, 24);
        assert!(
            screen_bottom.contains("STEP_24_COMMAND_PAYLOAD"),
            "滚到底部后应能看到脚本最后一行:\n{screen_bottom}"
        );
    }
}
