//! 【划词复制】【行复制元信息】记录单条正文视觉行的有效内容起始列、装饰行标记、
//! 软折行续行标记以及精确行尾空白，供选区提取 100% 无损还原源文本。

use crate::linebreak::SoftWrapSpace;
use crate::markdown::inline::Folded;

/// 单条正文视觉行在划词复制时的元信息。
#[derive(Debug, Clone, Default)]
pub struct RowCopyMeta {
    /// 正文起始列偏移（相对 `body_area.x`，划词复制时自动跳过左侧装饰列）
    pub content_left: u16,
    /// 纯装饰行（如代码块语言标签行、用户消息上下空边框），多行框选时自动跳过
    pub decorative: bool,
    /// 软折行产生的续行，复制时无缝拼接到上一行
    pub join_previous: bool,
    /// 存在后续软折行续行时，本行去除行尾空白后的正文本体显示宽度（相对 `content_left`）
    pub wrap_core_width: u16,
    /// 存在后续软折行续行时，本行被 `trim_end()` 剥离或超出可视宽度的精确行尾空白
    pub wrap_trailing_ws: SoftWrapSpace,
}

impl RowCopyMeta {
    /// 构造带左侧偏移的普通内容行元信息（非装饰、不拼接上一行）。
    ///
    /// 参数:
    /// - `content_left`: 正文相对 `body_area.x` 的起始列偏移
    ///
    /// 返回:
    /// - 初始化完成的 `RowCopyMeta`
    pub fn content(content_left: u16) -> Self {
        Self {
            content_left,
            ..Self::default()
        }
    }

    /// 构造纯装饰行元信息（多行框选时自动跳过）。
    ///
    /// 参数:
    /// - `content_left`: 装饰列后的内容起始列偏移
    ///
    /// 返回:
    /// - `decorative = true` 的 `RowCopyMeta`
    pub fn decorative_line(content_left: u16) -> Self {
        Self {
            content_left,
            decorative: true,
            ..Self::default()
        }
    }

    /// 构造带完整软折行拼接元信息的内容行记录。
    ///
    /// 参数:
    /// - `content_left`: 正文起始列偏移
    /// - `join_previous`: 当前行是否为上一视觉行的软折行续行
    /// - `wrap_core_width`: 后续存在软折行时本行去除行尾空白后的显示宽度
    /// - `wrap_trailing_ws`: 后续存在软折行时本行行尾精确空白
    ///
    /// 返回:
    /// - 携带无损软折行元信息的 `RowCopyMeta`
    pub fn wrapped(
        content_left: u16,
        join_previous: bool,
        wrap_core_width: u16,
        wrap_trailing_ws: SoftWrapSpace,
    ) -> Self {
        Self {
            content_left,
            decorative: false,
            join_previous,
            wrap_core_width,
            wrap_trailing_ws,
        }
    }

    /// 直接从 Markdown 折行结果 `Folded` 派生无损复制元信息。
    ///
    /// 参数:
    /// - `content_left`: 正文起始列偏移
    /// - `decorative`: 是否为纯装饰行
    /// - `folded`: 已完成折行的富文本视觉行
    ///
    /// 返回:
    /// - 完整继承 `joined`、`wrap_core_width` 与 `wrap_trailing_ws` 的 `RowCopyMeta`
    pub fn from_folded(content_left: u16, decorative: bool, folded: &Folded) -> Self {
        Self {
            content_left,
            decorative,
            join_previous: folded.joined,
            wrap_core_width: folded.wrap_core_width,
            wrap_trailing_ws: folded.wrap_trailing_ws.clone(),
        }
    }
}
