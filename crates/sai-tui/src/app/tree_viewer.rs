//! 【会话分支树】【离屏交互状态机】管理 `/tree` 全屏交互分支浏览与跳转视图的
//! 过滤模式、动态树线拓扑重构、预览文档缓存、分支原地跳转回放与按节点分叉会话。

use std::collections::{HashMap, HashSet};

use ratatui::layout::Rect;

use crate::acp::{SessionTreeNode, SessionTreeSnapshot};
use crate::theme;
use crate::ui::prompt_viewer::{RenderedPromptDoc, render_markdown_document};

mod navigation;

pub use super::tree_viewer_fold::{TreeFilterMode, TreeToolGroup, VisibleTreeRow};
use super::tree_viewer_fold::{build_dialogue_folded_rows, tool_group_preview_markdown};

#[derive(Debug, Clone, PartialEq, Eq)]
struct PreviewCacheKey {
    snapshot_version: u64,
    theme_rev: u64,
    target_key: String,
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
    /// 已展开的工具过程分组 ID 集合（默认全部折叠，仅展示用户消息与最终回复）
    pub expanded_tool_groups: HashSet<String>,
    preview_cache_key: Option<PreviewCacheKey>,
    /// 等待回退回执期间只记录用户消息编号，关闭视图时一并丢弃
    pending_user_id: Option<String>,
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
            expanded_tool_groups: HashSet::new(),
            preview_cache_key: None,
            pending_user_id: None,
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
        let query = self.search_query.trim();
        let nodes = &self.snapshot.nodes;

        // 1. 【会话分支树】【扁平搜索】先限制节点类型，仅对搜索结果排序，不重排原有分支
        if !query.is_empty() {
            let candidates = (0..nodes.len()).filter(|&i| self.filter.accepts(nodes[i].kind));
            self.visible_rows = crate::fuzzy::ranked(query, candidates, |&i| {
                let node = &nodes[i];
                [
                    &node.summary,
                    &node.id,
                    &node.short_id,
                    node.kind.badge(),
                    &node.detail_markdown,
                ]
            })
            .into_iter()
            .map(|node_idx| VisibleTreeRow {
                node_idx,
                tree_prefix: String::new(),
                visible_children: nodes[node_idx].child_count,
                tool_group: None,
                in_tool_group: false,
            })
            .collect();
            if prefer_node_id.is_none() {
                self.selected_idx = 0;
                self.list_scroll = 0;
                self.preview_scroll = 0;
            }
            self.restore_selection_after_rebuild(prefer_node_id);
            return;
        }

        // 2. 默认对话主干将工具调用过程折叠为可展开分组，仅保留用户消息与最终回复
        if self.filter == TreeFilterMode::Dialogue {
            let rows = build_dialogue_folded_rows(nodes, &self.expanded_tool_groups);
            self.visible_rows = rows;
            self.restore_selection_after_rebuild(prefer_node_id);
            return;
        }

