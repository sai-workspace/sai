//! 【终端】【内容预览】在可见消息中定位源码和预览，保持编辑器草稿不变。

use super::App;
use crate::i18n::t;
use crate::markdown::preview::DOCUMENT;
use crate::ui::{HoverTarget, rows::InlineAction};
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

impl App {
    /// 【终端】【复制源码】按 entry 和 block 定位当前帧源码，省略界面标签与软折行。
    pub(super) fn copy_preview_source(&mut self, entry: u64, block: usize) {
        if let Some(item) = self
            .last_hits
            .previews
            .iter()
            .find(|p| p.entry == entry && p.block == block)
        {
            crate::clipboard::copy_text(&item.source);
            self.toast(t(self.tool_labels, "已复制源码", "Source copied"), false);
        }
    }

    /// 【终端】【预览快捷键】根据按键 key 切换当前块或整条回复，返回是否已消费事件。
    pub(super) fn handle_preview_shortcut(&mut self, key: KeyEvent) -> bool {
        let cycle = key.code == KeyCode::F(6) && key.modifiers == KeyModifiers::SHIFT;
        if !cycle && (!matches!(key.code, KeyCode::F(6 | 7)) || !key.modifiers.is_empty()) {
            return false;
        }
        let child = self.child_tabs.active.is_some();
        if (child && self.child_waiting())
            || (!child && (self.permission.is_some() || self.elicitation.is_some()))
        {
            return false;
        }
        if key.kind == KeyEventKind::Press {
            let document = key.code == KeyCode::F(7);
            if child {
                self.with_child_body(|app| app.switch_visible_preview(document, cycle));
            } else {
                self.switch_visible_preview(document, cycle);
            }
        }
        true
    }

    /// 【终端】【定位内容】document 指定全文模式，cycle 只移动焦点，保持各块当前模式。
    fn switch_visible_preview(&mut self, document: bool, cycle: bool) {
        let top = if self.auto_follow {
            self.last_hits
                .total_body_rows
                .saturating_sub(self.last_hits.visible_body_rows)
        } else {
            self.scroll
        };
        let center = top + self.last_hits.visible_body_rows / 2;
        let hover = match &self.hover {
            HoverTarget::InlineButton {
                entry_id,
                action: InlineAction::Preview { block, .. } | InlineAction::CopySource { block },
                ..
            } => Some((*entry_id, *block)),
            _ => None,
        };
        // 1. 重排后仍用消息和块编号定位，避免切换高度变化导致连续按键跳到相邻块
        let focus = self.md_cache.preview_focus();
        let mut candidates = self
            .last_hits
            .previews
            .iter()
            .filter(|p| (p.block == DOCUMENT) == document && !p.failed);
        let target = if cycle {
            let first = candidates.clone().next();
            candidates
                .find(|p| focus == Some((p.entry, p.block)))
                .and_then(|_| candidates.next())
                .or(first)
        } else {
            candidates.min_by_key(|p| {
                let matches = |key: Option<(u64, usize)>| {
                    key.is_some_and(|(entry, block)| {
                        entry == p.entry && (document || block == p.block)
                    })
                };
                (
                    !matches(hover),
                    !matches(focus),
                    p.start.saturating_sub(center) + center.saturating_sub(p.end.saturating_sub(1)),
                )
            })
        };
        let Some(item) = target else {
            self.toast(
                t(
                    self.tool_labels,
                    "当前视口没有可切换的内容",
                    "No matching preview in view",
                ),
                false,
            );
            return;
        };
        // 2. 若标题已经滚出屏幕，则将其移回视口顶部
        self.scroll = top.min(item.start);
        self.auto_follow = false;
        self.selection = None;
        self.hover = HoverTarget::None;
        if cycle {
            self.md_cache.focus_preview(item.entry, item.block);
        } else {
            self.md_cache
                .set_source(item.entry, item.block, !item.showing_source);
        }
    }
}
