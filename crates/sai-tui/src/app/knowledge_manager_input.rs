//! 【知识与能力管理】【离屏视图键盘与鼠标交互分发】处理 Skills / Memory 离屏管理界面的
//! 全部按键导航、实时筛选、4 态暴露切换、内联记忆表单编辑、内联删除确认、列表/正文分栏滚动与滚动条拖拽。

use crossterm::event::{
    KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};

use crate::clipboard;
use crate::kernel::tools::skill_policy::SkillExposure;
use crate::ui::HoverTarget;
use crate::ui::overlay_hits::KnowledgeManagerAction;

use super::App;
use super::knowledge_manager::KnowledgeTab;
use super::mouse::rect_contains;

impl App {
    /// 【知识管理】【键盘事件分发】独占处理离屏 Skills/Memory 管理视图的全部按键。
    ///
    /// 参数:
    /// - `key`: crossterm 键盘事件
    pub(super) fn handle_knowledge_manager_key(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);

        // 1. 最高优先级：内联删除确认横条（Enter/y 确认，Esc/n 取消）
        let in_confirm = self
            .knowledge_manager
            .as_ref()
            .is_some_and(|m| m.confirm_delete.is_some());
        if in_confirm {
            match key.code {
                KeyCode::Enter | KeyCode::Char('y' | 'Y') => {
                    if let Some(mgr) = &mut self.knowledge_manager {
                        match mgr.confirm_delete_memory() {
                            Ok(msg) => self.toast(msg, false),
                            Err(err) => self.toast(err, true),
                        }
                    }
                }
                KeyCode::Esc | KeyCode::Char('n' | 'N' | 'q' | 'Q') => {
                    if let Some(mgr) = &mut self.knowledge_manager {
                        mgr.confirm_delete = None;
                    }
                }
                _ => {}
            }
            return;
        }

        // 2. Memory 或 Jev 内联字段编辑表单
        let in_mem_editor = self
            .knowledge_manager
            .as_ref()
            .is_some_and(|m| m.editor.is_some());
        if in_mem_editor {
            self.handle_memory_editor_key(key);
            return;
        }
        let in_jev_editor = self
            .knowledge_manager
            .as_ref()
            .is_some_and(|m| m.jev.editor.is_some());
        if in_jev_editor {
            self.handle_jev_editor_key(key);
            return;
        }
        if self
            .knowledge_manager
            .as_ref()
            .is_some_and(|m| m.codemode.editor.is_some())
        {
            self.handle_codemode_editor_key(key);
            return;
        }

        // 3. 顶部实时筛选搜索输入态（Enter/Esc 退出输入保持筛选，Backspace 删字）
        let in_search = self
            .knowledge_manager
            .as_ref()
            .is_some_and(|m| m.search_mode);
        if in_search {
            if let Some(mgr) = &mut self.knowledge_manager {
                match key.code {
                    KeyCode::Esc => {
                        mgr.search_mode = false;
                        mgr.search_query.clear();
                        mgr.selected = 0;
                        mgr.list_scroll = 0;
                        mgr.preview_scroll = 0;
                        mgr.clamp_selection();
                    }
                    KeyCode::Enter => {
                        mgr.search_mode = false;
                    }
                    KeyCode::Backspace => {
                        mgr.search_query.pop();
                        mgr.selected = 0;
                        mgr.list_scroll = 0;
                        mgr.preview_scroll = 0;
                        mgr.clamp_selection();
                    }
                    KeyCode::Char(c) if !ctrl => {
                        mgr.search_query.push(c);
                        mgr.selected = 0;
                        mgr.list_scroll = 0;
                        mgr.preview_scroll = 0;
                        mgr.clamp_selection();
                    }
                    _ => {}
                }
            }
            return;
        }

        // 4. 常规浏览与管理快捷键
        let cur_tab = match &self.knowledge_manager {
            Some(m) => m.tab,
            None => return,
        };

        if ctrl && matches!(key.code, KeyCode::Char('c' | 'C')) {
            self.knowledge_manager = None;
            self.hover = HoverTarget::None;
            return;
        }

