//! 【终端侧栏】【会话信息】显示工作目录、执行模式和当前模型的供应商。

use ratatui::style::{Color, Modifier};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use super::sidebar::{SidebarData, build_section_header};
use crate::transcript::short_id;
use crate::{i18n, linebreak, theme};

/// 【终端侧栏】【会话信息】根据 data 在 lines 中追加宽度为 w 列的会话信息，无返回值。
pub(super) fn append_header(lines: &mut Vec<Line<'static>>, data: &SidebarData<'_>, w: u16) {
    // 1. 【终端侧栏】【会话信息】主会话显示项目与模式，Worker 显示名称和父会话
    let collapsed_cwd = crate::paths::collapse_home_dir(data.cwd.trim());
    let short_cwd = crate::ui::format::shorten_path_left(&collapsed_cwd, w.max(4));
    if let Some((w_name, w_acp, parent_short, closed)) = data.active_worker_header {
        lines.push(build_section_header(
            &format!("Worker · {w_name}"),
            theme::accent_bold(),
            Vec::new(),
            w,
            false,
            Color::Reset,
        ));
        let w_meta = data
            .tool_labels
            .sidebar_worker_meta(w_acp, parent_short, *closed)
            .trim_start()
            .to_string();
        lines.push(Line::styled(linebreak::clip(&w_meta, w), theme::dim()));
        lines.push(Line::styled(short_cwd, theme::faint()));
    } else {
        let project_name = std::path::Path::new(data.cwd.trim())
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                data.transcript
                    .title
                    .as_deref()
                    .filter(|t| !t.trim().is_empty())
            })
            .unwrap_or_else(|| data.tool_labels.sidebar_untitled_session());
        let id_spans = data
            .transcript
            .session_id
            .as_deref()
            .map(|sid| vec![Span::styled(format!("#{}", short_id(sid)), theme::faint())])
            .unwrap_or_default();
        lines.push(build_section_header(
            project_name,
            theme::text().add_modifier(Modifier::BOLD),
            id_spans,
            w,
            false,
            Color::Reset,
        ));
        lines.push(Line::styled(short_cwd, theme::dim()));
        let mut meta = match data.tier {
            Some(tier) if !tier.trim().is_empty() => format!("{} · {tier}", data.mode_label),
            _ => data.mode_label.to_string(),
        };
        if let Some(badge) = data.code_mode_badge {
            meta.push_str(&format!(" · {badge}"));
        }
        lines.push(Line::styled(linebreak::clip(&meta, w), theme::faint()));
    }

    // 2. 【终端侧栏】【供应商】按终端显示宽度给标签留出空间，完整保留左右栏间隔
    if let Some(provider) = data.provider_id {
        let label = i18n::t(data.tool_labels, "供应商", "Provider");
        let room = w.saturating_sub(label.width() as u16 + 1);
        lines.push(build_section_header(
            label,
            theme::dim(),
            vec![Span::styled(
                linebreak::clip(provider, room),
                theme::model(),
            )],
            w,
            false,
            Color::Reset,
        ));
    }
}
