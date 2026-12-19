//! 【系统提示词检视】【离屏阅读器状态机与交互】管理 `/system-prompt` 全屏离屏阅读器的
//! 分页签切换、垂直滚动、Schema 折叠、软换行、增量搜索跳转、剪贴板复制与实时刷新。

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Rect;

use crate::acp::{AcpCommand, SystemPromptSnapshot, ToolDefinitionSnapshot};
use crate::backend::BackendHandle;
use crate::clipboard;
use crate::theme;
use crate::ui::HoverTarget;
use crate::ui::overlay_hits::PromptViewerAction;
use crate::ui::prompt_viewer::{RenderedPromptDoc, build_tab_markdown, render_prompt_document};

use super::App;
use super::mouse::rect_contains;

/// 离屏阅读器顶部导航页签分类。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptViewerTab {
    /// 全部内容汇总（静态系统提示词 + 运行期增量 + 顶层直连工具 + 延迟工具）
    All,
    /// 仅查看静态系统提示词与运行期上下文增量
    SystemPrompt,
    /// 仅查看顶层直接发送给模型的工具定义（含完整 JSON Schema）
    DirectTools,
    /// 仅查看延迟按需发现的工具定义与 Skills 策略摘要
    DeferredTools,
}

impl PromptViewerTab {
    /// 切换至下一个页签（循环）。
    pub const fn next(self) -> Self {
        match self {
            Self::All => Self::SystemPrompt,
            Self::SystemPrompt => Self::DirectTools,
            Self::DirectTools => Self::DeferredTools,
            Self::DeferredTools => Self::All,
        }
    }

    /// 切换至上一个页签（循环）。
    pub const fn prev(self) -> Self {
        match self {
            Self::All => Self::DeferredTools,
            Self::SystemPrompt => Self::All,
            Self::DirectTools => Self::SystemPrompt,
            Self::DeferredTools => Self::DirectTools,
        }
    }
}

/// 渲染缓存键：任一维度变化时才重走 `markdown::render_rich`，其余滚动/拖拽/搜索均为 O(1)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RenderCacheKey {
    snapshot_version: u64,
    theme_rev: u64,
    tab: PromptViewerTab,
    expand_schemas: bool,
    wrap_lines: bool,
    text_width: u16,
    lang: crate::i18n::UiLang,
}

/// `/system-prompt` 全屏离屏 TUI 阅读器运行时状态。
#[derive(Debug, Clone)]
pub struct PromptViewerState {
    pub snapshot: SystemPromptSnapshot,
    pub snapshot_version: u64,
    pub active_tab: PromptViewerTab,
    pub scroll: usize,
    pub visible_rows: usize,
    pub max_scroll: usize,
    pub last_text_width: u16,
    pub wrap_lines: bool,
    pub expand_schemas: bool,
    pub dragging_scrollbar: bool,
    pub search_mode: bool,
    pub search_query: String,
    pub match_lines: Vec<usize>,
    pub current_match: usize,
    pub cached_doc: RenderedPromptDoc,
    pub lang: crate::i18n::UiLang,
    cache_key: Option<RenderCacheKey>,
}

impl PromptViewerState {
    /// 从内置内核导出的快照创建离屏阅读器初始状态。
    ///
    /// 参数:
    /// - `snapshot`: 当前会话的系统提示词与工具定义快照
    ///
    /// 返回:
    /// - 默认打开「全部」页签、展开 Schema 与软换行的阅读器状态
    pub fn new(snapshot: SystemPromptSnapshot) -> Self {
        Self {
            snapshot,
            snapshot_version: 1,
            active_tab: PromptViewerTab::All,
            scroll: 0,
            visible_rows: 24,
            max_scroll: 0,
            last_text_width: 96,
            wrap_lines: true,
            expand_schemas: true,
            dragging_scrollbar: false,
            search_mode: false,
            search_query: String::new(),
            match_lines: Vec::new(),
            current_match: 0,
            cached_doc: RenderedPromptDoc::default(),
            lang: crate::i18n::UiLang::Zh,
            cache_key: None,
        }
    }

    /// 同步界面语言并确保已完成 Markdown + Schema 语法着色渲染缓存。
    pub fn ensure_rendered_styled(&mut self, text_width: u16, lang: crate::i18n::UiLang) {
        self.lang = lang;
        self.ensure_rendered(text_width);
    }

