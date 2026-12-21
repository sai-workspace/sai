//! 【终端】【输入历史】复用搜索选择器，限定在当前会话或可编辑的子标签内。

use std::collections::HashSet;

use super::{App, child_tabs::ChildKind};
use crate::i18n::t;
use crate::input::{InputEditor, history::HISTORY_LIMIT};
use crate::transcript::{EntryKind, Transcript};
use crate::ui::overlay::{PickerItem, PickerKind, PickerState};

impl App {
    /// 【终端】【打开输入历史】无参数，构建当前编辑器的搜索列表，无返回值。
    pub(super) fn open_input_history(&mut self) {
        let (editor, transcript) = if let Some(tab) = self.child_tabs.current() {
            if tab.kind != ChildKind::Interactive {
                return;
            }
            (&tab.editor, tab.transcript.as_ref())
        } else {
            (&self.editor, &self.transcript)
        };
        let items = history_items(editor, transcript);
        self.windows_paste.reset();
        self.selection = None;
        self.dragging = false;
        self.picker = Some(PickerState::new(
            PickerKind::InputHistory,
            t(
                self.tool_labels,
                "输入历史 · 回车填入输入框",
                "Input history · Enter to edit",
            ),
            items,
            0,
        ));
    }

    /// 【终端】【关闭输入历史】切换会话时丢弃上一编辑器的选项，无参数或返回值。
    pub(super) fn dismiss_input_history(&mut self) {
        if self
            .picker
            .as_ref()
            .is_some_and(|picker| picker.kind == PickerKind::InputHistory)
        {
            self.dismiss_picker();
        }
    }

    /// 【终端】【选择历史输入】按 item 的记录来源恢复完整正文，不发送消息，无返回值。
    pub(super) fn apply_input_history(&mut self, item: PickerItem) {
        let editor = if let Some(tab) = self.child_tabs.current_mut() {
            if tab.kind != ChildKind::Interactive {
                return;
            }
            &mut tab.editor
        } else {
            &mut self.editor
        };
        if let Ok(index) = item.id.parse::<usize>() {
            editor.recall_history(index);
        } else {
            editor.recall_prompt(item.meta);
        }
        if self.child_tabs.active.is_none() {
            self.completion_selected = 0;
            self.completion_dismissed_text = Some(self.editor.text().to_owned());
        }
    }
}

/// 【终端】【汇总输入】接收当前 editor 和 transcript，返回去重后的历史选项，最近输入优先。
fn history_items(editor: &InputEditor, transcript: &Transcript) -> Vec<PickerItem> {
    // 1. 【终端】【读取历史】优先保留编辑器原子块和未进入时间线的斜杠命令
    let local = editor
        .history_entries()
        .map(|(index, text)| (Some(index), text));
    let prompts = transcript.entries.iter().rev().filter_map(|entry| {
        let EntryKind::User { images, .. } = &entry.kind else {
            return None;
        };
        let mut text = entry.text.clone();
        for image in images {
            text = text.replacen(&image.label, "", 1);
        }
        Some((None, text))
    });
    // 2. 【终端】【回填来源】仅将预览折为单行，保留恢复会话时的原始换行与缩进
    let mut seen = HashSet::new();
    local
        .chain(prompts)
        .filter(|(_, text)| !text.trim().is_empty() && seen.insert(text.clone()))
        .take(HISTORY_LIMIT)
        .map(|(index, text)| {
            let label = text.replace(['\r', '\n', '\t'], " ");
            let mut item = PickerItem::simple(
                index.map(|i| i.to_string()).unwrap_or_default(),
                label,
                "",
                false,
            );
            if index.is_none() {
                item.meta = text;
            }
            item
        })
        .collect()
}
