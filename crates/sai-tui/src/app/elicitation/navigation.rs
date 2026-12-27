//! 【代理提问】【表单导航】维护切题、核对和输入焦点。

use super::{App, ElicitationFieldKind, ElicitationState};
use crate::clipboard;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use serde_json::json;

impl super::ElicitationFieldState {
    /// 【代理提问】【单选改答】按 idx 选中 option，改为普通预设项时丢弃先前的自填答案。
    fn select_single(&mut self, idx: usize, option: &crate::acp::ElicitationOption) {
        self.selected_idx = Some(idx);
        if !option.value.eq_ignore_ascii_case("other") {
            self.text.clear();
        }
    }
}

impl ElicitationState {
    /// 【代理提问】【输入回答】向正在编辑的字段追加 text，同步自填单选和滚动位置，无返回值。
    pub(in crate::app) fn append_answer(&mut self, text: &str) {
        if text.is_empty() || self.review_scroll.is_some() || self.req.mode == "url" {
            return;
        }
        let Some(answer) = self.answers.get_mut(self.active_field) else {
            return;
        };
        if !answer.editing_text {
            return;
        }
        // 1. 提问框只支持单行编辑，粘贴的控制字符不参与表单导航
        answer.text.extend(
            text.chars()
                .map(|ch| if ch.is_control() { ' ' } else { ch }),
        );
        // 2. 选择自填项时撤销先前的预设答案
        if let ElicitationFieldKind::SingleSelect(opts) = &self.req.fields[self.active_field].kind {
            answer.selected_idx = opts
                .iter()
                .position(|o| o.value.eq_ignore_ascii_case("other"));
        }
        answer.scroll_pinned_to_cursor = true;
    }

    /// 【代理提问】【切题】按 step 打开题目，总题数代表核对页，返回时恢复文本编辑状态
    pub(in crate::app) fn show_step(&mut self, step: usize) {
        let count = self.req.fields.len();
        if step == count && count > 1 {
            self.review_scroll = Some(0);
        } else if let Some(field) = self.req.fields.get(step) {
            self.review_scroll = None;
            self.active_field = step;
            let answer = &mut self.answers[step];
            if matches!(
                field.kind,
                ElicitationFieldKind::Text { .. } | ElicitationFieldKind::Number { .. }
            ) {
                answer.editing_text = true;
            }
        }
    }

    /// 【代理提问】【核对导航】根据 key 和上帧滚动上限 max 翻阅或选题，返回是否请求提交
    fn review_key(&mut self, key: KeyEvent, max: usize) -> bool {
        let Some(scroll) = self.review_scroll.as_mut() else {
            return false;
        };
        match key.code {
            KeyCode::Enter => return true,
            KeyCode::Esc => self.review_scroll = None,
            KeyCode::Tab | KeyCode::Right => self.show_step(0),
            KeyCode::BackTab | KeyCode::Left => self.show_step(self.req.fields.len() - 1),
            KeyCode::Char(c @ '1'..='9') => {
                let i = c as usize - '1' as usize;
                if i < self.req.fields.len() {
                    self.show_step(i);
                }
            }
            KeyCode::Up => *scroll = scroll.saturating_sub(1),
            KeyCode::Down => *scroll = (*scroll + 1).min(max),
            KeyCode::PageUp => *scroll = scroll.saturating_sub(5),
            KeyCode::PageDown => *scroll = (*scroll + 5).min(max),
            KeyCode::Home => *scroll = 0,
            KeyCode::End => *scroll = max,
            _ => {}
        }
        false
    }
}

