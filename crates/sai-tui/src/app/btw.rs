//! 【TUI `/btw`】【旁路追问状态机与交互】支持在主回合空闲或运行中随时发起只读旁路追问，
//! 以独立浮窗实时渲染流式思考与 Markdown 回答，零写入主对话记录、独立取消且不中断主回合。

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

use crate::acp::{AcpCommand, TurnUsage};
use crate::clipboard;
use crate::i18n::{is_en, t};
use crate::input::InputEditor;
use crate::ui::HoverTarget;
use crate::ui::OverlayFooterAction;

use super::App;
use super::mouse::rect_contains;

/// `/btw` 旁路追问浮窗状态。
pub struct BtwModalState {
    /// 当前旁路追问唯一递增编号（用于过滤已取消请求的迟到事件）
    pub btw_id: u64,
    /// 关联的会话 ID
    pub session_id: String,
    /// 当前提问正文
    pub question: String,
    /// 模型流式输出的思考过程（默认折叠，按 `t` 展开）
    pub thought: String,
    /// 模型流式输出的回答正文（Markdown）
    pub answer: String,
    /// 当前是否仍在流式生成中
    pub running: bool,
    /// 错误提示（若有）
    pub error: Option<String>,
    /// 本次旁路追问消耗统计（若有）
    pub usage: Option<TurnUsage>,
    /// 正文区垂直滚动偏移（行）
    pub scroll: usize,
    /// 正文区最大滚动偏移（由每帧渲染回填）
    pub max_scroll: usize,
    /// 正文区可视行数（供 `PgUp`/`PgDn` 翻页）
    pub visible_rows: usize,
    /// 流式输出期间是否自动跟随底部
    pub auto_follow: bool,
    /// 是否展开思考过程
    pub show_thought: bool,
    /// 是否处于输入新旁路问题的编辑态（无参 `/btw` 或按 `n`/`i` 进入）
    pub editing_input: bool,
    /// 浮窗内联追问输入框
    pub input: InputEditor,
}

impl BtwModalState {
    /// 创建空白输入态的 `/btw` 浮窗。
    pub fn new_input(session_id: String) -> Self {
        Self {
            btw_id: 0,
            session_id,
            question: String::new(),
            thought: String::new(),
            answer: String::new(),
            running: false,
            error: None,
            usage: None,
            scroll: 0,
            max_scroll: 0,
            visible_rows: 10,
            auto_follow: true,
            show_thought: false,
            editing_input: true,
            input: InputEditor::new(),
        }
    }

    /// 创建立即发起流式请求的 `/btw` 浮窗。
    pub fn new_running(btw_id: u64, session_id: String, question: String) -> Self {
        Self {
            btw_id,
            session_id,
            question,
            thought: String::new(),
            answer: String::new(),
            running: true,
            error: None,
            usage: None,
            scroll: 0,
            max_scroll: 0,
            visible_rows: 10,
            auto_follow: true,
            show_thought: false,
            editing_input: false,
            input: InputEditor::new(),
        }
    }
}

impl App {
    /// 【TUI `/btw`】【处理 `/btw` 斜杠命令】支持 `/btw <问题>` 立即发起旁路追问，
    /// 或无参 `/btw` 打开浮窗内联输入；主回合运行期间亦可并发执行，绝不入队阻塞。
    ///
    /// 参数:
    /// - `arg`: `/btw` 之后的问题正文
    ///
    /// 返回:
    /// - 恒返回 `true` 表示已本地消费该命令
    pub(super) fn handle_btw_command(&mut self, arg: &str) -> bool {
        let Some(sid) = self.transcript.session_id.clone() else {
            self.toast(
                t(
                    self.tool_labels,
                    "当前会话尚未就绪，暂无法发起 /btw 旁路追问",
                    "Session not ready yet for /btw side question",
                ),
                true,
            );
            return true;
        };
        let trimmed = arg.trim();
        if trimmed.is_empty() {
            if let Some(st) = &mut self.btw_modal {
                st.editing_input = true;
                st.input.clear();
            } else {
                self.btw_modal = Some(BtwModalState::new_input(sid));
            }
            return true;
        }
        self.dispatch_btw_question(sid, trimmed.to_owned());
        true
    }

