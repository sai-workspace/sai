//! 【内置内核】【Code Mode 预算化工具目录与增量差异引擎】将原本内联于 `exec` 工具描述的动态工具声明
//! 剥离为独立的 `<code-mode-catalog>` / `<code-mode-catalog-delta>` 上下文块：
//! 1. 保持 `exec` 工具定义字节恒定，彻底避免动态工具解锁或配置热重载击穿上游 KV Cache；
//! 2. 首次渲染采用 `pinned` 优先 + 命名空间轮询分配策略，在严格字节预算内均衡覆盖各领域工具；
//! 3. 后续仅对新增、签名变更或移除的工具输出紧凑 Delta 增量块，未变化时零字节开销。

use std::collections::{BTreeMap, VecDeque};

use crate::kernel::tools::exposure::CORE_DIRECT_TOOLS;

/// 首次注入 `<code-mode-catalog>` 的声明总字节预算。
const MAX_CATALOG_RENDER_BYTES: usize = 24_000;

/// 单个参与 Code Mode 目录渲染与增量比对的工具条目。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodeModeCatalogItem {
    pub js_name: String,
    pub tool_name: String,
    pub namespace: String,
    pub description: String,
    pub signature: String,
    pub is_deferred: bool,
    pub pinned: bool,
}

impl CodeModeCatalogItem {
    /// 生成面向模型阅读的单行紧凑声明（含命名空间标签与首句说明）。
    pub fn render_line(&self) -> String {
        let first_sentence = self
            .description
            .split(['\n', '.'])
            .next()
            .unwrap_or("")
            .trim();
        format!(
            "- [{}] `{}` — {first_sentence}",
            self.namespace, self.signature
        )
    }
}

/// 不可变的 Code Mode 工具目录快照（用于与 `RuntimeContextBaseline` 进行 O(N) 精确增量比对）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CodeModeCatalogSnapshot {
    /// 当前会话是否处于启用 Code Mode 的模式（`CodeMode` / `CodeModeOnly`）
    pub active: bool,
    /// 按工具名有序排列的全部可见（非延迟）Code Mode 工具映射
    pub visible: BTreeMap<String, CodeModeCatalogItem>,
    /// 延迟工具总数（提示模型可通过 `tools.tool_search` / `ALL_TOOLS` 发现）
    pub deferred_count: usize,
}

impl CodeModeCatalogSnapshot {
    /// 根据全部可调用 Code Mode 工具条目构建有序目录快照。
    ///
    /// 参数:
    /// - `active`: 当前路由器是否启用了 Code Mode
    /// - `items`: 全部允许在沙箱内调用的工具条目
    ///
    /// 返回:
    /// - 确定性排序的 [`CodeModeCatalogSnapshot`]
    pub fn from_items(active: bool, items: Vec<CodeModeCatalogItem>) -> Self {
        if !active {
            return Self::default();
        }
        let mut visible = BTreeMap::new();
        let mut deferred_count = 0usize;
        for item in items {
            if item.is_deferred {
                deferred_count += 1;
            } else {
                visible.insert(item.tool_name.clone(), item);
            }
        }
        Self {
            active: true,
            visible,
            deferred_count,
        }
    }

    /// 判断某工具名是否属于默认置顶（pinned）的核心工具。
    pub fn is_default_pinned(tool_name: &str) -> bool {
        CORE_DIRECT_TOOLS.contains(&tool_name) || tool_name == "llm"
    }
}

/// 【内置内核】【渲染首次 Code Mode 目录块】按 `pinned` 优先 + 命名空间轮询策略在字节预算内挑选工具签名。
///
/// 参数:
/// - `snapshot`: 当前会话生效的 Code Mode 工具目录快照
///
/// 返回:
/// - 启用且非空时返回 `<code-mode-catalog>...</code-mode-catalog>` 正文，否则返回 `None`
pub fn render_initial_catalog(snapshot: &CodeModeCatalogSnapshot) -> Option<String> {
    if !snapshot.active {
        return None;
    }

    // 1. 拆分置顶核心工具与其余按命名空间分组的队列，保证各命名空间均衡获得预算
    let mut pinned: Vec<&CodeModeCatalogItem> = Vec::new();
    let mut by_ns: BTreeMap<&str, VecDeque<&CodeModeCatalogItem>> = BTreeMap::new();
    for item in snapshot.visible.values() {
        if item.pinned {
            pinned.push(item);
        } else {
            by_ns
                .entry(item.namespace.as_str())
                .or_default()
                .push_back(item);
        }
    }

    let mut ordered: Vec<&CodeModeCatalogItem> = Vec::with_capacity(snapshot.visible.len());
    ordered.extend(pinned);
    loop {
        let mut progressed = false;
        for queue in by_ns.values_mut() {
            if let Some(item) = queue.pop_front() {
                ordered.push(item);
                progressed = true;
            }
        }
        if !progressed {
            break;
        }
    }

    // 2. 在预算范围内拼接声明行并统计溢出条数
    let mut lines: Vec<String> = Vec::new();
    let mut used_bytes = 0usize;
    let mut omitted = 0usize;
    for item in ordered {
        let line = item.render_line();
        if used_bytes + line.len() + 1 > MAX_CATALOG_RENDER_BYTES {
            omitted += 1;
            continue;
        }
        used_bytes += line.len() + 1;
        lines.push(line);
    }

    if lines.is_empty() && snapshot.deferred_count == 0 {
        return None;
    }

    let mut out = String::from(
        "<code-mode-catalog>\nEnabled `tools.*` declarations (also accessible via `tools.<namespace>.<name>`):\n",
    );
    out.push_str(&lines.join("\n"));
    if omitted > 0 || snapshot.deferred_count > 0 {
        out.push_str(&format!(
            "\n({omitted} additional enabled tools omitted by budget; {} deferred tools available via `tools.tool_search`, `ALL_TOOLS`, or `describeTool(name)`.)",
            snapshot.deferred_count
        ));
    }
    out.push_str("\n</code-mode-catalog>");
    Some(out)
}

