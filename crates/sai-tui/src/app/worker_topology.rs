//! 【Worker 编排】【拓扑查询与槽位重命名】提供解耦后的 `slot_key <-> worker_id` 查询、
//! 活跃会话解析、祖先环路检测、子树嵌套深度重算与槽位原子重命名能力。

use std::collections::{HashMap, HashSet, VecDeque};

use crate::backend::BackendHandle;
use crate::transcript::short_id;
use crate::worker::resolve_acp_spec;

use super::App;
use super::acp_pool::CallbackBatchKey;

impl App {
    /// 按槽位键查询对应的 `worker_id`（解耦 `slot_key` 命名，同时兼容 `worker:<id>` 与原 `session_id`）。
    ///
    /// 参数:
    /// - `slot_key`: 前台或后台槽位键
    ///
    /// 返回:
    /// - 目标槽位为 Worker 时返回 `Some(worker_id)`，普通会话返回 `None`
    pub(super) fn slot_worker_id(&self, slot_key: &str) -> Option<String> {
        if self.active_slot_key().as_deref() == Some(slot_key) {
            return self.active_worker.as_ref().map(|w| w.worker_id.clone());
        }
        self.parallel_sessions
            .get(slot_key)
            .and_then(|s| s.worker.as_ref())
            .map(|w| w.worker_id.clone())
    }

    /// 返回指定槽位在 Worker 协作树中的嵌套深度（普通根会话为 `0`，Worker 为 `>= 1`）。
    ///
    /// 参数:
    /// - `slot_key`: 目标槽位键
    ///
    /// 返回:
    /// - 当前嵌套深度
    pub(super) fn slot_depth(&self, slot_key: &str) -> usize {
        if self.active_slot_key().as_deref() == Some(slot_key) {
            return self.active_worker.as_ref().map_or(0, |w| w.depth);
        }
        self.parallel_sessions
            .get(slot_key)
            .and_then(|s| s.worker.as_ref())
            .map_or(0, |w| w.depth)
    }

    /// 返回指定槽位若为 Worker 时指向的父槽位键。
    fn slot_parent_key(&self, slot_key: &str) -> Option<String> {
        let parent = if self.active_slot_key().as_deref() == Some(slot_key) {
            self.active_worker
                .as_ref()
                .map(|w| w.parent_session_id.clone())
        } else {
            self.parallel_sessions
                .get(slot_key)
                .and_then(|s| s.worker.as_ref())
                .map(|w| w.parent_session_id.clone())
        };
        parent.filter(|p| !p.trim().is_empty())
    }

    /// 判断 `candidate_ancestor` 是否等于 `node_key` 或是其祖先节点（用于阻止环状 Worker 拓扑）。
    ///
    /// 参数:
    /// - `candidate_ancestor`: 待校验的候选祖先槽位键
    /// - `node_key`: 起始节点槽位键
    ///
    /// 返回:
    /// - 存在自环或祖先包含关系时返回 `true`
    pub(super) fn is_ancestor_or_self(&self, candidate_ancestor: &str, node_key: &str) -> bool {
        let mut cur = node_key.to_string();
        let mut visited: HashSet<String> = HashSet::new();
        while visited.insert(cur.clone()) {
            if cur == candidate_ancestor {
                return true;
            }
            let Some(parent) = self.slot_parent_key(&cur) else {
                break;
            };
            cur = parent;
        }
        false
    }

    /// 计算挂载在 `root_key` 下的所有子孙 Worker 的最大相对层数（无子孙时为 `0`）。
    ///
    /// 参数:
    /// - `root_key`: 子树根节点槽位键
    ///
    /// 返回:
    /// - 最大相对深度偏移量
    pub(super) fn max_descendant_depth_offset(&self, root_key: &str) -> usize {
        let mut max_offset = 0usize;
        for key in self.all_worker_slot_keys() {
            let mut cur = key;
            let mut steps = 0usize;
            let mut visited: HashSet<String> = HashSet::new();
            while visited.insert(cur.clone()) {
                let Some(parent) = self.slot_parent_key(&cur) else {
                    break;
                };
                steps = steps.saturating_add(1);
                if parent == root_key {
                    max_offset = max_offset.max(steps);
                    break;
                }
                cur = parent;
            }
        }
        max_offset
    }