    /// 分配递增 `btw_id`、更新浮窗状态并向当前活跃后端派发 `AcpCommand::AskBtw`。
    ///
    /// 参数:
    /// - `session_id`: 目标会话 ID
    /// - `question`: 旁路追问正文
    pub(super) fn dispatch_btw_question(&mut self, session_id: String, question: String) {
        // 1. 若已有在途旁路追问，先仅取消旧旁路请求，绝不干扰主回合
        if let Some(prev) = &self.btw_modal
            && prev.running
            && prev.btw_id > 0
            && let Some(client) = self.active_client()
        {
            client.send(AcpCommand::CancelBtw {
                btw_id: prev.btw_id,
                session_id: prev.session_id.clone(),
            });
        }
        let btw_id = self.next_btw_id;
        self.next_btw_id = self.next_btw_id.saturating_add(1).max(1);
        self.btw_modal = Some(BtwModalState::new_running(
            btw_id,
            session_id.clone(),
            question.clone(),
        ));
        if let Some(client) = self.active_client() {
            client.send(AcpCommand::AskBtw {
                btw_id,
                session_id,
                question,
            });
        } else if let Some(st) = &mut self.btw_modal {
            st.running = false;
            st.error = Some(
                t(
                    self.tool_labels,
                    "当前未连接任何 Agent 后端，无法执行 /btw 旁路追问",
                    "No active agent backend connected for /btw",
                )
                .to_owned(),
            );
        }
    }

    /// 消费内核推送的 `/btw` 流式正文或思考增量。
    ///
    /// 参数:
    /// - `btw_id`: 旁路追问编号
    /// - `text`: 流式增量片段
    /// - `is_thought`: 是否为模型推理思考内容
    pub(super) fn handle_btw_delta(&mut self, btw_id: u64, text: String, is_thought: bool) {
        let Some(st) = &mut self.btw_modal else {
            return;
        };
        if st.btw_id != btw_id {
            return;
        }
        if is_thought {
            st.thought.push_str(&text);
        } else {
            st.answer.push_str(&text);
        }
    }

    /// 消费内核推送的 `/btw` 结束事件并记录用量或错误信息。
    ///
    /// 参数:
    /// - `btw_id`: 旁路追问编号
    /// - `usage`: 可选 Token 用量统计
    /// - `error`: 可选错误说明
    /// - `cancelled`: 是否被用户主动取消
    pub(super) fn handle_btw_finished(
        &mut self,
        btw_id: u64,
        usage: Option<TurnUsage>,
        error: Option<String>,
        cancelled: bool,
    ) {
        let Some(st) = &mut self.btw_modal else {
            return;
        };
        if st.btw_id != btw_id {
            return;
        }
        st.running = false;
        st.usage = usage;
        if let Some(err) = error {
            st.error = Some(err);
        } else if cancelled && st.answer.trim().is_empty() {
            st.error = Some(
                t(
                    self.tool_labels,
                    "已中止本次旁路追问",
                    "Side question cancelled",
                )
                .to_owned(),
            );
        }
    }

    /// 关闭 `/btw` 浮窗；若旁路请求仍在运行则先下发独立取消命令。
    pub(super) fn close_btw_modal(&mut self) {
        if let Some(st) = self.btw_modal.take()
            && st.running
            && st.btw_id > 0
            && let Some(client) = self.active_client()
        {
            client.send(AcpCommand::CancelBtw {
                btw_id: st.btw_id,
                session_id: st.session_id,
            });
        }
        self.hover = HoverTarget::None;
    }

