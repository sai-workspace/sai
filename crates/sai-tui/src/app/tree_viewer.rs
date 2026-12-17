//! 【会话分支树】【离屏交互状态机】管理 `/tree` 全屏交互分支浏览与跳转视图的
//! 过滤模式、动态树线拓扑重构、预览文档缓存、分支原地跳转回放与按节点分叉会话。

use std::collections::{HashMap, HashSet};

use ratatui::layout::Rect;

use crate::acp::{
    AcpCommand, SessionTreeNavigated, SessionTreeNode, SessionTreeNodeKind, SessionTreeSnapshot,
};
use crate::backend::BackendHandle;
use crate::theme;
use crate::transcript::short_id;
use crate::ui::prompt_viewer::{RenderedPromptDoc, render_markdown_document};

use super::App;

/// `/tree` 分支浏览器的节点过滤模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TreeFilterMode {
    /// 对话主干（起点 + 用户 + 助手 + 压缩 + 目标 + 模型/思考变更，隐藏高频工具结果）
    Dialogue,
    /// 仅展示用户提问节点（适合快速回跳历史轮次）
    UsersOnly,
    /// 展示全量可见节点（含工具结果与微压缩）
    All,
}

impl TreeFilterMode {
    pub const ALL: [Self; 3] = [Self::Dialogue, Self::UsersOnly, Self::All];

    /// 返回面向顶栏芯片展示的简短中文名称。
    #[allow(dead_code)]
    pub const fn label(self) -> &'static str {
        self.label_styled(crate::i18n::UiLang::Zh)
    }

    /// 按当前界面语言返回分支树过滤模式名称。
    pub const fn label_styled(self, lang: crate::i18n::UiLang) -> &'static str {
        use crate::i18n::t;
        match self {
            Self::Dialogue => t(lang, "对话主干", "Dialogue"),
            Self::UsersOnly => t(lang, "仅用户", "Users"),
            Self::All => t(lang, "全部节点", "All"),
        }
    }

    /// 切换至下一个过滤模式（循环）。
    pub const fn next(self) -> Self {
        match self {
            Self::Dialogue => Self::UsersOnly,
            Self::UsersOnly => Self::All,
            Self::All => Self::Dialogue,
        }
    }

    /// 切换至上一个过滤模式（循环）。
    pub const fn prev(self) -> Self {
        match self {
            Self::Dialogue => Self::All,
            Self::UsersOnly => Self::Dialogue,
            Self::All => Self::UsersOnly,
        }
    }

    /// 判断给定节点类别在当前过滤模式下是否可见。
    pub const fn accepts(self, kind: SessionTreeNodeKind) -> bool {
        match self {
            Self::Dialogue => kind.is_dialogue_node(),
            Self::UsersOnly => {
                matches!(kind, SessionTreeNodeKind::Root | SessionTreeNodeKind::User)
            }
            Self::All => true,
        }
    }
}

/// 经过过滤与树线重构后的单条可见列表行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VisibleTreeRow {
    /// 对应 `snapshot.nodes` 中的索引
    pub node_idx: usize,
    /// 面向左侧列表绘制的树状分支连接线前缀（如 `"├─ "`、`"│  └─ "`）
    pub tree_prefix: String,
    /// 在当前过滤视图下的直接可见子节点数
    pub visible_children: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PreviewCacheKey {
    snapshot_version: u64,
    theme_rev: u64,
    node_id: String,
    text_width: u16,
}

/// `/tree` 全屏离屏交互分支树视图运行时状态。
#[derive(Debug, Clone)]
pub struct TreeViewerState {
    pub snapshot: SessionTreeSnapshot,
    pub snapshot_version: u64,
    pub filter: TreeFilterMode,
    pub search_mode: bool,
    pub search_query: String,
    pub visible_rows: Vec<VisibleTreeRow>,
    pub selected_idx: usize,
    pub list_scroll: usize,
    pub list_visible_rows: usize,
    pub list_max_scroll: usize,
    pub dragging_list_scrollbar: bool,
    pub preview_scroll: usize,
    pub preview_visible_rows: usize,
    pub preview_max_scroll: usize,
    pub dragging_preview_scrollbar: bool,
    pub last_preview_width: u16,
    pub cached_preview: RenderedPromptDoc,
    preview_cache_key: Option<PreviewCacheKey>,
}