/// 【内置内核】【计算 Code Mode 目录增量差异】对比窗口基线与当前快照，仅输出新增/更新/移除的工具声明。
///
/// 参数:
/// - `prev`: 上一次已注入给模型的目录快照
/// - `next`: 当前最新目录快照
///
/// 返回:
/// - 无变化时返回 `None`；有变化时返回 `<code-mode-catalog>` 或 `<code-mode-catalog-delta>` 正文
pub fn diff_catalog_instruction(
    prev: Option<&CodeModeCatalogSnapshot>,
    next: &CodeModeCatalogSnapshot,
) -> Option<String> {
    match (prev, next.active) {
        (None, false) => None,
        (None, true) => render_initial_catalog(next),
        (Some(old), false) => {
            if old.active {
                Some(
                    "<code-mode-catalog-delta>\nCode Mode disabled; `exec`/`wait` catalog is no longer active.\n</code-mode-catalog-delta>"
                        .into(),
                )
            } else {
                None
            }
        }
        (Some(old), true) => {
            if !old.active {
                return render_initial_catalog(next);
            }
            let mut added: Vec<String> = Vec::new();
            let mut updated: Vec<String> = Vec::new();
            let mut removed: Vec<String> = Vec::new();

            for (name, item) in &next.visible {
                match old.visible.get(name) {
                    None => added.push(item.render_line()),
                    Some(prev_item)
                        if prev_item.signature != item.signature
                            || prev_item.description != item.description =>
                    {
                        updated.push(item.render_line());
                    }
                    Some(_) => {}
                }
            }
            for name in old.visible.keys() {
                if !next.visible.contains_key(name) {
                    removed.push(format!("- `tools.{name}`"));
                }
            }

            if added.is_empty() && updated.is_empty() && removed.is_empty() {
                return None;
            }

            let mut sections: Vec<String> = Vec::new();
            if !added.is_empty() {
                sections.push(format!("Added:\n{}", added.join("\n")));
            }
            if !updated.is_empty() {
                sections.push(format!("Updated:\n{}", updated.join("\n")));
            }
            if !removed.is_empty() {
                sections.push(format!("Removed:\n{}", removed.join("\n")));
            }
            Some(format!(
                "<code-mode-catalog-delta>\n{}\n</code-mode-catalog-delta>",
                sections.join("\n")
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_item(name: &str, ns: &str, pinned: bool, deferred: bool) -> CodeModeCatalogItem {
        CodeModeCatalogItem {
            js_name: name.into(),
            tool_name: name.into(),
            namespace: ns.into(),
            description: format!("Desc for {name}."),
            signature: format!("tools.{name}(args?: {{}}): Promise<any>"),
            is_deferred: deferred,
            pinned,
        }
    }

    #[test]
    fn renders_pinned_first_and_computes_minimal_delta() {
        let s1 = CodeModeCatalogSnapshot::from_items(
            true,
            vec![
                sample_item("zeta", "extra", false, false),
                sample_item("read", "coding", true, false),
                sample_item("clock_now", "utility", false, true),
            ],
        );
        let initial = diff_catalog_instruction(None, &s1).expect("initial catalog");
        let read_pos = initial.find("tools.read").unwrap();
        let zeta_pos = initial.find("tools.zeta").unwrap();
        assert!(read_pos < zeta_pos, "pinned 工具必须排在普通工具之前");
        assert!(initial.contains("1 deferred tools"));

        // 无变更时返回 None（零额外 Token）
        assert!(diff_catalog_instruction(Some(&s1), &s1).is_none());

        // 解锁新工具并移除旧工具时仅输出 Delta 差集
        let s2 = CodeModeCatalogSnapshot::from_items(
            true,
            vec![
                sample_item("read", "coding", true, false),
                sample_item("history_search", "history", false, false),
            ],
        );
        let delta = diff_catalog_instruction(Some(&s1), &s2).expect("delta catalog");
        assert!(delta.contains("<code-mode-catalog-delta>"));
        assert!(delta.contains("Added:\n- [history] `tools.history_search"));
        assert!(delta.contains("Removed:\n- `tools.zeta`"));
        assert!(
            !delta.contains("tools.read"),
            "未变化工具不应在 Delta 中重复出现"
        );
    }
}