    /// 确保已按指定正文列宽与当前主题完成 Markdown + Schema 语法着色渲染缓存。
    ///
    /// 参数:
    /// - `text_width`: 本帧正文视口可用列宽
    pub fn ensure_rendered(&mut self, text_width: u16) {
        let width = text_width.max(16);
        self.last_text_width = width;
        let key = RenderCacheKey {
            snapshot_version: self.snapshot_version,
            theme_rev: theme::revision(),
            tab: self.active_tab,
            expand_schemas: self.expand_schemas,
            wrap_lines: self.wrap_lines,
            text_width: width,
            lang: self.lang,
        };
        if self.cache_key == Some(key) {
            return;
        }
        self.cached_doc = render_prompt_document(
            &self.snapshot,
            self.active_tab,
            self.expand_schemas,
            self.wrap_lines,
            width,
            self.lang,
        );
        self.cache_key = Some(key);
        if !self.search_query.trim().is_empty() {
            self.recompute_search_matches(false);
        }
    }

    /// 原地刷新快照数据并保留当前页签、展开开关与滚动位置（用于按 `r` 实时刷新）。
    ///
    /// 参数:
    /// - `snapshot`: 最新拉取的系统提示词快照
    pub fn refresh_snapshot(&mut self, snapshot: SystemPromptSnapshot) {
        self.snapshot = snapshot;
        self.snapshot_version = self.snapshot_version.saturating_add(1);
        self.cache_key = None;
        self.ensure_rendered(self.last_text_width);
        self.recompute_search_matches(false);
    }

    /// 切换目标页签并重置滚动偏移，若存在活跃搜索词则自动重新匹配。
    ///
    /// 参数:
    /// - `tab`: 目标页签
    pub fn set_tab(&mut self, tab: PromptViewerTab) {
        if self.active_tab == tab {
            return;
        }
        self.active_tab = tab;
        self.scroll = 0;
        self.dragging_scrollbar = false;
        self.cache_key = None;
        self.ensure_rendered(self.last_text_width);
        self.recompute_search_matches(true);
    }

    /// 向上或向下滚动指定行数并约束在合法边界内。
    pub fn scroll_by(&mut self, delta: isize) {
        if delta < 0 {
            self.scroll = self.scroll.saturating_sub(delta.unsigned_abs());
        } else {
            self.scroll = self
                .scroll
                .saturating_add(delta as usize)
                .min(self.max_scroll);
        }
    }

    /// 按滚动条轨道上的屏幕行坐标等比例定位垂直滚动偏移（与主聊天区滚动条交互一致）。
    ///
    /// 参数:
    /// - `bar`: 当前帧右侧滚动条命中矩形
    /// - `row`: 鼠标当前所在终端行坐标
    pub fn scroll_to_scrollbar_row(&mut self, bar: Rect, row: u16) {
        if bar.height == 0 || self.max_scroll == 0 {
            self.scroll = 0;
            return;
        }
        let clamped = row.clamp(bar.y, bar.bottom().saturating_sub(1));
        let rel = clamped.saturating_sub(bar.y) as f64;
        let span = bar.height.saturating_sub(1).max(1) as f64;
        let target = ((rel / span) * self.max_scroll as f64).round() as usize;
        self.scroll = target.min(self.max_scroll);
    }

    /// 基于当前缓存的 Markdown 纯文本行重新计算搜索命中行号，并在需要时居中滚动至首个命中行。
    pub fn recompute_search_matches(&mut self, jump_to_first: bool) {
        if self.search_query.trim().is_empty() {
            self.match_lines.clear();
            self.current_match = 0;
            return;
        }
        self.ensure_rendered(self.last_text_width);
        // 【终端搜索】【文档定位】按正文顺序保留命中行，n 和 N 继续按照阅读方向跳转
        let mut query = crate::fuzzy::Query::new(&self.search_query);
        self.match_lines = self
            .cached_doc
            .plain_lines
            .iter()
            .enumerate()
            .filter(|(_, line)| query.matches(&[line]))
            .map(|(idx, _)| idx)
            .collect();
        if self.match_lines.is_empty() {
            self.current_match = 0;
        } else if jump_to_first || self.current_match >= self.match_lines.len() {
            self.current_match = 0;
            if jump_to_first {
                self.center_on_current_match();
            }
        }
    }

    /// 跳转至下一条或上一条搜索命中行。
    pub fn step_match(&mut self, forward: bool) -> bool {
        if self.match_lines.is_empty() {
            return false;
        }
        let len = self.match_lines.len();
        self.current_match = if forward {
            (self.current_match + 1) % len
        } else if self.current_match == 0 {
            len - 1
        } else {
            self.current_match - 1
        };
        self.center_on_current_match();
        true
    }

