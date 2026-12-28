//! 【终端图片】【正/负分离有界 LRU 缓存与文件元数据缓存】
//! 1. 将成功解码结果（正缓存）与超限/损坏失败结果（负缓存）物理隔离存储，
//!    彻底杜绝大量 >16MiB 或不可读图片冲刷并逐出合法缩略图；
//! 2. 使用 O(1) HashMap + 批量 25% LRU 淘汰替代小容量 FIFO `VecDeque`，消除长会话顺序扫描颠簸；
//! 3. 对本地图片路径提供 500ms 短 TTL 元数据缓存，将 30 FPS 渲染期的重复 `stat()` 系统调用降至最低。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

/// 本地图片元数据缓存有效期（兼顾 30 FPS 稳态零重复 stat 与外部改图半秒内自动刷新）。
const STAT_CACHE_TTL: Duration = Duration::from_millis(500);
/// 本地图片元数据缓存最大路径容量。
const STAT_CACHE_MAX: usize = 2048;

type FileStatCache = HashMap<PathBuf, (Instant, Option<CachedFileMeta>)>;

/// 正/负结果隔离存储的有界 LRU 缓存。
pub(crate) struct SplitPreviewCache<V> {
    clock: u64,
    pos_max: usize,
    neg_max: usize,
    positive: HashMap<u64, (u64, V, usize)>,
    budget: usize,
    weight: fn(&V) -> usize,
    negative: HashMap<u64, u64>,
}

impl<V: Clone> SplitPreviewCache<V> {
    /// 创建指定正/负容量的分离式有界 LRU 缓存。
    ///
    /// 参数:
    /// - `pos_max`: 有效解码结果最大条目数
    /// - `neg_max`: 失败/超限负结果最大条目数
    ///
    /// 返回:
    /// - 初始化后的 `SplitPreviewCache`
    pub(crate) fn new(pos_max: usize, neg_max: usize) -> Self {
        Self {
            clock: 0,
            pos_max: pos_max.max(1),
            neg_max: neg_max.max(1),
            positive: HashMap::new(),
            budget: usize::MAX,
            weight: |_| 0,
            negative: HashMap::new(),
        }
    }

    /// 【终端图片】【限制容量】按 budget 限制正缓存，weight 返回每项预估字节数，不影响负缓存。
    pub(crate) fn with_budget(mut self, budget: usize, weight: fn(&V) -> usize) -> Self {
        self.budget = budget;
        self.weight = weight;
        self
    }

    /// 【终端图片】【回收空间】按访问顺序为 bytes 字节的新条目腾出空间，数量超限时批量淘汰。
    fn make_room(&mut self, bytes: usize) {
        let mut used: usize = self.positive.values().map(|(_, _, n)| *n).sum();
        let available = self.budget - bytes;
        let batch = if self.positive.len() >= self.pos_max {
            (self.pos_max / 4).max(1)
        } else {
            0
        };
        if batch == 0 && used <= available {
            return;
        }
        let mut order: Vec<_> = self
            .positive
            .iter()
            .map(|(&k, (ts, _, _))| (*ts, k))
            .collect();
        order.sort_unstable();
        for (i, (_, key)) in order.into_iter().enumerate() {
            if i >= batch && used <= available {
                break;
            }
            if let Some((_, _, n)) = self.positive.remove(&key) {
                used -= n;
            }
        }
    }
    fn next_tick(&mut self) -> u64 {
        self.clock = self.clock.wrapping_add(1);
        self.clock
    }

    /// 按键查询缓存并刷新访问代际（`Some(Some(v))` 正命中、`Some(None)` 负命中、`None` 未命中）。
    ///
    /// 参数:
    /// - `key`: 稳定内容哈希键
    ///
    /// 返回:
    /// - 命中时返回 `Some(Option<V>)`，未命中返回 `None`
    pub(crate) fn get(&mut self, key: u64) -> Option<Option<V>> {
        if self.positive.contains_key(&key) {
            let tick = self.next_tick();
            if let Some((last_used, val, _)) = self.positive.get_mut(&key) {
                *last_used = tick;
                return Some(Some(val.clone()));
            }
        }
        if self.negative.contains_key(&key) {
            let tick = self.next_tick();
            if let Some(last_used) = self.negative.get_mut(&key) {
                *last_used = tick;
                return Some(None);
            }
        }
        None
    }

    /// 写入正结果或负结果：负结果仅进入 `negative` 槽，绝不挤占或驱逐 `positive` 中的有效预览。
    ///
    /// 参数:
    /// - `key`: 稳定内容哈希键
    /// - `value`: `Some(v)` 写入正缓存，`None` 写入负缓存
    pub(crate) fn insert(&mut self, key: u64, value: Option<V>) {
        let tick = self.next_tick();
        match value {
            Some(v) => {
                self.negative.remove(&key);
                self.positive.remove(&key);
                let bytes = (self.weight)(&v);
                if bytes <= self.budget {
                    self.make_room(bytes);
                    self.positive.insert(key, (tick, v, bytes));
                }
            }
            None => {
                self.positive.remove(&key);
                if self.negative.len() >= self.neg_max && !self.negative.contains_key(&key) {
                    evict_oldest_negative(&mut self.negative, (self.neg_max / 4).max(1));
                }
                self.negative.insert(key, tick);
            }
        }
    }
}

