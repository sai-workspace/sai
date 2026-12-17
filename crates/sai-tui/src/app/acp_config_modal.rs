//! 【TUI ACP 配置】【交互控制器】处理 `/acp config` 子命令、键盘导航与鼠标点击分发。

use std::path::PathBuf;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

use crate::acp::{AcpConfig, normalize_backend_key};
use crate::i18n::{is_en, t};
use crate::kernel::config_store::{load_acp_config, save_acp_config};
use crate::ui::{HoverTarget, OverlayFooterAction};

use super::App;
pub use super::acp_config_state::{
    ACP_PICKER_OPEN_CONFIG_ID, AcpConfigFocus, AcpConfigModalState, AcpListItem,
};
use super::mouse::rect_contains;

impl App {
    /// 打开 `/acp config` 共享 ACP 入口与启动命令配置弹窗（使用默认 `acp.json`）。
    pub fn open_acp_config_modal(&mut self) {
        let models_path = crate::paths::kernel_models_path();
        self.open_acp_config_modal_with_path(models_path);
    }

    /// 【TUI ACP 配置】【打开所选后端】定位选择器中的后端并将焦点移至可编辑入口命令
    ///
    /// 参数:
    /// - `backend_id`: 所选后端 ID；配置入口保留 ID 使用默认定位
    ///
    /// 返回:
    /// - 无返回值，更新当前配置弹窗与键盘焦点
    pub(super) fn open_acp_config_modal_for_backend(&mut self, backend_id: &str) {
        self.open_acp_config_modal();
        if backend_id != ACP_PICKER_OPEN_CONFIG_ID
            && let Some(modal) = &mut self.acp_config_modal
        {
            modal.rebuild_items(Some(backend_id));
            if modal.can_edit_form() {
                modal.focused = AcpConfigFocus::EntryField;
            }
        }
    }

    /// 使用显式 `models.json` 路径打开 ACP 配置弹窗（供常规命令与离线测试共用）。
    ///
    /// 参数:
    /// - `models_path`: 目标配置文件路径
    pub fn open_acp_config_modal_with_path(&mut self, models_path: Option<PathBuf>) {
        self.picker = None;
        self.model_config_modal = None;
        let cur = if self.primary_host.is_builtin {
            None
        } else {
            Some(self.backend_key.as_str())
        };
        self.acp_config_modal = Some(AcpConfigModalState::load(models_path, cur));
    }

    /// 处理 `/acp config [subcmd]` 命令行快捷操作或直接打开交互配置弹窗。
    ///
    /// 参数:
    /// - `rest`: `config` 之后的剩余子参数
    pub(super) fn handle_acp_config_subcommand(&mut self, rest: &str) {
        let lang = self.tool_labels;
        let trimmed = rest.trim();
        if trimmed.is_empty() {
            self.open_acp_config_modal();
            return;
        }
        let mut parts = trimmed.splitn(2, char::is_whitespace);
        let sub = parts.next().unwrap_or("").to_ascii_lowercase();
        let tail = parts.next().unwrap_or("").trim();
        let Some(path) = crate::paths::kernel_models_path() else {
            self.toast(
                t(
                    lang,
                    "无法定位 acp.json 配置路径",
                    "Cannot locate acp.json path",
                ),
                true,
            );
            return;
        };

        match sub.as_str() {
            "default" => {
                if tail.is_empty() {
                    let cur = load_acp_config(Some(&path))
                        .effective_default_backend()
                        .to_string();
                    let msg = if is_en(lang) {
                        format!("Current default startup backend: {cur}")
                    } else {
                        format!("当前默认启动后端：{cur}")
                    };
                    self.toast(msg, false);
                    return;
                }
                let key = normalize_backend_key(tail);
                let mut cfg = load_acp_config(Some(&path));
                cfg.default_backend = (key != "builtin").then(|| key.clone());
                match save_acp_config(&path, &cfg) {
                    Ok(()) => {
                        let msg = if is_en(lang) {
                            format!("Default startup backend set to `{key}`")
                        } else {
                            format!("默认启动后端已设为 `{key}`")
                        };
                        self.toast(msg, false);
                    }
                    Err(err) => self.toast(err.to_string(), true),
                }
            }
            "reset" => {
                let mut cfg = load_acp_config(Some(&path));
                if tail.is_empty() || tail.eq_ignore_ascii_case("all") {
                    cfg = AcpConfig::default();
                } else {
                    let _ = cfg.remove_or_reset_backend(tail);
                }
                match save_acp_config(&path, &cfg) {
                    Ok(()) => self.toast(
                        t(
                            lang,
                            "已重置 ACP 配置并写入 acp.json",
                            "Reset ACP config in acp.json",
                        ),
                        false,
                    ),
                    Err(err) => self.toast(err.to_string(), true),
                }
            }
            _ => {
                self.open_acp_config_modal();
            }
        }
    }