impl TreeViewerState {
    /// 从内核分支树快照创建交互视图，并自动定位高亮当前激活叶节点。
    ///
    /// 参数:
    /// - `snapshot`: 内核导出的完整会话分支树快照
    ///
    /// 返回:
    /// - 初始化后的 `TreeViewerState`
    pub fn new(snapshot: SessionTreeSnapshot) -> Self {
        let mut st = Self {
            snapshot,
            snapshot_version: 1,
            filter: TreeFilterMode::Dialogue,
            search_mode: false,
            search_query: String::new(),
            visible_rows: Vec::new(),
            selected_idx: 0,
            list_scroll: 0,
            list_visible_rows: 20,
            list_max_scroll: 0,
            dragging_list_scrollbar: false,
            preview_scroll: 0,
            preview_visible_rows: 20,
            preview_max_scroll: 0,
            dragging_preview_scrollbar: false,
            last_preview_width: 48,
            cached_preview: RenderedPromptDoc::default(),
            preview_cache_key: None,
        };
        st.rebuild_visible_rows(None);
        st.focus_active_leaf();
        st
    }

    /// 原地刷新会话树快照，尽量保留之前选中的节点或回落到当前激活叶节点。
    pub fn refresh_snapshot(&mut self, snapshot: SessionTreeSnapshot) {
        let prev_id = self.selected_node().map(|n| n.id.clone());
        self.snapshot = snapshot;
        self.snapshot_version = self.snapshot_version.saturating_add(1);
        self.preview_cache_key = None;
        self.rebuild_visible_rows(prev_id.as_deref());
        if prev_id.is_none() {
            self.focus_active_leaf();
        }
        self.ensure_preview_rendered(self.last_preview_width);
    }

    /// 切换节点过滤模式并动态重构分支树连接线。
    pub fn set_filter(&mut self, filter: TreeFilterMode) {
        if self.filter == filter {
            return;
        }
        let prev_id = self.selected_node().map(|n| n.id.clone());
        self.filter = filter;
        self.rebuild_visible_rows(prev_id.as_deref());
        self.preview_scroll = 0;
        self.preview_cache_key = None;
    }

    /// 根据当前过滤模式与搜索词重建可见行序列与动态树线前缀。
    ///
    /// 参数:
    /// - `prefer_node_id`: 优先保持选中的节点 ID
    pub fn rebuild_visible_rows(&mut self, prefer_node_id: Option<&str>) {
        let query = self.search_query.trim().to_ascii_lowercase();
        let nodes = &self.snapshot.nodes;

        // 1. 搜索态返回扁平匹配结果（支持按 ID、角色标签、摘要与正文检索）
        if !query.is_empty() {
            let mut rows = Vec::new();
            for (idx, node) in nodes.iter().enumerate() {
                if !self.filter.accepts(node.kind) {
                    continue;
                }
                let matched = node.id.to_ascii_lowercase().contains(&query)
                    || node.short_id.to_ascii_lowercase().contains(&query)
                    || node.summary.to_ascii_lowercase().contains(&query)
                    || node.kind.badge().to_ascii_lowercase().contains(&query)
                    || node.detail_markdown.to_ascii_lowercase().contains(&query);
                if matched {
                    rows.push(VisibleTreeRow {
                        node_idx: idx,
                        tree_prefix: String::new(),
                        visible_children: node.child_count,
                    });
                }
            }
            self.visible_rows = rows;
            self.restore_selection_after_rebuild(prefer_node_id);
            return;
        }

        // 2. 非搜索态按当前过滤条件构建紧凑父子拓扑并重算树状分支连接线
        let mut by_id: HashMap<&str, usize> = HashMap::with_capacity(nodes.len());
        let mut included: HashSet<&str> = HashSet::with_capacity(nodes.len());
        for (idx, node) in nodes.iter().enumerate() {
            by_id.insert(node.id.as_str(), idx);
            if self.filter.accepts(node.kind) {
                included.insert(node.id.as_str());
            }
        }

        let mut children: HashMap<Option<&str>, Vec<usize>> = HashMap::new();
        for (idx, node) in nodes.iter().enumerate() {
            if !included.contains(node.id.as_str()) {
                continue;
            }
            let mut cursor = node.parent_id.as_deref();
            let mut vis_parent: Option<&str> = None;
            let mut hops = 0usize;
            while let Some(pid) = cursor {
                if hops > nodes.len() {
                    break;
                }
                hops += 1;
                if included.contains(pid) {
                    vis_parent = Some(pid);
                    break;
                }
                cursor = by_id
                    .get(pid)
                    .and_then(|&pidx| nodes[pidx].parent_id.as_deref());
            }
            children.entry(vis_parent).or_default().push(idx);
        }

        let mut out = Vec::with_capacity(included.len());
        build_visible_rows_dfs(None, "", 0, nodes, &children, &mut out);
        self.visible_rows = out;
        self.restore_selection_after_rebuild(prefer_node_id);
    }

