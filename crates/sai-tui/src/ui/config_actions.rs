//! 【配置面板】【操作提示】按字段类型和编辑状态生成与按键一致的操作条。

use super::{
    HoverTarget, knowledge_manager::chip_style, overlay_hits::KnowledgeManagerAction as Hit,
};
use crate::app::config_draft::Kind;
use crate::app::config_editor::Action;
use crate::app::knowledge_manager::KnowledgeManagerState;
use crate::i18n::{UiLang, t};
use crate::{linebreak::clip, theme};
use ratatui::{Frame, layout::Rect, widgets::Paragraph};
use unicode_width::UnicodeWidthStr;

/// 【配置面板】【操作条】在 frame 的 area 按 mgr、lang 绘制当前有效操作，根据 hover 高亮并登记 actions，无返回值。
pub(super) fn draw(
    frame: &mut Frame,
    area: Rect,
    mgr: &KnowledgeManagerState,
    hover: &HoverTarget,
    actions: &mut Vec<(Rect, Hit)>,
    lang: UiLang,
) {
    let narrow = area.width < super::knowledge_manager::WIDE_SPLIT_MIN_COLS;
    let small = area.width < 44;
    let mut x = area.x + 1;
    let mut button = |label: &str, hit: Hit| {
        let width = label.width() as u16;
        if x.saturating_add(width) > area.right() {
            return;
        }
        let rect = Rect::new(x, area.y, width, 1);
        frame.render_widget(
            Paragraph::new(label).style(chip_style(false, hover, hit)),
            rect,
        );
        actions.push((rect, hit));
        x += width + 1;
    };
    // 1. 编辑时只展示保存和取消，避免仍显示能修改磁盘的后台控件
    if let Some(draft) = mgr.config_draft() {
        let save = if small {
            t(lang, "[保存]", "[Save]")
        } else if draft.kind == Kind::Multiline {
            t(lang, "[保存 Ctrl+S]", "[Save Ctrl+S]")
        } else {
            t(lang, "[保存 Enter]", "[Save Enter]")
        };
        button(save, Hit::Config(Action::Save));
        button(
            if small {
                t(lang, "[取消]", "[Cancel]")
            } else {
                t(lang, "[取消 Esc]", "[Cancel Esc]")
            },
            Hit::Config(Action::Cancel),
        );
        return;
    }
    // 2. 操作与当前类型一一对应，不为地址或密钥展示无效的增减按钮
    if let Some(kind) = mgr.config_kind() {
        let label = match kind {
            Kind::Bool => t(lang, "[切换]", "[Toggle]"),
            Kind::Choice => t(lang, "[选择]", "[Choose]"),
            _ => t(lang, "[编辑]", "[Edit]"),
        };
        button(label, Hit::Config(Action::Activate));
        if matches!(kind, Kind::Number | Kind::Choice) {
            button(
                if kind == Kind::Number { "[-]" } else { "[←]" },
                Hit::Config(Action::Step(-1)),
            );
            button(
                if kind == Kind::Number { "[+]" } else { "[→]" },
                Hit::Config(Action::Step(1)),
            );
        }
        if narrow {
            button(
                if mgr.narrow_preview_open {
                    t(lang, "[列表]", "[List]")
                } else {
                    t(lang, "[详情]", "[Info]")
                },
                Hit::Config(Action::Details),
            );
        }
        button(t(lang, "[重置 0]", "[Reset 0]"), Hit::Config(Action::Reset));
        if kind == Kind::Choice {
            button(
                t(lang, "[手动输入 e]", "[Type e]"),
                Hit::Config(Action::Edit),
            );
        }
    }
    button(t(lang, "[关闭]", "[Close]"), Hit::Close);
    button(t(lang, "[刷新 r]", "[Refresh r]"), Hit::Refresh);
    if !mgr.search_query.is_empty() && x < area.right() {
        frame.render_widget(
            Paragraph::new(clip(&format!("/{}", mgr.search_query), area.right() - x))
                .style(theme::warn()),
            Rect::new(x, area.y, area.right() - x, 1),
        );
    }
}

/// 【配置面板】【底栏提示】以 mgr 的焦点、终端宽度 width 和语言 lang 生成当前键位提示，返回文字。
pub(super) fn hint(mgr: &KnowledgeManagerState, width: u16, lang: UiLang) -> String {
    if mgr.search_mode {
        return t(
            lang,
            " ↑↓ 选择 · Enter 保留筛选 · Esc 清空",
            " ↑↓ Select · Enter Apply · Esc Clear",
        )
        .into();
    }
    if let Some(draft) = mgr.config_draft() {
        return match draft.kind {
            Kind::Multiline => t(
                lang,
                " Ctrl+S 保存 · Enter 换行 · Esc 取消 · Ctrl+U 清空",
                " Ctrl+S Save · Enter Newline · Esc Cancel · Ctrl+U Clear",
            ),
            _ if !draft.options.is_empty() => t(
                lang,
                " ↑↓ 选择 · Enter 保存 · Esc 取消",
                " ↑↓ Choose · Enter Save · Esc Cancel",
            ),
            _ if draft.replace => t(
                lang,
                " 输入替换 · ←→ 移动 · Enter 保存 · Esc 取消",
                " Type to replace · ←→ Move · Enter Save · Esc Cancel",
            ),
            _ => t(
                lang,
                " Enter 保存 · Esc 取消 · Ctrl+U 清空 · 支持终端粘贴",
                " Enter Save · Esc Cancel · Ctrl+U Clear · Terminal paste",
            ),
        }
        .into();
    }
    if mgr.narrow_preview_open {
        return t(
            lang,
            " Esc 返回列表 · ↑↓ 滚动 · Enter 操作",
            " Esc List · ↑↓ Scroll · Enter Apply",
        )
        .into();
    }
    let kind = mgr.config_kind();
    let mut label = match kind {
        Some(Kind::Bool) => t(lang, " ↑↓ 选择 · Enter 切换", " ↑↓ Select · Enter Toggle"),
        Some(Kind::Choice) => t(lang, " ↑↓ 选择 · Enter 选项", " ↑↓ Select · Enter Options"),
        Some(_) => t(lang, " ↑↓ 选择 · Enter 编辑", " ↑↓ Select · Enter Edit"),
        None => t(lang, " Esc 清空筛选", " Esc Clear filter"),
    }
    .to_owned();
    if width < super::knowledge_manager::WIDE_SPLIT_MIN_COLS {
        label.push_str(t(lang, " · ? 详情", " · ? Info"));
    }
    if matches!(kind, Some(Kind::Choice | Kind::Number)) {
        label.push_str(t(lang, " · ←→ 即时调整", " · ←→ Apply"));
    }
    label.push_str(t(
        lang,
        " · / 筛选 · Tab 切页 · Esc 返回 · j/k 滚动预览",
        " · / Filter · Tab Tabs · Esc Back · j/k Scroll",
    ));
    label
}