impl App {
    /// 处理活跃中 `elicitation/create` 提问抽屉的键盘交互。
    ///
    /// 参数:
    /// - `key`: crossterm 键盘事件
    pub(in crate::app) fn handle_elicitation_key(&mut self, key: KeyEvent) {
        let Some(state) = self.elicitation.as_mut() else {
            return;
        };

        // 1. Ctrl+C 随时取消本次提问并返回 cancelled
        if key.code == KeyCode::Char('c') && key.modifiers == KeyModifiers::CONTROL {
            self.answer_elicitation("cancel", None);
            return;
        }

        // 2. URL 模式或无表单字段时，支持打开链接、确认继续或取消
        if state.req.mode == "url" || state.req.fields.is_empty() {
            match key.code {
                KeyCode::Enter | KeyCode::Char('y') | KeyCode::Char('Y') => {
                    self.answer_elicitation("accept", Some(json!({})));
                }
                KeyCode::Char('o') | KeyCode::Char('O') => {
                    if let Some(url) = &state.req.url {
                        clipboard::open_target(url);
                        self.toast("已在浏览器打开确认链接", false);
                    }
                }
                KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('N') => {
                    self.answer_elicitation("cancel", None);
                }
                _ => {}
            }
            return;
        }

        let field_count = state.req.fields.len();
        let active = state.active_field.min(field_count - 1);
        state.active_field = active;
        if (key.code == KeyCode::Char('s') && key.modifiers == KeyModifiers::CONTROL)
            || (key.code == KeyCode::Enter && key.modifiers.contains(KeyModifiers::CONTROL))
        {
            self.try_submit_elicitation();
            return;
        }
        if state.review_scroll.is_some() {
            if state.review_key(key, self.last_hits.overlay.elicitation.max_scroll) {
                self.try_submit_elicitation();
            }
            return;
        }

        // 3. 多题左右/Tab 切换（纯文本编辑态保留 Left/Right，仅 Tab/BackTab 切题）
        let is_pure_text = matches!(
            state.req.fields[active].kind,
            ElicitationFieldKind::Text { .. } | ElicitationFieldKind::Number { .. }
        );
        if field_count > 1 {
            let switch_prev = key.code == KeyCode::BackTab
                || (!state.answers[active].editing_text && key.code == KeyCode::Left);
            let switch_next = key.code == KeyCode::Tab
                || (!state.answers[active].editing_text && key.code == KeyCode::Right);
            if switch_prev {
                state.show_step(active.checked_sub(1).unwrap_or(field_count));
                return;
            }
            if switch_next {
                state.show_step(active + 1);
                return;
            }
            if key.code == KeyCode::Char('r') && !state.answers[active].editing_text {
                state.show_step(field_count);
                return;
            }
        }

        // 4. PageUp / PageDown 支持在超长提问卡片内自由翻阅完整问题与选项说明
        if matches!(key.code, KeyCode::PageUp | KeyCode::PageDown) {
            let hits = &self.last_hits.overlay.elicitation;
            let ans = &mut state.answers[active];
            let base = if ans.scroll_pinned_to_cursor {
                hits.scroll_offset
            } else {
                ans.scroll_offset
            };
            ans.scroll_offset = if key.code == KeyCode::PageUp {
                base.saturating_sub(5)
            } else {
                base.saturating_add(5).min(hits.max_scroll)
            };
            ans.scroll_pinned_to_cursor = false;
            return;
        }

        let has_other = state.req.fields[active].other_key.is_some();
        let opt_len = match &state.req.fields[active].kind {
            ElicitationFieldKind::SingleSelect(opts)
            | ElicitationFieldKind::MultiSelect { options: opts, .. } => opts.len(),
            ElicitationFieldKind::Boolean { .. } => 2,
            ElicitationFieldKind::Text { .. } | ElicitationFieldKind::Number { .. } => 0,
        };
        let row_count = opt_len + usize::from(has_other);

        // 5. 文本输入态（纯文本框或 Write-in 自定义输入）
        if state.answers[active].editing_text {
            match key.code {
                KeyCode::Esc => {
                    if is_pure_text {
                        self.answer_elicitation("cancel", None);
                    } else {
                        state.answers[active].editing_text = false;
                    }
                }
                KeyCode::Backspace => {
                    state.answers[active].text.pop();
                    state.answers[active].scroll_pinned_to_cursor = true;
                }
                KeyCode::Up if !is_pure_text && opt_len > 0 => {
                    state.answers[active].editing_text = false;
                    state.answers[active].cursor_opt = opt_len - 1;
                }
                KeyCode::Down if !is_pure_text && opt_len > 0 => {
                    state.answers[active].editing_text = false;
                    state.answers[active].cursor_opt = 0;
                }
                KeyCode::Enter => {
                    if let ElicitationFieldKind::SingleSelect(opts) = &state.req.fields[active].kind
                        && !state.answers[active].text.trim().is_empty()
                    {
                        state.answers[active].selected_idx = opts
                            .iter()
                            .position(|o| o.value.eq_ignore_ascii_case("other"));
                    }
                    if active + 1 < field_count {
                        state.show_step(active + 1);
                    } else {
                        self.try_submit_elicitation();
                    }
                }
                KeyCode::Char(c)
                    if !key.modifiers.contains(KeyModifiers::CONTROL)
                        && !key.modifiers.contains(KeyModifiers::ALT) =>
                {
                    state.append_answer(c.encode_utf8(&mut [0; 4]));
                }
                _ => {}
            }
            return;
        }

        // 6. 选项导航态（单选 / 多选 / 布尔）
        match key.code {
            KeyCode::Esc => {
                self.answer_elicitation("cancel", None);
            }
            KeyCode::Up if row_count > 0 => {
                let cur = state.answers[active].cursor_opt;
                state.answers[active].cursor_opt = if cur == 0 { row_count - 1 } else { cur - 1 };
                state.answers[active].scroll_pinned_to_cursor = true;
            }
            KeyCode::Down if row_count > 0 => {
                let cur = state.answers[active].cursor_opt;
                state.answers[active].cursor_opt = (cur + 1) % row_count;
                state.answers[active].scroll_pinned_to_cursor = true;
            }
            KeyCode::Char('i') | KeyCode::Char('w') if has_other => {
                state.answers[active].cursor_opt = opt_len;
                state.answers[active].editing_text = true;
                state.answers[active].scroll_pinned_to_cursor = true;
            }
            KeyCode::Char(' ') => {
                let cur = state.answers[active].cursor_opt;
                if has_other && cur == opt_len {
                    state.answers[active].editing_text = true;
                    return;
                }
                match &state.req.fields[active].kind {
                    ElicitationFieldKind::SingleSelect(opts) => {
                        if cur < opts.len() {
                            state.answers[active].select_single(cur, &opts[cur]);
                            if has_other && opts[cur].value.eq_ignore_ascii_case("other") {
                                state.answers[active].editing_text = true;
                            }
                        }
                    }
                    ElicitationFieldKind::MultiSelect { .. } => {
                        if let Some(cell) = state.answers[active].checked.get_mut(cur) {
                            *cell = !*cell;
                        }
                    }
                    ElicitationFieldKind::Boolean { .. } => {
                        state.answers[active].bool_val = cur == 0;
                    }
                    _ => {}
                }
            }
            KeyCode::Char(c) if ('1'..='9').contains(&c) => {
                let idx = (c as usize) - ('1' as usize);
                if idx >= opt_len {
                    return;
                }
                state.answers[active].cursor_opt = idx;
                match &state.req.fields[active].kind {
                    ElicitationFieldKind::SingleSelect(opts) => {
                        state.answers[active].select_single(idx, &opts[idx]);
                        if has_other
                            && opts[idx].value.eq_ignore_ascii_case("other")
                            && state.answers[active].text.trim().is_empty()
                        {
                            state.answers[active].editing_text = true;
                        } else if active + 1 < field_count {
                            state.active_field = active + 1;
                        } else {
                            self.try_submit_elicitation();
                        }
                    }
                    ElicitationFieldKind::MultiSelect { .. } => {
                        if let Some(cell) = state.answers[active].checked.get_mut(idx) {
                            *cell = !*cell;
                        }
                    }
                    ElicitationFieldKind::Boolean { .. } => {
                        state.answers[active].bool_val = idx == 0;
                        if active + 1 < field_count {
                            state.active_field = active + 1;
                        } else {
                            self.try_submit_elicitation();
                        }
                    }
                    _ => {}
                }
            }
            KeyCode::Enter => {
                let cur = state.answers[active].cursor_opt;
                if has_other && cur == opt_len {
                    if state.answers[active].text.trim().is_empty() {
                        state.answers[active].editing_text = true;
                    } else if active + 1 < field_count {
                        state.active_field = active + 1;
                    } else {
                        self.try_submit_elicitation();
                    }
                    return;
                }
                match &state.req.fields[active].kind {
                    ElicitationFieldKind::SingleSelect(opts) => {
                        if cur < opts.len() {
                            state.answers[active].select_single(cur, &opts[cur]);
                            if has_other
                                && opts[cur].value.eq_ignore_ascii_case("other")
                                && state.answers[active].text.trim().is_empty()
                            {
                                state.answers[active].editing_text = true;
                                return;
                            }
                        }
                        if active + 1 < field_count {
                            state.active_field = active + 1;
                        } else {
                            self.try_submit_elicitation();
                        }
                    }
                    ElicitationFieldKind::MultiSelect { min_items, .. } => {
                        let any_checked = state.answers[active].checked.iter().any(|&c| c);
                        let min_req =
                            min_items.unwrap_or(usize::from(state.req.fields[active].required));
                        if !any_checked
                            && min_req > 0
                            && state.answers[active].text.trim().is_empty()
                            && cur < opt_len
                        {
                            // 若用户尚未按空格勾选且当前为必填题，Enter 直接选中当前光标项
                            state.answers[active].checked[cur] = true;
                        }
                        if active + 1 < field_count {
                            state.active_field = active + 1;
                        } else {
                            self.try_submit_elicitation();
                        }
                    }
                    ElicitationFieldKind::Boolean { .. } => {
                        state.answers[active].bool_val = cur == 0;
                        if active + 1 < field_count {
                            state.active_field = active + 1;
                        } else {
                            self.try_submit_elicitation();
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    /// 响应鼠标单击提问抽屉中的单个选项或自定义输入行。
    ///
    /// 参数:
    /// - `opt_idx`: 被点击选项的索引（或自定义输入行对应的尾部索引）
    /// - `is_other`: 是否点击了自定义自由输入行
    pub(in crate::app) fn click_elicitation_option(&mut self, opt_idx: usize, is_other: bool) {
        let Some(state) = self.elicitation.as_mut() else {
            return;
        };
        let field_count = state.req.fields.len();
        if field_count == 0 {
            return;
        }
        let active = state.active_field.min(field_count - 1);
        state.active_field = active;
        let has_other = state.req.fields[active].other_key.is_some();
        state.answers[active].cursor_opt = opt_idx;

        // 1. 点击自定义输入行：进入自由输入模式
        if is_other && has_other {
            state.answers[active].editing_text = true;
            return;
        }
        state.answers[active].editing_text = false;

        // 2. 单选/布尔点击即选中并推进或提交，多选点击切换勾选状态
        match &state.req.fields[active].kind {
            ElicitationFieldKind::SingleSelect(opts) => {
                if opt_idx >= opts.len() {
                    return;
                }
                state.answers[active].select_single(opt_idx, &opts[opt_idx]);
                if has_other
                    && opts[opt_idx].value.eq_ignore_ascii_case("other")
                    && state.answers[active].text.trim().is_empty()
                {
                    state.answers[active].editing_text = true;
                } else if active + 1 < field_count {
                    state.active_field = active + 1;
                } else {
                    self.try_submit_elicitation();
                }
            }
            ElicitationFieldKind::MultiSelect { .. } => {
                if let Some(cell) = state.answers[active].checked.get_mut(opt_idx) {
                    *cell = !*cell;
                }
            }
            ElicitationFieldKind::Boolean { .. } => {
                state.answers[active].bool_val = opt_idx == 0;
                if active + 1 < field_count {
                    state.active_field = active + 1;
                } else {
                    self.try_submit_elicitation();
                }
            }
            ElicitationFieldKind::Text { .. } | ElicitationFieldKind::Number { .. } => {}
        }
    }
}
