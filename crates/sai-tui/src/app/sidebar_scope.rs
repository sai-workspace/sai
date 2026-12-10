//! 【侧边栏】【跨目录子代理归属判定与 Daemon Worker 融合】
//! 1. 解析当前前台会话或常驻 Bot 的规范父会话标识集合（严格隔离不同 Bot 与普通会话）；
//! 2. 判定某条历史/冷会话是否属于当前 Bot/会话直接或间接派发的子代理，支持跨 `cwd` 显示，
//!    同时确保无关目录的非子代理会话及他人子代理保持隐藏；
//! 3. 将当前活跃常驻 Bot 在 `sai daemon` 中托管的子 Worker 合并进侧边栏「Workers」分区，
//!    并处理点击守护进程 Worker 时的聚焦或状态提示。

use std::collections::{HashMap, HashSet};
use std::path::Path;

use sai_core::acp::SessionSummary;
use sai_core::kernel::personal::extract_bot_id_from_session_key;
use sai_core::worker::{WorkerSummary, worker_slot_key};

use crate::ui::overlay::same_directory;

use super::App;
use super::session_slot::{SessionLiveStatus, SidebarWorkerItem};
use super::worker_reply::sidebar_worker_rank;

/// 守护进程托管 Bot Worker 在右侧边栏中使用的只读/附着槽位前缀。
const DAEMON_WORKER_SLOT_PREFIX: &str = "daemon-worker:";

/// 父子归属链路向上追溯的最大深度，防止异常环路导致死循环。
const MAX_PARENT_TRACE_HOPS: usize = 8;

/// 构造守护进程 Bot Worker 在侧边栏中的稳定槽位键（`daemon-worker:<bot_id>:<worker_id>`）。
///
/// 参数:
/// - `bot_id`: 归属 Bot 规范 ID（小写）
/// - `worker_id`: 守护进程 Worker 标识（如 `w-1` / `wa-1`）
///
/// 返回:
/// - 侧边栏点击热区与去重使用的槽位键
pub(super) fn daemon_worker_slot_key(bot_id: &str, worker_id: &str) -> String {
    format!("{DAEMON_WORKER_SLOT_PREFIX}{bot_id}:{worker_id}")
}

/// 解析侧边栏守护进程 Worker 槽位键为 `(bot_id, worker_id)`。
///
/// 参数:
/// - `slot_key`: 待解析的槽位键
///
/// 返回:
/// - 命中守护进程 Worker 前缀时返回 `Some((bot_id, worker_id))`
pub(super) fn parse_daemon_worker_slot_key(slot_key: &str) -> Option<(&str, &str)> {
    let rest = slot_key.strip_prefix(DAEMON_WORKER_SLOT_PREFIX)?;
    let (bot_id, worker_id) = rest.split_once(':')?;
    if bot_id.is_empty() || worker_id.is_empty() {
        return None;
    }
    Some((bot_id, worker_id))
}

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

/// 将 `WorkerSummary` 的文本状态映射为侧边栏统一 `(SessionLiveStatus, closed, has_error)`。
///
/// 参数:
/// - `worker`: 守护进程返回的 Worker 摘要
///
/// 返回:
/// - `(状态枚举, 是否已关闭, 是否存在异常)`
fn map_daemon_worker_status(worker: &WorkerSummary) -> (SessionLiveStatus, bool, bool) {
    let status = worker.status.trim().to_ascii_lowercase();
    let exit_err = matches!(
        worker.exit_reason.as_deref(),
        Some("timeout" | "error" | "rejected" | "disconnected")
    );
    let has_error = worker.last_error.is_some() || exit_err;

    match status.as_str() {
        "waiting_input" | "waiting_decision" | "waiting_approval" => {
            (SessionLiveStatus::WaitingInput, false, false)
        }
        "running" | "starting" | "connecting" => (SessionLiveStatus::Running, false, false),
        "closed" => (SessionLiveStatus::Inactive, true, has_error),
        "error" | "timeout" | "failed" | "rejected" | "disconnected" => {
            (SessionLiveStatus::ActiveIdle { unread_done: false }, false, true)
        }
        _ => (
            SessionLiveStatus::ActiveIdle { unread_done: false },
            false,
            has_error,
        ),
    }
}

