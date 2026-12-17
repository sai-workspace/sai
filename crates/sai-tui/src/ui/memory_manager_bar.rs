//! 【界面层】【Memory 双作用域控制条与列表行渲染】为离屏知识管理视图的 Memory 标签页
//! 提供紧凑的双作用域统计头、筛选与自动提炼开关工具条以及带 `[项目]`/`[全局]` 徽章的列表行绘制。

use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use crate::app::knowledge_manager::{KnowledgeManagerState, MemoryRowItem};
use crate::app::memory_manager_ops::MemoryScopeFilter;
use crate::kernel::tools::memory_scope::MemoryScope;
use crate::theme;

use super::HoverTarget;
use super::knowledge_manager::{chip_style, clip_head};
use super::overlay_hits::KnowledgeManagerAction;

/// 构建 Memory 标签页顶部状态栏右侧摘要文本（项目/全局条数与自动提炼状态）。
///
/// 参数:
/// - `mgr`: 当前知识管理状态
/// - `lang`: 当前界面语言
///
/// 返回:
/// - 格式化后的单行统计摘要
pub(super) fn memory_header_stats(
    mgr: &KnowledgeManagerState,
    lang: crate::i18n::UiLang,
) -> String {
    use crate::i18n::{is_en, t};
    let (proj, glob) = mgr.memory_scope_counts();
    let distill = if mgr.memory_distill.auto_distill_on_compaction {
        t(lang, "开", "On")
    } else {
        t(lang, "关", "Off")
    };
    if is_en(lang) {
        format!("Project {proj} · Global {glob} · Distill:{distill}")
    } else {
        format!("项目 {proj} · 全局 {glob} · 提炼:{distill}")
    }
}

/// 填充 Memory 标签页控制行的筛选芯片、增删改按钮与压缩后自动提炼开关芯片。
///
/// 参数:
/// - `area`: 控制行整体矩形
/// - `mgr`: 当前知识管理状态
/// - `hover`: 当前鼠标悬停目标
/// - `spans`: 输出渲染片段列表
/// - `cur_x`: 当前游标 X 坐标（原地推进）
/// - `actions`: 输出本帧鼠标可点击动作热区
/// - `lang`: 当前界面语言
pub(super) fn push_memory_controls_chips(
    area: Rect,
    mgr: &KnowledgeManagerState,
    hover: &HoverTarget,
    spans: &mut Vec<Span<'static>>,
    cur_x: &mut u16,
    actions: &mut Vec<(Rect, KnowledgeManagerAction)>,
    lang: crate::i18n::UiLang,
) {
    use crate::i18n::{is_en, t};

    // 1. 双作用域筛选芯片：全部 / 项目 / 全局
    for flt in MemoryScopeFilter::ALL {
        let label = format!("[{}]", flt.label_styled(lang));
        let w = UnicodeWidthStr::width(label.as_str()) as u16;
        if cur_x.saturating_add(w + 18) > area.right() {
            break;
        }
        let active = mgr.memory_scope_filter == flt;
        let act = KnowledgeManagerAction::SetMemoryScopeFilter(flt);
        actions.push((Rect::new(*cur_x, area.y, w, 1), act));
        spans.push(Span::styled(label, chip_style(active, hover, act)));
        spans.push(Span::raw(" "));
        *cur_x = cur_x.saturating_add(w + 1);
    }

    // 2. 记忆 CRUD 与自动提炼开关芯片
    let distill_on = mgr.memory_distill.auto_distill_on_compaction;
    let distill_lbl = if is_en(lang) {
        if distill_on {
            "[Auto-Distill:On a]"
        } else {
            "[Auto-Distill:Off a]"
        }
    } else if distill_on {
        "[自动提炼:开 a]"
    } else {
        "[自动提炼:关 a]"
    };

    for (label, act, active) in [
        (
            t(lang, "[+新建 n]", "[+New n]"),
            KnowledgeManagerAction::NewMemory,
            false,
        ),
        (
            t(lang, "[编辑 e]", "[Edit e]"),
            KnowledgeManagerAction::EditMemory,
            false,
        ),
        (
            t(lang, "[删除 d]", "[Delete d]"),
            KnowledgeManagerAction::RequestDeleteMemory,
            false,
        ),
        (
            distill_lbl,
            KnowledgeManagerAction::ToggleMemoryAutoDistill,
            distill_on,
        ),
        (
            t(lang, "[复制路径 y]", "[Copy Path y]"),
            KnowledgeManagerAction::CopyPath,
            false,
        ),
    ] {
        let w = UnicodeWidthStr::width(label) as u16;
        if cur_x.saturating_add(w + 18) > area.right() {
            break;
        }
        actions.push((Rect::new(*cur_x, area.y, w, 1), act));
        spans.push(Span::styled(label, chip_style(active, hover, act)));
        spans.push(Span::raw(" "));
        *cur_x = cur_x.saturating_add(w + 1);
    }
}

/// 渲染 Memory 左侧列表单行（含选中指示符、作用域紧凑标签、记忆名与更新日期）。
///
/// 参数:
/// - `item`: 单条记忆快照
/// - `selected`: 是否为当前选中行
/// - `text_w`: 可用文本列宽
/// - `lang`: 当前界面语言
///
/// 返回:
/// - 单行 ratatui `Line`
pub(super) fn render_memory_list_row(
    item: &MemoryRowItem,
    selected: bool,
    text_w: u16,
    lang: crate::i18n::UiLang,
) -> Line<'static> {
    use crate::i18n::is_en;
    let marker = if selected { "› " } else { "  " };
    let name_style = if selected {
        theme::accent_bold()
    } else {
        theme::text()
    };
    let scope_tag = if is_en(lang) {
        match item.summary.scope {
            MemoryScope::Project => "P ",
            MemoryScope::Global => "G ",
        }
    } else {
        match item.summary.scope {
            MemoryScope::Project => "项 ",
            MemoryScope::Global => "全 ",
        }
    };
    let scope_style = match item.summary.scope {
        MemoryScope::Project => theme::accent(),
        MemoryScope::Global => theme::good(),
    };
    let scope_w = UnicodeWidthStr::width(scope_tag) as u16;
    let date_s = item
        .summary
        .updated_at
        .split_whitespace()
        .next()
        .unwrap_or("");
    let date_w = UnicodeWidthStr::width(date_s) as u16;
    let avail_name = usize::from(text_w.saturating_sub(2 + scope_w + date_w + 2));
    let title = clip_head(&item.summary.name, avail_name.max(8));
    let title_w = UnicodeWidthStr::width(title.as_str()) as u16;
    let pad = text_w.saturating_sub(2 + scope_w + title_w + date_w);

    Line::from(vec![
        Span::styled(marker, name_style),
        Span::styled(scope_tag, scope_style),
        Span::styled(title, name_style),
        Span::raw(" ".repeat(usize::from(pad))),
        Span::styled(date_s.to_string(), theme::dim()),
    ])
}
