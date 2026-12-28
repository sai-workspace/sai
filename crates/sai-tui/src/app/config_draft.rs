//! 【配置面板】【字段草稿】隔离未提交的文本、选项和光标状态。

use crate::input::InputEditor;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Bool,
    Number,
    Text,
    Secret,
    Multiline,
    Choice,
}

pub struct Draft {
    pub input: InputEditor,
    pub kind: Kind,
    pub options: Vec<String>,
    pub replace: bool,
}

impl Draft {
    /// 【配置面板】【打开字段】根据字段类型 kind、原值 value 和候选 options 建立独立草稿，返回编辑状态。
    pub fn new(kind: Kind, mut value: String, mut options: Vec<String>) -> Self {
        // 1. 保留已配置的自定义供应商，不用首个内置选项覆盖它
        if !options.is_empty() && !options.contains(&value) {
            if value.is_empty() {
                value = options[0].clone();
            } else {
                options.insert(0, value.clone());
            }
        }
        // 2. 单行初始全选，移动光标后按插入方式编辑；多行策略默认追加
        let replace = options.is_empty() && kind != Kind::Multiline && !value.is_empty();
        let mut input = InputEditor::new();
        input.set_text(value);
        Self {
            input,
            kind,
            options,
            replace,
        }
    }

    /// 【配置面板】【选项定位】返回当前候选下标，普通文本框返回 None，无参数。
    pub fn selected(&self) -> Option<usize> {
        self.options.iter().position(|v| v == self.input.text())
    }

    /// 【配置面板】【选择候选】仅将 index 指定的候选写入草稿，不提交配置，无返回值。
    pub fn pick(&mut self, index: usize) {
        if let Some(option) = self.options.get(index) {
            self.input.set_text(option.clone());
        }
    }

    /// 【配置面板】【粘贴】按字段类型规范化 text，空粘贴不清除选区，返回是否插入文本。
    pub fn paste(&mut self, text: &str) -> bool {
        if !self.options.is_empty() {
            return false;
        }
        let multiline = self.kind == Kind::Multiline;
        let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
        let value = if multiline {
            normalized.as_str()
        } else {
            normalized.trim_end_matches('\n')
        };
        let clean: String = value
            .chars()
            .filter_map(|c| match c {
                '\n' | '\t' if multiline => Some(c),
                '\n' | '\t' => Some(' '),
                _ if c.is_control() => None,
                _ => Some(c),
            })
            .collect();
        if clean.is_empty() {
            return false;
        }
        if self.replace {
            self.input.clear();
        }
        self.replace = false;
        self.input.insert_str(&clean);
        true
    }

    /// 【配置面板】【移动与输入】根据 key 和实际折行宽度 width 修改草稿，不处理提交或取消，无返回值。
    pub fn edit(&mut self, key: KeyEvent, width: u16) {
        use KeyCode::*;
        if let Some(index) = self.selected() {
            let len = self.options.len();
            self.pick(match key.code {
                Up | Left | BackTab => (index + len - 1) % len,
                Down | Right | Tab | Char(' ') => (index + 1) % len,
                Home => 0,
                End => len - 1,
                _ => return,
            });
            return;
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let multiline = self.kind == Kind::Multiline;
        let input = &mut self.input;
        match key.code {
            Enter if multiline => input.insert_char('\n'),
            Delete | Backspace if self.replace => input.clear(),
            Backspace => {
                input.backspace();
            }
            Delete => {
                input.delete();
            }
            Left => input.move_left(),
            Right => input.move_right(),
            Up if multiline => {
                input.move_up(width);
            }
            Down if multiline => {
                input.move_down(width);
            }
            Home => input.move_home(),
            End => input.move_end(),
            Char('a' | 'A') if ctrl => input.move_to_start(),
            Char('e' | 'E') if ctrl => input.move_to_end(),
            Char('u' | 'U') if ctrl => input.clear(),
            Char('w' | 'W') if ctrl => input.delete_word_back(),
            Char(c) if !ctrl && !key.modifiers.contains(KeyModifiers::ALT) && !c.is_control() => {
                if self.replace {
                    input.clear();
                }
                input.insert_char(c);
            }
            _ => return,
        }
        self.replace = false;
    }
}
