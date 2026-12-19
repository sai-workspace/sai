//! 【上下文自管理】【分支寻址】原始序列供召回，只有有效序列可供写入，短编号不参与排序。

use super::projection::{
    ProjectedBranchEntry as Row, is_protected_thinking, message_content, project_branch_entries,
};
use super::{FreehandTurnCollector, PendingFreehandAction as Edit};
use crate::kernel::ai::{ContentBlock, LlmMessage};
use crate::kernel::session::{SessionEntry, SessionEntryKind as Kind, SessionTree};
use std::collections::{HashMap, HashSet};

pub(super) struct Snapshot<'a> {
    pub rows: Vec<Row>,
    pub originals: Vec<&'a SessionEntry>,
    pub busy: HashSet<String>,
    pub current_user: Option<String>,
    pub next_summary: usize,
    short: HashMap<String, String>,
    summaries: HashMap<String, Vec<String>>,
    active: HashMap<String, usize>,
    raw: HashMap<String, usize>,
    legacy: bool,
}

impl<'a> Snapshot<'a> {
    /// 【上下文自管理】【固定快照】按 tree 当前分支、collector 在途助手和 legacy 寻址方式建立索引，返回快照。
    pub fn new(tree: &'a SessionTree, collector: &FreehandTurnCollector, legacy: bool) -> Self {
        let rows = project_branch_entries(tree);
        let mut short = HashMap::new();
        let mut originals = Vec::new();
        let mut summaries = HashMap::new();
        let mut busy = HashSet::from([collector.assistant_entry_id.clone()]);
        let mut owner = None;
        // 1. 【上下文自管理】【归档索引】仅当前父链可寻址，内部消息没有短编号
        for entry in tree.path_to_leaf() {
            if let Some(ctx) = &entry.ctx {
                if entry.id == collector.assistant_entry_id {
                    owner = Some(ctx.number);
                }
                if owner.is_some()
                    && ctx.assistant == owner
                    && matches!(
                        entry.kind,
                        Kind::Message {
                            message: LlmMessage::ToolResult { .. }
                        }
                    )
                {
                    busy.insert(entry.id.clone());
                }
                short.insert(ctx.number.to_string(), entry.id.clone());
                originals.push(entry);
            }
            for edit in entry.batch.iter().flat_map(|b| &b.edits) {
                if let Edit::Merge { id, sources, .. } = edit {
                    summaries.insert(id.clone(), sources.clone());
                }
            }
        }
        let current_user = rows
            .iter()
            .rev()
            .find(|r| {
                r.editable && r.sources.is_empty() && matches!(r.message, LlmMessage::User { .. })
            })
            .map(|r| r.entry_id.clone());
        // 2. 【上下文自管理】【跨分支分配】只读取整棵树的摘要高水位，绝不借用其他分支的来源
        let next_summary = tree
            .entries
            .iter()
            .filter_map(|e| e.batch.as_ref())
            .flat_map(|b| &b.edits)
            .filter_map(|e| match e {
                Edit::Merge { id, .. } => id.strip_prefix('s')?.parse::<usize>().ok(),
                _ => None,
            })
            .max()
            .unwrap_or(0)
            + 1;
        let raw = originals
            .iter()
            .enumerate()
            .map(|(i, e)| (e.id.clone(), i))
            .collect();
        let active = rows
            .iter()
            .enumerate()
            .map(|(i, r)| (r.entry_id.clone(), i))
            .collect();
        Self {
            rows,
            originals,
            busy,
            current_user,
            next_summary,
            short,
            summaries,
            active,
            raw,
            legacy,
        }
    }

    /// 【上下文自管理】【定位节点】按 id 与索引 map 定位有效或原始消息，失败返回具体编号。
    fn position(&self, id: &str, map: &HashMap<String, usize>) -> Result<usize, String> {
        let key = if self.legacy {
            if !self.raw.contains_key(id) {
                return Err(format!("unknown_entry: {id}"));
            }
            id
        } else {
            self.short.get(id).map_or(id, String::as_str)
        };
        map.get(key)
            .copied()
            .ok_or_else(|| format!("unknown_or_inactive: {id}"))
    }

    /// 【上下文自管理】【闭区间】按 spec 两端在 map 中的位置返回起止下标，拒绝缺失和逆序。
    fn bounds(&self, spec: &str, map: &HashMap<String, usize>) -> Result<(usize, usize), String> {
        let (a, b) = spec.split_once("..").unwrap_or((spec, spec));
        let lo = self.position(a, map)?;
        let hi = self.position(b, map)?;
        if lo > hi {
            return Err(format!("reversed_range: {spec}"));
        }
        Ok((lo, hi))
    }

    /// 【上下文自管理】【写入范围】按 spec 返回当前有效切片，禁止跨越只读或执行中节点。
    pub fn select(&self, spec: &str) -> Result<&[Row], String> {
        let (a, b) = self.bounds(spec, &self.active)?;
        let rows = &self.rows[a..=b];
        self.check(rows)?;
        Ok(rows)
    }

    /// 【上下文自管理】【保护范围】校验 rows 在展开隐式范围后仍然可写，返回错误和具体编号。
    pub fn check(&self, rows: &[Row]) -> Result<(), String> {
        for row in rows {
            if !row.editable {
                return Err(format!("read_only: {}", row.display_id()));
            }
            if self.busy.contains(&row.entry_id)
                || self.current_user.as_ref() == Some(&row.entry_id)
            {
                return Err(format!("current_turn: {}", row.display_id()));
            }
        }
        Ok(())
    }

    /// 【上下文自管理】【交接锚点】按 spec 定位保留的首项，不能从工具结果、摘要或在途消息切入。
    pub fn keep(&self, spec: &str) -> Result<String, String> {
        let i = self.position(spec, &self.active)?;
        let row = &self.rows[i];
        if i == 0
            || !row.editable
            || self.busy.contains(&row.entry_id)
            || !row.sources.is_empty()
            || matches!(row.message, LlmMessage::ToolResult { .. })
        {
            return Err(format!("invalid_keep_from: {spec}"));
        }
        Ok(row.entry_id.clone())
    }

    /// 【上下文自管理】【展开来源】将 specs 展开成原始节点下标，按分支顺序排序去重，拒绝无权限条目。
    pub fn recall(&self, specs: &[String]) -> Result<Vec<usize>, String> {
        let mut selected = std::collections::BTreeSet::new();
        for spec in specs {
            if !self.legacy
                && let Some(sources) = self.summaries.get(spec)
            {
                for source in sources {
                    selected.insert(self.position(source, &self.raw)?);
                }
            } else {
                let (lo, hi) = self.bounds(spec, &self.raw)?;
                selected.extend(lo..=hi);
            }
        }
        for &i in &selected {
            let entry = self.originals[i];
            if self.busy.contains(&entry.id) {
                return Err(format!("current_turn: {}", entry.id));
            }
            if let Kind::Message { message } = &entry.kind
                && message_content(message)
                    .iter()
                    .all(|b| is_protected_thinking(b) || matches!(b, ContentBlock::Thinking { .. }))
            {
                return Err(format!("read_only: {}", entry.id));
            }
        }
        Ok(selected.into_iter().collect())
    }
}
