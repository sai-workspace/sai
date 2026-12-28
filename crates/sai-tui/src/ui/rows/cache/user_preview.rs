//! 【渲染缓存】【用户折行】缓存未着色的正文前缀与视觉行总数，不保留隐藏正文、主题或图片状态。

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use crate::linebreak::{self, SoftWrapSpace};
use crate::sanitize::sanitize_multiline_cow;

use super::{MdCache, WrappedLine};

const MAX_PREVIEW_LINES: usize = 64;

pub(super) struct UserPreview {
    total: usize,
    lines: Vec<WrappedLine>,
}

impl UserPreview {
    /// 【渲染缓存】【预览容量】无参数，返回行表、可见正文和复制空白的预留字节数。
    pub(super) fn bytes(&self) -> usize {
        let mut bytes = size_of_val(self) + self.lines.capacity() * size_of::<WrappedLine>();
        for line in &self.lines {
            bytes += line.text.capacity();
            if let SoftWrapSpace::Custom(space) = &line.wrap_trailing_ws {
                bytes += space.capacity();
            }
        }
        bytes
    }
}

/// 【渲染缓存】【用户折行】按 width 遍历清洗后的 text，向 emit 交付前 limit 行和复制元数据，返回全部视觉行数。
fn visit(
    text: &str,
    width: usize,
    limit: usize,
    mut emit: impl FnMut(&str, bool, u16, SoftWrapSpace),
) -> usize {
    let clean = sanitize_multiline_cow(text, 4);
    let mut total = 0;
    for raw in clean.split('\n') {
        linebreak::wrap_plain(raw, width, |line| {
            total += 1;
            if total <= limit {
                let (core, tail) = line.copy_tail();
                emit(line.text, line.join_previous, core, tail);
            }
        });
    }
    total
}

impl MdCache {
    /// 【渲染缓存】【预览复用】按 entry_id、正文 text、宽度 width 和折叠上限 limit 返回共享排版。
    fn user_preview(
        &mut self,
        entry_id: u64,
        text: &str,
        width: usize,
        limit: usize,
    ) -> Arc<UserPreview> {
        let mut hash = DefaultHasher::new();
        (width, limit, text).hash(&mut hash);
        self.users
            .get_or_build((self.scope, entry_id), hash.finish(), || {
                let mut lines = Vec::new();
                let total = visit(
                    text,
                    width,
                    limit,
                    |line, join_previous, wrap_core_width, wrap_trailing_ws| {
                        lines.push(WrappedLine {
                            text: line.to_owned(),
                            join_previous,
                            wrap_core_width,
                            wrap_trailing_ws,
                        });
                    },
                );
                UserPreview { total, lines }
            })
    }

    /// 【渲染缓存】【用户正文】按 entry_id、text、width 和 limit 向 emit 提供可见行及复制元数据，返回准确总行数。
    pub(in crate::ui::rows) fn visit_user_lines(
        &mut self,
        entry_id: u64,
        text: &str,
        width: usize,
        limit: usize,
        mut emit: impl FnMut(&str, bool, u16, SoftWrapSpace),
    ) -> usize {
        // 1. 【渲染缓存】【全文展开】大范围展开直接流式绘制，不在缓存之外临时复制整篇正文
        if limit > MAX_PREVIEW_LINES {
            return visit(text, width, limit, emit);
        }
        // 2. 【渲染缓存】【折叠预览】按当前样式和图片状态重新生成可见行，不重复清洗或折行
        let preview = self.user_preview(entry_id, text, width, limit);
        for line in &preview.lines {
            emit(
                &line.text,
                line.join_previous,
                line.wrap_core_width,
                line.wrap_trailing_ws.clone(),
            );
        }
        preview.total
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 【渲染缓存】【内容失效】无参数，验证等长替换、宽度、展开行数和前后台会话彼此隔离，无返回值。
    #[test]
    fn reuses_only_matching_user_previews() {
        let mut cache = MdCache::new();
        cache.set_scope(Some("main"), None);
        let first = cache.user_preview(1, "abcd efgh", 4, 1);
        assert_eq!(first.total, 2);
        assert_eq!(first.lines[0].wrap_trailing_ws.as_str(), " ");
        assert!(Arc::ptr_eq(
            &first,
            &cache.user_preview(1, "abcd efgh", 4, 1)
        ));
        let changed = cache.user_preview(1, "wxyz efgh", 4, 1);
        assert_eq!(changed.lines[0].text, "wxyz ");
        let wide = cache.user_preview(1, "wxyz efgh", 20, 1);
        assert_eq!(wide.total, 1);
        let expanded = cache.user_preview(1, "wxyz efgh", 4, 2);
        assert!(expanded.lines[1].join_previous);
        assert_eq!(cache.users.usage(), (1, expanded.bytes()));
        cache.set_scope(Some("main"), Some("child"));
        assert!(!Arc::ptr_eq(
            &expanded,
            &cache.user_preview(1, "wxyz efgh", 4, 2)
        ));
        assert_eq!(cache.users.usage().0, 2);
    }

    /// 【渲染缓存】【折叠一致性】无参数，校验缓存与展开的 Unicode、空行、清洗及软换行复制信息一致，无返回值。
    #[test]
    fn cached_prefix_matches_streamed_expansion() {
        let mut cache = MdCache::new();
        let body = "中文\talpha   beta\n\nfin\r\nabc\u{301}def\n".repeat(1800);
        let mut capture = |limit| {
            let mut lines = Vec::new();
            let total = cache.visit_user_lines(4, &body, 6, limit, |s, join, core, tail| {
                lines.push((s.to_owned(), join, core, tail));
            });
            (total, lines)
        };
        let (count, head) = capture(8);
        let (full_count, all) = capture(usize::MAX);
        assert_eq!(count, full_count);
        assert_eq!(all.len(), full_count);
        assert_eq!(head, &all[..8]);
        assert_eq!(capture(8).1, head);
        assert!(cache.users.usage().1 < 2048);
    }
}
