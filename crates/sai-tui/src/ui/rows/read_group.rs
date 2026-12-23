//! 连续文件探索工具归并模块：将连续多条纯文本文件读取与 grep/find/ls 文件搜索折叠为紧凑单行「探索 aa bb cc」，
//! 点击后原地展开为逐条「读取 aa」「搜索 foo」并支持再次点击收起。

use ratatui::text::Span;
use unicode_width::UnicodeWidthStr;

use crate::linebreak;
use crate::theme;
use crate::transcript::{Entry, EntryKind};

use super::read_preview::{extract_read_path, file_basename, is_read_tool_call};
use super::search::is_file_search_tool;
use super::search_request::file_search_label;
use super::tool_image::resolve_tool_images;
use super::{RenderRow, RowAction, RowCopyMeta, ToolLabelStyle};

/// 判断单条时间线记录是否可并入连续文件探索「探索」分组。
///
/// 规则：归并无 Diff、无图片预览且非子代理的纯文本读取与文件搜索（grep/find/ls），
/// 确保读图工具仍直接展示小图、Web 搜索保持独立搜索卡片。
///
/// 参数:
/// - `entry`: 待判断的时间线条目
/// - `subagents`: 当前活跃子代理列表
///
/// 返回:
/// - 可并入连续读取分组时返回 `true`
pub(super) fn is_groupable_read_entry(entry: &Entry, subagents: &[crate::subagent::Agent]) -> bool {
    let EntryKind::Tool {
        name,
        title,
        kind,
        raw_input,
        output,
        diffs,
        images,
        ..
    } = &entry.kind
    else {
        return false;
    };
    let is_file_search = is_file_search_tool(name, kind);
    let is_read = !is_file_search && is_read_tool_call(name, kind);
    if (!is_read && !is_file_search) || !diffs.is_empty() {
        return false;
    }
    if crate::subagent::is_subagent_family_tool(name)
        && subagents.iter().any(|agent| agent.entry_id == entry.id)
    {
        return false;
    }
    if is_read {
        let clean_title = crate::sanitize::sanitize_inline(title);
        let read_path = extract_read_path(&clean_title, raw_input.as_ref());
        // 读图工具需保留小图直出体验，不收进纯文本探索条
        if !resolve_tool_images(images, read_path.as_deref(), output, raw_input.as_ref()).is_empty()
        {
            return false;
        }
    } else if !images.is_empty() {
        return false;
    }
    true
}

/// 判断单条读取工具是否处于失败/错误/取消态。
fn is_entry_failed(entry: &Entry) -> bool {
    matches!(
        &entry.kind,
        EntryKind::Tool { status, .. }
            if matches!(status.as_str(), "failed" | "error" | "cancelled")
    )
}

/// 聚合连续读取组的状态图标、样式、失败条数与运行态标志。
///
/// 视觉策略：全部成功打绿勾，部分失败使用橙色（`theme::warn()`）对勾 `✓` 替代警告三角，全部失败才使用红色 `✕`。
fn aggregate_status(
    entries: &[Entry],
    busy: bool,
    elapsed_ms: u64,
) -> (&'static str, ratatui::style::Style, usize, bool) {
    let mut any_running = false;
    let mut failed_count = 0usize;
    let mut any_pending = false;
    for entry in entries {
        if let EntryKind::Tool { status, .. } = &entry.kind {
            match status.as_str() {
                "completed" => {}
                "failed" | "error" | "cancelled" => failed_count += 1,
                "pending" => any_pending = true,
                _ => any_running = true,
            }
        }
    }
    let all_failed = failed_count > 0 && failed_count == entries.len();
    if any_running {
        let cell = if busy {
            crate::ui::motion::tool_indicator(elapsed_ms)
        } else {
            crate::ui::motion::background_indicator(elapsed_ms)
        };
        (cell.glyph, cell.style, failed_count, true)
    } else if all_failed {
        ("✕", theme::error(), failed_count, false)
    } else if failed_count > 0 {
        ("✓", theme::warn(), failed_count, false)
    } else if any_pending {
        ("◌", theme::warn(), 0, true)
    } else {
        ("✓", theme::good(), 0, false)
    }
}

/// 提取单条读取工具的简短文件名标签（如 `mod.rs`、`tool.rs`）。
fn read_entry_label(entry: &Entry) -> String {
    let EntryKind::Tool {
        name,
        title,
        kind,
        raw_input,
        ..
    } = &entry.kind
    else {
        return String::new();
    };
    let clean_title = crate::sanitize::sanitize_inline(title);
    if is_file_search_tool(name, kind) {
        let label = file_search_label(name, kind, &clean_title, raw_input.as_ref());
        if !label.is_empty() {
            return label;
        }
    }
    if !is_file_search_tool(name, kind) {
        let read_path = extract_read_path(&clean_title, raw_input.as_ref());
        read_path
            .as_deref()
            .map(file_basename)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| {
                if clean_title.eq_ignore_ascii_case(name) || clean_title.is_empty() {
                    name.clone()
                } else {
                    clean_title
                }
            })
    } else {
        name.to_string()
    }
}