    fn center_on_current_match(&mut self) {
        let Some(&line_idx) = self.match_lines.get(self.current_match) else {
            return;
        };
        let half = self.visible_rows / 3;
        self.scroll = line_idx.saturating_sub(half);
    }

    /// 导出当前选中页签的完整 Markdown 原文（直接复用渲染端单一真源，供 `y` 一键复制）。
    ///
    /// 返回:
    /// - 完整格式化 Markdown 文本
    pub fn export_current_tab_text(&self) -> String {
        build_tab_markdown(
            &self.snapshot,
            self.active_tab,
            self.expand_schemas,
            self.lang,
        )
    }
}

impl App {
    /// 【系统提示词检视】【触发 `/system-prompt`】向当前内置内核请求快照，或离线演示模式直接打开离屏阅读器。
    pub(super) fn handle_system_prompt_command(&mut self) {
        // 1. 离线 `--demo` 模式构造示例快照供即刻体验离屏阅读器
        if self.active_client().is_none() {
            let demo_snap = build_demo_system_prompt_snapshot(&self.cwd, &self.model_label());
            self.open_system_prompt_viewer(demo_snap);
            return;
        }
        // 2. 仅内置内核暴露完整系统提示词与工具 Schema，外部 ACP 后端给出明确提示
        let is_builtin = if self.active_backend_id == 0 {
            self.primary_host.is_builtin
        } else {
            self.workers
                .clients
                .get(&self.active_backend_id)
                .is_some_and(BackendHandle::is_builtin)
        };
        if !is_builtin {
            let label = if self.active_backend_id == 0 {
                self.primary_host.current_spec.clone()
            } else {
                self.active_worker
                    .as_ref()
                    .map(|w| w.acp_label.clone())
                    .unwrap_or_else(|| "external-acp".into())
            };
            let msg = if crate::i18n::is_en(self.tool_labels) {
                format!(
                    "Current backend ({label}) uses external ACP without internal prompt inspection; /system-prompt is builtin-only"
                )
            } else {
                format!(
                    "当前后端（{label}）为外部 ACP 协议，未暴露内部系统提示词；仅内置内核支持 /system-prompt"
                )
            };
            self.toast(msg, true);
            return;
        }
        let Some(sid) = self.transcript.session_id.clone() else {
            self.toast(
                crate::i18n::t(
                    self.tool_labels,
                    "当前会话尚未就绪，请稍后再试 /system-prompt",
                    "Session not ready yet; try /system-prompt again shortly",
                ),
                true,
            );
            return;
        };
        if let Some(client) = self.active_client() {
            client.send(AcpCommand::InspectSystemPrompt { session_id: sid });
        }
    }

    /// 接收内核导出的系统提示词快照并打开（或原地刷新）全屏离屏阅读器。
    ///
    /// 参数:
    /// - `snapshot`: 内置内核返回的系统提示词与工具定义快照
    pub(super) fn open_system_prompt_viewer(&mut self, snapshot: SystemPromptSnapshot) {
        self.selection = None;
        self.dragging = false;
        self.dragging_scrollbar = false;
        self.hover = HoverTarget::None;
        let lang = self.tool_labels;
        if let Some(existing) = &mut self.prompt_viewer {
            existing.lang = lang;
            existing.refresh_snapshot(snapshot);
            self.toast(
                crate::i18n::t(
                    lang,
                    "已刷新系统提示词与工具定义快照",
                    "Refreshed system prompt & tool snapshot",
                ),
                false,
            );
        } else {
            let mut state = PromptViewerState::new(snapshot);
            state.lang = lang;
            self.prompt_viewer = Some(state);
        }
    }