/// 提取跨目录路径的紧凑目录尾名用于 Worker 次行提示（同目录返回 `None`）。
///
/// 参数:
/// - `worker_cwd`: Worker 工作目录
/// - `current_cwd`: 当前 TUI 会话工作目录
///
/// 返回:
/// - 跨目录且能提取目录尾名时返回 `Some(目录名)`
fn cross_cwd_badge(worker_cwd: &str, current_cwd: &str) -> Option<String> {
    let trimmed = worker_cwd.trim();
    if trimmed.is_empty()
        || (!current_cwd.trim().is_empty() && same_directory(trimmed, current_cwd))
    {
        return None;
    }
    Path::new(trimmed)
        .file_name()
        .and_then(|n| n.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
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

        // 2. 仅在当前处于对应 Bot 会话时登记该 Bot 在守护进程中的直属 Worker 边（严禁混入他 Bot）
        if let Some(bot_id) = self.current_bot_id()
            && let Some(list) = self.personal_live.cached_bot_workers.get(&bot_id)
        {
            for w in list {
                if !parent_matches_bot(&w.parent_session_id, &bot_id) {
                    continue;
                }
                let Some(parent) = normalize_key(&w.parent_session_id) else {
                    continue;
                };
                if let Some(sk) = normalize_key(&worker_slot_key(&w.worker_id)) {
                    edges.insert(sk, parent.clone());
                }
                if let Some(sid) = w.session_id.as_deref().and_then(normalize_key) {
                    edges.insert(sid, parent);
                }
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
        if let Some(bot_id) = self.current_bot_id()
            && let Some(list) = self.personal_live.cached_bot_workers.get(&bot_id)
        {
            for w in list {
                if !parent_matches_bot(&w.parent_session_id, &bot_id) {
                    continue;
                }
                if let Some(sid) = w.session_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    sids.insert(sid.to_owned());
                }
            }
        }
        sids
    }

    /// 【侧边栏】【合并当前 Bot 的 Daemon 子 Worker】将当前活跃常驻 Bot 在守护进程中派发/纳管的
    /// 全部直属子代理（含跨 `cwd` 子代理）转换为侧栏条目，严禁混入其他 Bot 的 Worker。
    ///
    /// 参数:
    /// - `local_slot_keys`: 已收录的本进程 Worker 槽位键集合（用于去重）
    /// - `local_session_ids`: 已收录的本进程 Worker 底层 `session_id` 集合（用于去重）
    ///
    /// 返回:
    /// - `(排序权重, 稳定次序键, SidebarWorkerItem)` 列表
    pub(crate) fn collect_active_bot_daemon_sidebar_workers(
        &self,
        local_slot_keys: &HashSet<String>,
        local_session_ids: &HashSet<String>,
    ) -> Vec<(u8, String, SidebarWorkerItem)> {
        let Some(bot_id) = self.current_bot_id() else {
            return Vec::new();
        };
        let Some(workers) = self.personal_live.cached_bot_workers.get(&bot_id) else {
            return Vec::new();
        };

        let mut out = Vec::new();
        for w in workers {
            // 1. 严格校验父会话归属，仅展示当前 Bot 自己派发的子代理
            if !parent_matches_bot(&w.parent_session_id, &bot_id) {
                continue;
            }
            // 2. 与本进程已有槽位去重，避免重复展示
            let w_slot = worker_slot_key(&w.worker_id);
            if local_slot_keys.contains(&w_slot) {
                continue;
            }
            if let Some(sid) = w.session_id.as_deref().filter(|s| !s.trim().is_empty())
                && local_session_ids.contains(sid)
            {
                continue;
            }
            let (status, closed, has_error) = map_daemon_worker_status(w);
            let name = if w.name.trim().is_empty() {
                w.worker_id.clone()
            } else {
                w.name.clone()
            };
            let current_action = cross_cwd_badge(&w.cwd, &self.cwd);
            out.push((
                sidebar_worker_rank(status, closed, has_error),
                w.worker_id.clone(),
                SidebarWorkerItem {
                    slot_key: daemon_worker_slot_key(&bot_id, &w.worker_id),
                    name,
                    acp_label: w.acp.clone(),
                    model_label: w.model.clone(),
                    role: w.role.clone(),
                    group: w.group.clone(),
                    is_current: false,
                    closed,
                    has_error,
                    elapsed_secs: w.duration_ms.map(|ms| ms / 1000),
                    current_action,
                    status,
                },
            ));
        }
        out
    }

    /// 【侧边栏】【点击守护进程 Worker】命中本进程槽位时直接热切换，否则展示该子代理的运行状态与目录摘要。
    ///
    /// 参数:
    /// - `slot_key`: 点击的侧边栏槽位键
    ///
    /// 返回:
    /// - 已作为守护进程 Worker 槽位处理返回 `true`，交由普通会话切换流程返回 `false`
    pub(crate) fn try_handle_daemon_worker_click(&mut self, slot_key: &str) -> bool {
        let Some((bot_id, worker_id)) = parse_daemon_worker_slot_key(slot_key) else {
            return false;
        };
        let found = self
            .personal_live
            .cached_bot_workers
            .get(&bot_id.to_ascii_lowercase())
            .and_then(|list| list.iter().find(|w| w.worker_id == worker_id))
            .cloned();
        let Some(w) = found else {
            self.toast(format!("未找到守护进程 Worker `{worker_id}` 的最新状态"), true);
            return true;
        };
        // 1. 若该 Worker 对应的会话已存在于本进程并行池，直接零延迟切入
        if let Some(sid) = w.session_id.as_deref().filter(|s| !s.trim().is_empty())
            && self.parallel_sessions.contains_key(sid)
        {
            self.switch_or_load_session(sid.to_owned());
            return true;
        }
        // 2. 否则反馈紧凑运行状态与工作目录摘要，避免向主后端发送无效 LoadSession
        let cwd_tail = crate::paths::collapse_home_dir(w.cwd.trim());
        let suffix = w
            .last_error
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|e| format!(" · 错误: {e}"))
            .unwrap_or_default();
        self.toast(
            format!(
                "Bot Worker {} ({}) [{}] · {}{suffix}",
                w.name, w.worker_id, w.status, cwd_tail
            ),
            w.last_error.is_some(),
        );
        true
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
