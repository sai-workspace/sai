//! 【侧边栏】【跨目录子代理归属判定】
//! 1. 解析当前前台会话或常驻 Bot 的规范父会话标识集合（严格隔离不同 Bot 与普通会话）；
//! 2. 判定某条历史/冷会话是否属于当前 Bot/会话直接或间接派发的子代理，支持跨 `cwd` 显示，
//!    同时确保无关目录的非子代理会话及他人子代理保持隐藏；

use std::collections::{HashMap, HashSet};

use sai_core::acp::SessionSummary;
use sai_core::kernel::personal::extract_bot_id_from_session_key;

use crate::ui::overlay::same_directory;

use super::App;

/// 父子归属链路向上追溯的最大深度，防止异常环路导致死循环。
const MAX_PARENT_TRACE_HOPS: usize = 8;

/// 判断给定 `parent_session_id` 是否指向指定 `bot_id`（兼容 `bot_<id>` 与历史 `bot:<id>`）。
///
/// 参数:
/// - `parent_session_id`: 候选父会话 ID
/// - `bot_id`: 目标 Bot 标识（大小写不敏感）
///
/// 返回:
/// - 归属一致返回 `true`
pub(super) fn parent_matches_bot(parent_session_id: &str, bot_id: &str) -> bool {
    let target = bot_id.trim().to_ascii_lowercase();
    if target.is_empty() {
        return false;
    }
    extract_bot_id_from_session_key(parent_session_id)
        .is_some_and(|parsed| parsed.eq_ignore_ascii_case(&target))
}

/// 将任意父/子会话键规范化为去空白小写串（空串返回 `None`）。
fn normalize_key(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_ascii_lowercase())
}

impl App {
    /// 返回当前前台所处常驻/本地 Bot 的规范 ID（非 Bot 会话返回 `None`）。
    ///
    /// 返回:
    /// - 当前活跃 Bot 的小写 ID
    pub(crate) fn current_bot_id(&self) -> Option<String> {
        if let Some((bid, _)) = &self.active_bot
            && let Some(norm) = normalize_key(bid)
        {
            return Some(norm);
        }
        self.transcript
            .session_id
            .as_deref()
            .and_then(extract_bot_id_from_session_key)
            .and_then(|bid| normalize_key(&bid))
    }

    /// 收集当前前台会话（或活跃 Bot）对应的全部规范父会话归属键（用于严格判定直属子代理）。
    ///
    /// 返回:
    /// - 去重后的规范小写父键集合（仅代表当前前台会话/Bot，不含其他 Bot）
    pub(crate) fn active_parent_session_keys(&self) -> HashSet<String> {
        let mut keys = HashSet::new();
        // 1. 当前处于 Bot 会话时纳入规范键 `bot_<id>` 与历史别名 `bot:<id>`
        if let Some(bot_id) = self.current_bot_id() {
            keys.insert(format!("bot_{bot_id}"));
            keys.insert(format!("bot:{bot_id}"));
        }
        // 2. 纳入当前前台槽位键与底层 ACP session_id
        if let Some(slot_key) = self.active_slot_key().and_then(|s| normalize_key(&s)) {
            keys.insert(slot_key);
        }
        if let Some(sid) = self
            .transcript
            .session_id
            .as_deref()
            .and_then(normalize_key)
        {
            keys.insert(sid);
        }
        keys
    }

    /// 构建当前作用域内已知 Worker 的 `child_key -> parent_key` 映射表（支持嵌套子代理追溯）。
    fn build_scoped_worker_parent_edges(&self) -> HashMap<String, String> {
        let mut edges: HashMap<String, String> = HashMap::new();

        // 1. 登记本进程前台与后台并行池中的 Worker 边
        if let Some(w) = &self.active_worker
            && let Some(parent) = normalize_key(&w.parent_session_id)
        {
            if let Some(sk) = normalize_key(&w.slot_key) {
                edges.insert(sk, parent.clone());
            }
            if let Some(sid) = self
                .transcript
                .session_id
                .as_deref()
                .and_then(normalize_key)
            {
                edges.insert(sid, parent);
            }
        }
        for (slot_key, slot) in &self.parallel_sessions {
            let Some(w) = &slot.worker else {
                continue;
            };
            let Some(parent) = normalize_key(&w.parent_session_id) else {
                continue;
            };
            if let Some(sk) = normalize_key(slot_key) {
                edges.insert(sk, parent.clone());
            }
            if let Some(sid) = normalize_key(&slot.session_id) {
                edges.insert(sid, parent);
            }
        }

        edges
    }

