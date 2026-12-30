//! 【供应商接入】【列表操作】按可用列数安排可点击的快捷键，删除前单独显示配置标识。

use ratatui::{Frame, layout::Rect, text::Line, widgets::Paragraph};

use super::{ConnectRow, HoverTarget, OverlayFooterAction as Action, View, panel};
use crate::i18n::{UiLang, t};
use crate::{linebreak, sanitize, theme};

/// 【供应商接入】【操作提示】根据 lang、终端宽度 width、选中行 active 和搜索、恢复状态返回按钮及分隔符。
pub(super) fn hints<'a>(
    lang: UiLang,
    width: u16,
    active: Option<&ConnectRow>,
    filtering: bool,
    hidden_only: bool,
    hidden_label: &'a str,
) -> Vec<(&'a str, Option<Action>)> {
    let mut hints = Vec::new();
    let mut add = |label, action| {
        if !hints.is_empty() {
            let separator = match width {
                ..=29 => " ",
                30..=43 => "  ",
                _ => " · ",
            };
            hints.push((separator, None));
        }
        hints.push((label, action));
    };
    // 1. 【供应商接入】【输入模式】搜索时字母只用于输入，恢复页不提供删除操作
    if filtering {
        add(t(lang, "Tab 浏览", "Tab Next"), None);
        add(t(lang, "Enter 完成", "Enter Done"), Some(Action::Confirm));
        add("Esc", Some(Action::Close));
    } else if hidden_only {
        add(t(lang, "V 返回", "V Back"), Some(Action::HiddenProviders));
        if active.is_some() {
            add(
                t(lang, "Enter 恢复", "Enter Restore"),
                Some(Action::Confirm),
            );
        }
        if width >= 31 {
            add("Esc", Some(Action::Close));
        }
    } else {
        // 2. 【供应商接入】【优先保留】可用空间不足时先省略导航提示，至少为显隐和删除留出位置
        let provider = match active {
            Some(ConnectRow::Provider(p)) => Some(p),
            _ => None,
        };
        let saved = provider.is_some_and(|p| p.is_existing);
        if width >= 44 {
            add(t(lang, "Tab 浏览", "Tab Next"), None);
            add(t(lang, "Shift+↑↓ 分组", "Shift+↑↓ Group"), None);
            if provider.is_some_and(|p| p.is_existing || p.is_local || p.detected_env.is_some()) {
                add(t(lang, "R 测试", "R Test"), Some(Action::Refresh));
            }
            if saved {
                add(t(lang, "F4 请求", "F4 Request"), Some(Action::EditRequest));
            }
        }
        if active.is_some() && (width >= 44 || provider.is_none()) {
            add(t(lang, "Enter 选择", "Enter"), Some(Action::Confirm));
        }
        let tight = saved && width < 28;
        if saved {
            let delete = if tight {
                t(lang, "D删除", "D Del")
            } else {
                t(lang, "D 删除", "D Delete")
            };
            add(delete, Some(Action::DeleteProvider));
        }
        if provider.is_some() {
            let hide = if tight {
                t(lang, "H隐藏", "H Hide")
            } else {
                t(lang, "H 隐藏", "H Hide")
            };
            add(hide, Some(Action::HideProvider));
        }
        let hidden = if tight {
            t(lang, "V已隐藏", "V View")
        } else {
            hidden_label
        };
        add(hidden, Some(Action::HiddenProviders));
        if !saved || width >= 35 {
            add("Esc", Some(Action::Close));
        }
    }
    hints
}

/// 【供应商接入】【确认删除】在 frame 的 full 内按 lang 和 hover 绘制目标 id，返回仅含确认与取消的热区。
pub(super) fn confirm_delete(
    frame: &mut Frame,
    full: Rect,
    id: &str,
    hover: &HoverTarget,
    lang: UiLang,
) -> View {
    let compact = full.width < 32;
    let title = if compact {
        t(lang, "确认删除供应商配置", "Delete provider?")
    } else {
        t(lang, "确认删除供应商配置", "Delete provider settings?")
    };
    let delete = if compact {
        t(lang, "Y 删除", "Y Delete")
    } else {
        t(lang, "Y/Enter 删除", "Y/Enter Delete")
    };
    let hints = [
        (delete, Some(Action::Confirm)),
        (if compact { "  " } else { " · " }, None),
        (t(lang, "Esc 取消", "Esc Cancel"), Some(Action::Close)),
    ];
    let id = sanitize::sanitize_inline(id);
    let mut lines = Vec::new();
    linebreak::wrap_plain(&id, full.width.min(80).saturating_sub(4).into(), |line| {
        lines.push(Line::styled(line.text, theme::error()));
    });
    let (inner, hits) = panel(frame, full, lines.len().max(1), title, hover, &hints);
    frame.render_widget(Paragraph::new(lines).centered(), inner);
    (hits, None)
}
