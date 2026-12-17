//! 【TUI 内置提示词配置】【交互控制器】处理 `/prompt-config`（`/prompt`）命令路由、
//! 键盘编辑、鼠标点击/滚轮、`$EDITOR` 外部编辑器协同与内置内核热重载同步。

use std::path::PathBuf;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

use crate::i18n::{is_en, t};
use crate::kernel::config_store::{PromptConfig, load_prompt_config, save_prompt_config};
use crate::ui::{HoverTarget, OverlayFooterAction};

use super::App;
use super::mouse::rect_contains;
pub use super::prompt_config_state::{
    PromptConfigAction, PromptConfigFocus, PromptConfigModalState,
};

impl App {
    /// 打开 `/prompt-config` 内置提示词配置弹窗（读取默认 `agent.json`）。
    pub fn open_prompt_config_modal(&mut self) {
        let models_path = crate::paths::kernel_models_path();
        self.open_prompt_config_modal_with_path(models_path);
    }

    /// 使用显式 `models.json` 路径打开内置提示词配置弹窗（供常规入口与离线测试共用）。
    ///
    /// 参数:
    /// - `models_path`: 目标配置文件路径
    pub fn open_prompt_config_modal_with_path(&mut self, models_path: Option<PathBuf>) {
        self.picker = None;
        self.model_config_modal = None;
        self.acp_config_modal = None;
        self.prompt_config_modal = Some(PromptConfigModalState::load(
            models_path,
            self.cwd.clone(),
            self.instruction_file.as_deref(),
        ));
    }

    /// 处理 `/prompt-config` 与 `/prompt` 斜杠指令（支持无参打开弹窗及 `file` / `reset` 快捷子命令）。
    ///
    /// 参数:
    /// - `arg`: 命令后的可选子参数
    pub(super) fn handle_prompt_config_command(&mut self, arg: &str) {
        let lang = self.tool_labels;
        let trimmed = arg.trim();
        if trimmed.is_empty() {
            self.open_prompt_config_modal();
            return;
        }
        let mut parts = trimmed.splitn(2, char::is_whitespace);
        let sub = parts.next().unwrap_or("").to_ascii_lowercase();
        let tail = parts.next().unwrap_or("").trim();
        let Some(path) = crate::paths::kernel_models_path() else {
            self.toast(
                t(
                    lang,
                    "无法定位 agent.json 配置路径",
                    "Cannot locate agent.json path",
                ),
                true,
            );
            return;
        };

        match sub.as_str() {
            "file" | "path" | "instruction" => {
                let mut cfg = load_prompt_config(Some(&path));
                let clear = tail.is_empty()
                    || tail.eq_ignore_ascii_case("clear")
                    || tail.eq_ignore_ascii_case("none")
                    || tail.eq_ignore_ascii_case("off");
                cfg.instruction_file = (!clear).then(|| tail.to_string());
                match save_prompt_config(&path, &cfg) {
                    Ok(saved) => {
                        self.sync_saved_prompt_config(&saved);
                        let msg = match saved.instruction_file.as_deref() {
                            Some(p) => {
                                if is_en(lang) {
                                    format!("Instruction file set to `{p}` and reloaded")
                                } else {
                                    format!("已配置指令文件 `{p}` 并热重载")
                                }
                            }
                            None => t(
                                lang,
                                "已清空外部指令文件路径并热重载",
                                "Cleared instruction file path and reloaded",
                            )
                            .to_string(),
                        };
                        self.toast(msg, false);
                    }
                    Err(err) => self.toast(err.to_string(), true),
                }
            }
            "reset" => {
                let mut cfg = load_prompt_config(Some(&path));
                if tail.eq_ignore_ascii_case("all") {
                    cfg = PromptConfig::default();
                } else {
                    cfg.base_prompt = None;
                }
                match save_prompt_config(&path, &cfg) {
                    Ok(saved) => {
                        self.sync_saved_prompt_config(&saved);
                        self.toast(
                            t(
                                lang,
                                "已恢复默认开头内置提示词并热重载",
                                "Restored default opening prompt and reloaded",
                            ),
                            false,
                        );
                    }
                    Err(err) => self.toast(err.to_string(), true),
                }
            }
            _ => self.open_prompt_config_modal(),
        }
    }

    /// 处理 `/prompt-config` 弹窗的键盘输入事件。
    ///
    /// 参数:
    /// - `key`: crossterm 按键事件
    pub(super) fn handle_prompt_config_key(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);

