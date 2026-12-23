//! 【TUI】【上下文阅读】按页排版当前明细，保留完整原文供复制。

use crate::app::context_inspector::report::Item;
use crate::{linebreak, markdown, sanitize, theme};
use ratatui::text::Line;
use unicode_segmentation::UnicodeSegmentation;

const CHUNK: usize = 12_000;

#[derive(Default)]
pub(crate) struct Preview {
    pub lines: Vec<Line<'static>>,
    pub offset: usize,
    pub page: usize,
    pub pages: usize,
    height: usize,
    width: u16,
    loaded: Option<usize>,
    cuts: Vec<usize>,
}

/// 【TUI】【原文折行】按显示列宽 width 切分正文 text，返回保留空行和缩进的行列表。
fn wrap(text: &str, width: u16) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    for line in text.split('\n') {
        let cells: Vec<_> = line.graphemes(true).collect();
        for range in linebreak::lines(&cells, width as usize) {
            lines.push(Line::styled(cells[range].concat(), theme::text()));
        }
    }
    lines
}

impl Preview {
    /// 【TUI】【详情范围】无参数，返回当前页正文可滚动的最大行偏移。
    pub fn max_scroll(&self) -> usize {
        self.lines.len().saturating_sub(self.height)
    }

    /// 【TUI】【滚动详情】移动 delta 行，到达边界后换页，无返回值。
    pub fn scroll(&mut self, delta: isize) {
        let max = self.max_scroll();
        if delta == isize::MIN {
            self.page = 0;
            self.offset = 0;
        } else if delta == isize::MAX {
            self.page = self.pages.saturating_sub(1);
            self.offset = usize::MAX;
        } else if self.offset >= max && delta > 0 && self.page + 1 < self.pages {
            self.page += 1;
            self.offset = 0;
        } else if self.offset == 0 && delta < 0 && self.page > 0 {
            self.page -= 1;
            self.offset = usize::MAX;
        } else {
            self.offset = self.offset.saturating_add_signed(delta).min(max);
        }
    }

    /// 【TUI】【详情缓存】按 item、原文模式 raw 和宽高准备可见页，返回前更新滚动范围。
    pub fn prepare(&mut self, item: &Item, raw: bool, width: u16, height: u16) {
        // 1. 长内容在靠近分页点的换行处断开，不切断多字节字符
        if self.cuts.is_empty() {
            let text = &item.text;
            self.cuts.push(0);
            let mut start = 0;
            while start < text.len() {
                let mut end = text.floor_char_boundary((start + CHUNK).min(text.len()));
                if end < text.len()
                    && let Some(i) = text[start..end].rfind('\n')
                    && i > CHUNK / 2
                {
                    end = start + i + 1;
                }
                self.cuts.push(end);
                start = end;
            }
            self.pages = self.cuts.len() - 1;
        }
        self.height = height as usize;
        if self.loaded != Some(self.page) || self.width != width {
            self.width = width;
            self.loaded = Some(self.page);
            let part = &item.text[self.cuts[self.page]..self.cuts[self.page + 1]];
            let text = sanitize::sanitize_multiline(&sanitize::strip_ansi(part), 4);
            // 2. 消息和提示词复用 Markdown，工具响应、源码和跨页文档保留原文
            self.lines = if item.markdown && !raw && self.pages == 1 && width >= 28 {
                markdown::render_rich(&text, width)
                    .lines
                    .iter()
                    .map(|line| Line::from(line.to_spans()))
                    .collect()
            } else {
                wrap(&text, width)
            };
        }
        self.offset = self
            .offset
            .min(self.lines.len().saturating_sub(self.height));
    }
}