    /// 处理 `/btw` 浮窗的键盘事件（编辑追问、滚动浏览、复制回答、展开思考与关闭）。
    ///
    /// 参数:
    /// - `key`: crossterm 键盘事件
    pub(super) fn handle_btw_key(&mut self, key: KeyEvent) {
        let editing = self.btw_modal.as_ref().is_some_and(|m| m.editing_input);
        if editing {
            match (key.code, key.modifiers) {
                (KeyCode::Esc, _) => {
                    let has_prev = self
                        .btw_modal
                        .as_ref()
                        .is_some_and(|m| !m.question.is_empty());
                    if has_prev {
                        if let Some(st) = &mut self.btw_modal {
                            st.editing_input = false;
                        }
                    } else {
                        self.close_btw_modal();
                    }
                }
                (KeyCode::Enter, KeyModifiers::NONE) => {
                    let payload = self.btw_modal.as_ref().and_then(|st| {
                        let q = st.input.text().trim().to_owned();
                        (!q.is_empty()).then(|| (st.session_id.clone(), q))
                    });
                    if let Some((sid, q)) = payload {
                        self.dispatch_btw_question(sid, q);
                    }
                }
                (KeyCode::Backspace, _) => {
                    if let Some(st) = &mut self.btw_modal {
                        st.input.backspace();
                    }
                }
                (KeyCode::Delete, _) => {
                    if let Some(st) = &mut self.btw_modal {
                        st.input.delete();
                    }
                }
                (KeyCode::Left, _) => {
                    if let Some(st) = &mut self.btw_modal {
                        st.input.move_left();
                    }
                }
                (KeyCode::Right, _) => {
                    if let Some(st) = &mut self.btw_modal {
                        st.input.move_right();
                    }
                }
                (KeyCode::Home, _) => {
                    if let Some(st) = &mut self.btw_modal {
                        st.input.move_to_start();
                    }
                }
                (KeyCode::End, _) => {
                    if let Some(st) = &mut self.btw_modal {
                        st.input.move_to_end();
                    }
                }
                (KeyCode::Char('u'), KeyModifiers::CONTROL) => {
                    if let Some(st) = &mut self.btw_modal {
                        st.input.clear();
                    }
                }
                (KeyCode::Char(c), mods)
                    if !mods.contains(KeyModifiers::CONTROL)
                        && !mods.contains(KeyModifiers::ALT) =>
                {
                    if let Some(st) = &mut self.btw_modal {
                        st.input.insert_char(c);
                    }
                }
                _ => {}
            }
            return;
        }

        match (key.code, key.modifiers) {
            (KeyCode::Esc, _) | (KeyCode::Char('q' | 'Q'), KeyModifiers::NONE) => {
                self.close_btw_modal();
            }
            (KeyCode::Char('c' | 'C'), KeyModifiers::NONE) => {
                self.copy_btw_answer();
            }
            (KeyCode::Char('t' | 'T'), KeyModifiers::NONE) => {
                if let Some(st) = &mut self.btw_modal {
                    st.show_thought = !st.show_thought;
                }
            }
            (KeyCode::Char('n' | 'N' | 'i' | 'I' | '/'), KeyModifiers::NONE) => {
                if let Some(st) = &mut self.btw_modal {
                    st.editing_input = true;
                    st.input.clear();
                }
            }
            (KeyCode::Up, _) | (KeyCode::Char('k'), KeyModifiers::NONE) => {
                if let Some(st) = &mut self.btw_modal {
                    st.auto_follow = false;
                    st.scroll = st.scroll.saturating_sub(1);
                }
            }
            (KeyCode::Down, _) | (KeyCode::Char('j'), KeyModifiers::NONE) => {
                if let Some(st) = &mut self.btw_modal {
                    st.scroll = st.scroll.saturating_add(1).min(st.max_scroll);
                    st.auto_follow = st.scroll >= st.max_scroll;
                }
            }
            (KeyCode::PageUp, _) => {
                if let Some(st) = &mut self.btw_modal {
                    st.auto_follow = false;
                    let step = st.visible_rows.saturating_sub(2).max(3);
                    st.scroll = st.scroll.saturating_sub(step);
                }
            }
            (KeyCode::PageDown, _) => {
                if let Some(st) = &mut self.btw_modal {
                    let step = st.visible_rows.saturating_sub(2).max(3);
                    st.scroll = st.scroll.saturating_add(step).min(st.max_scroll);
                    st.auto_follow = st.scroll >= st.max_scroll;
                }
            }
            (KeyCode::Home, _) | (KeyCode::Char('g'), KeyModifiers::NONE) => {
                if let Some(st) = &mut self.btw_modal {
                    st.auto_follow = false;
                    st.scroll = 0;
                }
            }
            (KeyCode::End, _) | (KeyCode::Char('G'), KeyModifiers::SHIFT) => {
                if let Some(st) = &mut self.btw_modal {
                    st.scroll = st.max_scroll;
                    st.auto_follow = true;
                }
            }
            _ => {}
        }
    }

    /// 处理 `/btw` 浮窗的鼠标悬停、点击与滚轮事件。
    ///
    /// 参数:
    /// - `mouse`: crossterm 鼠标事件
    ///
    /// 返回:
    /// - 是否需要触发重绘
    pub(super) fn handle_btw_mouse(&mut self, mouse: MouseEvent) -> bool {
        let had_selection = self.selection.is_some();
        self.selection = None;
        self.dragging = false;
        self.dragging_scrollbar = false;

        let col = mouse.column;
        let row = mouse.row;
        let hits = self.last_hits.overlay.btw_modal.clone();
        let footer_hit = hits
            .footer_actions
            .iter()
            .find(|(rect, _)| rect_contains(*rect, col, row))
            .map(|(_, a)| *a);

        match mouse.kind {
            MouseEventKind::ScrollUp => {
                if let Some(st) = &mut self.btw_modal {
                    st.auto_follow = false;
                    st.scroll = st.scroll.saturating_sub(3);
                }
                true
            }
            MouseEventKind::ScrollDown => {
                if let Some(st) = &mut self.btw_modal {
                    st.scroll = st.scroll.saturating_add(3).min(st.max_scroll);
                    st.auto_follow = st.scroll >= st.max_scroll;
                }
                true
            }
            MouseEventKind::Moved => {
                let next_hover = footer_hit.map_or(HoverTarget::None, HoverTarget::OverlayAction);
                let changed = next_hover != self.hover;
                self.hover = next_hover;
                changed || had_selection
            }
            MouseEventKind::Down(MouseButton::Left) => {
                if let Some(act) = footer_hit {
                    match act {
                        OverlayFooterAction::Copy => self.copy_btw_answer(),
                        OverlayFooterAction::Close => self.close_btw_modal(),
                        OverlayFooterAction::Confirm => {
                            if let Some(st) = &mut self.btw_modal {
                                if st.editing_input {
                                    let q = st.input.text().trim().to_owned();
                                    let sid = st.session_id.clone();
                                    if !q.is_empty() {
                                        self.dispatch_btw_question(sid, q);
                                    }
                                } else {
                                    st.editing_input = true;
                                    st.input.clear();
                                }
                            }
                        }
                        _ => {}
                    }
                    return true;
                }
                if !rect_contains(hits.popup, col, row) {
                    self.close_btw_modal();
                    return true;
                }
                had_selection
            }
            _ => had_selection,
        }
    }