    /// 自顶向下重算 `root_key` 子树下全部子孙 Worker 的嵌套深度，保持 `depth` 与拓扑严格一致。
    ///
    /// 参数:
    /// - `root_key`: 根节点槽位键
    /// - `root_depth`: 根节点当前深度（普通会话为 `0`，Worker 为 `>= 1`）
    pub(super) fn recompute_subtree_depths(&mut self, root_key: &str, root_depth: usize) {
        let mut frontier: VecDeque<(String, usize)> = VecDeque::new();
        let mut visited: HashSet<String> = HashSet::new();
        frontier.push_back((root_key.to_string(), root_depth));
        visited.insert(root_key.to_string());

        while let Some((parent_key, parent_depth)) = frontier.pop_front() {
            let child_depth = parent_depth.saturating_add(1);
            let mut children: Vec<String> = Vec::new();
            if let Some(w) = &mut self.active_worker
                && w.parent_session_id == parent_key
                && visited.insert(w.slot_key.clone())
            {
                w.depth = child_depth;
                children.push(w.slot_key.clone());
            }
            for (slot_key, slot) in &mut self.parallel_sessions {
                if let Some(w) = &mut slot.worker
                    && w.parent_session_id == parent_key
                    && visited.insert(slot_key.clone())
                {
                    w.depth = child_depth;
                    children.push(slot_key.clone());
                }
            }
            for child in children {
                frontier.push_back((child, child_depth));
            }
        }
    }

    /// 根据查询文本解析内存中已激活的会话或 Worker 槽位键（支持 `current`、精确 ID、Worker 名称与唯一前缀）。
    ///
    /// 参数:
    /// - `query`: 会话 ID、前缀、Worker ID/名称或 `"current"`
    ///
    /// 返回:
    /// - 唯一命中返回 `Ok(slot_key)`，未命中或存在歧义返回带中文说明的 `Err`
    pub(super) fn resolve_live_slot_key(&self, query: &str) -> Result<String, String> {
        let needle = query.trim();
        if needle.is_empty() || needle.eq_ignore_ascii_case("current") || needle == "." {
            return self
                .active_slot_key()
                .ok_or_else(|| "当前前台会话尚未就绪".to_string());
        }
        // 1. 优先匹配 Worker ID / 名称 / Worker 槽位键
        if let Some(worker_key) = self.find_worker_slot_key(needle) {
            return Ok(worker_key);
        }
        // 2. 精确匹配当前前台或后台槽位键及 ACP session_id
        if let Some(fg_key) = self.active_slot_key()
            && (fg_key == needle || self.transcript.session_id.as_deref() == Some(needle))
        {
            return Ok(fg_key);
        }
        if self.parallel_sessions.contains_key(needle) {
            return Ok(needle.to_string());
        }
        for (key, slot) in &self.parallel_sessions {
            if !slot.session_id.is_empty() && slot.session_id == needle {
                return Ok(key.clone());
            }
        }
        // 3. 在内存中活跃槽位内执行大小写不敏感前缀匹配（兼容 `#short_id`）
        let clean = needle.strip_prefix('#').unwrap_or(needle);
        let clean_lower = clean.to_ascii_lowercase();
        let mut matches: Vec<String> = Vec::new();
        if let Some(fg_key) = self.active_slot_key() {
            let sid_match = self
                .transcript
                .session_id
                .as_deref()
                .is_some_and(|s| s.to_ascii_lowercase().starts_with(&clean_lower));
            if sid_match || fg_key.to_ascii_lowercase().starts_with(&clean_lower) {
                matches.push(fg_key);
            }
        }
        for (key, slot) in &self.parallel_sessions {
            let sid_match = !slot.session_id.is_empty()
                && slot
                    .session_id
                    .to_ascii_lowercase()
                    .starts_with(&clean_lower);
            if (sid_match || key.to_ascii_lowercase().starts_with(&clean_lower))
                && !matches.iter().any(|m| m == key)
            {
                matches.push(key.clone());
            }
        }
        if matches.len() == 1 {
            return Ok(matches.remove(0));
        }
        if matches.len() > 1 {
            let list: Vec<String> = matches.iter().map(|k| short_id(k).to_string()).collect();
            return Err(format!(
                "会话前缀 `{needle}` 匹配到多个活跃会话（{}），请输入更长的会话 ID",
                list.join(", ")
            ));
        }
        // 4. 若仅存在于历史冷会话列表，提示用户先加载恢复
        if let Some(cold) = self.recent_sessions.iter().find(|s| {
            s.session_id == clean || s.session_id.to_ascii_lowercase().starts_with(&clean_lower)
        }) {
            return Err(format!(
                "会话 #{} 当前未加载到内存中，请先在侧栏打开或通过 /resume 恢复后再纳管",
                short_id(&cold.session_id)
            ));
        }
        Err(format!("未找到活跃会话或 Worker: {needle}"))
    }