/// 【终端】【探索计数】根据 entries 中工具类型和 labels 语言返回计数后缀，混合组按操作次数统计。
fn group_count(entries: &[Entry], labels: ToolLabelStyle) -> String {
    let total = entries.len();
    if entries.iter().any(|entry| matches!(&entry.kind, EntryKind::Tool { name, kind, .. } if is_file_search_tool(name, kind))) {
        match labels {
            ToolLabelStyle::Zh => format!(" · {total} 项操作"),
            ToolLabelStyle::Semantic => format!(" · {total} actions"),
        }
    } else {
        labels.read_group_count_suffix(total)
    }
}

/// 将连续读取组渲染为收起态单行摘要：`✓ 探索 aa bb cc ▸` 或 `✓ Explored aa bb cc ▸`。
///
/// 参数:
/// - `entries`: 连续可归并的读取条目切片（长度 >= 2）
/// - `width`: 正文可用列宽
/// - `elapsed_ms`: 应用运行时长（毫秒）
/// - `tool_labels`: 当前工具标签语言风格
/// - `out`: 正文渲染行向量
pub(super) fn build_collapsed_read_group(
    entries: &[Entry],
    width: u16,
    busy: bool,
    elapsed_ms: u64,
    tool_labels: ToolLabelStyle,
    out: &mut Vec<RenderRow>,
) {
    let Some(first) = entries.first() else {
        return;
    };
    let (icon, icon_style, failed_count, any_running) = aggregate_status(entries, busy, elapsed_ms);
    let all_failed = failed_count > 0 && failed_count == entries.len();

    // 1. 收集展示文件名并记录每个文件名是否失败（同一文件仅保留首次出现位置，仅失败文件名标红）
    let mut names: Vec<(String, bool)> = Vec::with_capacity(entries.len());
    for entry in entries {
        let lbl = read_entry_label(entry);
        if lbl.is_empty() {
            continue;
        }
        let failed = is_entry_failed(entry);
        if let Some((_, existing_failed)) = names.iter_mut().find(|(n, _)| n == &lbl) {
            // 若同文件后续重新读取成功，则清除失败标记；否则保持失败状态
            *existing_failed = failed;
        } else {
            names.push((lbl, failed));
        }
    }
    let total_reads = entries.len();
    let count_suffix = if names.len() < total_reads {
        group_count(entries, tool_labels)
    } else {
        String::new()
    };
    let failed_suffix = if failed_count > 0 {
        tool_labels.read_group_failed_suffix(failed_count)
    } else {
        String::new()
    };

    // 2. 在可用宽度内按文件逐段拼装 Span：组前缀用主题强调色，成功文件名用代码色，失败项单独标红
    let prefix = tool_labels.read_group_prefix(any_running);
    let fold_mark = " ▸";
    let fixed_w =
        2 + prefix.width() + count_suffix.width() + failed_suffix.width() + fold_mark.width();
    let names_budget = usize::from(width).saturating_sub(fixed_w).max(6);

    let mut spans = vec![
        Span::styled(format!("{icon} "), icon_style),
        Span::styled(prefix, theme::accent_bold()),
    ];
    let mut used = 0usize;
    let mut shown = 0usize;
    for (idx, (name, failed)) in names.iter().enumerate() {
        let sep_w = usize::from(idx > 0);
        let name_w = name.width();
        let remaining_after = names.len().saturating_sub(idx + 1);
        let tail_reserve = if remaining_after > 0 {
            format!(" … (+{remaining_after})").width()
        } else {
            0
        };
        let item_style = if *failed {
            theme::error()
        } else {
            theme::md_code()
        };
        if idx == 0 {
            if name_w + tail_reserve <= names_budget {
                spans.push(Span::styled(name.clone(), item_style));
                used = name_w;
                shown = 1;
            } else {
                let clipped = linebreak::clip(
                    name,
                    names_budget.saturating_sub(tail_reserve).max(4) as u16,
                );
                spans.push(Span::styled(clipped, item_style));
                shown = 1;
                break;
            }
        } else if used + sep_w + name_w + tail_reserve <= names_budget {
            spans.push(Span::styled(" ", theme::dim()));
            spans.push(Span::styled(name.clone(), item_style));
            used += sep_w + name_w;
            shown += 1;
        } else {
            break;
        }
    }
    let hidden = names.len().saturating_sub(shown);
    if hidden > 0 {
        spans.push(Span::styled(format!(" … (+{hidden})"), theme::faint()));
    }
    if !count_suffix.is_empty() {
        spans.push(Span::styled(count_suffix, theme::faint()));
    }
    if !failed_suffix.is_empty() {
        spans.push(Span::styled(
            failed_suffix,
            if all_failed {
                theme::error()
            } else {
                theme::warn()
            },
        ));
    }
    spans.push(Span::styled(fold_mark, theme::faint()));

    out.push(RenderRow {
        entry_id: first.id,
        spans,
        links: Vec::new(),
        buttons: Vec::new(),
        action: RowAction::ToggleReadGroup,
        copy_meta: RowCopyMeta::default(),
    });
}

