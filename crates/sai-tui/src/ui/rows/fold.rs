//! 正文折叠提示、自适应展开按钮与底部收起操作条构建模块。

use ratatui::text::Span;
use unicode_width::UnicodeWidthStr;

use super::{RenderRow, RowAction, RowCopyMeta, ToolLabelStyle};
use crate::{theme, transcript::FoldSection};

/// 正文行内操作按钮的语义动作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InlineAction {
    /// 【终端】【预览】切换指定块的显示模式，或复制该块源码
    Preview {
        block: usize,
        source: bool,
    },
    CopySource {
        block: usize,
    },
    /// 增量展开指定步长（仅在剩余行数大于步长时展示）
    RevealStep {
        section: FoldSection,
        step: usize,
    },
    /// 一次性展开该分区全部剩余行
    RevealAll {
        section: FoldSection,
    },
    /// 将局部读取工具切换为查看完整本地文件
    ReadFullFile,
    /// 收起当前展开条目（等效于点击顶部标题行）
    CollapseEntry,
    /// 切换用户消息下方附带小图的展开/收起状态
    ToggleUserImages,
    /// 使用系统看图器（xdg-open）打开用户消息中的指定图片（无本地路径时自动落盘临时文件）
    OpenUserImage {
        image_index: usize,
    },
    /// 切换工具条目下方附带小图的展开/收起状态
    ToggleToolImages,
    /// 使用系统看图器（xdg-open）打开工具条目中的指定图片（无本地路径时自动落盘临时文件）
    OpenToolImage {
        image_index: usize,
    },
}

/// 单个行内操作按钮在当前行内的列范围（相对正文左边界 `body.x`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InlineButton {
    pub col_start: u16,
    pub col_end: u16,
    pub action: InlineAction,
}

/// 构造折叠/底部操作条时的可选配置。
#[derive(Debug, Clone, Copy)]
pub(super) struct ActionBarOptions {
    /// 需要呈现折叠信息的分区与实际被隐藏的视觉行数
    pub fold: Option<(FoldSection, usize)>,
    /// 是否展示「查看完整文件」按钮（仅局部读取且本地文件存在更多行时为真）
    pub show_full_file: bool,
    /// 是否在尾部附带「▴ 收起」按钮
    pub show_collapse: bool,
    /// 当前正文可用列宽（超出时自动降级为紧凑标签，防止窄屏静默裁切按钮）
    pub width: u16,
    /// 当前双语标签风格
    pub tool_labels: ToolLabelStyle,
}

/// 【正文】【智能操作条】根据实际剩余行数与分区步长构建紧凑的行内按钮条（无背景色，悬停仅前景高亮）。
///
/// 参数:
/// - `entry_id`: 时间线条目 ID
/// - `opts`: 折叠分区、完整文件、列宽与语言风格配置
///
/// 返回:
/// - 若存在任意需渲染的操作项则返回 `Some(RenderRow)`，否则返回 `None`
pub(super) fn action_bar(entry_id: u64, opts: ActionBarOptions) -> Option<RenderRow> {
    let build = |compact: bool| -> (
        Vec<Span<'static>>,
        Vec<InlineButton>,
        Option<FoldSection>,
        usize,
    ) {
        let mut spans: Vec<Span<'static>> = Vec::new();
        let mut buttons: Vec<InlineButton> = Vec::new();
        let mut col: usize = 0;

        let push_plain = |spans: &mut Vec<Span<'static>>, col: &mut usize, text: String| {
            *col += text.width();
            spans.push(Span::styled(text, theme::faint()));
        };
        let push_btn = |spans: &mut Vec<Span<'static>>,
                        buttons: &mut Vec<InlineButton>,
                        col: &mut usize,
                        label: String,
                        action: InlineAction| {
            let start = u16::try_from(*col).unwrap_or(u16::MAX);
            let w = label.width();
            *col += w;
            let end = u16::try_from(*col).unwrap_or(u16::MAX);
            spans.push(Span::styled(label, theme::dim()));
            buttons.push(InlineButton {
                col_start: start,
                col_end: end,
                action,
            });
        };

        let mut fold_section = None;
        if let Some((section, omitted)) = opts.fold
            && omitted > 0
        {
            fold_section = Some(section);
            let step = section.reveal_step();
            push_plain(
                &mut spans,
                &mut col,
                opts.tool_labels
                    .fold_omitted_prefix(section, omitted, compact),
            );
            push_plain(&mut spans, &mut col, " · ".to_string());

            if omitted > step {
                push_btn(
                    &mut spans,
                    &mut buttons,
                    &mut col,
                    opts.tool_labels.fold_reveal_step_label(step, compact),
                    InlineAction::RevealStep { section, step },
                );
                push_plain(&mut spans, &mut col, " · ".to_string());
                push_btn(
                    &mut spans,
                    &mut buttons,
                    &mut col,
                    opts.tool_labels.fold_reveal_all_label(compact).to_string(),
                    InlineAction::RevealAll { section },
                );
            } else {
                push_btn(
                    &mut spans,
                    &mut buttons,
                    &mut col,
                    opts.tool_labels
                        .fold_reveal_exact_label(section, omitted, compact),
                    InlineAction::RevealAll { section },
                );
            }
        }

        if opts.show_full_file {
            if !spans.is_empty() {
                push_plain(&mut spans, &mut col, " · ".to_string());
            } else {
                push_plain(&mut spans, &mut col, "  ".to_string());
            }
            push_btn(
                &mut spans,
                &mut buttons,
                &mut col,
                opts.tool_labels.fold_full_file_label(compact).to_string(),
                InlineAction::ReadFullFile,
            );
        }

        if opts.show_collapse {
            if !spans.is_empty() {
                push_plain(&mut spans, &mut col, " · ".to_string());
            } else {
                push_plain(&mut spans, &mut col, "  ".to_string());
            }
            push_btn(
                &mut spans,
                &mut buttons,
                &mut col,
                opts.tool_labels.fold_collapse_label(compact).to_string(),
                InlineAction::CollapseEntry,
            );
        }
        (spans, buttons, fold_section, col)
    };

    // 1. 优先构建标准文案，若超出正文可用列宽则自动切换紧凑文案防止按钮越界裁切
    let (mut spans, mut buttons, fold_section, total_w) = build(false);
    if opts.width > 0 && total_w > usize::from(opts.width) {
        let (c_spans, c_buttons, _, _) = build(true);
        spans = c_spans;
        buttons = c_buttons;
    }

    if buttons.is_empty() {
        return None;
    }

    Some(RenderRow {
        entry_id,
        spans,
        links: Vec::new(),
        buttons,
        action: fold_section.map_or(RowAction::None, RowAction::Fold),
        copy_meta: RowCopyMeta {
            decorative: true,
            ..Default::default()
        },
    })
}

/// 生成仅包含底部「▴ 收起」按钮的精简操作行。
///
/// 参数:
/// - `entry_id`: 时间线条目 ID
/// - `width`: 当前正文可用列宽
/// - `tool_labels`: 当前双语标签风格
///
/// 返回:
/// - 包含单个 `CollapseEntry` 按钮的 `RenderRow`
pub(super) fn collapse_bar(entry_id: u64, width: u16, tool_labels: ToolLabelStyle) -> RenderRow {
    action_bar(
        entry_id,
        ActionBarOptions {
            fold: None,
            show_full_file: false,
            show_collapse: true,
            width,
            tool_labels,
        },
    )
    .expect("collapse bar always contains a button")
}
