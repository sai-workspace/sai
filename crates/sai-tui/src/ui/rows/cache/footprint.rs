//! 【渲染缓存】【容量估算】计入容器预留空间及嵌套缓冲区，不包括分配器元数据和哈希表桶。
//! 共享文本与图片按每个引用全额计入，避免其他持有者释放后低估本缓存的保留量。

use ratatui::text::Span;
use std::borrow::Cow;
use std::mem::{size_of, size_of_val};

use crate::diff::{ComputedDiff, DiffRowKind};
use crate::linebreak::SoftWrapSpace;
use crate::markdown::{MdRenderResult, preview::Kind};
use crate::term_image::ImageSource;

/// 【渲染缓存】【向量容量】按 items 的元素大小和预留槽位数返回底层缓冲区字节数。
fn buffer<T>(items: &Vec<T>) -> usize {
    items.capacity() * size_of::<T>()
}

/// 【渲染缓存】【文本片段】返回 spans 槽位和自有文本容量，静态借用文本不重复计入。
fn spans_bytes(spans: &Vec<Span<'static>>) -> usize {
    buffer(spans)
        + spans
            .iter()
            .map(|span| match &span.content {
                Cow::Borrowed(_) => 0,
                Cow::Owned(text) => text.capacity(),
            })
            .sum::<usize>()
}

/// 【渲染缓存】【图像引用】返回 source 在内存中保留的路径、媒体类型与编码数据容量，不访问磁盘。
fn image_bytes(source: &ImageSource) -> usize {
    match source {
        ImageSource::LocalPath(path) => path.capacity(),
        ImageSource::Base64 {
            mime_type,
            data,
            path,
        } => mime_type.capacity() + data.len() + path.as_ref().map_or(0, |p| p.capacity()),
    }
}

/// 【渲染缓存】【正文容量】按 result 的行、图像及预览卡片估算 Markdown 排版保留的字节数。
pub(super) fn markdown(result: &MdRenderResult) -> usize {
    // 1. 【渲染缓存】【正文行】逐行统计前缀、折行文本、链接、内联图像与复制时还原的空白
    let mut bytes = size_of_val(result)
        + buffer(&result.lines)
        + buffer(&result.images)
        + buffer(&result.cards);
    for line in &result.lines {
        let folded = &line.folded;
        bytes += spans_bytes(&line.lead) + spans_bytes(&folded.spans);
        bytes += buffer(&folded.links)
            + folded
                .links
                .iter()
                .map(|(_, _, url)| url.capacity())
                .sum::<usize>();
        bytes += buffer(&folded.graphics)
            + folded
                .graphics
                .iter()
                .map(|graphic| image_bytes(&graphic.source))
                .sum::<usize>();
        if let SoftWrapSpace::Custom(space) = &folded.wrap_trailing_ws {
            bytes += space.capacity();
        }
    }
    // 2. 【渲染缓存】【富媒体】预览的原始正文与图像来源也会随排版一起保留
    for image in &result.images {
        bytes += image_bytes(&image.source);
    }
    for card in &result.cards {
        bytes += card.source.len();
        if let Kind::Code(language) = &card.kind {
            bytes += language.capacity();
        }
    }
    bytes
}

/// 【渲染缓存】【差异容量】返回 diff 的行表容量及实际保留的上下文、删除与新增文本容量。
pub(super) fn diff(diff: &ComputedDiff) -> usize {
    let mut bytes = size_of_val(diff) + buffer(&diff.rows);
    for row in &diff.rows {
        bytes += match row {
            DiffRowKind::HunkSep => 0,
            DiffRowKind::Context { text, .. }
            | DiffRowKind::Removed { text, .. }
            | DiffRowKind::Added { text, .. } => text.capacity(),
        };
    }
    bytes
}