/// 为已展开的连续读取组输出顶部折叠控制行：`✓ 探索 · N 次读取 ▾` 或 `✓ Explored · N reads ▾`（再次点击整组收起）。
///
/// 参数:
/// - `entries`: 连续读取条目切片
/// - `width`: 正文可用列宽
/// - `elapsed_ms`: 应用运行时长（毫秒）
/// - `tool_labels`: 当前工具标签语言风格
/// - `out`: 正文渲染行向量
pub(super) fn build_expanded_read_group_header(
    entries: &[Entry],
    width: u16,
    busy: bool,
    elapsed_ms: u64,
    tool_labels: ToolLabelStyle,
    out: &mut Vec<RenderRow>,
) {
    let Some(first) = entries.first() else {
        return;
    };
    let (icon, icon_style, failed_count, any_running) = aggregate_status(entries, busy, elapsed_ms);
    let all_failed = failed_count > 0 && failed_count == entries.len();
    let failed_suffix = if failed_count > 0 {
        tool_labels.read_group_failed_suffix(failed_count)
    } else {
        String::new()
    };
    let label = if entries.iter().all(|e| matches!(&e.kind, EntryKind::Tool { name, kind, .. } if !is_file_search_tool(name, kind))) {
        tool_labels.read_group_expanded_header(entries.len(), any_running)
    } else {
        format!("{}{}", tool_labels.read_group_prefix(any_running).trim_end(), group_count(entries, tool_labels))
    };
    let budget = width
        .saturating_sub(4 + u16::try_from(failed_suffix.width()).unwrap_or(0))
        .max(6);
    let clipped = linebreak::clip(&label, budget);
    let mut spans = vec![
        Span::styled(format!("{icon} "), icon_style),
        Span::styled(clipped, theme::accent_bold()),
    ];
    if !failed_suffix.is_empty() {
        spans.push(Span::styled(
            failed_suffix,
            if all_failed {
                theme::error()
            } else {
                theme::warn()
            },
        ));
    }
    spans.push(Span::styled(" ▾", theme::faint()));
    out.push(RenderRow {
        entry_id: first.id,
        spans,
        links: Vec::new(),
        buttons: Vec::new(),
        action: RowAction::ToggleReadGroup,
        copy_meta: RowCopyMeta::decorative_line(0),
    });
}

#[cfg(test)]
mod tests {
    use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use unicode_width::UnicodeWidthStr;

    use crate::acp::ToolImage;
    use crate::app::App;
    use crate::term_image::{self, ImageProtocol};
    use crate::theme::{self, ThemePreset};

    fn read_screen(term: &Terminal<TestBackend>) -> String {
        let buf = term.backend().buffer();
        let mut s = String::new();
        for y in 0..buf.area.height {
            let mut x = 0u16;
            while x < buf.area.width {
                let sym = buf[(x, y)].symbol();
                s.push_str(sym);
                x += u16::try_from(sym.width()).unwrap_or(1).max(1);
            }
            s.push('\n');
        }
        s
    }

