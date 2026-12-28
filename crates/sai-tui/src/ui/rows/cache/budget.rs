//! 【渲染缓存】【容量管理】按条数与估算字节限制共享结果，避免长历史逐帧扫描时反复淘汰自身。

use std::collections::HashMap;
use std::hash::Hash;
use std::sync::Arc;

struct Slot<V> {
    value: Arc<V>,
    bytes: usize,
    fingerprint: u64,
    last_used: u64,
}

pub(super) struct Budget<K, V> {
    entries: HashMap<K, Slot<V>>,
    used: usize,
    max_bytes: usize,
    max_entries: usize,
    measure: fn(&V) -> usize,
    clock: u64,
    frame_start: Option<u64>,
}

impl<K: Copy + Eq + Hash, V> Budget<K, V> {
    /// 【渲染缓存】【创建预算】用 max_entries 和 max_bytes 限制缓存，按 measure 估算单项容量，返回空缓存。
    pub(super) fn new(max_entries: usize, max_bytes: usize, measure: fn(&V) -> usize) -> Self {
        Self {
            entries: HashMap::new(),
            used: 0,
            max_bytes,
            max_entries,
            measure,
            clock: 0,
            frame_start: None,
        }
    }

    /// 【渲染缓存】【帧内复用】无参数，记录本次正文遍历的起点，保护本帧已访问的结果，无返回值。
    pub(super) fn begin_frame(&mut self) {
        self.frame_start = Some(self.clock);
    }

    /// 【渲染缓存】【定向失效】删除 key 对应的旧结果并扣除已用容量，无返回值。
    pub(super) fn remove(&mut self, key: &K) {
        if let Some(slot) = self.entries.remove(key) {
            self.used -= slot.bytes;
        }
    }

    /// 【渲染缓存】【查询排版】按 key 与 fingerprint 复用内容，未命中时调用 build，返回可在淘汰后继续使用的结果。
    pub(super) fn get_or_build(
        &mut self,
        key: K,
        fingerprint: u64,
        build: impl FnOnce() -> V,
    ) -> Arc<V> {
        // 1. 【渲染缓存】【版本校验】同一标识只保留最新版本，先释放无效结果再构建新内容
        self.clock = self.clock.wrapping_add(1);
        if let Some(slot) = self.entries.get_mut(&key)
            && slot.fingerprint == fingerprint
        {
            slot.last_used = self.clock;
            return Arc::clone(&slot.value);
        }
        self.remove(&key);
        let value = Arc::new(build());
        let bytes = (self.measure)(&value);
        if bytes > self.max_bytes {
            return value;
        }

        // 2. 【渲染缓存】【容量淘汰】历史超过预算时只淘汰旧帧内容，避免顺序扫描导致下一帧全部未命中
        while self.entries.len() >= self.max_entries || self.used > self.max_bytes - bytes {
            let Some((&oldest, slot)) = self.entries.iter().min_by_key(|(_, slot)| slot.last_used)
            else {
                return value;
            };
            if self.frame_start.is_some_and(|start| slot.last_used > start) {
                return value;
            }
            self.remove(&oldest);
        }
        self.used += bytes;
        self.entries.insert(
            key,
            Slot {
                value: Arc::clone(&value),
                bytes,
                fingerprint,
                last_used: self.clock,
            },
        );
        value
    }

    /// 【渲染缓存】【预算断言】无参数，返回当前条目数和已计入预算的字节数。
    #[cfg(test)]
    pub(super) fn usage(&self) -> (usize, usize) {
        (self.entries.len(), self.used)
    }
}
