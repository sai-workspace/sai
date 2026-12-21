//! 【会话分支树】【工具过程折叠】将默认对话主干中的工具调用中间节点与工具结果聚合为可展开分组行，
//! 默认仅保留用户消息与最终助手回复，展开后仍可逐节点选中、预览、跳转与分叉。

use std::collections::{HashMap, HashSet};

use crate::acp::{SessionTreeNode, SessionTreeNodeKind};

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
            Self::All => Self::UsersOnly,
            Self::UsersOnly => Self::Dialogue,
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

/// 可展开/收起的工具过程分组描述。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeToolGroup {
    /// 分组唯一标识（由所属可见父节点 ID 派生）
    pub group_id: String,
    /// 归属该分组的隐藏工具过程节点下标（按原始 DFS 顺序）
    pub node_indices: Vec<usize>,
    /// 当前是否已展开显示组内明细行
    pub expanded: bool,
    /// 面向列表行展示的简短摘要
    pub summary: String,
}

/// 经过过滤与树线重构后的单条可见列表行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VisibleTreeRow {
    /// 对应 `snapshot.nodes` 中的索引；分组行指向首个隐藏节点作为代表
    pub node_idx: usize,
    /// 面向左侧列表绘制的树状分支连接线前缀（如 `"├─ "`、`"│  └─ "`）
    pub tree_prefix: String,
    /// 在当前过滤视图下的直接可见子节点数
    pub visible_children: usize,
    /// 分组头行携带可展开分组元数据；普通节点行与展开后的成员行为 `None`
    pub tool_group: Option<TreeToolGroup>,
    /// 是否属于已展开工具分组内的成员节点行
    pub in_tool_group: bool,
}

/// 判断节点是否属于默认折叠的工具调用过程（助手工具调用、工具结果、微压缩）。
///
/// 参数:
/// - `node`: 会话树节点快照
///
/// 返回:
/// - 属于工具过程时返回 `true`
pub fn is_tool_activity(node: &SessionTreeNode) -> bool {
    match node.kind {
        SessionTreeNodeKind::ToolResult | SessionTreeNodeKind::MicroCompact => true,
        SessionTreeNodeKind::Assistant => node.has_tool_calls,
        _ => false,
    }
}

/// 根据可见父节点 ID 生成稳定的工具分组标识。
///
/// 参数:
/// - `parent_id`: 分组所属可见父节点 ID（根级使用 `__root__`）
///
/// 返回:
/// - 稳定分组 ID
pub fn tool_group_id(parent_id: &str) -> String {
    format!("tool-group:{parent_id}")
}

/// 判断对话主干节点是否为默认保留的「主节点」（非工具过程且属于对话主干）。
fn is_dialogue_primary(node: &SessionTreeNode) -> bool {
    !is_tool_activity(node) && TreeFilterMode::Dialogue.accepts(node.kind)
}

/// 沿父链查找节点最近的对话主干可见祖先，返回其在 `nodes` 中的索引。
fn resolve_primary_ancestor(
    nodes: &[SessionTreeNode],
    by_id: &HashMap<&str, usize>,
    node: &SessionTreeNode,
) -> Option<usize> {
    let mut cursor = node.parent_id.as_deref();
    let mut hops = 0usize;
    while let Some(pid) = cursor {
        if hops > nodes.len() {
            break;
        }
        hops += 1;
        let &pidx = by_id.get(pid)?;
        if is_dialogue_primary(&nodes[pidx]) {
            return Some(pidx);
        }
        cursor = nodes[pidx].parent_id.as_deref();
    }
    None
}