    /// 处理 ACP 配置弹窗的键盘交互（列表导航、表单输入、保存、设为默认、重置与关闭）。
    ///
    /// 参数:
    /// - `key`: crossterm 按键事件
    pub(super) fn handle_acp_config_key(&mut self, key: KeyEvent) {
        let lang = self.tool_labels;
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);

        if key.code == KeyCode::Esc {
            let cancel_add = self
                .acp_config_modal
                .as_ref()
                .is_some_and(|m| m.adding_custom);
            if cancel_add {
                if let Some(m) = &mut self.acp_config_modal {
                    m.adding_custom = false;
                    m.rebuild_items(None);
                    m.focused = AcpConfigFocus::BackendList;
                }
            } else {
                self.acp_config_modal = None;
            }
            return;
        }

        // 1. 全局保存 / 设为默认 / 重置快捷键（在列表和表单聚焦时均可用）
        if ctrl && matches!(key.code, KeyCode::Char('s' | 'S')) {
            self.acp_config_save_current();
            return;
        }
        if ctrl && matches!(key.code, KeyCode::Char('d' | 'D')) {
            self.acp_config_set_default();
            return;
        }
        if ctrl && matches!(key.code, KeyCode::Char('r' | 'R')) {
            self.acp_config_reset_current();
            return;
        }

        // 2. Tab / Shift+Tab 顺逆向切换焦点
        if key.code == KeyCode::Tab || key.code == KeyCode::BackTab {
            if let Some(m) = &mut self.acp_config_modal {
                let cycle = m.focus_cycle();
                let pos = cycle.iter().position(|f| *f == m.focused).unwrap_or(0);
                let next = if key.code == KeyCode::BackTab || shift {
                    (pos + cycle.len() - 1) % cycle.len()
                } else {
                    (pos + 1) % cycle.len()
                };
                m.focused = cycle[next];
            }
            return;
        }

        let focused = self
            .acp_config_modal
            .as_ref()
            .map_or(AcpConfigFocus::BackendList, |m| m.focused);

        // 3. 左侧后端列表聚焦快捷键
        if focused == AcpConfigFocus::BackendList {
            match key.code {
                KeyCode::Up | KeyCode::Char('k') => {
                    if let Some(m) = &mut self.acp_config_modal
                        && !m.items.is_empty()
                    {
                        let next = if m.selected_idx == 0 {
                            m.items.len() - 1
                        } else {
                            m.selected_idx - 1
                        };
                        m.select_index(next);
                        if m.adding_custom {
                            m.focused = AcpConfigFocus::BackendList;
                        }
                    }
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    if let Some(m) = &mut self.acp_config_modal
                        && !m.items.is_empty()
                    {
                        let next = (m.selected_idx + 1) % m.items.len();
                        m.select_index(next);
                        if m.adding_custom {
                            m.focused = AcpConfigFocus::BackendList;
                        }
                    }
                }
                KeyCode::Enter | KeyCode::Right => {
                    if let Some(m) = &mut self.acp_config_modal {
                        if matches!(m.items.get(m.selected_idx), Some(AcpListItem::AddCustom)) {
                            m.begin_add_custom();
                        } else if m.can_edit_form() {
                            m.focused = AcpConfigFocus::EntryField;
                        }
                    }
                }
                KeyCode::Char('a' | 'A' | 'n' | 'N') if !ctrl && !alt => {
                    if let Some(m) = &mut self.acp_config_modal {
                        m.begin_add_custom();
                    }
                }
                KeyCode::Char('d' | 'D') if !ctrl && !alt => {
                    self.acp_config_set_default();
                }
                KeyCode::Char('r' | 'R') if !ctrl && !alt => {
                    self.acp_config_reset_current();
                }
                KeyCode::Char('s' | 'S') if !ctrl && !alt => {
                    self.acp_config_save_current();
                }
                KeyCode::Char('q' | 'Q') if !ctrl && !alt => {
                    self.acp_config_modal = None;
                }
                _ => {}
            }
            return;
        }