    fn restore_selection_after_rebuild(&mut self, prefer_node_id: Option<&str>) {
        if self.visible_rows.is_empty() {
            self.selected_idx = 0;
            self.list_scroll = 0;
            return;
        }
        if let Some(target_id) = prefer_node_id
            && let Some(pos) = self.visible_rows.iter().position(|r| {
                self.visible_node_for_row(r)
                    .is_some_and(|n| n.id == target_id)
            })
        {
            self.selected_idx = pos;
            self.ensure_selected_visible();
            return;
        }
        self.selected_idx = self.selected_idx.min(self.visible_rows.len() - 1);
        self.ensure_selected_visible();
    }

    /// 将光标定位到当前激活叶节点（若当前过滤模式隐藏了激活叶，则回退定位到激活路径最深可见节点）。
    pub fn focus_active_leaf(&mut self) {
        if self.visible_rows.is_empty() {
            return;
        }
        let target = self
            .visible_rows
            .iter()
            .position(|r| {
                self.visible_node_for_row(r)
                    .is_some_and(|n| n.is_active_leaf)
            })
            .or_else(|| {
                self.visible_rows.iter().rposition(|r| {
                    self.visible_node_for_row(r)
                        .is_some_and(|n| n.on_active_path)
                })
            })
            .unwrap_or(0);
        self.select_index(target);
    }

    /// 根据可见行安全取得对应的会话树节点，屏蔽异常快照中的失效索引。
    pub fn visible_node_for_row(&self, row: &VisibleTreeRow) -> Option<&SessionTreeNode> {
        self.snapshot.nodes.get(row.node_idx)
    }

    /// 返回当前高亮选中的树节点引用。
    pub fn selected_node(&self) -> Option<&SessionTreeNode> {
        let row = self.visible_rows.get(self.selected_idx)?;
        self.visible_node_for_row(row)
    }

    /// 将选中下标设为目标位置并同步重置右侧预览滚动位置。
    pub fn select_index(&mut self, idx: usize) {
        if self.visible_rows.is_empty() {
            self.selected_idx = 0;
            return;
        }
        let next = idx.min(self.visible_rows.len() - 1);
        if next != self.selected_idx {
            self.selected_idx = next;
            self.preview_scroll = 0;
            self.preview_cache_key = None;
        }
        self.ensure_selected_visible();
    }

    /// 相对移动当前列表选中行。
    pub fn move_selection(&mut self, delta: isize) {
        if self.visible_rows.is_empty() {
            return;
        }
        let max_idx = self.visible_rows.len() - 1;
        let next = if delta < 0 {
            self.selected_idx.saturating_sub(delta.unsigned_abs())
        } else {
            self.selected_idx
                .saturating_add(delta as usize)
                .min(max_idx)
        };
        self.select_index(next);
    }

    /// 确保选中项落在左侧列表视口内。
    pub fn ensure_selected_visible(&mut self) {
        let vis = self.list_visible_rows.max(1);
        if self.selected_idx < self.list_scroll {
            self.list_scroll = self.selected_idx;
        } else if self.selected_idx >= self.list_scroll + vis {
            self.list_scroll = self.selected_idx + 1 - vis;
        }
        let max_scroll = self.visible_rows.len().saturating_sub(vis);
        self.list_scroll = self.list_scroll.min(max_scroll);
    }

    /// 按目标列宽缓存渲染当前选中节点的右侧 Markdown 详情预览。
    pub fn ensure_preview_rendered(&mut self, text_width: u16) {
        let width = text_width.max(16);
        self.last_preview_width = width;
        let Some(node) = self.selected_node() else {
            self.cached_preview = RenderedPromptDoc::default();
            self.preview_cache_key = None;
            return;
        };
        let key = PreviewCacheKey {
            snapshot_version: self.snapshot_version,
            theme_rev: theme::revision(),
            node_id: node.id.clone(),
            text_width: width,
        };
        if self.preview_cache_key.as_ref() == Some(&key) {
            return;
        }
        self.cached_preview = render_markdown_document(&node.detail_markdown, true, width);
        self.preview_cache_key = Some(key);
    }

    /// 垂直滚动右侧详情预览视口。
    pub fn scroll_preview_by(&mut self, delta: isize) {
        if delta < 0 {
            self.preview_scroll = self.preview_scroll.saturating_sub(delta.unsigned_abs());
        } else {
            self.preview_scroll = self
                .preview_scroll
                .saturating_add(delta as usize)
                .min(self.preview_max_scroll);
        }
    }