    /// 【侧边栏】【归属判定】判断指定会话是否由当前 Bot 或当前会话直接/间接派发。
    ///
    /// 参数:
    /// - `session_id`: 待判定的会话 ID
    /// - `parent_session_id`: 会话摘要中携带的可选父会话 ID
    ///
    /// 返回:
    /// - 属于当前 Bot/会话派发的子代理返回 `true`，否则返回 `false`
    pub(crate) fn is_owned_child_session(
        &self,
        session_id: &str,
        parent_session_id: Option<&str>,
    ) -> bool {
        let owners = self.active_parent_session_keys();
        if owners.is_empty() {
            return false;
        }
        let edges = self.build_scoped_worker_parent_edges();

        // 1. 优先沿显式 `parent_session_id` 向上追溯至当前归属者
        if let Some(direct_parent) = parent_session_id.and_then(normalize_key)
            && reaches_owner(&direct_parent, &owners, &edges)
        {
            return true;
        }
        // 2. 兜底按 `session_id` 查找已知 Worker 边（兼容未落盘 parent_session 的外部 ACP Worker）
        if let Some(sid_key) = normalize_key(session_id)
            && let Some(parent) = edges.get(&sid_key)
            && reaches_owner(parent, &owners, &edges)
        {
            return true;
        }
        false
    }

    /// 【侧边栏】【冷会话作用域过滤】判断历史冷会话是否应在右侧边栏「最近会话」展示：
    /// - 排除常驻 Bot 会话与已在「Workers」分区展示的重复会话；
    /// - 同工作目录会话正常展示；
    /// - 跨工作目录会话仅在属于当前 Bot/会话派发的子代理时放行，其余无关目录会话保持隐藏。
    ///
    /// 参数:
    /// - `summary`: 候选历史会话摘要
    /// - `displayed_worker_sids`: 已在「Workers」分区渲染的底层 `session_id` 集合（用于去重）
    ///
    /// 返回:
    /// - 应在侧边栏展示返回 `true`
    pub(crate) fn is_recent_session_visible_in_sidebar(
        &self,
        summary: &SessionSummary,
        displayed_worker_sids: &HashSet<String>,
    ) -> bool {
        // 1. 常驻 Bot 会话由独立 Bots 分区展示，已出现在 Workers 分区的子会话不重复占行
        if summary.session_id.starts_with("bot_")
            || displayed_worker_sids.contains(&summary.session_id)
        {
            return false;
        }
        // 2. 同工作目录（或任一方缺少目录信息）保持原有展示逻辑
        if self.cwd.trim().is_empty()
            || summary.cwd.trim().is_empty()
            || same_directory(&summary.cwd, &self.cwd)
        {
            return true;
        }
        // 3. 跨目录会话仅放行当前 Bot/会话自己派发的子代理
        self.is_owned_child_session(&summary.session_id, summary.parent_session_id.as_deref())
    }

    /// 收集当前已在「Workers」分区展示的全部底层 `session_id`（供「最近会话」去重）。
    pub(crate) fn displayed_worker_session_ids(&self) -> HashSet<String> {
        let mut sids = HashSet::new();
        if self.active_worker.is_some()
            && let Some(sid) = &self.transcript.session_id
            && !sid.trim().is_empty()
        {
            sids.insert(sid.clone());
        }
        for slot in self.parallel_sessions.values() {
            if slot.worker.is_some() && !slot.session_id.trim().is_empty() {
                sids.insert(slot.session_id.clone());
            }
        }
        sids
    }


}

/// 沿 `parent -> grandparent` 边表向上追溯（带环检测），判断节点是否归属 `owners`。
fn reaches_owner(
    start_parent: &str,
    owners: &HashSet<String>,
    edges: &HashMap<String, String>,
) -> bool {
    let mut cur = start_parent.to_string();
    let mut visited: HashSet<String> = HashSet::new();
    for _ in 0..=MAX_PARENT_TRACE_HOPS {
        if owners.contains(&cur) {
            return true;
        }
        if !visited.insert(cur.clone()) {
            break;
        }
        match edges.get(&cur) {
            Some(next) => cur = next.clone(),
            None => break,
        }
    }
    false
}