/// 为工具分组生成简短摘要，优先提炼去重后的工具名。
fn summarize_tool_group(nodes: &[SessionTreeNode], indices: &[usize]) -> String {
    let mut names: Vec<String> = Vec::new();
    for &idx in indices {
        let Some(node) = nodes.get(idx) else {
            continue;
        };
        let raw = node.summary.trim();
        let extracted = if let Some(rest) = raw
            .strip_prefix("调用工具:")
            .or_else(|| raw.strip_prefix("调用工具："))
        {
            rest.split([',', '，'])
                .next()
                .map(str::trim)
                .unwrap_or("")
        } else if node.kind == SessionTreeNodeKind::ToolResult {
            raw.split_whitespace()
                .next()
                .unwrap_or("")
                .trim_end_matches(|c: char| !c.is_alphanumeric() && c != '_' && c != '-')
        } else {
            ""
        };
        if !extracted.is_empty() && !names.iter().any(|x| x == extracted) {
            names.push(extracted.to_owned());
        }
        if names.len() >= 3 {
            break;
        }
    }
    if names.is_empty() {
        format!("{} 项工具过程", indices.len())
    } else if indices.len() > names.len() {
        format!("{} 等 {} 项", names.join("、"), indices.len())
    } else {
        format!("{} · {} 项", names.join("、"), indices.len())
    }
}

/// 折叠展示树节点，承载主节点、工具分组头或展开后的工具成员。
enum FoldItem {
    Primary {
        node_idx: usize,
        children: Vec<FoldItem>,
    },
    Group {
        parent_id: String,
        node_indices: Vec<usize>,
        expanded: bool,
        children: Vec<FoldItem>,
    },
    Hidden {
        node_idx: usize,
    },
}

/// 递归构建某个对话主干父节点下的展示子树：先放置工具分组行，再放置所有可见主节点子分支。
fn build_fold_items(
    nodes: &[SessionTreeNode],
    parent_idx: Option<usize>,
    primary_children: &HashMap<Option<usize>, Vec<usize>>,
    hidden_by_parent: &HashMap<Option<usize>, Vec<usize>>,
    expanded_groups: &HashSet<String>,
    parent_id: &str,
) -> Vec<FoldItem> {
    let mut items = Vec::new();
    if let Some(hidden) = hidden_by_parent.get(&parent_idx)
        && !hidden.is_empty()
    {
        let group_id = tool_group_id(parent_id);
        let expanded = expanded_groups.contains(&group_id);
        let children = if expanded {
            hidden
                .iter()
                .map(|&node_idx| FoldItem::Hidden { node_idx })
                .collect()
        } else {
            Vec::new()
        };
        items.push(FoldItem::Group {
            parent_id: parent_id.to_owned(),
            node_indices: hidden.clone(),
            expanded,
            children,
        });
    }
    if let Some(children) = primary_children.get(&parent_idx) {
        for &node_idx in children {
            let node = &nodes[node_idx];
            let children = build_fold_items(
                nodes,
                Some(node_idx),
                primary_children,
                hidden_by_parent,
                expanded_groups,
                &node.id,
            );
            items.push(FoldItem::Primary { node_idx, children });
        }
    }
    items
}

/// 深度优先展开折叠展示树，并计算每行的树状连接线前缀。
fn flatten_fold_items(
    items: &[FoldItem],
    prefix: &str,
    depth: usize,
    nodes: &[SessionTreeNode],
    out: &mut Vec<VisibleTreeRow>,
) {
    for (i, item) in items.iter().enumerate() {
        let is_last = i + 1 == items.len();
        let (row_prefix, next_prefix) = if depth == 0 {
            (String::new(), String::new())
        } else {
            let conn = if is_last { "└─ " } else { "├─ " };
            let next = format!("{prefix}{}", if is_last { "   " } else { "│  " });
            (format!("{prefix}{conn}"), next)
        };
        match item {
            FoldItem::Primary {
                node_idx,
                children,
            } => {
                out.push(VisibleTreeRow {
                    node_idx: *node_idx,
                    tree_prefix: row_prefix,
                    visible_children: children.len(),
                    tool_group: None,
                    in_tool_group: false,
                });
                flatten_fold_items(children, &next_prefix, depth + 1, nodes, out);
            }
            FoldItem::Group {
                parent_id,
                node_indices,
                expanded,
                children,
            } => {
                let group_id = tool_group_id(parent_id);
                let summary = summarize_tool_group(nodes, node_indices);
                out.push(VisibleTreeRow {
                    node_idx: node_indices.first().copied().unwrap_or(usize::MAX),
                    tree_prefix: row_prefix,
                    visible_children: children.len(),
                    tool_group: Some(TreeToolGroup {
                        group_id,
                        node_indices: node_indices.clone(),
                        expanded: *expanded,
                        summary,
                    }),
                    in_tool_group: false,
                });
                flatten_fold_items(children, &next_prefix, depth + 1, nodes, out);
            }
            FoldItem::Hidden { node_idx } => {
                out.push(VisibleTreeRow {
                    node_idx: *node_idx,
                    tree_prefix: row_prefix,
                    visible_children: 0,
                    tool_group: None,
                    in_tool_group: true,
                });
            }
        }
    }
}

