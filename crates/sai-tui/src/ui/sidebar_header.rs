//! 【终端侧栏】【会话信息】显示工作目录、执行模式与当前模型路由信息。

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

    // 2. 【终端侧栏】【模型路由】主行展示完整模型键，下方按供应商、分组、模型对齐拆解
    if let Some(identity) = data.model_identity
        && !identity.full.trim().is_empty()
    {
        let route_label = i18n::t(data.tool_labels, "模型路由", "Route");
        let provider_label = i18n::t(data.tool_labels, "供应商", "Provider");
        let group_label = i18n::t(data.tool_labels, "分组", "Group");
        let model_label = i18n::t(data.tool_labels, "模型", "Model");
        let default_group = i18n::t(data.tool_labels, "默认", "Default");
        let labels: &[&str] = if identity.provider.is_some() {
            if data.compact {
                &[route_label]
            } else {
                &[route_label, provider_label, group_label, model_label]
            }
        } else {
            &[model_label]
        };
        let label_w = labels.iter().map(|s| s.width()).max().unwrap_or(0) as u16 + 2;
        let room = w.saturating_sub(label_w).max(1);

        // 1. 【终端侧栏】【模型路由】缺少供应商前缀时只保留一行模型名，避免出现空分区
        if let Some(provider) = identity.provider.as_deref() {
            lines.push(kv_row(
                route_label,
                &identity.full,
                label_w,
                room,
                theme::model().add_modifier(Modifier::BOLD),
            ));
            // 2. 【终端侧栏】【紧凑排版】短终端只保留完整模型键，其余拆解行在常规高度展开
            if data.compact {
                return;
            }
            lines.push(kv_row(
                provider_label,
                provider,
                label_w,
                room,
                theme::text(),
            ));
            let (group, group_style) = match identity.group.as_deref() {
                Some(group) => (group, theme::text()),
                None => (default_group, theme::faint()),
            };
            lines.push(kv_row(group_label, group, label_w, room, group_style));
            lines.push(kv_row(
                model_label,
                &identity.model,
                label_w,
                room,
                theme::model(),
            ));
        } else {
            lines.push(kv_row(
                model_label,
                &identity.full,
                label_w,
                room,
                theme::model().add_modifier(Modifier::BOLD),
            ));
        }
    }
}

/// 【终端侧栏】【键值行】按固定标签列宽 label_w 与数值可用宽度 room 构造单行键值对，返回样式化文本行。
fn kv_row(
    label: &str,
    value: &str,
    label_w: u16,
    room: u16,
    value_style: ratatui::style::Style,
) -> Line<'static> {
    let gap = label_w.saturating_sub(label.width() as u16);
    Line::from(vec![
        Span::styled(label.to_string(), theme::dim()),
        Span::styled(" ".repeat(gap as usize), theme::dim()),
        Span::styled(linebreak::clip(value, room), value_style),
    ])
}