        // 1. Esc 关闭弹窗；Ctrl+S 保存并热重载；Ctrl+R 恢复默认开头提示词；Ctrl+G/Alt+G 唤起外部编辑器
        if key.code == KeyCode::Esc {
            self.prompt_config_modal = None;
            return;
        }
        if ctrl && matches!(key.code, KeyCode::Char('s' | 'S')) {
            self.prompt_config_save();
            return;
        }
        if ctrl && matches!(key.code, KeyCode::Char('r' | 'R')) {
            self.prompt_config_reset_base();
            return;
        }
        if (ctrl && matches!(key.code, KeyCode::Char('g' | 'G')))
            || (alt && matches!(key.code, KeyCode::Char('g' | 'G')))
        {
            self.external_editor_pending = true;
            return;
        }

        // 2. Tab / Shift+Tab 在指令文件路径与多行开头提示词之间切换焦点
        if key.code == KeyCode::Tab || key.code == KeyCode::BackTab {
            if let Some(m) = &mut self.prompt_config_modal {
                m.focused = m.focused.toggle();
            }
            return;
        }

        let focused = self
            .prompt_config_modal
            .as_ref()
            .map_or(PromptConfigFocus::InstructionFile, |m| m.focused);

        // 3. 字段内编辑按键分发（单行 Enter 切往多行正文，多行 Enter 正常换行）
        match key.code {
            KeyCode::Enter => {
                if focused == PromptConfigFocus::InstructionFile {
                    if let Some(m) = &mut self.prompt_config_modal {
                        m.focused = PromptConfigFocus::BasePrompt;
                    }
                } else if let Some(m) = &mut self.prompt_config_modal {
                    m.base_prompt.insert_char('\n');
                    m.manual_scroll = false;
                    m.status_note = None;
                }
            }
            KeyCode::Up => {
                if let Some(m) = &mut self.prompt_config_modal {
                    if focused == PromptConfigFocus::BasePrompt {
                        let w = m.last_base_width.max(16);
                        m.base_prompt.move_up(w);
                        m.manual_scroll = false;
                    } else {
                        m.focused = PromptConfigFocus::BasePrompt;
                    }
                }
            }
            KeyCode::Down => {
                if let Some(m) = &mut self.prompt_config_modal {
                    if focused == PromptConfigFocus::BasePrompt {
                        let w = m.last_base_width.max(16);
                        m.base_prompt.move_down(w);
                        m.manual_scroll = false;
                    } else {
                        m.focused = PromptConfigFocus::BasePrompt;
                    }
                }
            }
            KeyCode::PageUp => {
                if let Some(m) = &mut self.prompt_config_modal
                    && focused == PromptConfigFocus::BasePrompt
                {
                    m.manual_scroll = true;
                    m.base_scroll = m.base_scroll.saturating_sub(6);
                }
            }
            KeyCode::PageDown => {
                if let Some(m) = &mut self.prompt_config_modal
                    && focused == PromptConfigFocus::BasePrompt
                {
                    m.manual_scroll = true;
                    m.base_scroll = m.base_scroll.saturating_add(6);
                }
            }
            KeyCode::Backspace => {
                if let Some(m) = &mut self.prompt_config_modal {
                    m.status_note = None;
                    m.manual_scroll = false;
                    let _ = m.focused_editor_mut().backspace();
                }
            }
            KeyCode::Delete => {
                if let Some(m) = &mut self.prompt_config_modal {
                    m.status_note = None;
                    m.manual_scroll = false;
                    let _ = m.focused_editor_mut().delete();
                }
            }
            KeyCode::Left => {
                if let Some(m) = &mut self.prompt_config_modal {
                    m.manual_scroll = false;
                    m.focused_editor_mut().move_left();
                }
            }
            KeyCode::Right => {
                if let Some(m) = &mut self.prompt_config_modal {
                    m.manual_scroll = false;
                    m.focused_editor_mut().move_right();
                }
            }
            KeyCode::Home => {
                if let Some(m) = &mut self.prompt_config_modal {
                    m.manual_scroll = false;
                    m.focused_editor_mut().move_home();
                }
            }
            KeyCode::End => {
                if let Some(m) = &mut self.prompt_config_modal {
                    m.manual_scroll = false;
                    m.focused_editor_mut().move_end();
                }
            }
            KeyCode::Char('a') if ctrl => {
                if let Some(m) = &mut self.prompt_config_modal {
                    m.manual_scroll = false;
                    m.focused_editor_mut().move_to_start();
                }
            }
            KeyCode::Char('e') if ctrl => {
                if let Some(m) = &mut self.prompt_config_modal {
                    m.manual_scroll = false;
                    m.focused_editor_mut().move_to_end();
                }
            }
            KeyCode::Char('u') if ctrl => {
                if let Some(m) = &mut self.prompt_config_modal {
                    m.status_note = None;
                    m.manual_scroll = false;
                    m.focused_editor_mut().clear();
                }
            }
            KeyCode::Char('w') if ctrl => {
                if let Some(m) = &mut self.prompt_config_modal {
                    m.status_note = None;
                    m.manual_scroll = false;
                    m.focused_editor_mut().delete_word_back();
                }
            }
            KeyCode::Char(c) if !ctrl && !alt && (!shift || !c.is_control()) => {
                if let Some(m) = &mut self.prompt_config_modal {
                    m.status_note = None;
                    m.manual_scroll = false;
                    m.focused_editor_mut().insert_char(c);
                }
            }
            _ => {}
        }
    }

    /// 处理 `/prompt-config` 弹窗的粘贴文本（单行路径自动去除换行，多行正文完整保留换行）。
    ///
    /// 参数:
    /// - `text`: 粘贴内容
    ///
    /// 返回:
    /// - 若事件被弹窗消费返回 `true`
    pub(super) fn handle_prompt_config_paste(&mut self, text: &str) -> bool {
        let Some(m) = &mut self.prompt_config_modal else {
            return false;
        };
        m.status_note = None;
        m.manual_scroll = false;
        match m.focused {
            PromptConfigFocus::InstructionFile => {
                let single = text.replace(['\r', '\n'], " ");
                m.instruction_file.insert_str(single.trim());
            }
            PromptConfigFocus::BasePrompt => {
                let clean = text.replace("\r\n", "\n").replace('\r', "\n");
                m.base_prompt.insert_str(&clean);
            }
        }
        true
    }

    /// 处理 `/prompt-config` 弹窗的鼠标悬停、点击与多行正文滚轮滚动。
    ///
    /// 参数:
    /// - `mouse`: crossterm 鼠标事件
    ///
    /// 返回:
    /// - 是否需要触发重绘
    pub(super) fn handle_prompt_config_mouse(&mut self, mouse: MouseEvent) -> bool {
        let had_sel = self.selection.take().is_some();
        self.dragging = false;
        self.dragging_scrollbar = false;

        let col = mouse.column;
        let row = mouse.row;
        let hits = self.last_hits.overlay.prompt_config.clone();

        if let Some(m) = &mut self.prompt_config_modal
            && hits.base_text_width > 0
        {
            m.last_base_width = hits.base_text_width;
        }

        let footer_hit = hits
            .footer_actions
            .iter()
            .find(|(rect, _)| rect_contains(*rect, col, row))
            .map(|(_, a)| *a);

        match mouse.kind {
            MouseEventKind::ScrollUp => {
                if rect_contains(hits.base_prompt_box, col, row)
                    && let Some(m) = &mut self.prompt_config_modal
                {
                    m.manual_scroll = true;
                    m.base_scroll = m.base_scroll.saturating_sub(3);
                    return true;
                }
                had_sel
            }
            MouseEventKind::ScrollDown => {
                if rect_contains(hits.base_prompt_box, col, row)
                    && let Some(m) = &mut self.prompt_config_modal
                {
                    m.manual_scroll = true;
                    m.base_scroll = m.base_scroll.saturating_add(3).min(hits.base_max_scroll);
                    return true;
                }
                had_sel
            }
            MouseEventKind::Moved => {
                let next_hover = footer_hit
                    .map(HoverTarget::OverlayAction)
                    .unwrap_or(HoverTarget::None);
                let changed = self.hover != next_hover;
                self.hover = next_hover;
                changed || had_sel
            }
            MouseEventKind::Down(MouseButton::Left) => {
                self.hover = HoverTarget::None;
                if let Some(act) = footer_hit {
                    match act {
                        OverlayFooterAction::Confirm => self.prompt_config_save(),
                        OverlayFooterAction::Close => self.prompt_config_modal = None,
                        _ => {}
                    }
                    return true;
                }
                if let Some((_, act)) = hits
                    .actions
                    .iter()
                    .find(|(rect, _)| rect_contains(*rect, col, row))
                {
                    self.run_prompt_config_action(*act);
                    return true;
                }
                if rect_contains(hits.instruction_box, col, row) {
                    if let Some(m) = &mut self.prompt_config_modal {
                        m.focused = PromptConfigFocus::InstructionFile;
                    }
                    return true;
                }
                if rect_contains(hits.base_prompt_box, col, row) {
                    if let Some(m) = &mut self.prompt_config_modal {
                        m.focused = PromptConfigFocus::BasePrompt;
                    }
                    return true;
                }
                if !rect_contains(hits.popup, col, row) {
                    self.prompt_config_modal = None;
                    return true;
                }
                true
            }
            _ => had_sel,
        }
    }

    fn run_prompt_config_action(&mut self, action: PromptConfigAction) {
        match action {
            PromptConfigAction::PresetAgentsMd => {
                if let Some(m) = &mut self.prompt_config_modal {
                    m.set_instruction_path("AGENTS.md");
                    m.focused = PromptConfigFocus::InstructionFile;
                }
            }
            PromptConfigAction::PresetClaudeMd => {
                if let Some(m) = &mut self.prompt_config_modal {
                    m.set_instruction_path("CLAUDE.md");
                    m.focused = PromptConfigFocus::InstructionFile;
                }
            }
            PromptConfigAction::ClearInstructionFile => {
                if let Some(m) = &mut self.prompt_config_modal {
                    m.set_instruction_path("");
                    m.focused = PromptConfigFocus::InstructionFile;
                }
            }
            PromptConfigAction::OpenExternalEditor => {
                self.external_editor_pending = true;
            }
            PromptConfigAction::ResetBasePrompt => {
                self.prompt_config_reset_base();
            }
        }
    }

    fn prompt_config_reset_base(&mut self) {
        let lang = self.tool_labels;
        if let Some(m) = &mut self.prompt_config_modal {
            m.reset_base_to_default();
            m.status_note = Some((
                t(
                    lang,
                    "已还原默认开头提示词，按 Ctrl+S 保存生效",
                    "Restored default opening prompt; press Ctrl+S to save",
                )
                .to_string(),
                false,
            ));
        }
    }

    /// 校验并持久化当前 `/prompt-config` 弹窗表单至 `agent.json`，随后原地热重载内置内核。
    pub(super) fn prompt_config_save(&mut self) {
        let lang = self.tool_labels;
        let res = match &mut self.prompt_config_modal {
            Some(m) => m.save(),
            None => return,
        };
        match res {
            Ok(saved) => {
                self.sync_saved_prompt_config(&saved);
                let msg = if is_en(lang) {
                    format!(
                        "Saved built-in prompt config (file: {}, base: {})",
                        saved.instruction_file.as_deref().unwrap_or("none"),
                        if saved.base_prompt.is_some() {
                            "custom"
                        } else {
                            "default"
                        }
                    )
                } else {
                    format!(
                        "已保存内置提示词配置并热重载（指令文件：{} · 开头提示词：{}）",
                        saved.instruction_file.as_deref().unwrap_or("未配置"),
                        if saved.base_prompt.is_some() {
                            "已自定义"
                        } else {
                            "默认"
                        }
                    )
                };
                if let Some(m) = &mut self.prompt_config_modal {
                    m.status_note = Some((msg.clone(), false));
                }
                self.toast(msg, false);
            }
            Err(err) => {
                if let Some(m) = &mut self.prompt_config_modal {
                    m.status_note = Some((err.clone(), true));
                }
                self.toast(err, true);
            }
        }
    }

    /// 持久化完成后同步清理遗留 `prefs.instruction_file` 并通知内置内核原地热重载（不击穿 KV 缓存）。
    fn sync_saved_prompt_config(&mut self, saved: &PromptConfig) {
        if self.instruction_file.is_some() {
            self.instruction_file = None;
            self.save_prefs();
        }
        if self.active_backend_is_builtin()
            && let (Some(client), Some(sid)) =
                (self.active_client(), self.transcript.session_id.clone())
        {
            client.send(crate::acp::AcpCommand::SetConfigOption {
                session_id: sid,
                config_id: "__reload_prompt__".into(),
                value: saved.instruction_file.clone().unwrap_or_default(),
            });
        }
    }
}