    /// 复制 `/btw` 当前回答正文至系统剪贴板并给出轻提示。
    fn copy_btw_answer(&mut self) {
        let Some(text) = self
            .btw_modal
            .as_ref()
            .map(|st| st.answer.trim().to_owned())
            .filter(|s| !s.is_empty())
        else {
            self.toast(
                t(
                    self.tool_labels,
                    "暂无可复制的旁路回答",
                    "No side answer to copy yet",
                ),
                false,
            );
            return;
        };
        clipboard::copy_text(&text);
        let msg = if is_en(self.tool_labels) {
            format!("Copied /btw answer ({} chars)", text.chars().count())
        } else {
            format!("已复制 /btw 旁路回答（{} 字）", text.chars().count())
        };
        self.toast(msg, false);
    }

    /// 在本帧渲染后同步全部阻断浮层与全屏视图的滚动边界与可视行数。
    pub(super) fn sync_overlay_scroll_bounds(&mut self, hits: &crate::ui::FrameHits) {
        if let Some(viewer) = &mut self.prompt_viewer {
            viewer.visible_rows = hits.overlay.prompt_viewer.visible_rows.max(1);
            viewer.max_scroll = hits.overlay.prompt_viewer.max_scroll;
            if hits.overlay.prompt_viewer.text_width > 0 {
                viewer.last_text_width = hits.overlay.prompt_viewer.text_width;
            }
            viewer.scroll = viewer.scroll.min(viewer.max_scroll);
        }
        if let Some(mgr) = &mut self.knowledge_manager {
            if hits.overlay.knowledge_manager.list_visible_rows > 0 {
                mgr.list_visible_rows = hits.overlay.knowledge_manager.list_visible_rows.max(1);
                mgr.list_max_scroll = hits.overlay.knowledge_manager.list_max_scroll;
                mgr.list_scroll = mgr.list_scroll.min(mgr.list_max_scroll);
            }
            mgr.preview_visible_rows = hits.overlay.knowledge_manager.preview_visible_rows.max(1);
            mgr.preview_max_scroll = hits.overlay.knowledge_manager.preview_max_scroll;
            mgr.preview_scroll = mgr.preview_scroll.min(mgr.preview_max_scroll);
        }
        if let Some(tree) = &mut self.tree_viewer {
            tree.list_visible_rows = hits.overlay.tree_viewer.list_visible_rows.max(1);
            tree.list_max_scroll = hits.overlay.tree_viewer.list_max_scroll;
            tree.list_scroll = tree.list_scroll.min(tree.list_max_scroll);
            tree.preview_visible_rows = hits.overlay.tree_viewer.preview_visible_rows.max(1);
            tree.preview_max_scroll = hits.overlay.tree_viewer.preview_max_scroll;
            tree.preview_scroll = tree.preview_scroll.min(tree.preview_max_scroll);
        }
        if let Some(um) = &mut self.usage_modal {
            um.visible_rows = hits.overlay.usage_modal.visible_rows.max(1);
            um.max_scroll = hits.overlay.usage_modal.max_scroll;
            um.scroll = um.scroll.min(um.max_scroll);
        }
        if let Some(btw) = &mut self.btw_modal {
            btw.visible_rows = hits.overlay.btw_modal.visible_rows.max(1);
            btw.max_scroll = hits.overlay.btw_modal.max_scroll;
            if btw.auto_follow {
                btw.scroll = btw.max_scroll;
            } else {
                btw.scroll = btw.scroll.min(btw.max_scroll);
            }
        }
    }
}