fn evict_oldest_negative(map: &mut HashMap<u64, u64>, count: usize) {
    let drop_n = count.max(1).min(map.len());
    let mut order: Vec<(u64, u64)> = map.iter().map(|(&k, &ts)| (ts, k)).collect();
    order.sort_unstable_by_key(|(ts, _)| *ts);
    for (_, k) in order.into_iter().take(drop_n) {
        map.remove(&k);
    }
}

/// 缓存后的本地图片文件元数据快照（避免每帧反复触发 `fs::metadata`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CachedFileMeta {
    pub(crate) is_file: bool,
    pub(crate) len: u64,
    pub(crate) modified: Option<SystemTime>,
}

/// 查询本地文件路径的短 TTL（500ms）元数据快照。
///
/// 参数:
/// - `path`: 本地文件路径
///
/// 返回:
/// - 路径可读时返回 `Some(CachedFileMeta)`，不存在或不可访问返回 `None`
pub(crate) fn cached_local_file_stat(path: &Path) -> Option<CachedFileMeta> {
    static STAT_CACHE: OnceLock<Mutex<FileStatCache>> = OnceLock::new();
    let lock = STAT_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let now = Instant::now();

    // 1. 优先命中 500ms 内的热路径缓存，直接省去系统调用
    if let Ok(guard) = lock.lock()
        && let Some((at, meta)) = guard.get(path)
        && now.duration_since(*at) < STAT_CACHE_TTL
    {
        return *meta;
    }

    // 2. 缓存过期或未命中时执行一次真实 stat，并按需清理过期条目
    let fresh = std::fs::metadata(path).ok().map(|m| CachedFileMeta {
        is_file: m.is_file(),
        len: m.len(),
        modified: m.modified().ok(),
    });
    if let Ok(mut guard) = lock.lock() {
        if guard.len() >= STAT_CACHE_MAX && !guard.contains_key(path) {
            guard.retain(|_, (at, _)| now.duration_since(*at) < STAT_CACHE_TTL);
            if guard.len() >= STAT_CACHE_MAX {
                let mut oldest: Vec<(Instant, PathBuf)> =
                    guard.iter().map(|(k, (at, _))| (*at, k.clone())).collect();
                oldest.sort_unstable_by_key(|(at, _)| *at);
                for (_, k) in oldest.into_iter().take(STAT_CACHE_MAX / 4) {
                    guard.remove(&k);
                }
            }
        }
        guard.insert(path.to_path_buf(), (now, fresh));
    }
    fresh
}

/// 基于短 TTL 元数据缓存判断本地路径是否为常规文件（用于渲染热路径防重复 `stat`）。
///
/// 参数:
/// - `path`: 本地文件路径
///
/// 返回:
/// - 存在且为常规文件时返回 `true`
pub fn cached_is_file(path: &Path) -> bool {
    cached_local_file_stat(path).is_some_and(|m| m.is_file)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 【终端图片】【容量回归】超限时淘汰冷项，替换同键不重复计费，超大单项不污染正负缓存。
    #[test]
    fn byte_budget_preserves_hot_entries_and_skips_oversized_values() {
        let mut cache = SplitPreviewCache::new(16, 8).with_budget(10, |v: &String| v.len());
        cache.insert(1, Some("1234".into()));
        cache.insert(2, Some("5678".into()));
        cache.get(1);
        cache.insert(3, Some("90123".into()));
        assert_eq!(cache.get(2), None);
        cache.insert(1, Some("abcde".into()));
        assert!(cache.get(3).is_some());
        cache.insert(1, Some("x".repeat(11)));
        assert!(cache.get(1).is_none());
        assert!(cache.get(3).is_some());
    }
    #[test]
    fn negative_insertions_never_evict_positive_entries() {
        let mut cache = SplitPreviewCache::<u32>::new(4, 8);
        for k in 1..=4u64 {
            cache.insert(k, Some(k as u32 * 10));
        }
        // 插入远超正负容量的负条目，正缓存必须完整留存
        for k in 100..200u64 {
            cache.insert(k, None);
        }
        for k in 1..=4u64 {
            assert_eq!(cache.get(k), Some(Some(k as u32 * 10)));
        }
    }

    #[test]
    fn positive_lru_preserves_hot_entries_on_eviction() {
        let mut cache = SplitPreviewCache::<u32>::new(4, 4);
        cache.insert(1, Some(10));
        cache.insert(2, Some(20));
        cache.insert(3, Some(30));
        cache.insert(4, Some(40));
        // 刷新 key=1 为热点，再写入 key=5，应优先淘汰最久未用的 key=2
        assert_eq!(cache.get(1), Some(Some(10)));
        cache.insert(5, Some(50));
        assert_eq!(cache.get(1), Some(Some(10)));
        assert_eq!(cache.get(2), None);
        assert_eq!(cache.get(5), Some(Some(50)));
    }
}