    /// 按左侧滚动条屏幕行坐标等比例定位树列表滚动偏移。
    pub fn scroll_list_to_bar_row(&mut self, bar: Rect, row: u16) {
        self.list_scroll = map_scrollbar_row(bar, row, self.list_max_scroll);
    }

    /// 按右侧滚动条屏幕行坐标等比例定位预览区滚动偏移。
    pub fn scroll_preview_to_bar_row(&mut self, bar: Rect, row: u16) {
        self.preview_scroll = map_scrollbar_row(bar, row, self.preview_max_scroll);
    }
}

fn build_visible_rows_dfs(
    parent_key: Option<&str>,
    prefix: &str,
    depth: usize,
    nodes: &[SessionTreeNode],
    children: &HashMap<Option<&str>, Vec<usize>>,
    out: &mut Vec<VisibleTreeRow>,
) {
    let Some(list) = children.get(&parent_key) else {
        return;
    };
    for (i, &idx) in list.iter().enumerate() {
        let is_last = i + 1 == list.len();
        let node = &nodes[idx];
        let vis_children = children.get(&Some(node.id.as_str())).map_or(0, Vec::len);
        let (row_prefix, next_prefix) = if depth == 0 {
            (String::new(), String::new())
        } else {
            let conn = if is_last { "└─ " } else { "├─ " };
            let next = format!("{prefix}{}", if is_last { "   " } else { "│  " });
            (format!("{prefix}{conn}"), next)
        };
        out.push(VisibleTreeRow {
            node_idx: idx,
            tree_prefix: row_prefix,
            visible_children: vis_children,
        });
        build_visible_rows_dfs(
            Some(node.id.as_str()),
            &next_prefix,
            depth + 1,
            nodes,
            children,
            out,
        );
    }
}

fn map_scrollbar_row(bar: Rect, row: u16, max_scroll: usize) -> usize {
    if bar.height == 0 || max_scroll == 0 {
        return 0;
    }
    let clamped = row.clamp(bar.y, bar.bottom().saturating_sub(1));
    let rel = clamped.saturating_sub(bar.y) as f64;
    let span = bar.height.saturating_sub(1).max(1) as f64;
    ((rel / span) * max_scroll as f64).round() as usize
}

impl App {
    /// 【会话分支树】【双模 `/tree` 命令入口】无参或 `/tree ui` 拉取分支树快照打开交互跳转视图，
    /// 带节点前缀或 `root` 时直接执行原地分支跳转并回放新分支时间线。
    ///
    /// 参数:
    /// - `arg`: `/tree` 后的参数文本
    ///
    /// 返回:
    /// - 恒返回 `true`（由前端命令层完成派发）
    pub(super) fn handle_tree_command(&mut self, arg: &str) -> bool {
        let lang = self.tool_labels;
        let trimmed = arg.trim();
        let Some(sid) = self.transcript.session_id.clone() else {
            self.toast(
                crate::i18n::t(
                    lang,
                    "当前尚未建立会话，无法打开分支树",
                    "No active session; cannot open branch tree",
                ),
                true,
            );
            return true;
        };
        let is_builtin = if self.active_backend_id == 0 {
            self.primary_host.is_builtin
        } else {
            matches!(self.active_client(), Some(BackendHandle::Builtin(_)))
        };
        if !is_builtin {
            self.toast(
                crate::i18n::t(
                    lang,
                    "当前后端不支持会话分支树交互跳转，请切换至内置内核",
                    "Session branch tree is only supported by the builtin kernel",
                ),
                true,
            );
            return true;
        }
        if let Some(client) = self.active_client() {
            if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("ui") {
                client.send(AcpCommand::InspectSessionTree { session_id: sid });
            } else if self.busy {
                self.toast(
                    crate::i18n::t(
                        lang,
                        "当前回合正在执行，请先停止或等待结束后再切换分支",
                        "Turn in progress; stop or wait before switching branches",
                    ),
                    true,
                );
            } else {
                client.send(AcpCommand::NavigateSessionTree {
                    session_id: sid,
                    target_id: trimmed.to_string(),
                });
            }
        } else {
            self.toast(
                crate::i18n::t(
                    lang,
                    "当前未连接内置内核，无法查看会话分支树",
                    "Builtin kernel not connected; cannot inspect tree",
                ),
                true,
            );
        }
        true
    }

    /// 打开或原地刷新 `/tree` 全屏离屏交互分支树视图。
    pub(super) fn open_session_tree_viewer(&mut self, snapshot: SessionTreeSnapshot) {
        self.selection = None;
        self.dragging = false;
        self.dragging_scrollbar = false;
        self.picker = None;
        self.prompt_viewer = None;
        self.knowledge_manager = None;
        if let Some(existing) = &mut self.tree_viewer {
            existing.refresh_snapshot(snapshot);
            self.toast(
                crate::i18n::t(
                    self.tool_labels,
                    "已刷新会话分支树",
                    "Refreshed session branch tree",
                ),
                false,
            );
        } else {
            self.tree_viewer = Some(TreeViewerState::new(snapshot));
        }
    }

