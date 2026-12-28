//! 【界面层】【知识管理底栏提示与内联确认条】渲染删除确认条、短暂 Toast 反馈与各标签页快捷键提示，
//! 从主视图拆分以保持单文件职责单一与行数受控。

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use unicode_width::UnicodeWidthStr;

use crate::app::knowledge_manager::{KnowledgeManagerState, KnowledgeTab};
use crate::linebreak;
use crate::theme;

use super::HoverTarget;
use super::knowledge_manager::chip_style;
use super::overlay_hits::KnowledgeManagerAction;

pub(super) fn draw_footer_row(
    frame: &mut Frame,
    area: Rect,
    mgr: &KnowledgeManagerState,
    hover: &HoverTarget,
    toast: Option<(&str, bool)>,
    actions: &mut Vec<(Rect, KnowledgeManagerAction)>,
    lang: crate::i18n::UiLang,
) {
    use crate::i18n::{is_en, t};
    // 1. 内联删除二次确认条具有最高优先级
    if let Some((scope, target)) = &mgr.confirm_delete {
        let scope_lbl = if is_en(lang) {
            scope.label_en()
        } else {
            scope.label_zh()
        };
        let prefix = if is_en(lang) {
            format!(" Delete [{scope_lbl}] memory `{target}`? ")
        } else {
            format!(" 确认删除[{scope_lbl}]记忆 `{target}` ？ ")
        };
        let mut cur_x = area.x;
        let mut spans = vec![Span::styled(
            prefix.clone(),
            theme::warn().add_modifier(Modifier::BOLD),
        )];
        cur_x = cur_x.saturating_add(UnicodeWidthStr::width(prefix.as_str()) as u16);
        for (lbl, act) in [
            (
                t(lang, "[Enter/Y 确认删除]", "[Enter/Y Delete]"),
                KnowledgeManagerAction::ConfirmDeleteMemory,
            ),
            (
                t(lang, "[Esc/N 取消]", "[Esc/N Cancel]"),
                KnowledgeManagerAction::CancelDeleteMemory,
            ),
        ] {
            let w = UnicodeWidthStr::width(lbl) as u16;
            if cur_x.saturating_add(w) <= area.right() {
                actions.push((Rect::new(cur_x, area.y, w, 1), act));
            }
            spans.push(Span::styled(lbl, chip_style(false, hover, act)));
            spans.push(Span::raw(" "));
            cur_x = cur_x.saturating_add(w + 1);
        }
        frame.render_widget(Paragraph::new(Line::from(spans)), area);
        return;
    }

    // 2. 短暂 Toast 反馈
    if let Some((msg, is_err)) = toast
        && (is_err || mgr.config_draft().is_none())
    {
        let style = if is_err {
            theme::error()
        } else {
            theme::good()
        };
        let clipped = linebreak::clip(msg, area.width.saturating_sub(2));
        frame.render_widget(
            Paragraph::new(Line::styled(format!(" {clipped}"), style)),
            area,
        );
        return;
    }

    if matches!(mgr.tab, KnowledgeTab::Jev | KnowledgeTab::Web) {
        let hint = super::config_actions::hint(mgr, area.width, lang);
        frame.render_widget(
            Paragraph::new(Line::styled(
                linebreak::clip(&hint, area.width),
                theme::dim(),
            )),
            area,
        );
        return;
    }
    // 3. 常规快捷键提示
    let hint = if mgr.editor.is_some() {
        t(
            lang,
            " Tab 切字段 · Ctrl+T 切项目/全局 · Ctrl+S 保存记忆 · Esc 取消返回 ",
            " Tab Field · Ctrl+T Scope · Ctrl+S Save · Esc Cancel ",
        )
    } else if mgr.codemode.editor.is_some() {
        t(
            lang,
            " Enter/Ctrl+S 校验并保存 · Esc 取消返回 ",
            " Enter/Ctrl+S Save · Esc Cancel ",
        )
    } else {
        match mgr.tab {
            KnowledgeTab::Skills => t(
                lang,
                " ↑↓ 选择 · Space/1-4 切暴露档 · 0 重置 · b/x 切内置/外部默认 · / 筛选 · j/k 滚预览 · Tab 切标签 · q/Esc 返回 ",
                " ↑↓ Select · Space/1-4 Exposure · 0 Reset · b/x Defaults · / Filter · j/k Scroll · Tab Tabs · q/Esc Back ",
            ),
            KnowledgeTab::Memory => t(
                lang,
                " ↑↓ 选择 · 1/2/3 切作用域 · n 新建 · e 编辑 · d 删除 · a 自动提炼 · / 检索 · y 复制路径 · Tab 切标签 · q/Esc 返回 ",
                " ↑↓ Select · 1/2/3 Scope · n New · e Edit · d Delete · a Distill · / Search · y Copy Path · Tab Tabs · q/Esc Back ",
            ),
            KnowledgeTab::Jev | KnowledgeTab::CodeMode | KnowledgeTab::Web => t(
                lang,
                " ↑↓ 选择 · Space/Enter 切换或编辑 · ←→ 步进微调 · 0 恢复默认 · / 筛选 · j/k 滚预览 · Tab 切标签 · q/Esc 返回 ",
                " ↑↓ Select · Space/Enter Edit · ←→ Step · 0 Reset · / Filter · j/k Scroll · Tab Tabs · q/Esc Back ",
            ),
        }
    };
    let clipped = linebreak::clip(hint, area.width);
    frame.render_widget(Paragraph::new(Line::styled(clipped, theme::dim())), area);
}