    #[test]
    fn consecutive_reads_collapse_into_explore_row_and_expand_on_click() {
        theme::init(ThemePreset::CatppuccinMocha, true);
        let mut app = App::new(None, "/tmp/agy-tui".into(), None, false, false);
        app.connecting = false;
        app.transcript.push_user("看看几个文件".into(), Vec::new());

        for (cid, name, content) in [
            ("r1", "src/aa.rs", "1: fn aa() {}"),
            ("r2", "src/bb.rs", "1: fn bb() {}"),
            ("r3", "src/cc.rs", "1: fn cc() {}"),
        ] {
            app.transcript.upsert_tool(
                cid.into(),
                Some("read_file".into()),
                Some(name.into()),
                Some("read".into()),
                Some("completed".into()),
                Some(serde_json::json!({ "Path": name })),
                Some(content.into()),
                Vec::new(),
            );
        }

        let mut term = Terminal::new(TestBackend::new(90, 26)).unwrap();

        // 1. 默认收起态：合并为单行「✓ 探索 aa.rs bb.rs cc.rs ▸」，不单独平铺「读取 · aa.rs」
        term.draw(|f| app.render(f)).unwrap();
        let collapsed = read_screen(&term);
        assert!(
            collapsed.contains("探索 aa.rs bb.rs cc.rs ▸"),
            "missing collapsed explore summary:\n{collapsed}"
        );
        assert!(
            !collapsed.contains("读取 · aa.rs"),
            "individual read rows should be hidden while group is collapsed:\n{collapsed}"
        );

        // 2. 点击探索行：展开为分组头 + 逐条「读取 · aa.rs」「读取 · bb.rs」「读取 · cc.rs」
        let (&group_row, _) = app
            .last_hits
            .read_group_rows
            .iter()
            .next()
            .expect("collapsed explore row should register hitbox");
        let click_col = app.last_hits.body.x + 4;
        app.handle_mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: click_col,
            row: group_row,
            modifiers: KeyModifiers::NONE,
        });
        app.handle_mouse(MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left),
            column: click_col,
            row: group_row,
            modifiers: KeyModifiers::NONE,
        });

        term.draw(|f| app.render(f)).unwrap();
        let expanded = read_screen(&term);
        assert!(
            expanded.contains("探索 · 3 次读取 ▾"),
            "missing expanded group header:\n{expanded}"
        );
        assert!(
            expanded.contains("读取 · aa.rs"),
            "missing expanded aa.rs:\n{expanded}"
        );
        assert!(
            expanded.contains("读取 · bb.rs"),
            "missing expanded bb.rs:\n{expanded}"
        );
        assert!(
            expanded.contains("读取 · cc.rs"),
            "missing expanded cc.rs:\n{expanded}"
        );

        // 3. 展开后仍可继续点击单条「读取 · aa.rs」查看源码预览
        let aa_row = expanded
            .lines()
            .enumerate()
            .find(|(_, l)| l.contains("读取 · aa.rs"))
            .map(|(y, _)| y as u16)
            .expect("find aa.rs row");
        app.handle_mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: click_col,
            row: aa_row,
            modifiers: KeyModifiers::NONE,
        });
        app.handle_mouse(MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left),
            column: click_col,
            row: aa_row,
            modifiers: KeyModifiers::NONE,
        });
        term.draw(|f| app.render(f)).unwrap();
        let detail = read_screen(&term);
        assert!(
            detail.contains("fn aa() {}"),
            "clicking individual read row should open preview:\n{detail}"
        );

        // 4. 再次点击顶部「探索 · 3 次读取 ▾」整组收起回「探索 aa.rs bb.rs cc.rs ▸」
        let (&hdr_row, _) = app
            .last_hits
            .read_group_rows
            .iter()
            .next()
            .expect("expanded group header should register hitbox");
        app.handle_mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: click_col,
            row: hdr_row,
            modifiers: KeyModifiers::NONE,
        });
        app.handle_mouse(MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left),
            column: click_col,
            row: hdr_row,
            modifiers: KeyModifiers::NONE,
        });
        term.draw(|f| app.render(f)).unwrap();
        let recollapsed = read_screen(&term);
        assert!(
            recollapsed.contains("探索 aa.rs bb.rs cc.rs ▸"),
            "clicking group header should re-collapse:\n{recollapsed}"
        );
        assert!(!recollapsed.contains("读取 · aa.rs"));
    }

    #[test]
    fn image_read_is_not_swallowed_into_explore_group() {
        theme::init(ThemePreset::CatppuccinMocha, true);
        term_image::probe::test_override::set(Some(ImageProtocol::Halfblock));

        let mut app = App::new(None, "/tmp/agy-tui".into(), None, false, false);
        app.connecting = false;
        app.transcript.push_user("读代码和图片".into(), Vec::new());
        app.transcript.upsert_tool(
            "r1".into(),
            Some("read_file".into()),
            Some("src/main.rs".into()),
            Some("read".into()),
            Some("completed".into()),
            Some(serde_json::json!({ "Path": "src/main.rs" })),
            Some("1: fn main() {}".into()),
            Vec::new(),
        );
        let img_id = app.transcript.upsert_tool(
            "r2".into(),
            Some("read_file".into()),
            Some("preview.png".into()),
            Some("read".into()),
            Some("completed".into()),
            None,
            None,
            Vec::new(),
        );
        app.transcript.attach_tool_images(
            img_id,
            vec![ToolImage {
                path: None,
                mime_type: Some("image/png".into()),
                base64_data: Some(term_image::generate_demo_png_base64()),
            }],
        );

        let mut term = Terminal::new(TestBackend::new(90, 26)).unwrap();
        term.draw(|f| app.render(f)).unwrap();
        let screen = read_screen(&term);
        assert!(
            !screen.contains("探索 "),
            "single text read + image read must not group:\n{screen}"
        );
        assert!(screen.contains("读取 · main.rs"));
        assert!(screen.contains("读取 · preview.png"));
        assert!(
            screen.contains('▀'),
            "image read thumbnail must still render"
        );

        term_image::probe::test_override::set(None);
    }
}