        // 3. 非搜索态按当前过滤条件构建紧凑父子拓扑并重算树状分支连接线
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
                if let Some(node) = self.visible_node_for_row(r) {
                    return node.id == target_id;
                }
                r.tool_group.as_ref().is_some_and(|group| {
                    group.node_indices.iter().any(|&idx| {
                        self.snapshot
                            .nodes
                            .get(idx)
                            .is_some_and(|n| n.id == target_id)
                    })
                })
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
        let group_contains = |row: &VisibleTreeRow, active_leaf_only: bool| {
            row.tool_group.as_ref().is_some_and(|group| {
                group.node_indices.iter().any(|&idx| {
                    self.snapshot.nodes.get(idx).is_some_and(|n| {
                        if active_leaf_only {
                            n.is_active_leaf
                        } else {
                            n.on_active_path
                        }
                    })
                })
            })
        };
        let target = self
            .visible_rows
            .iter()
            .position(|r| {
                self.visible_node_for_row(r)
                    .is_some_and(|n| n.is_active_leaf)
                    || group_contains(r, true)
            })
            .or_else(|| {
                self.visible_rows.iter().rposition(|r| {
                    self.visible_node_for_row(r)
                        .is_some_and(|n| n.on_active_path)
                        || group_contains(r, false)
                })
            })
            .unwrap_or(0);
        self.select_index(target);
    }

    /// 根据可见行安全取得对应的会话树节点；工具分组头行不对应单个可跳转节点。
    pub fn visible_node_for_row(&self, row: &VisibleTreeRow) -> Option<&SessionTreeNode> {
        if row.tool_group.is_some() {
            return None;
        }
        self.snapshot.nodes.get(row.node_idx)
    }

    /// 返回当前高亮选中的工具分组（选中行非分组头时返回 `None`）。
    pub fn selected_tool_group(&self) -> Option<&TreeToolGroup> {
        self.visible_rows
            .get(self.selected_idx)
            .and_then(|row| row.tool_group.as_ref())
    }

    /// 判断当前可见行中是否存在可展开的工具分组。
    pub fn has_tool_groups(&self) -> bool {
        self.visible_rows.iter().any(|row| row.tool_group.is_some())
    }

    /// 判断当前是否存在处于折叠态的工具分组。
    pub fn has_collapsed_tool_groups(&self) -> bool {
        self.visible_rows
            .iter()
            .any(|row| row.tool_group.as_ref().is_some_and(|group| !group.expanded))
    }

    /// 切换指定工具分组的展开/折叠状态并保持分组头行处于选中态。
    ///
    /// 参数:
    /// - `group_id`: 目标工具分组 ID
    pub fn toggle_tool_group(&mut self, group_id: &str) {
        let gid = group_id.to_owned();
        if !self.expanded_tool_groups.remove(&gid) {
            self.expanded_tool_groups.insert(gid.clone());
        }
        self.preview_cache_key = None;
        self.rebuild_visible_rows(None);
        if let Some(pos) = self.visible_rows.iter().position(|row| {
            row.tool_group
                .as_ref()
                .is_some_and(|group| group.group_id == gid)
        }) {
            self.select_index(pos);
        }
        self.preview_scroll = 0;
    }

    /// 切换当前选中行的工具分组展开/折叠状态。
    ///
    /// 返回:
    /// - 当前选中行确为工具分组头并完成切换时返回 `true`
    pub fn toggle_selected_tool_group(&mut self) -> bool {
        let Some(group_id) = self
            .selected_tool_group()
            .map(|group| group.group_id.clone())
        else {
            return false;
        };
        self.toggle_tool_group(&group_id);
        true
    }

    /// 一键展开全部折叠工具分组，或在全部已展开时统一收起。
    pub fn toggle_all_tool_groups(&mut self) {
        let group_ids: Vec<String> = self
            .visible_rows
            .iter()
            .filter_map(|row| row.tool_group.as_ref().map(|group| group.group_id.clone()))
            .collect();
        if group_ids.is_empty() {
            return;
        }
        if self.has_collapsed_tool_groups() {
            self.expanded_tool_groups.extend(group_ids);
        } else {
            self.expanded_tool_groups.clear();
        }
        self.preview_cache_key = None;
        self.rebuild_visible_rows(None);
        self.preview_scroll = 0;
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
        let (target_key, markdown) = if let Some(group) = self.selected_tool_group() {
            (
                format!("group:{}:{}", group.group_id, group.expanded),
                tool_group_preview_markdown(&self.snapshot.nodes, group),
            )
        } else if let Some(node) = self.selected_node() {
            (format!("node:{}", node.id), node.detail_markdown.clone())
        } else {
            self.cached_preview = RenderedPromptDoc::default();
            self.preview_cache_key = None;
            return;
        };
        let key = PreviewCacheKey {
            snapshot_version: self.snapshot_version,
            theme_rev: theme::revision(),
            target_key,
            text_width: width,
        };
        if self.preview_cache_key.as_ref() == Some(&key) {
            return;
        }
        self.cached_preview = render_markdown_document(&markdown, true, width);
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
            tool_group: None,
            in_tool_group: false,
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