    /// 重新向内核拉取最新分支树快照。
    pub(super) fn refresh_session_tree_viewer(&mut self) {
        let Some(sid) = self.transcript.session_id.clone() else {
            return;
        };
        if let Some(client) = self.active_client() {
            client.send(AcpCommand::InspectSessionTree { session_id: sid });
        }
    }

    /// 将当前高亮选中的树节点派发给内核执行原地分支跳转。
    pub(super) fn jump_to_selected_tree_node(&mut self) {
        if self.busy {
            self.toast(
                crate::i18n::t(
                    self.tool_labels,
                    "当前回合正在执行，请先停止或等待结束后再切换分支",
                    "Turn in progress; stop or wait before switching branches",
                ),
                true,
            );
            return;
        }
        let Some((target_id, is_active, user_text)) = self
            .tree_viewer
            .as_ref()
            .and_then(|v| v.selected_node())
            .map(|n| (n.id.clone(), n.is_active_leaf, n.user_text.clone()))
        else {
            return;
        };
        if is_active {
            self.tree_viewer = None;
            if let Some(text) = user_text.filter(|text| !text.trim().is_empty()) {
                self.editor.set_text(text);
            }
            self.toast(
                crate::i18n::t(
                    self.tool_labels,
                    "已处于该分支节点",
                    "Already on this branch node",
                ),
                false,
            );
            return;
        }
        let Some(sid) = self.transcript.session_id.clone() else {
            return;
        };
        self.pending_tree_input = user_text.filter(|text| !text.trim().is_empty());
        if let Some(client) = self.active_client() {
            client.send(AcpCommand::NavigateSessionTree {
                session_id: sid,
                target_id,
            });
        } else {
            self.toast("当前未连接内置内核，无法切换分支", true);
        }
    }

    /// 从当前高亮选中的树节点分叉生成独立新会话。
    pub(super) fn fork_from_selected_tree_node(&mut self) {
        let Some(target_id) = self
            .tree_viewer
            .as_ref()
            .and_then(|v| v.selected_node())
            .map(|n| n.id.clone())
        else {
            return;
        };
        let Some(sid) = self.transcript.session_id.clone() else {
            return;
        };
        if let Some(client) = self.active_client() {
            client.send(AcpCommand::ForkSessionFromNode {
                session_id: sid,
                target_id: (target_id != "root").then_some(target_id),
            });
            self.toast("正在从选中节点分叉新会话…", false);
        }
    }

    /// 【会话分支树】【应用分支跳转回放】关闭离屏树视图，清空旧分支前端记录并完整回放目标分支时间线。
    ///
    /// 参数:
    /// - `nav`: 内核返回的分支切换与时间线回放载荷
    pub(super) fn apply_session_tree_navigated(&mut self, nav: SessionTreeNavigated) {
        // 1. 关闭离屏树视图并重置前端时间线状态（保留当前 session_id）
        self.tree_viewer = None;
        self.selection = None;
        self.dragging = false;
        self.dragging_scrollbar = false;
        self.background.clear();
        self.todo_call_ids.clear();
        self.current_goal = None;
        self.transcript.clear();
        self.transcript.session_id = Some(nav.session_id.clone());

        // 2. 逐条回放目标分支历史记录并同步上下文占用、模型与配置选项
        let was_connecting = self.connecting;
        self.connecting = true;
        for update in nav.updates {
            self.handle_session_update(update);
        }
        self.connecting = was_connecting;
        self.transcript.collapse_completed_turns();

        self.transcript.context_used = nav.used_tokens;
        self.transcript.context_window = nav.context_window;
        if !nav.config_options.is_empty() {
            self.config_options = nav.config_options;
        }
        self.current_mode = nav.current_mode;
        if let Some(name) = nav.model_name {
            self.fallback_model_name = name;
        }
        self.auto_follow = true;
        self.scroll = 0;

        if let Some(text) = self.pending_tree_input.take() {
            self.editor.set_text(text);
            self.completion_selected = 0;
            self.completion_dismissed_text = Some(self.editor.text().to_owned());
        }

        let msg = match nav.target_leaf_id.as_deref() {
            Some(id) => format!("已切换分支至节点 #{}", short_id(id)),
            None => "已切换至会话起点（空根）".into(),
        };
        self.toast(msg, false);
    }
}
