//! 【终端】【内容预览】在同一次 Markdown 解析中记录切换栏与对应源码，保持流式块编号稳定。

use std::collections::HashSet;
use std::sync::Arc;
use unicode_width::UnicodeWidthStr;

use super::{
    MdLine, MdRenderResult, Renderer, build_lead, code_card, inline::Folded, mermaid, rich_block,
};

/// 0 表示整条消息，独立内容块按文档顺序从 1 开始。
pub const DOCUMENT: usize = 0;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    Document,
    Code(String),
    Markdown,
    Svg,
    Mermaid,
    Math,
}

impl Kind {
    /// 【终端】【格式识别】解析围栏语言 lang，返回支持切换的格式。
    pub(super) fn parse(lang: &str) -> Self {
        if rich_block::is_math_lang(lang) {
            Self::Math
        } else if rich_block::is_svg_lang(lang) {
            Self::Svg
        } else if mermaid::is_mermaid_lang(lang) {
            Self::Mermaid
        } else if matches!(
            lang.to_ascii_lowercase().as_str(),
            "markdown" | "md" | "mdown"
        ) {
            Self::Markdown
        } else {
            Self::Code(lang.to_owned())
        }
    }
}

#[derive(Debug, Clone)]
pub struct Card {
    pub id: usize,
    pub kind: Kind,
    pub row: usize,
    pub end: usize,
    pub source: Arc<str>,
    pub showing_source: bool,
    pub failed: bool,
}

/// 【终端】【消息预览】根据源视图集合 modes 排版 text，返回宽度为 width 的正文和交互标记。
pub fn render(text: &str, width: u16, modes: &HashSet<usize>) -> MdRenderResult {
    let source = modes.contains(&DOCUMENT);
    let mut result = if source {
        let mut result = MdRenderResult::default();
        let clean = crate::sanitize::sanitize_multiline(text, 4);
        code_card::render_code_block(
            "markdown",
            &clean,
            false,
            width,
            |_| Vec::new(),
            &mut result.lines,
            &mut result.images,
        );
        result
    } else {
        super::render_document(text, width, Some(modes))
    };
    // 1. 普通短消息不增加工具栏，单独的图表只显示自身的控制条
    if source || result.document_markup {
        if !source {
            result
                .lines
                .insert(0, MdLine::plain(Vec::new(), Folded::default()));
            for img in &mut result.images {
                img.row_index += 1;
            }
            for card in &mut result.cards {
                card.row += 1;
                card.end += 1;
            }
        }
        result.cards.insert(
            0,
            Card {
                id: DOCUMENT,
                kind: Kind::Document,
                row: 0,
                end: result.lines.len(),
                source: Arc::from(text),
                showing_source: source,
                failed: false,
            },
        );
    }
    result
}

impl Renderer<'_> {
    /// 【终端】【块级预览】按 kind 和 lang 展示 body，预览失败保留源码与复制入口。
    pub(super) fn preview_block(&mut self, kind: Kind, lang: &str, body: &str) {
        let id = self.cards.len() + 1;
        let source = self.modes.is_some_and(|m| m.contains(&id));
        let row = self.out.len();
        let room = self.room();
        // 1. 复用已有代码标题行，避免切换时重复绘制语言标签和列表编号
        let containers = &mut self.containers;
        let markdown = kind == Kind::Markdown && !source && room >= 12;
        let rendered = if matches!(kind, Kind::Code(_)) {
            // 2. 普通代码预览沿用语言高亮，源码模式与无语言块使用纯文本并预留标题行
            let syntax = if source || lang.is_empty() {
                "text"
            } else {
                lang
            };
            code_card::render_code_block(
                syntax,
                body,
                false,
                room,
                |first| build_lead(containers, first),
                &mut self.out,
                &mut self.images,
            );
            true
        } else if markdown {
            // 3. Markdown 示例只递归展开一层，嵌套代码保持字面边界
            self.out.push(MdLine::plain(
                build_lead(containers, true),
                Folded::default(),
            ));
            let nested = super::render_rich(body, room);
            let offset = self.out.len();
            let lead = self.lead(false);
            let indent = lead.iter().map(|s| s.content.width()).sum::<usize>() as u16;
            for mut line in nested.lines {
                line.lead.splice(0..0, lead.iter().cloned());
                line.content_offset = line.content_offset.saturating_add(indent);
                self.out.push(line);
            }
            for mut image in nested.images {
                image.row_index += offset;
                image.col_offset = image.col_offset.saturating_add(indent);
                self.images.push(image);
            }
            true
        } else {
            code_card::render_code_block(
                lang,
                body,
                !source,
                room,
                |first| build_lead(containers, first),
                &mut self.out,
                &mut self.images,
            )
        };
        let failed = !source && !rendered;
        self.cards.push(Card {
            id,
            kind,
            row,
            end: self.out.len(),
            source: Arc::from(body),
            showing_source: source || failed,
            failed,
        });
    }
}