        match key.code {
            KeyCode::Esc => {
                // 窄屏预览态按 Esc 先退回列表，列表态存在搜索词先清空，否则关闭离屏视图
                let mut should_close = false;
                if let Some(mgr) = &mut self.knowledge_manager {
                    if mgr.narrow_preview_open {
                        mgr.narrow_preview_open = false;
                    } else if !mgr.search_query.is_empty() {
                        mgr.search_query.clear();
                        mgr.selected = 0;
                        mgr.list_scroll = 0;
                        mgr.clamp_selection();
                    } else {
                        should_close = true;
                    }
                }
                if should_close {
                    self.knowledge_manager = None;
                    self.hover = HoverTarget::None;
                }
            }
            KeyCode::Char('q' | 'Q') => {
                self.knowledge_manager = None;
                self.hover = HoverTarget::None;
            }
            KeyCode::Tab => {
                if let Some(mgr) = &mut self.knowledge_manager {
                    mgr.switch_tab(mgr.tab.next());
                }
            }
            KeyCode::BackTab => {
                if let Some(mgr) = &mut self.knowledge_manager {
                    mgr.switch_tab(mgr.tab.prev());
                }
            }
            KeyCode::Char('/') => {
                if let Some(mgr) = &mut self.knowledge_manager {
                    mgr.search_mode = true;
                }
            }
            KeyCode::Up => {
                if let Some(mgr) = &mut self.knowledge_manager {
                    if mgr.narrow_preview_open {
                        mgr.preview_scroll = mgr.preview_scroll.saturating_sub(1);
                    } else if mgr.selected > 0 {
                        mgr.selected -= 1;
                        mgr.ensure_selected_visible();
                        mgr.preview_scroll = 0;
                    }
                }
            }
            KeyCode::Down => {
                if let Some(mgr) = &mut self.knowledge_manager {
                    if mgr.narrow_preview_open {
                        mgr.preview_scroll = mgr
                            .preview_scroll
                            .saturating_add(1)
                            .min(mgr.preview_max_scroll);
                    } else {
                        let max_idx = mgr.visible_count().saturating_sub(1);
                        if mgr.selected < max_idx {
                            mgr.selected += 1;
                            mgr.ensure_selected_visible();
                            mgr.preview_scroll = 0;
                        }
                    }
                }
            }
            KeyCode::Char('j') => {
                if let Some(mgr) = &mut self.knowledge_manager {
                    mgr.preview_scroll = mgr
                        .preview_scroll
                        .saturating_add(2)
                        .min(mgr.preview_max_scroll);
                }
            }
            KeyCode::Char('k') => {
                if let Some(mgr) = &mut self.knowledge_manager {
                    mgr.preview_scroll = mgr.preview_scroll.saturating_sub(2);
                }
            }
            KeyCode::PageDown => {
                if let Some(mgr) = &mut self.knowledge_manager {
                    let step = mgr.preview_visible_rows.saturating_sub(2).max(4);
                    mgr.preview_scroll = mgr
                        .preview_scroll
                        .saturating_add(step)
                        .min(mgr.preview_max_scroll);
                }
            }
            KeyCode::PageUp => {
                if let Some(mgr) = &mut self.knowledge_manager {
                    let step = mgr.preview_visible_rows.saturating_sub(2).max(4);
                    mgr.preview_scroll = mgr.preview_scroll.saturating_sub(step);
                }
            }
            KeyCode::Home | KeyCode::Char('g') => {
                if let Some(mgr) = &mut self.knowledge_manager {
                    mgr.preview_scroll = 0;
                }
            }
            KeyCode::End | KeyCode::Char('G') => {
                if let Some(mgr) = &mut self.knowledge_manager {
                    mgr.preview_scroll = mgr.preview_max_scroll;
                }
            }
            KeyCode::Enter => {
                if cur_tab == KnowledgeTab::Jev {
                    self.activate_selected_jev_field();
                } else if cur_tab == KnowledgeTab::CodeMode {
                    self.activate_selected_codemode_field();
                } else if let Some(mgr) = &mut self.knowledge_manager {
                    mgr.narrow_preview_open = !mgr.narrow_preview_open;
                }
            }
            KeyCode::Char('r' | 'R') => {
                if let Some(mgr) = &mut self.knowledge_manager {
                    mgr.refresh();
                }
                self.notify_kernel_skills_reloaded();
                self.notify_kernel_jev_reloaded();
                self.notify_kernel_tools_reloaded();
                self.toast("已重新扫描 Skills、Memory、Jev 与 Code Mode 配置", false);
            }
            KeyCode::Char('y' | 'Y') => {
                self.copy_selected_knowledge_path();
            }
            // Skills 专属快捷键：Space 循环切暴露档、1-4 直设 4 态、0 重置、b/x 切内置/外部默认档
            KeyCode::Char(' ') if cur_tab == KnowledgeTab::Skills => {
                self.apply_skill_action(|mgr| mgr.cycle_selected_skill_exposure());
            }
            KeyCode::Char('1') if cur_tab == KnowledgeTab::Skills => {
                self.apply_skill_action(|mgr| {
                    mgr.set_selected_skill_exposure(SkillExposure::Index)
                });
            }
            KeyCode::Char('2') if cur_tab == KnowledgeTab::Skills => {
                self.apply_skill_action(|mgr| {
                    mgr.set_selected_skill_exposure(SkillExposure::NameOnly)
                });
            }
            KeyCode::Char('3') if cur_tab == KnowledgeTab::Skills => {
                self.apply_skill_action(|mgr| {
                    mgr.set_selected_skill_exposure(SkillExposure::JevRoute)
                });
            }
            KeyCode::Char('4') if cur_tab == KnowledgeTab::Skills => {
                self.apply_skill_action(|mgr| {
                    mgr.set_selected_skill_exposure(SkillExposure::Hidden)
                });
            }
            KeyCode::Char('0') if cur_tab == KnowledgeTab::Skills => {
                self.apply_skill_action(|mgr| mgr.reset_selected_skill_exposure());
            }
            KeyCode::Char('b' | 'B') if cur_tab == KnowledgeTab::Skills => {
                self.apply_skill_action(|mgr| mgr.cycle_source_default(true));
            }
            KeyCode::Char('x' | 'X') if cur_tab == KnowledgeTab::Skills => {
                self.apply_skill_action(|mgr| mgr.cycle_source_default(false));
            }
            // Memory 专属快捷键：n 新建、e 编辑、d/Delete 删除
            KeyCode::Char('n' | 'N') if cur_tab == KnowledgeTab::Memory => {
                if let Some(mgr) = &mut self.knowledge_manager {
                    mgr.open_new_memory_editor();
                }
            }
            KeyCode::Char('e' | 'E') if cur_tab == KnowledgeTab::Memory => {
                if let Some(mgr) = &mut self.knowledge_manager
                    && let Err(err) = mgr.open_edit_memory_editor()
                {
                    self.toast(err, true);
                }
            }
            KeyCode::Char('d' | 'D') | KeyCode::Delete if cur_tab == KnowledgeTab::Memory => {
                if let Some(mgr) = &mut self.knowledge_manager
                    && let Err(err) = mgr.request_delete_selected_memory()
                {
                    self.toast(err, true);
                }
            }
            // Jev 专属快捷键：Space 翻转/编辑、Left/Right 步进微调、e 编辑、0 重置字段
            KeyCode::Char(' ') if cur_tab == KnowledgeTab::Jev => {
                self.activate_selected_jev_field();
            }
            KeyCode::Char('e' | 'E') if cur_tab == KnowledgeTab::Jev => {
                if let Some(mgr) = &mut self.knowledge_manager
                    && let Some(field) = mgr.selected_jev_field()
                {
                    mgr.jev.open_editor(field);
                }
            }
            KeyCode::Left if cur_tab == KnowledgeTab::Jev => {
                self.step_selected_jev_field(-1);
            }
            KeyCode::Right if cur_tab == KnowledgeTab::Jev => {
                self.step_selected_jev_field(1);
            }
            KeyCode::Char('0') if cur_tab == KnowledgeTab::Jev => {
                self.reset_selected_jev_field();
            }
            other if cur_tab == KnowledgeTab::CodeMode => {
                let _ = self.handle_codemode_tab_key(other);
            }
            _ => {}
        }
    }

    fn handle_memory_editor_key(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);

        // 1. Ctrl+S 保存落盘，Esc 取消编辑
        if ctrl && matches!(key.code, KeyCode::Char('s' | 'S')) {
            if let Some(mgr) = &mut self.knowledge_manager {
                match mgr.save_memory_editor() {
                    Ok(msg) => self.toast(msg, false),
                    Err(err) => self.toast(err, true),
                }
            }
            return;
        }
        if key.code == KeyCode::Esc {
            if let Some(mgr) = &mut self.knowledge_manager {
                mgr.editor = None;
            }
            return;
        }

        let Some(mgr) = &mut self.knowledge_manager else {
            return;
        };
        let Some(ed) = &mut mgr.editor else {
            return;
        };

        // 2. Tab / BackTab 在名称与正文之间切换焦点
        if matches!(key.code, KeyCode::Tab | KeyCode::BackTab) {
            ed.focus_body = !ed.focus_body;
            return;
        }

        // 3. 名称栏按 Enter 直接跳入正文编辑；正文栏支持换行与常规光标编辑
        if !ed.focus_body && key.code == KeyCode::Enter {
            ed.focus_body = true;
            return;
        }

        let target = if ed.focus_body {
            &mut ed.body
        } else {
            &mut ed.name
        };
        match key.code {
            KeyCode::Enter if ed.focus_body => target.insert_char('\n'),
            KeyCode::Backspace => {
                let _ = target.backspace();
            }
            KeyCode::Delete => {
                let _ = target.delete();
            }
            KeyCode::Left => target.move_left(),
            KeyCode::Right => target.move_right(),
            KeyCode::Home => target.move_to_start(),
            KeyCode::End => target.move_to_end(),
            KeyCode::Up if ed.focus_body => {
                let _ = target.move_up(60);
            }
            KeyCode::Down if ed.focus_body => {
                let _ = target.move_down(60);
            }
            KeyCode::Char('a') if ctrl => target.move_to_start(),
            KeyCode::Char('e') if ctrl => target.move_to_end(),
            KeyCode::Char('u') if ctrl => target.clear(),
            KeyCode::Char(c) if !ctrl && !alt && (!shift || !c.is_control()) => {
                target.insert_char(c);
            }
            _ => {}
        }
    }

    fn apply_skill_action(
        &mut self,
        op: impl FnOnce(&mut super::knowledge_manager::KnowledgeManagerState) -> Result<String, String>,
    ) {
        let outcome = self.knowledge_manager.as_mut().map(op);
        if let Some(res) = outcome {
            match res {
                Ok(msg) => {
                    self.notify_kernel_skills_reloaded();
                    self.toast(msg, false);
                }
                Err(err) => self.toast(err, true),
            }
        }
    }

    fn copy_selected_knowledge_path(&mut self) {
        let Some(mgr) = &self.knowledge_manager else {
            return;
        };
        let path_text = match mgr.tab {
            KnowledgeTab::Skills => mgr
                .selected_skill()
                .map(|s| s.entry.location_display())
                .unwrap_or_else(|| mgr.cwd.clone()),
            KnowledgeTab::Memory => mgr
                .selected_memory()
                .map(|m| m.summary.path.display().to_string())
                .unwrap_or_else(|| mgr.memories_dir.display().to_string()),
            KnowledgeTab::Jev | KnowledgeTab::CodeMode => mgr
                .models_path
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| mgr.jev.config.resolved_endpoint()),
        };
        clipboard::copy_text(&path_text);
        self.toast(format!("已复制路径：{path_text}"), false);
    }

    /// 【知识管理】【鼠标事件分发】处理离屏管理视图的顶栏标签、筛选芯片、列表点击、
    /// 技能暴露档按钮、分栏滚轮与右侧预览滚动条点击/拖拽。
    ///
    /// 参数:
    /// - `mouse`: crossterm 鼠标事件
    ///
    /// 返回:
    /// - 是否需要触发界面重绘
    pub(super) fn handle_knowledge_manager_mouse(&mut self, mouse: MouseEvent) -> bool {
        let col = mouse.column;
        let row = mouse.row;
        let hits = self.last_hits.overlay.knowledge_manager.clone();
        let action_hit = hits
            .actions
            .iter()
            .find(|(rect, _)| rect_contains(*rect, col, row))
            .map(|(_, a)| *a);
        let list_hit = hits
            .list_items
            .iter()
            .find(|(rect, _)| rect_contains(*rect, col, row))
            .map(|(_, idx)| *idx);
        let on_preview_sb =
            hits.preview_scrollbar.width > 0 && rect_contains(hits.preview_scrollbar, col, row);
        let on_list_sb =
            hits.list_scrollbar.width > 0 && rect_contains(hits.list_scrollbar, col, row);

        match mouse.kind {
            MouseEventKind::ScrollUp => {
                if let Some(mgr) = &mut self.knowledge_manager {
                    if rect_contains(hits.list_area, col, row) && !mgr.narrow_preview_open {
                        mgr.list_scroll = mgr.list_scroll.saturating_sub(3);
                        return true;
                    }
                    let prev = mgr.preview_scroll;
                    mgr.preview_scroll = mgr.preview_scroll.saturating_sub(3);
                    return mgr.preview_scroll != prev;
                }
                false
            }
            MouseEventKind::ScrollDown => {
                if let Some(mgr) = &mut self.knowledge_manager {
                    if rect_contains(hits.list_area, col, row) && !mgr.narrow_preview_open {
                        let prev = mgr.list_scroll;
                        mgr.list_scroll = mgr
                            .list_scroll
                            .saturating_add(3)
                            .min(mgr.list_max_scroll);
                        return mgr.list_scroll != prev;
                    }
                    let prev = mgr.preview_scroll;
                    mgr.preview_scroll = mgr
                        .preview_scroll
                        .saturating_add(3)
                        .min(mgr.preview_max_scroll);
                    return mgr.preview_scroll != prev;
                }
                false
            }
            MouseEventKind::Moved => {
                let next_hover = if on_preview_sb || on_list_sb {
                    HoverTarget::Scrollbar
                } else if let Some(act) = action_hit {
                    HoverTarget::KnowledgeAction(act)
                } else {
                    HoverTarget::None
                };
                if next_hover != self.hover {
                    self.hover = next_hover;
                    return true;
                }
                false
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                if let Some(mgr) = &mut self.knowledge_manager {
                    if mgr.dragging_scrollbar && hits.preview_scrollbar.height > 0 {
                        let target = map_scrollbar_row_to_offset(
                            row,
                            hits.preview_scrollbar,
                            mgr.preview_max_scroll,
                        );
                        if target != mgr.preview_scroll {
                            mgr.preview_scroll = target;
                            return true;
                        }
                    } else if mgr.dragging_list_scrollbar && hits.list_scrollbar.height > 0 {
                        let target = map_scrollbar_row_to_offset(
                            row,
                            hits.list_scrollbar,
                            mgr.list_max_scroll,
                        );
                        if target != mgr.list_scroll {
                            mgr.list_scroll = target;
                            return true;
                        }
                    }
                }
                false
            }
            MouseEventKind::Up(MouseButton::Left) => {
                if let Some(mgr) = &mut self.knowledge_manager
                    && (mgr.dragging_scrollbar || mgr.dragging_list_scrollbar)
                {
                    mgr.dragging_scrollbar = false;
                    mgr.dragging_list_scrollbar = false;
                    return true;
                }
                false
            }
            MouseEventKind::Down(MouseButton::Left) => {
                if on_preview_sb
                    && let Some(mgr) = &mut self.knowledge_manager
                {
                    mgr.dragging_scrollbar = true;
                    mgr.dragging_list_scrollbar = false;
                    self.hover = HoverTarget::Scrollbar;
                    mgr.preview_scroll = map_scrollbar_row_to_offset(
                        row,
                        hits.preview_scrollbar,
                        mgr.preview_max_scroll,
                    );
                    return true;
                }
                if on_list_sb
                    && let Some(mgr) = &mut self.knowledge_manager
                {
                    mgr.dragging_list_scrollbar = true;
                    mgr.dragging_scrollbar = false;
                    self.hover = HoverTarget::Scrollbar;
                    mgr.list_scroll = map_scrollbar_row_to_offset(
                        row,
                        hits.list_scrollbar,
                        mgr.list_max_scroll,
                    );
                    return true;
                }
                if let Some(act) = action_hit {
                    self.trigger_knowledge_action(act);
                    return true;
                }
                if let Some(idx) = list_hit
                    && let Some(mgr) = &mut self.knowledge_manager
                {
                    mgr.selected = idx;
                    mgr.ensure_selected_visible();
                    mgr.preview_scroll = 0;
                    mgr.confirm_delete = None;
                    return true;
                }
                false
            }
            _ => false,
        }
    }

    fn trigger_knowledge_action(&mut self, action: KnowledgeManagerAction) {
        match action {
            KnowledgeManagerAction::SelectTab(tab) => {
                if let Some(mgr) = &mut self.knowledge_manager {
                    mgr.switch_tab(tab);
                }
            }
            KnowledgeManagerAction::SetSkillFilter(filter) => {
                if let Some(mgr) = &mut self.knowledge_manager {
                    mgr.skill_filter = filter;
                    mgr.selected = 0;
                    mgr.list_scroll = 0;
                    mgr.preview_scroll = 0;
                    mgr.clamp_selection();
                }
            }
            KnowledgeManagerAction::SetSkillExposure(exp) => {
                self.apply_skill_action(|mgr| mgr.set_selected_skill_exposure(exp));
            }
            KnowledgeManagerAction::ResetSkillExposure => {
                self.apply_skill_action(|mgr| mgr.reset_selected_skill_exposure());
            }
            KnowledgeManagerAction::CycleSourceDefault { builtin } => {
                self.apply_skill_action(|mgr| mgr.cycle_source_default(builtin));
            }
            KnowledgeManagerAction::NewMemory => {
                if let Some(mgr) = &mut self.knowledge_manager {
                    mgr.open_new_memory_editor();
                }
            }
            KnowledgeManagerAction::EditMemory => {
                if let Some(mgr) = &mut self.knowledge_manager
                    && let Err(err) = mgr.open_edit_memory_editor()
                {
                    self.toast(err, true);
                }
            }
            KnowledgeManagerAction::SaveMemory => {
                if let Some(mgr) = &mut self.knowledge_manager {
                    match mgr.save_memory_editor() {
                        Ok(msg) => self.toast(msg, false),
                        Err(err) => self.toast(err, true),
                    }
                }
            }
            KnowledgeManagerAction::CancelEditor => {
                if let Some(mgr) = &mut self.knowledge_manager {
                    mgr.editor = None;
                }
            }
            KnowledgeManagerAction::RequestDeleteMemory => {
                if let Some(mgr) = &mut self.knowledge_manager
                    && let Err(err) = mgr.request_delete_selected_memory()
                {
                    self.toast(err, true);
                }
            }
            KnowledgeManagerAction::ConfirmDeleteMemory => {
                if let Some(mgr) = &mut self.knowledge_manager {
                    match mgr.confirm_delete_memory() {
                        Ok(msg) => self.toast(msg, false),
                        Err(err) => self.toast(err, true),
                    }
                }
            }
            KnowledgeManagerAction::CancelDeleteMemory => {
                if let Some(mgr) = &mut self.knowledge_manager {
                    mgr.confirm_delete = None;
                }
            }
            KnowledgeManagerAction::FocusEditorField { body } => {
                if let Some(mgr) = &mut self.knowledge_manager
                    && let Some(ed) = &mut mgr.editor
                {
                    ed.focus_body = body;
                }
            }
            KnowledgeManagerAction::JevToggleOrEdit => {
                self.activate_selected_jev_field();
            }
            KnowledgeManagerAction::JevStep { delta } => {
                self.step_selected_jev_field(delta);
            }
            KnowledgeManagerAction::JevResetField => {
                self.reset_selected_jev_field();
            }
            KnowledgeManagerAction::JevSaveEdit => {
                let outcome = self.knowledge_manager.as_mut().map(|mgr| {
                    let res = mgr.jev.commit_editor(mgr.models_path.as_ref());
                    if res.is_ok() {
                        mgr.invalidate_preview();
                    }
                    res
                });
                if let Some(res) = outcome {
                    match res {
                        Ok(msg) => {
                            self.notify_kernel_jev_reloaded();
                            self.toast(msg, false);
                        }
                        Err(err) => self.toast(err, true),
                    }
                }
            }
            KnowledgeManagerAction::JevCancelEdit => {
                if let Some(mgr) = &mut self.knowledge_manager {
                    mgr.jev.editor = None;
                }
            }
            act @ (KnowledgeManagerAction::CodeModeToggleOrEdit
            | KnowledgeManagerAction::CodeModeStep { .. }
            | KnowledgeManagerAction::CodeModeResetField
            | KnowledgeManagerAction::CodeModeSaveEdit
            | KnowledgeManagerAction::CodeModeCancelEdit) => {
                let _ = self.handle_codemode_mouse_action(act);
            }
            KnowledgeManagerAction::CopyPath => {
                self.copy_selected_knowledge_path();
            }
            KnowledgeManagerAction::Refresh => {
                if let Some(mgr) = &mut self.knowledge_manager {
                    mgr.refresh();
                }
                self.notify_kernel_skills_reloaded();
                self.notify_kernel_jev_reloaded();
                self.notify_kernel_tools_reloaded();
                self.toast("已刷新 Skills、Memory、Jev 与 Code Mode 配置", false);
            }
            KnowledgeManagerAction::Close => {
                self.knowledge_manager = None;
                self.hover = HoverTarget::None;
            }
        }
    }
}

fn map_scrollbar_row_to_offset(row: u16, bar: ratatui::layout::Rect, max_scroll: usize) -> usize {
    if max_scroll == 0 || bar.height <= 1 {
        return 0;
    }
    let rel = usize::from(row.saturating_sub(bar.y)).min(usize::from(bar.height - 1));
    let span = usize::from(bar.height - 1);
    (rel.saturating_mul(max_scroll) + span / 2) / span
}