        // 4. 右侧文本输入字段编辑按键
        match key.code {
            KeyCode::Enter => {
                self.acp_config_save_current();
            }
            KeyCode::Up => {
                if let Some(m) = &mut self.acp_config_modal {
                    let cycle = m.focus_cycle();
                    let pos = cycle.iter().position(|f| *f == m.focused).unwrap_or(0);
                    m.focused = cycle[(pos + cycle.len() - 1) % cycle.len()];
                }
            }
            KeyCode::Down => {
                if let Some(m) = &mut self.acp_config_modal {
                    let cycle = m.focus_cycle();
                    let pos = cycle.iter().position(|f| *f == m.focused).unwrap_or(0);
                    m.focused = cycle[(pos + 1) % cycle.len()];
                }
            }
            KeyCode::Backspace => {
                if let Some(ed) = self
                    .acp_config_modal
                    .as_mut()
                    .and_then(AcpConfigModalState::focused_editor_mut)
                {
                    let _ = ed.backspace();
                }
            }
            KeyCode::Delete => {
                if let Some(ed) = self
                    .acp_config_modal
                    .as_mut()
                    .and_then(AcpConfigModalState::focused_editor_mut)
                {
                    let _ = ed.delete();
                }
            }
            KeyCode::Left => {
                if let Some(ed) = self
                    .acp_config_modal
                    .as_mut()
                    .and_then(AcpConfigModalState::focused_editor_mut)
                {
                    ed.move_left();
                }
            }
            KeyCode::Right => {
                if let Some(ed) = self
                    .acp_config_modal
                    .as_mut()
                    .and_then(AcpConfigModalState::focused_editor_mut)
                {
                    ed.move_right();
                }
            }
            KeyCode::Home => {
                if let Some(ed) = self
                    .acp_config_modal
                    .as_mut()
                    .and_then(AcpConfigModalState::focused_editor_mut)
                {
                    ed.move_to_start();
                }
            }
            KeyCode::End => {
                if let Some(ed) = self
                    .acp_config_modal
                    .as_mut()
                    .and_then(AcpConfigModalState::focused_editor_mut)
                {
                    ed.move_to_end();
                }
            }
            KeyCode::Char('a') if ctrl => {
                if let Some(ed) = self
                    .acp_config_modal
                    .as_mut()
                    .and_then(AcpConfigModalState::focused_editor_mut)
                {
                    ed.move_to_start();
                }
            }
            KeyCode::Char('e') if ctrl => {
                if let Some(ed) = self
                    .acp_config_modal
                    .as_mut()
                    .and_then(AcpConfigModalState::focused_editor_mut)
                {
                    ed.move_to_end();
                }
            }
            KeyCode::Char('u') if ctrl => {
                if let Some(ed) = self
                    .acp_config_modal
                    .as_mut()
                    .and_then(AcpConfigModalState::focused_editor_mut)
                {
                    ed.clear();
                }
            }
            KeyCode::Char(c) if !ctrl && !alt && (!shift || !c.is_control()) => {
                if let Some(m) = &mut self.acp_config_modal {
                    m.status_note = None;
                    if let Some(ed) = m.focused_editor_mut() {
                        ed.insert_char(c);
                    }
                }
            }
            _ => {
                let _ = lang;
            }
        }
    }

    /// 处理 ACP 配置弹窗的粘贴事件（写入当前激活文本输入框）。
    ///
    /// 参数:
    /// - `text`: 粘贴文本内容
    ///
    /// 返回:
    /// - 已被 ACP 配置弹窗消费返回 `true`
    pub(super) fn handle_acp_config_paste(&mut self, text: &str) -> bool {
        let Some(m) = &mut self.acp_config_modal else {
            return false;
        };
        let cleaned = if m.focused == AcpConfigFocus::EnvField {
            text.lines()
                .map(str::trim)
                .filter(|line| !line.is_empty() && !line.starts_with('#'))
                .collect::<Vec<_>>()
                .join("; ")
        } else {
            text.replace(['\r', '\n'], " ")
        };
        if let Some(ed) = m.focused_editor_mut() {
            ed.insert_str(&cleaned);
            m.status_note = None;
        }
        true
    }

    /// 处理 ACP 配置弹窗的鼠标悬停、点击与滚轮事件。
    ///
    /// 参数:
    /// - `mouse`: crossterm 鼠标事件
    ///
    /// 返回:
    /// - 是否需要触发重绘
    pub(super) fn handle_acp_config_mouse(&mut self, mouse: MouseEvent) -> bool {
        let had_sel = self.selection.take().is_some();
        self.dragging = false;
        self.dragging_scrollbar = false;

        let col = mouse.column;
        let row = mouse.row;
        let hits = self.last_hits.overlay.acp_config.clone();

        let footer_hit = hits
            .footer_actions
            .iter()
            .find(|(r, _)| rect_contains(*r, col, row))
            .map(|(_, a)| *a);
        let next_hover = match footer_hit {
            Some(act) => HoverTarget::OverlayAction(act),
            None => HoverTarget::None,
        };
        let hover_changed = self.hover != next_hover;
        self.hover = next_hover;

        match mouse.kind {
            MouseEventKind::Moved => had_sel || hover_changed,
            MouseEventKind::ScrollUp => {
                if let Some(m) = &mut self.acp_config_modal
                    && !m.items.is_empty()
                {
                    let next = m.selected_idx.saturating_sub(1);
                    m.select_index(next);
                }
                true
            }
            MouseEventKind::ScrollDown => {
                if let Some(m) = &mut self.acp_config_modal
                    && !m.items.is_empty()
                {
                    let next = (m.selected_idx + 1).min(m.items.len() - 1);
                    m.select_index(next);
                }
                true
            }
            MouseEventKind::Down(MouseButton::Left) => {
                if let Some(act) = footer_hit {
                    match act {
                        OverlayFooterAction::Confirm => self.acp_config_save_current(),
                        OverlayFooterAction::Close => self.acp_config_modal = None,
                        _ => {}
                    }
                    return true;
                }
                if let Some((_, idx)) = hits
                    .backend_items
                    .iter()
                    .find(|(r, _)| rect_contains(*r, col, row))
                {
                    if let Some(m) = &mut self.acp_config_modal {
                        m.select_index(*idx);
                        if !m.adding_custom {
                            m.focused = AcpConfigFocus::BackendList;
                        }
                    }
                    return true;
                }
                if let Some((_, focus_target)) = hits
                    .field_boxes
                    .iter()
                    .find(|(r, _)| rect_contains(*r, col, row))
                {
                    if let Some(m) = &mut self.acp_config_modal
                        && m.can_edit_form()
                        && (*focus_target != AcpConfigFocus::IdField || m.adding_custom)
                    {
                        m.focused = *focus_target;
                    }
                    return true;
                }
                if rect_contains(hits.set_default_btn, col, row) {
                    self.acp_config_set_default();
                    return true;
                }
                if rect_contains(hits.reset_btn, col, row) {
                    self.acp_config_reset_current();
                    return true;
                }
                if hits.popup.width > 0 && !rect_contains(hits.popup, col, row) {
                    self.acp_config_modal = None;
                    return true;
                }
                had_sel || hover_changed
            }
            _ => had_sel || hover_changed,
        }
    }

    fn acp_config_save_current(&mut self) {
        let lang = self.tool_labels;
        let outcome = self.acp_config_modal.as_mut().map(|m| m.save_current(lang));
        if let Some(res) = outcome {
            match res {
                Ok((_, msg)) => self.toast(msg, false),
                Err(err) => {
                    if let Some(m) = &mut self.acp_config_modal {
                        m.status_note = Some((err.clone(), true));
                    }
                    self.toast(err, true);
                }
            }
        }
    }

    fn acp_config_set_default(&mut self) {
        let lang = self.tool_labels;
        let outcome = self
            .acp_config_modal
            .as_mut()
            .map(|m| m.set_current_as_default(lang));
        if let Some(res) = outcome {
            match res {
                Ok(msg) => self.toast(msg, false),
                Err(err) => {
                    if let Some(m) = &mut self.acp_config_modal {
                        m.status_note = Some((err.clone(), true));
                    }
                    self.toast(err, true);
                }
            }
        }
    }

    fn acp_config_reset_current(&mut self) {
        let lang = self.tool_labels;
        let outcome = self
            .acp_config_modal
            .as_mut()
            .map(|m| m.reset_or_delete_current(lang));
        if let Some(res) = outcome {
            match res {
                Ok(msg) => self.toast(msg, false),
                Err(err) => {
                    if let Some(m) = &mut self.acp_config_modal {
                        m.status_note = Some((err.clone(), true));
                    }
                    self.toast(err, true);
                }
            }
        }
    }
}
