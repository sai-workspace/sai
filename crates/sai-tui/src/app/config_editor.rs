//! 【配置面板】【交互分发】Jev 和 Web 的按键与鼠标共享同一套字段操作。

use super::App;
use super::config_draft::{Draft, Kind};
use super::knowledge_manager::{KnowledgeManagerState, KnowledgeTab};
use crate::i18n::t;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Activate,
    Edit,
    Step(i32),
    Reset,
    Details,
    Pick(usize),
    Save,
    Cancel,
}

impl KnowledgeManagerState {
    /// 【配置面板】【当前控件】返回当前选中字段的交互类型，无匹配时返回 None，无参数。
    pub(crate) fn config_kind(&self) -> Option<Kind> {
        match self.tab {
            KnowledgeTab::Jev => Some(self.selected_jev_field()?.kind()),
            KnowledgeTab::Web => Some(self.selected_web_field(self.lang)?.kind()),
            _ => None,
        }
    }

    /// 【配置面板】【读取草稿】返回当前页签独占的编辑状态，无参数。
    pub(crate) fn config_draft(&self) -> Option<&Draft> {
        match self.tab {
            KnowledgeTab::Jev => Some(&self.jev.editor.as_ref()?.draft),
            KnowledgeTab::Web => Some(&self.web.editor.as_ref()?.draft),
            _ => None,
        }
    }

    /// 【配置面板】【修改草稿】返回当前页签可写的编辑状态，无参数。
    pub(super) fn config_draft_mut(&mut self) -> Option<&mut Draft> {
        match self.tab {
            KnowledgeTab::Jev => Some(&mut self.jev.editor.as_mut()?.draft),
            KnowledgeTab::Web => Some(&mut self.web.editor.as_mut()?.draft),
            _ => None,
        }
    }

    /// 【配置面板】【字段操作】按 action 操作当前字段，仅实际写盘时返回保存结果。
    fn apply_config_action(&mut self, action: Action) -> Option<Result<String, String>> {
        use Action::*;
        let editing = self.config_draft().is_some();
        // 1. 编辑期间只允许选项变更、保存和取消，过期的鼠标热区不得覆盖草稿
        if editing {
            match action {
                Cancel => {
                    self.jev.editor = None;
                    self.web.editor = None;
                }
                Pick(index) => self.config_draft_mut()?.pick(index),
                Save => {
                    return Some(match self.tab {
                        KnowledgeTab::Jev => self.jev.commit_editor(self.models_path.as_ref()),
                        KnowledgeTab::Web => {
                            self.web.commit_editor(self.models_path.as_ref(), self.lang)
                        }
                        _ => return None,
                    });
                }
                _ => {}
            }
            return None;
        }
        if self.search_mode {
            return None;
        }
        // 2. 布尔项直接切换；文本和密钥没有步进操作，不能触发写入或热重载
        let kind = self.config_kind()?;
        let action = match action {
            Activate if kind == Kind::Bool => Step(1),
            Step(_) if !matches!(kind, Kind::Bool | Kind::Choice | Kind::Number) => return None,
            Details => {
                self.narrow_preview_open = !self.narrow_preview_open;
                self.preview_scroll = 0;
                return None;
            }
            other => other,
        };
        let path = self.models_path.as_ref();
        match self.tab {
            KnowledgeTab::Jev => {
                let field = self.selected_jev_field()?;
                match action {
                    Activate | Edit => self.jev.open_editor(field),
                    Step(delta) => return Some(self.jev.step_field(path, field, delta)),
                    Reset => return Some(self.jev.reset_field(path, field)),
                    _ => {}
                }
            }
            KnowledgeTab::Web => {
                let field = self.selected_web_field(self.lang)?;
                match action {
                    Activate | Edit => self.web.open_editor(field, action == Activate),
                    Step(delta) => return Some(self.web.step_field(path, field, delta, self.lang)),
                    Reset => return Some(self.web.reset_field(path, field, self.lang)),
                    _ => {}
                }
            }
            _ => {}
        }
        None
    }
}

impl App {
    /// 【配置面板】【处理动作】将 action 交给当前面板，只在持久化成功后刷新预览并通知对应内核，无返回值。
    pub(super) fn config_action(&mut self, action: Action) {
        let Some(mgr) = &mut self.knowledge_manager else {
            return;
        };
        let Some(result) = mgr.apply_config_action(action) else {
            return;
        };
        match result {
            Ok(msg) => {
                mgr.invalidate_preview();
                mgr.preview_scroll = 0;
                match mgr.tab {
                    KnowledgeTab::Jev => self.notify_kernel_jev_reloaded(),
                    KnowledgeTab::Web => self.notify_kernel_web_reloaded(),
                    _ => return,
                }
                self.toast(msg, false);
            }
            Err(err) => self.toast(err, true),
        }
    }

    /// 【配置面板】【按键分派】处理 key，返回是否由字段编辑器或配置列表消费。
    pub(super) fn config_key(&mut self, key: KeyEvent) -> bool {
        use KeyCode::*;
        let Some(mgr) = &mut self.knowledge_manager else {
            return false;
        };
        if !matches!(mgr.tab, KnowledgeTab::Jev | KnowledgeTab::Web) || mgr.search_mode {
            return false;
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let hits = &self.last_hits.overlay.knowledge_manager;
        let action = if let Some(draft) = mgr.config_draft_mut() {
            match key.code {
                Esc => Action::Cancel,
                Enter if draft.kind != Kind::Multiline => Action::Save,
                Char('s' | 'S') if ctrl => Action::Save,
                Char('v' | 'V') if ctrl && draft.options.is_empty() => {
                    #[cfg(all(unix, not(target_os = "macos")))]
                    let pasted = crate::clipboard_unix::read_text();
                    #[cfg(any(not(unix), target_os = "macos"))]
                    let pasted = crate::clipboard::read_clipboard_text();
                    if let Some(text) = pasted {
                        draft.paste(&text);
                    } else {
                        self.toast(
                            t(
                                self.tool_labels,
                                "未读取到文字，请使用终端粘贴",
                                "Use your terminal’s paste shortcut",
                            ),
                            true,
                        );
                    }
                    return true;
                }
                _ => {
                    draft.edit(key, hits.config_width.max(1));
                    return true;
                }
            }
        } else {
            if ctrl || key.modifiers.contains(KeyModifiers::ALT) {
                return !matches!(key.code, Char('c' | 'C'));
            }
            match key.code {
                Enter | Char(' ') => Action::Activate,
                Char('e' | 'E') => Action::Edit,
                Left => Action::Step(-1),
                Right => Action::Step(1),
                Char('0') => Action::Reset,
                Char('?') if hits.narrow_config => Action::Details,
                Home | End | PageDown | PageUp if !mgr.narrow_preview_open => {
                    let page = mgr.list_visible_rows.max(1);
                    mgr.selected = match key.code {
                        Home => 0,
                        End => mgr.visible_count().saturating_sub(1),
                        PageDown => mgr.selected.saturating_add(page),
                        _ => mgr.selected.saturating_sub(page),
                    };
                    mgr.clamp_selection();
                    mgr.preview_scroll = 0;
                    return true;
                }
                _ => return false,
            }
        };
        self.config_action(action);
        true
    }
}