    /// 【系统提示词检视】【键盘事件分发】处理离屏阅读器内的滚动、切页、搜索、折叠、复制与退出。
    ///
    /// 参数:
    /// - `key`: crossterm 按键事件
    pub(super) fn handle_prompt_viewer_key(&mut self, key: KeyEvent) {
        // 1. 搜索输入模式：独占捕获字符、退格、Enter 确认与 Esc 退出搜索
        if self.prompt_viewer.as_ref().is_some_and(|v| v.search_mode) {
            match (key.code, key.modifiers) {
                (KeyCode::Esc, _) => {
                    if let Some(v) = &mut self.prompt_viewer {
                        v.search_mode = false;
                        v.search_query.clear();
                        v.match_lines.clear();
                        v.current_match = 0;
                    }
                }
                (KeyCode::Enter, _) => {
                    if let Some(v) = &mut self.prompt_viewer {
                        v.search_mode = false;
                        v.recompute_search_matches(true);
                    }
                }
                (KeyCode::Backspace, _) => {
                    if let Some(v) = &mut self.prompt_viewer {
                        v.search_query.pop();
                        v.recompute_search_matches(true);
                    }
                }
                (KeyCode::Char('u'), KeyModifiers::CONTROL) => {
                    if let Some(v) = &mut self.prompt_viewer {
                        v.search_query.clear();
                        v.recompute_search_matches(false);
                    }
                }
                (KeyCode::Char(ch), m) if m.is_empty() || m == KeyModifiers::SHIFT => {
                    if let Some(v) = &mut self.prompt_viewer {
                        v.search_query.push(ch);
                        v.recompute_search_matches(true);
                    }
                }
                _ => {}
            }
            return;
        }

        // 2. 普通阅读模式快捷键
        let page_step =
            self.prompt_viewer
                .as_ref()
                .map_or(16, |v| v.visible_rows.saturating_sub(2).max(4)) as isize;
        let half_step = (page_step / 2).max(3);

        match (key.code, key.modifiers) {
            (KeyCode::Esc, _) => {
                // 若存在高亮搜索词，先按一次 Esc 清除搜索高亮；否则关闭离屏阅读器
                if let Some(v) = &mut self.prompt_viewer
                    && !v.search_query.is_empty()
                {
                    v.search_query.clear();
                    v.match_lines.clear();
                    v.current_match = 0;
                    return;
                }
                self.prompt_viewer = None;
                self.hover = HoverTarget::None;
            }
            (KeyCode::Char('q' | 'Q'), KeyModifiers::NONE | KeyModifiers::SHIFT) => {
                self.prompt_viewer = None;
                self.hover = HoverTarget::None;
            }
            (KeyCode::Up, _) | (KeyCode::Char('k'), KeyModifiers::NONE) => {
                if let Some(v) = &mut self.prompt_viewer {
                    v.scroll_by(-1);
                }
            }
            (KeyCode::Down, _) | (KeyCode::Char('j'), KeyModifiers::NONE) => {
                if let Some(v) = &mut self.prompt_viewer {
                    v.scroll_by(1);
                }
            }
            (KeyCode::PageUp, _) | (KeyCode::Char('b'), KeyModifiers::NONE) => {
                if let Some(v) = &mut self.prompt_viewer {
                    v.scroll_by(-page_step);
                }
            }
            (KeyCode::PageDown, _) | (KeyCode::Char(' '), KeyModifiers::NONE) => {
                if let Some(v) = &mut self.prompt_viewer {
                    v.scroll_by(page_step);
                }
            }
            (KeyCode::Char('u'), KeyModifiers::CONTROL) => {
                if let Some(v) = &mut self.prompt_viewer {
                    v.scroll_by(-half_step);
                }
            }
            (KeyCode::Char('d'), KeyModifiers::CONTROL) => {
                if let Some(v) = &mut self.prompt_viewer {
                    v.scroll_by(half_step);
                }
            }
            (KeyCode::Home, _) | (KeyCode::Char('g'), KeyModifiers::NONE) => {
                if let Some(v) = &mut self.prompt_viewer {
                    v.scroll = 0;
                }
            }
            (KeyCode::End, _) | (KeyCode::Char('G'), KeyModifiers::SHIFT | KeyModifiers::NONE) => {
                if let Some(v) = &mut self.prompt_viewer {
                    v.scroll = v.max_scroll;
                }
            }
            (KeyCode::Tab, _) | (KeyCode::Right, _) | (KeyCode::Char('l'), KeyModifiers::NONE) => {
                if let Some(v) = &mut self.prompt_viewer {
                    let next = v.active_tab.next();
                    v.set_tab(next);
                }
            }
            (KeyCode::BackTab, _)
            | (KeyCode::Left, _)
            | (KeyCode::Char('h'), KeyModifiers::NONE) => {
                if let Some(v) = &mut self.prompt_viewer {
                    let prev = v.active_tab.prev();
                    v.set_tab(prev);
                }
            }
            (KeyCode::Char('1'), KeyModifiers::NONE) => {
                if let Some(v) = &mut self.prompt_viewer {
                    v.set_tab(PromptViewerTab::All);
                }
            }
            (KeyCode::Char('2'), KeyModifiers::NONE) => {
                if let Some(v) = &mut self.prompt_viewer {
                    v.set_tab(PromptViewerTab::SystemPrompt);
                }
            }
            (KeyCode::Char('3'), KeyModifiers::NONE) => {
                if let Some(v) = &mut self.prompt_viewer {
                    v.set_tab(PromptViewerTab::DirectTools);
                }
            }
            (KeyCode::Char('4'), KeyModifiers::NONE) => {
                if let Some(v) = &mut self.prompt_viewer {
                    v.set_tab(PromptViewerTab::DeferredTools);
                }
            }
            (KeyCode::Char('/'), KeyModifiers::NONE | KeyModifiers::SHIFT) => {
                if let Some(v) = &mut self.prompt_viewer {
                    v.search_mode = true;
                }
            }
            (KeyCode::Char('n'), KeyModifiers::NONE) => {
                if let Some(v) = &mut self.prompt_viewer {
                    v.step_match(true);
                }
            }
            (KeyCode::Char('N'), KeyModifiers::SHIFT | KeyModifiers::NONE) => {
                if let Some(v) = &mut self.prompt_viewer {
                    v.step_match(false);
                }
            }
            (KeyCode::Char('s'), KeyModifiers::NONE) => {
                self.execute_prompt_viewer_action(PromptViewerAction::ToggleSchemas);
            }
            (KeyCode::Char('w'), KeyModifiers::NONE) => {
                self.execute_prompt_viewer_action(PromptViewerAction::ToggleWrap);
            }
            (KeyCode::Char('r'), KeyModifiers::NONE) => {
                self.execute_prompt_viewer_action(PromptViewerAction::Refresh);
            }
            (KeyCode::Char('y'), KeyModifiers::NONE)
            | (KeyCode::Char('c'), KeyModifiers::CONTROL) => {
                self.execute_prompt_viewer_action(PromptViewerAction::Copy);
            }
            _ => {}
        }
    }

