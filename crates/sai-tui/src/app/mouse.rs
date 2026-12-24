//! 鼠标滚轮、悬停高亮、滚动条拖动、划词复制与点击交互。

use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};

use crate::clipboard;
use crate::ui::overlay::PickerKind;
use crate::ui::selection::{Region, Selection, Viewport};
use crate::ui::{HomeAction, HoverTarget, clamp_sidebar_width};

use super::App;

impl App {
    /// 处理终端鼠标事件（滚动、悬停高亮、点击与划词拖拽）。
    ///
    /// 参数:
    /// - `mouse`: crossterm 鼠标事件
    ///
    /// 返回:
    /// - 界面状态实际发生变化（需要重绘）时返回 `true`，空白区移动等无效事件返回 `false`
    pub fn handle_mouse(&mut self, mouse: MouseEvent) -> bool {
        if self.should_quit {
            return false;
        }
        if let Some(redraw) = self.handle_overlay_mouse(mouse) {
            return redraw;
        }

        if let Some(changed) = self.handle_overview_mouse(mouse) {
            return changed;
        }
        if let Some(changed) = self.handle_child_mouse(mouse) {
            return changed;
        }
        match mouse.kind {
            MouseEventKind::Moved => {
                if self.dragging || self.dragging_scrollbar || self.dragging_sidebar {
                    return false;
                }
                let next = self.resolve_hover_target(mouse.column, mouse.row);
                if next != self.hover {
                    self.hover = next;
                    return true;
                }
                false
            }
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                self.hover = HoverTarget::None;
                let up = mouse.kind == MouseEventKind::ScrollUp;
                if rect_contains(self.last_hits.sidebar.area, mouse.column, mouse.row)
                    && self.last_hits.sidebar.max_scroll > 0
                {
                    let old = self.sidebar_scroll;
                    self.sidebar_scroll = old
                        .saturating_add_signed(if up { -3 } else { 3 })
                        .min(self.last_hits.sidebar.max_scroll);
                    if old != self.sidebar_scroll {
                        self.follow_wheel(Region::Sidebar, mouse);
                    }
                } else {
                    let old = self.scroll;
                    if up {
                        self.scroll_up(3);
                    } else {
                        self.scroll_down(3);
                    }
                    if old != self.scroll {
                        self.follow_wheel(Region::Body, mouse);
                    }
                }
                true
            }
            MouseEventKind::Down(MouseButton::Left) => {
                let col = mouse.column;
                let row = mouse.row;
                // 1. 【终端】【预览操作】按下后保持按钮可见，避免下一帧丢失松开时的点击目标
                self.hover = match self.resolve_hover_target(col, row) {
                    target @ HoverTarget::InlineButton { .. } => target,
                    _ => HoverTarget::None,
                };
                // 2. 点击「↓ 回到底部」按钮：立即回到最底部并恢复自动跟随
                if rect_contains(self.last_hits.bottom_button, col, row) {
                    self.selection = None;
                    self.dragging = false;
                    self.dragging_scrollbar = false;
                    self.dragging_sidebar = false;
                    self.jump_to_bottom();
                    return true;
                }
                // 2. 按住右侧侧栏分隔线：开始拖动调整左右比例，不建立文本选区
                if self.sidebar_divider_at(col, row) {
                    self.selection = None;
                    self.dragging = false;
                    self.dragging_scrollbar = false;
                    self.dragging_sidebar = true;
                    return true;
                }
                // 2. 点击/按住正文右侧滚动条：立即按比例定位并开始拖动
                if rect_contains(self.last_hits.scrollbar, col, row) {
                    self.selection = None;
                    self.dragging = false;
                    self.dragging_scrollbar = true;
                    self.dragging_sidebar = false;
                    self.scroll_to_scrollbar_row(row);
                    return true;
                }
                self.selection = Some(self.begin_selection(col, row));
                self.dragging = false;
                self.dragging_scrollbar = false;
                self.dragging_sidebar = false;
                true
            }
            MouseEventKind::Down(MouseButton::Right) => {
                if self.remove_composer_image_at(mouse.column, mouse.row) {
                    return true;
                }
                self.reveal_fold_at(mouse.column, mouse.row, true)
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                let col = mouse.column;
                let row = mouse.row;
                if self.dragging_sidebar {
                    self.resize_sidebar_to_col(col);
                    return true;
                }
                if self.dragging_scrollbar {
                    self.scroll_to_scrollbar_row(row);
                    return true;
                }
                if let Some(sel) = &mut self.selection
                    && sel.drag((col, row))
                {
                    self.dragging = true;
                    return true;
                }
                false
            }
            MouseEventKind::Up(MouseButton::Left) => {
                let col = mouse.column;
                let row = mouse.row;
                if self.dragging_sidebar {
                    self.dragging_sidebar = false;
                    let ratio = self.sidebar_ratio;
                    self.save_display_pref(move |prefs| prefs.sidebar_ratio = ratio);
                    self.hover = self.resolve_hover_target(col, row);
                    return true;
                }
                if self.dragging_scrollbar {
                    self.dragging_scrollbar = false;
                    self.scroll_to_scrollbar_row(row);
                    self.hover = self.resolve_hover_target(col, row);
                    return true;
                }
                if self.dragging {
                    self.dragging = false;
                    if let Some(mut sel) = self.selection {
                        let view = sel
                            .viewport(self.last_hits.body_view(), self.last_hits.sidebar.viewport);
                        sel.release(view, (col, row));
                        self.selection = self.copy_selection(sel).then_some(sel);
                    }
                    return true;
                }

                // 单击（非拖拽）：取消选区并处理按钮/链接/折叠/侧边栏点击
                self.selection = None;
                self.handle_left_click(col, row);
                true
            }
            _ => false,
        }
    }

    /// 根据鼠标坐标解析紧凑可交互组件的悬停目标（排除正文大块与折叠区）。
    ///
    /// 参数:
    /// - `col`: 终端列坐标
    /// - `row`: 终端行坐标
    ///
    /// 返回:
    /// - 命中的紧凑 `HoverTarget`，未命中返回 `HoverTarget::None`
    fn resolve_hover_target(&self, col: u16, row: u16) -> HoverTarget {
        // 0. 启动首页可点击快捷项与最近会话列表
        if let Some((idx, (_, action))) = self
            .last_hits
            .home
            .actions
            .iter()
            .enumerate()
            .find(|(_, (rect, _))| rect_contains(*rect, col, row))
        {
            return HoverTarget::HomeAction(idx, *action);
        }
        if let Some((_, _, sid)) = self
            .last_hits
            .home
            .sessions
            .iter()
            .find(|(_, rect, _)| rect_contains(*rect, col, row))
        {
            return HoverTarget::HomeSession(sid.clone());
        }
        // 1. 顶部右侧侧栏开关、`more` 弹窗入口、顶部黏性用户条、正文右侧滚动条、底部停靠任务条、「回到底部」按钮与底栏芯片
        if rect_contains(self.last_hits.sticky_prompt.sidebar_toggle_area, col, row) {
            return HoverTarget::SidebarToggle;
        }
        if rect_contains(self.last_hits.sticky_prompt.more_area, col, row) {
            return HoverTarget::TopMore;
        }
        if let Some(eid) = self.last_hits.sticky_prompt.entry_id
            && rect_contains(self.last_hits.sticky_prompt.area, col, row)
        {
            return HoverTarget::StickyUserPrompt(eid);
        }
        if self.last_hits.sticky_fold.action.is_some()
            && rect_contains(self.last_hits.sticky_fold.area, col, row)
        {
            return HoverTarget::StickyFold;
        }
        if rect_contains(self.last_hits.scrollbar, col, row) {
            return HoverTarget::Scrollbar;
        }
        if rect_contains(self.last_hits.todo_bar_toggle, col, row) {
            return HoverTarget::TodoBarToggle;
        }
        if rect_contains(self.last_hits.bottom_button, col, row) {
            return HoverTarget::BottomButton;
        }
        if let Some(chip) = self.last_hits.footer.hit_chip(col, row) {
            return HoverTarget::FooterChip(chip);
        }
        if rect_contains(self.last_hits.footer.usage_cell, col, row) {
            return HoverTarget::UsageCell;
        }
        // 1.5 右侧边栏分隔线：悬停高亮并提示可拖动
        if self.sidebar_divider_at(col, row) {
            return HoverTarget::SidebarDivider;
        }
        // 2. 右侧边栏紧凑交互项（待办、子代理、后台任务、上下文进度区、最近会话）
        let side = &self.last_hits.sidebar;
        if side.area.width > 0 && col >= side.area.x && col < side.area.right() {
            if rect_contains(side.todo_area, col, row) {
                return HoverTarget::SidebarTodo;
            }
            if let Some((_, entry)) = side
                .subagent_rows
                .iter()
                .find(|(screen_y, _)| *screen_y == row)
            {
                return HoverTarget::SidebarSubagent(*entry);
            }
            if let Some((_, eid)) = side.bg_rows.iter().find(|(y, _)| *y == row) {
                return HoverTarget::SidebarBackground(*eid);
            }
            if rect_contains(side.goal_area, col, row) {
                return HoverTarget::SidebarGoal;
            }
            if rect_contains(side.context_area, col, row) {
                return HoverTarget::SidebarContext;
            }
            if side.changes.header_row == Some(row) {
                return HoverTarget::SidebarChangesHeader;
            }
            if let Some(hit) = side.changes.file_rows.iter().find(|h| h.row == row) {
                return HoverTarget::SidebarChangeFile(hit.index);
            }
            if side.changes.more_row == Some(row) {
                return HoverTarget::SidebarChangesMore;
            }
            if let Some((_, bid)) = side.bot_rows.iter().find(|(y, _)| *y == row) {
                return HoverTarget::SidebarBot(bid.clone());
            }
            if let Some((_, sid)) = side.session_rows.iter().find(|(y, _)| *y == row) {
                return HoverTarget::SidebarSession(sid.clone());
            }
            return HoverTarget::None;
        }
        // 3. 【正文】【操作按钮】精确命中折叠展开、查看完整文件或底部收起按钮（无背景，仅文字高亮）
        if rect_contains(self.last_hits.body_text, col, row)
            && let Some((entry_id, buttons)) = self.last_hits.inline_buttons.get(&row)
        {
            let rel_col = col.saturating_sub(self.last_hits.body.x);
            if let Some(btn) = buttons
                .iter()
                .find(|b| rel_col >= b.col_start && rel_col < b.col_end)
            {
                return HoverTarget::InlineButton {
                    row,
                    col_start: self.last_hits.body.x.saturating_add(btn.col_start),
                    col_end: self.last_hits.body.x.saturating_add(btn.col_end),
                    entry_id: *entry_id,
                    action: btn.action,
                };
            }
        }
        if col >= self.last_hits.body.x && col < self.last_hits.body.right() {
            let rel_col = col.saturating_sub(self.last_hits.body.x);
            if let Some((_, _, _, links)) = self
                .last_hits
                .body_rows
                .iter()
                .find(|(y, _, _, _)| *y == row)
                && let Some((a, b, _)) =
                    links.iter().find(|(a, b, _)| rel_col >= *a && rel_col < *b)
            {
                return HoverTarget::BodyLink {
                    row,
                    col_start: self.last_hits.body.x.saturating_add(*a),
                    col_end: self.last_hits.body.x.saturating_add(*b),
                };
            }
        }
        if rect_contains(self.last_hits.body_text, col, row)
            && self
                .last_hits
                .previews
                .iter()
                .any(|p| p.visible.contains(&row))
        {
            return HoverTarget::PreviewRow(row);
        }
        HoverTarget::None
    }

    /// 判断坐标是否落在右侧边栏左侧分隔线上。
    ///
    /// 参数:
    /// - `col`: 终端列坐标
    /// - `row`: 终端行坐标
    ///
    /// 返回:
    /// - 命中侧栏分隔线时返回 `true`
    fn sidebar_divider_at(&self, col: u16, row: u16) -> bool {
        self.last_hits.sidebar_divider_col == Some(col)
            && row < self.last_hits.screen_snapshot.height
    }

    /// 按拖动到的终端列坐标重新计算并更新侧栏宽度占比。
    ///
    /// 参数:
    /// - `col`: 鼠标拖动事件当前所在的终端列坐标
    fn resize_sidebar_to_col(&mut self, col: u16) {
        let full_w = self
            .last_hits
            .main_area
            .width
            .saturating_add(self.last_hits.sidebar.area.width);
        let full_w = if full_w > 0 {
            full_w
        } else {
            self.last_hits.screen_snapshot.width
        };
        if full_w < 115 {
            return;
        }
        let desired = full_w.saturating_sub(col);
        let clamped = clamp_sidebar_width(full_w, desired);
        self.sidebar_ratio = Some(clamped as f32 / full_w as f32);
    }

    /// 【划词复制】【滚轮跟随】仅当选区所在区域滚动时，用 mouse 更新按住左键的终点，无返回值。
    pub(super) fn follow_wheel(&mut self, region: Region, mouse: MouseEvent) {
        if let Some(sel) = &mut self.selection
            && sel.region == region
            && sel.pressed()
        {
            sel.drag((mouse.column, mouse.row));
            self.dragging = true;
        }
    }

    /// 【划词复制】【复制操作】复制选区 sel 并显示字符数，返回是否复制了非空内容。
    pub(super) fn copy_selection(&mut self, sel: Selection) -> bool {
        let text = self.last_hits.extract_selection(sel);
        if text.is_empty() {
            return false;
        }
        let count = text.chars().count();
        clipboard::copy_text(&text);
        let msg = if crate::i18n::is_en(self.tool_labels) {
            format!("Copied selection ({count} chars)")
        } else {
            format!("已复制选中内容 ({count} 字符)")
        };
        self.toast(msg, false);
        true
    }

    /// 【划词复制】【起选区域】根据按下位置 (col, row) 返回可滚动或固定的选区。
    fn begin_selection(&self, col: u16, row: u16) -> Selection {
        let point = (col, row);
        let side = &self.last_hits.sidebar;
        if !side.viewport.area.is_empty() && col >= side.area.x && col < side.area.right() {
            return Selection::begin(Region::Sidebar, side.viewport, point);
        }
        let fixed = |area| Selection::begin(Region::Screen, Viewport { area, first: 0 }, point);
        let input = self.last_hits.input_area;
        if !self.last_hits.input_text_area.is_empty() && rect_contains(input, col, row) {
            return fixed(self.last_hits.input_text_area);
        }
        // 1. 【划词复制】【正文边距】允许从正文左右留白开始拖选，但禁止跨入侧栏或输入框
        let main = self.last_hits.main_area;
        if !self.last_hits.body_text.is_empty()
            && col >= main.x
            && col < main.right()
            && (input.height == 0 || row < input.y)
        {
            return Selection::begin(Region::Body, self.last_hits.body_view(), point);
        }
        // 2. 【划词复制】【首页兜底】没有正文时使用主栏或屏幕范围
        if !main.is_empty() {
            return fixed(main);
        }
        let screen = &self.last_hits.screen_snapshot;
        fixed(ratatui::layout::Rect::new(
            0,
            0,
            screen.width.max(1),
            screen.height.max(1),
        ))
    }

    pub(super) fn handle_left_click(&mut self, col: u16, row: u16) {
        // 0.0 输入框顶部图片缩略图左键点击直接用系统看图器打开
        if self.open_composer_image_at(col, row) {
            return;
        }
        // 0. 启动首页快捷操作与最近会话直达恢复
        if let Some((_, action)) = self
            .last_hits
            .home
            .actions
            .iter()
            .find(|(rect, _)| rect_contains(*rect, col, row))
            .copied()
        {
            match action {
                HomeAction::PersonalInbox => {
                    self.show_personal_tab(crate::personal::PersonalTab::Inbox)
                }
                HomeAction::Model => {
                    let title = crate::i18n::t(self.tool_labels, "选择模型", "Select Model");
                    self.open_config_picker("model", title, PickerKind::Model);
                }
                HomeAction::Effort => {
                    let title =
                        crate::i18n::t(self.tool_labels, "选择思考等级", "Select Reasoning Effort");
                    self.open_config_picker("thought_level", title, PickerKind::Effort);
                }
                HomeAction::Mode => self.open_mode_picker(),
                HomeAction::Queue => self.open_queue_picker(),
                HomeAction::Resume => self.open_resume_picker(),
                HomeAction::Theme => self.open_theme_picker(),
                HomeAction::Todos => self.open_todos_picker(),
                HomeAction::Thought => self.open_thought_picker(),
                HomeAction::Help => self.open_help_picker(),
            }
            return;
        }
        if let Some((_, _, sid)) = self
            .last_hits
            .home
            .sessions
            .iter()
            .find(|(_, rect, _)| rect_contains(*rect, col, row))
            .cloned()
        {
            self.load_session(sid);
            return;
        }
        // 0.34 顶部最右侧侧边栏开关按钮点击切换侧边栏显隐
        if rect_contains(self.last_hits.sticky_prompt.sidebar_toggle_area, col, row) {
            self.toggle_sidebar();
            return;
        }
        // 0.35 顶部右侧 `more` 按钮点击打开用户消息跳转弹窗
        if rect_contains(self.last_hits.sticky_prompt.more_area, col, row) {
            self.open_user_messages_picker();
            return;
        }
        // 0.4 顶部黏性上条用户消息点击展开并跳转至完整用户消息位置
        if let Some(eid) = self.last_hits.sticky_prompt.entry_id
            && rect_contains(self.last_hits.sticky_prompt.area, col, row)
        {
            if let Some(&start) = self.last_hits.entry_starts.get(&eid) {
                self.scroll = start;
                self.auto_follow = false;
            }
            return;
        }
        // 0.45 顶部超长展开块吸顶折叠标题条：一键收起该块并将滚动平滑锚定回原标题行
        if let Some(action) = self.last_hits.sticky_fold.action
            && rect_contains(self.last_hits.sticky_fold.area, col, row)
        {
            let anchor_row = self.last_hits.sticky_fold.anchor_row;
            match action {
                crate::ui::sticky_fold::StickyFoldAction::Entry(eid)
                | crate::ui::sticky_fold::StickyFoldAction::UserFold(eid) => {
                    self.transcript.set_entry_expanded(eid, false);
                }
                crate::ui::sticky_fold::StickyFoldAction::ReadGroup(gid) => {
                    if self.transcript.is_read_group_expanded(gid) {
                        self.transcript.toggle_read_group(gid);
                    }
                }
                crate::ui::sticky_fold::StickyFoldAction::TurnFold(aid) => {
                    if !self.transcript.is_turn_fold_collapsed(aid) {
                        self.transcript.toggle_turn_fold(aid);
                    }
                }
            }
            self.auto_follow = false;
            self.scroll = anchor_row;
            return;
        }
        // 0.5 底部停靠任务条点击切换展开/收起
        if rect_contains(self.last_hits.todo_bar_toggle, col, row) {
            self.toggle_todo_bar();
            return;
        }
        if let HoverTarget::SidebarTodo = self.resolve_hover_target(col, row) {
            if let Some(entry_id) = self.last_hits.sidebar.todo_entry_id {
                self.transcript.set_entry_expanded(entry_id, true);
                if let Some(&start) = self.last_hits.entry_starts.get(&entry_id) {
                    self.scroll = start;
                    self.auto_follow = false;
                }
            }
            return;
        }
        if let HoverTarget::SidebarSubagent(entry) = self.resolve_hover_target(col, row) {
            if self.open_bot_subagent(entry) {
                return;
            }
            self.select_child_tab(None);
            self.transcript.set_entry_expanded(entry, true);
            if let Some(start) = self.last_hits.entry_starts.get(&entry) {
                self.scroll = *start;
                self.auto_follow = false;
            }
            return;
        }
        if self.click_inline_button_at(col, row) {
            return;
        }
        // 0. 点击「回到底部」/ 底栏用量格 / 侧边栏上下文进度条
        if rect_contains(self.last_hits.bottom_button, col, row) {
            self.jump_to_bottom();
            return;
        }
        if let Some(chip) = self.last_hits.footer.hit_chip(col, row) {
            match chip {
                crate::ui::FooterChip::Model => {
                    let title = crate::i18n::t(self.tool_labels, "选择模型", "Select Model");
                    self.open_config_picker("model", title, PickerKind::Model);
                }
                crate::ui::FooterChip::Effort => {
                    let title =
                        crate::i18n::t(self.tool_labels, "选择思考等级", "Select Reasoning Effort");
                    self.open_config_picker("thought_level", title, PickerKind::Effort);
                }
                crate::ui::FooterChip::Mode => self.open_mode_picker(),
                crate::ui::FooterChip::QueueMode | crate::ui::FooterChip::Queue => {
                    self.open_queue_picker()
                }
                crate::ui::FooterChip::PersonalInbox => {
                    self.show_personal_tab(crate::personal::PersonalTab::Inbox)
                }
                crate::ui::FooterChip::PersonalBots => {
                    self.show_personal_tab(crate::personal::PersonalTab::Bots)
                }
                crate::ui::FooterChip::Goal => self.open_goal_panel(),
            }
            return;
        }
        if rect_contains(self.last_hits.sidebar.goal_area, col, row) {
            self.open_goal_panel();
            return;
        }
        if rect_contains(self.last_hits.footer.usage_cell, col, row)
            || rect_contains(self.last_hits.sidebar.context_area, col, row)
        {
            self.open_context_inspector();
            return;
        }

        // 1. 点击侧边栏后台任务 / 改动面板 / 切换最近会话
        if self.last_hits.sidebar.area.width > 0
            && col >= self.last_hits.sidebar.area.x
            && col < self.last_hits.sidebar.area.right()
        {
            if self.last_hits.sidebar.changes.header_row == Some(row) {
                let next_collapsed = !self.last_hits.sidebar.changes.effectively_collapsed;
                self.sidebar_changes.collapsed = Some(next_collapsed);
                self.request_git_changes_refresh(true);
                return;
            }
            if self.last_hits.sidebar.changes.more_row == Some(row) {
                self.sidebar_changes.show_all = !self.sidebar_changes.show_all;
                return;
            }
            if let Some(hit) = self
                .last_hits
                .sidebar
                .changes
                .file_rows
                .iter()
                .find(|h| h.row == row)
                .cloned()
            {
                if let Some(eid) = hit.entry_id {
                    self.transcript.set_entry_expanded(eid, true);
                    self.auto_follow = false;
                    self.pending_scroll_to_entry = Some(eid);
                } else {
                    crate::clipboard::copy_text(&hit.path);
                    let msg = if crate::i18n::is_en(self.tool_labels) {
                        format!("Copied changed path: {}", hit.path)
                    } else {
                        format!("已复制改动路径：{}", hit.path)
                    };
                    self.toast(msg, false);
                }
                return;
            }
            if let Some((_, eid)) = self
                .last_hits
                .sidebar
                .bg_rows
                .iter()
                .find(|(y, _)| *y == row)
            {
                let eid = *eid;
                self.transcript.expand_turn_containing_entry(eid);
                if let Some(&target_row) = self.last_hits.entry_starts.get(&eid) {
                    self.auto_follow = false;
                    self.scroll = target_row;
                }
                return;
            }
            if let Some((_, bid)) = self
                .last_hits
                .sidebar
                .bot_rows
                .iter()
                .find(|(y, _)| *y == row)
                .cloned()
            {
                self.select_child_tab(None);
                self.enter_bot_session(&bid);
                return;
            }
            if let Some((_, sid)) = self
                .last_hits
                .sidebar
                .session_rows
                .iter()
                .find(|(y, _)| *y == row)
                .cloned()
            {
                self.load_session(sid);
                return;
            }
        }

        // 2. 点击正文区域：优先打开链接，其次展开/收起连续读取探索组，最后展开/折叠思考与工具块
        if col >= self.last_hits.body.x && col < self.last_hits.body.right() {
            let rel_col = col.saturating_sub(self.last_hits.body.x);
            if let Some((_, eid, clickable, links)) = self
                .last_hits
                .body_rows
                .iter()
                .find(|(y, _, _, _)| *y == row)
                .cloned()
            {
                if let Some((_, _, url)) =
                    links.iter().find(|(a, b, _)| rel_col >= *a && rel_col < *b)
                {
                    clipboard::open_target(url);
                    let msg = if crate::i18n::is_en(self.tool_labels) {
                        format!("Opened {url}")
                    } else {
                        format!("已打开 {url}")
                    };
                    self.toast(msg, false);
                    return;
                }
                if let Some(&anchor_id) = self.last_hits.turn_fold_rows.get(&row) {
                    self.transcript.toggle_turn_fold(anchor_id);
                    return;
                }
                if let Some(&group_id) = self.last_hits.read_group_rows.get(&row) {
                    self.transcript.toggle_read_group(group_id);
                    return;
                }
                if clickable {
                    self.transcript.toggle_entry(eid);
                }
            }
        }
    }

    fn jump_to_bottom(&mut self) {
        let max_scroll = self
            .last_hits
            .total_body_rows
            .saturating_sub(self.last_hits.visible_body_rows);
        self.scroll = max_scroll;
        self.auto_follow = true;
    }

    fn scroll_to_scrollbar_row(&mut self, row: u16) {
        let bar = self.last_hits.scrollbar;
        if bar.height == 0 {
            return;
        }
        let max_scroll = self
            .last_hits
            .total_body_rows
            .saturating_sub(self.last_hits.visible_body_rows);
        if max_scroll == 0 {
            self.scroll = 0;
            self.auto_follow = true;
            return;
        }
        let clamped = row.clamp(bar.y, bar.bottom().saturating_sub(1));
        let rel = clamped.saturating_sub(bar.y) as f64;
        let span = bar.height.saturating_sub(1).max(1) as f64;
        let target = ((rel / span) * max_scroll as f64).round() as usize;
        self.scroll = target.min(max_scroll);
        self.auto_follow = self.scroll >= max_scroll;
    }

    pub(super) fn scroll_up(&mut self, lines: usize) {
        self.auto_follow = false;
        self.scroll = self.scroll.saturating_sub(lines);
    }

    pub(super) fn scroll_down(&mut self, lines: usize) {
        let max_scroll = self
            .last_hits
            .total_body_rows
            .saturating_sub(self.last_hits.visible_body_rows);
        self.scroll = (self.scroll + lines).min(max_scroll);
        if self.scroll >= max_scroll {
            self.auto_follow = true;
        }
    }
}

pub(super) fn rect_contains(rect: ratatui::layout::Rect, col: u16, row: u16) -> bool {
    rect.width > 0
        && rect.height > 0
        && col >= rect.x
        && col < rect.right()
        && row >= rect.y
        && row < rect.bottom()
}