    /// 推断指定 `backend_id` 对应的 ACP 标签与启动命令（支持主后端与脱离后的独立后端无损还原）。
    ///
    /// 参数:
    /// - `backend_id`: 会话绑定的后端编号
    ///
    /// 返回:
    /// - `(acp_label, acp_cmd)`
    pub(super) fn infer_slot_acp_info(&self, backend_id: u64) -> (String, String) {
        if backend_id == 0 {
            if self.primary_host.is_builtin {
                return ("builtin".into(), "builtin".into());
            }
            let spec = resolve_acp_spec(
                Some(&self.primary_host.current_spec),
                &self.workers.default_acp_cmd,
            );
            return (spec.label, spec.raw_cmd);
        }
        if let Some(info) = self.workers.backend_info.get(&backend_id) {
            return info.clone();
        }
        if self
            .workers
            .clients
            .get(&backend_id)
            .is_some_and(BackendHandle::is_builtin)
        {
            ("builtin".into(), "builtin".into())
        } else {
            let spec = resolve_acp_spec(None, &self.workers.default_acp_cmd);
            (spec.label, spec.raw_cmd)
        }
    }

    /// 判断槽位键是否已被其他活跃槽位占用（排除 `ignore_key` 自身）。
    ///
    /// 参数:
    /// - `key`: 待检查槽位键
    /// - `ignore_key`: 排除自身对比的可选键
    ///
    /// 返回:
    /// - 已被占用返回 `true`
    pub(super) fn is_slot_key_in_use(&self, key: &str, ignore_key: Option<&str>) -> bool {
        if ignore_key == Some(key) {
            return false;
        }
        self.active_slot_key().as_deref() == Some(key) || self.parallel_sessions.contains_key(key)
    }

    /// 原子重命名槽位键并同步更新 `parallel_sessions`、`backend_to_slot`、子 Worker 父指针、合批缓冲与微信待审槽位。
    ///
    /// 参数:
    /// - `old_key`: 原槽位键
    /// - `new_key`: 目标稳定槽位键
    /// - `backend_id`: 该槽位绑定的后端编号
    /// - `is_fg`: 是否当前位于前台
    pub(super) fn rekey_slot(
        &mut self,
        old_key: &str,
        new_key: &str,
        backend_id: u64,
        is_fg: bool,
    ) {
        if old_key == new_key {
            return;
        }
        // 1. 迁移后台槽位键
        if !is_fg && let Some(slot) = self.parallel_sessions.remove(old_key) {
            self.parallel_sessions.insert(new_key.to_string(), slot);
        }
        // 2. 更新独立后端反向索引
        if backend_id != 0 {
            self.workers
                .backend_to_slot
                .insert(backend_id, new_key.to_string());
        }
        // 3. 刷新所有下级 Worker 指向该槽位的 parent_session_id
        if let Some(w) = &mut self.active_worker
            && w.parent_session_id == old_key
        {
            w.parent_session_id = new_key.to_string();
        }
        for slot in self.parallel_sessions.values_mut() {
            if let Some(w) = &mut slot.worker
                && w.parent_session_id == old_key
            {
                w.parent_session_id = new_key.to_string();
            }
        }
        // 4. 迁移待冲刷合批回调缓冲中的 parent_session_id 键
        let old_batches = std::mem::take(&mut self.workers.pending_batches);
        let mut migrated: HashMap<CallbackBatchKey, super::acp_pool::PendingCallbackBatch> =
            HashMap::with_capacity(old_batches.len());
        for (mut key, batch) in old_batches {
            if key.parent_session_id == old_key {
                key.parent_session_id = new_key.to_string();
            }
            migrated
                .entry(key)
                .and_modify(|existing| {
                    existing.entries.extend(batch.entries.clone());
                    existing.flush_at = existing.flush_at.min(batch.flush_at);
                })
                .or_insert(batch);
        }
        self.workers.pending_batches = migrated;
        // 5. 同步微信待审批槽位指针
        if self.wechat.pending_permission_slot.as_deref() == Some(old_key) {
            self.wechat.pending_permission_slot = Some(new_key.to_string());
        }
    }
}