    /// 【系统提示词检视】【鼠标事件分发】拦截滚轮滚动、滚动条点击/拖拽与顶栏按钮点击，避免穿透至底层聊天界面。
    ///
    /// 参数:
    /// - `mouse`: crossterm 鼠标事件
    ///
    /// 返回:
    /// - 状态发生变化需要重绘返回 `true`
    pub(super) fn handle_prompt_viewer_mouse(&mut self, mouse: MouseEvent) -> bool {
        let had_selection = self.selection.take().is_some();
        self.dragging = false;
        self.dragging_scrollbar = false;

        let col = mouse.column;
        let row = mouse.row;
        let hits = self.last_hits.overlay.prompt_viewer.clone();
        let on_scrollbar = rect_contains(hits.scrollbar, col, row);
        let hit_action = hits
            .actions
            .iter()
            .find(|(rect, _)| rect_contains(*rect, col, row))
            .map(|(_, a)| *a);

        match mouse.kind {
            MouseEventKind::ScrollUp => {
                if let Some(v) = &mut self.prompt_viewer {
                    v.dragging_scrollbar = false;
                    v.scroll_by(-3);
                }
                true
            }
            MouseEventKind::ScrollDown => {
                if let Some(v) = &mut self.prompt_viewer {
                    v.dragging_scrollbar = false;
                    v.scroll_by(3);
                }
                true
            }
            MouseEventKind::Moved => {
                if self
                    .prompt_viewer
                    .as_ref()
                    .is_some_and(|v| v.dragging_scrollbar)
                {
                    return false;
                }
                let next_hover = if on_scrollbar {
                    HoverTarget::Scrollbar
                } else {
                    hit_action.map_or(HoverTarget::None, HoverTarget::PromptAction)
                };
                let changed = next_hover != self.hover;
                self.hover = next_hover;
                had_selection || changed
            }
            MouseEventKind::Down(MouseButton::Left) => {
                if on_scrollbar {
                    if let Some(v) = &mut self.prompt_viewer {
                        v.dragging_scrollbar = true;
                        v.scroll_to_scrollbar_row(hits.scrollbar, row);
                    }
                    self.hover = HoverTarget::Scrollbar;
                    return true;
                }
                if let Some(act) = hit_action {
                    self.execute_prompt_viewer_action(act);
                    return true;
                }
                had_selection
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                if let Some(v) = &mut self.prompt_viewer
                    && v.dragging_scrollbar
                {
                    v.scroll_to_scrollbar_row(hits.scrollbar, row);
                    return true;
                }
                false
            }
            MouseEventKind::Up(MouseButton::Left) => {
                if let Some(v) = &mut self.prompt_viewer
                    && v.dragging_scrollbar
                {
                    v.dragging_scrollbar = false;
                    v.scroll_to_scrollbar_row(hits.scrollbar, row);
                    self.hover = if on_scrollbar {
                        HoverTarget::Scrollbar
                    } else {
                        hit_action.map_or(HoverTarget::None, HoverTarget::PromptAction)
                    };
                    return true;
                }
                had_selection
            }
            _ => had_selection,
        }
    }