/// 构建默认对话主干折叠视图：将所有工具过程归属到最近可见祖先下，聚合为单个可展开分组行。
///
/// 参数:
/// - `nodes`: 内核导出的会话树节点列表
/// - `expanded_groups`: 已展开的工具分组 ID 集合
///
/// 返回:
/// - 含树线前缀与分组折叠状态的可见行列表
pub fn build_dialogue_folded_rows(
    nodes: &[SessionTreeNode],
    expanded_groups: &HashSet<String>,
) -> Vec<VisibleTreeRow> {
    if nodes.is_empty() {
        return Vec::new();
    }
    let mut by_id: HashMap<&str, usize> = HashMap::with_capacity(nodes.len());
    for (idx, node) in nodes.iter().enumerate() {
        by_id.insert(node.id.as_str(), idx);
    }

    // 1. 计算主节点最近可见主祖先，以及隐藏工具节点的分组归属
    let mut primary_children: HashMap<Option<usize>, Vec<usize>> = HashMap::new();
    let mut hidden_by_parent: HashMap<Option<usize>, Vec<usize>> = HashMap::new();
    for (idx, node) in nodes.iter().enumerate() {
        let parent = resolve_primary_ancestor(nodes, &by_id, node);
        if is_dialogue_primary(node) {
            primary_children.entry(parent).or_default().push(idx);
        } else {
            hidden_by_parent.entry(parent).or_default().push(idx);
        }
    }

    // 2. 顶层以虚拟根（parent_id == None 的主节点）构建展示树；若存在游离隐藏节点也归入根分组
    let mut items = Vec::new();
    if let Some(hidden) = hidden_by_parent.get(&None)
        && !hidden.is_empty()
    {
        let group_id = tool_group_id("__root__");
        let expanded = expanded_groups.contains(&group_id);
        let children = if expanded {
            hidden
                .iter()
                .map(|&node_idx| FoldItem::Hidden { node_idx })
                .collect()
        } else {
            Vec::new()
        };
        items.push(FoldItem::Group {
            parent_id: "__root__".into(),
            node_indices: hidden.clone(),
            expanded,
            children,
        });
    }
    if let Some(top) = primary_children.get(&None) {
        for &node_idx in top {
            let children = build_fold_items(
                nodes,
                Some(node_idx),
                &primary_children,
                &hidden_by_parent,
                expanded_groups,
                &nodes[node_idx].id,
            );
            items.push(FoldItem::Primary { node_idx, children });
        }
    }

    let mut out = Vec::new();
    flatten_fold_items(&items, "", 0, nodes, &mut out);
    out
}

/// 为工具分组生成右侧 Markdown 预览内容。
///
/// 参数:
/// - `nodes`: 完整节点快照
/// - `group`: 目标工具分组
///
/// 返回:
/// - Markdown 格式的分组详情
pub fn tool_group_preview_markdown(nodes: &[SessionTreeNode], group: &TreeToolGroup) -> String {
    let mut md = format!(
        "## 工具过程分组\n\n共 {} 个节点，默认折叠。按 Enter 或双击{}，展开后可选择具体节点跳转或分叉。\n\n",
        group.node_indices.len(),
        if group.expanded { "折叠" } else { "展开" }
    );
    for &idx in &group.node_indices {
        let Some(node) = nodes.get(idx) else {
            continue;
        };
        md.push_str(&format!(
            "- [{}] `{}` {}\n",
            node.kind.badge(),
            node.short_id,
            node.summary
        ));
    }
    md
}