    fn execute_prompt_viewer_action(&mut self, action: PromptViewerAction) {
        match action {
            PromptViewerAction::SelectTab(tab) => {
                if let Some(v) = &mut self.prompt_viewer {
                    v.set_tab(tab);
                }
            }
            PromptViewerAction::ToggleSchemas => {
                if let Some(v) = &mut self.prompt_viewer {
                    v.expand_schemas = !v.expand_schemas;
                    v.cache_key = None;
                    v.ensure_rendered(v.last_text_width);
                    v.recompute_search_matches(false);
                }
            }
            PromptViewerAction::ToggleWrap => {
                if let Some(v) = &mut self.prompt_viewer {
                    v.wrap_lines = !v.wrap_lines;
                    v.cache_key = None;
                    v.ensure_rendered(v.last_text_width);
                    v.recompute_search_matches(false);
                }
            }
            PromptViewerAction::Refresh => {
                self.handle_system_prompt_command();
            }
            PromptViewerAction::Copy => {
                if let Some(v) = &self.prompt_viewer {
                    let text = v.export_current_tab_text();
                    let chars = text.chars().count();
                    clipboard::copy_text(&text);
                    let msg = if crate::i18n::is_en(self.tool_labels) {
                        format!("Copied current view ({chars} chars)")
                    } else {
                        format!("已复制当前视图内容 ({chars} 字符)")
                    };
                    self.toast(msg, false);
                }
            }
            PromptViewerAction::Close => {
                self.prompt_viewer = None;
                self.hover = HoverTarget::None;
            }
        }
    }
}

fn build_demo_system_prompt_snapshot(cwd: &str, model_label: &str) -> SystemPromptSnapshot {
    let prompt = format!(
        "You are an expert coding assistant operating inside sai (built-in kernel).\n\
         Available tools: read, write, edit, bash.\n\
         Guidelines:\n\
         - Inspect files before editing.\n\
         Environment: cwd={cwd}\n\n\
         <sai_builtin_skills>\n\
           <skill source=\"sai-builtin\" exposure=\"index\">\n\
             <name>sai-help</name>\n\
             <description>Built-in sai Agent guide.</description>\n\
             <location>builtin://sai/sai-help/SKILL.md</location>\n\
           </skill>\n\
         </sai_builtin_skills>"
    );
    SystemPromptSnapshot {
        session_id: "demo-session".into(),
        model_label: model_label.into(),
        api_protocol: "demo".into(),
        execution_mode: "default".into(),
        tool_mode: "direct".into(),
        cwd: cwd.into(),
        frozen: false,
        instruction_file: None,
        system_prompt_tokens: (prompt.len() as u64 / 4).max(1),
        direct_tools_tokens: 96,
        system_prompt: prompt,
        runtime_contexts: vec![
            "<runtime-context kind=\"session_env\">\nLocal date: 2026-12-06\n</runtime-context>"
                .into(),
        ],
        direct_tools: vec![ToolDefinitionSnapshot {
            name: "read".into(),
            namespace: "fs".into(),
            description: "Read file contents with optional line range.".into(),
            parameters_json: "{\n  \"type\": \"object\",\n  \"properties\": {\n    \"path\": { \"type\": \"string\" }\n  },\n  \"required\": [\"path\"]\n}".into(),
            estimated_tokens: 48,
            direct: true,
            unlocked: true,
        }],
        deferred_tools: vec![ToolDefinitionSnapshot {
            name: "reload_config".into(),
            namespace: "config".into(),
            description: "Validate and hot-reload models.json and prefs.json.".into(),
            parameters_json: "{\n  \"type\": \"object\",\n  \"properties\": {\n    \"validate_only\": { \"type\": \"boolean\" }\n  }\n}".into(),
            estimated_tokens: 42,
            direct: false,
            unlocked: false,
        }],
        skills_summary: "共 1 (索引 1 · 仅名 0 · Jev路由 0 · 隐藏 0)".into(),
    }
}
