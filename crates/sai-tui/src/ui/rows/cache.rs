//! 【渲染缓存】【有界 LRU 缓存】为 Markdown 渲染结果、思考折行、Myers Diff 与本地读取预览文件
//! 提供基于内容哈希、文件 mtime 与访问代际（LRU）的有界缓存，消除 512 条清空悬崖与每帧深拷贝。

use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::{Hash, Hasher};
use std::sync::Arc;
use std::time::SystemTime;

use crate::acp::ToolDiff;
use crate::markdown::MdRenderResult;
use crate::term_image;
use crate::{diff, linebreak, markdown, theme};

mod budget;
mod footprint;
#[cfg(test)]
mod tests;
mod user_preview;

use budget::Budget;

const USER_CACHE_BUDGET: usize = 2 * 1024 * 1024;
const USER_CACHE_MAX: usize = 2048;
const MD_CACHE_BUDGET: usize = 16 * 1024 * 1024;
const DIFF_CACHE_BUDGET: usize = 8 * 1024 * 1024;
const MD_CACHE_MAX: usize = 512;
const THOUGHT_CACHE_MAX: usize = 512;
const DIFF_CACHE_MAX: usize = 512;
const READ_FILE_CACHE_MAX: usize = 64;
const FILE_CACHE_BUDGET: usize = 8 * 1024 * 1024;
const MAX_CACHED_FILE_BYTES: u64 = 2 * 1024 * 1024;

#[derive(Hash, PartialEq, Eq, Clone)]
struct ThoughtCacheKey {
    entry_id: u64,
    width: u16,
}

struct CachedEntry<V> {
    fingerprint: u64,
    last_used: u64,
    value: V,
}

struct CachedReadFile {
    bytes: usize,
    len: u64,
    modified: Option<SystemTime>,
    last_used: u64,
    lines: Option<Arc<Vec<String>>>,
}

/// 用户与思考正文折行缓存项：保留单行文本以及软折行无损复制元信息。
#[derive(Debug, Clone)]
pub struct WrappedLine {
    pub text: String,
    pub join_previous: bool,
    pub wrap_core_width: u16,
    pub wrap_trailing_ws: linebreak::SoftWrapSpace,
}

/// 【渲染缓存】【思考预览】仅缓存当前展开范围及其上方省略的准确行数。
#[derive(Default)]
struct ThoughtWindow {
    limit: usize,
    omitted: usize,
    lines: Vec<WrappedLine>,
}

impl ThoughtWindow {
    /// 【渲染缓存】【思考预览】按 width 折行 text，返回末尾 limit 行及省略行数。
    fn new(text: &str, width: usize, limit: usize) -> Self {
        // 1. 【渲染缓存】【思考预览】滚动保留原文切片，隐藏行不分配正文与空白字符串
        let clean = crate::sanitize::sanitize_multiline_cow(text, 4);
        let mut tail = VecDeque::new();
        let mut total = 0;
        for raw_line in clean.lines() {
            linebreak::wrap_plain(raw_line, width, |line| {
                total += 1;
                if limit == 0 {
                    return;
                }
                if tail.len() == limit {
                    tail.pop_front();
                }
                tail.push_back(line);
            });
        }
        // 2. 【渲染缓存】【思考预览】只为最终显示的视觉行复制正文和软折行元信息
        let omitted = total - tail.len();
        let lines = tail
            .into_iter()
            .map(|line| {
                let (wrap_core_width, wrap_trailing_ws) = line.copy_tail();
                WrappedLine {
                    text: line.text.to_owned(),
                    join_previous: line.join_previous,
                    wrap_core_width,
                    wrap_trailing_ws,
                }
            })
            .collect();
        Self {
            limit,
            omitted,
            lines,
        }
    }
}

/// 渲染帧间复用的时间线多级有界 LRU 缓存。
pub struct MdCache {
    scope: u64,
    focus: Option<(u64, usize)>,
    source_modes: HashMap<(u64, u64), HashSet<usize>>,
    clock: u64,
    pub(super) resume: Option<super::resume::Resume>,
    entries: Budget<(u64, u64), MdRenderResult>,
    users: Budget<(u64, u64), user_preview::UserPreview>,
    thoughts: HashMap<ThoughtCacheKey, CachedEntry<ThoughtWindow>>,
    diffs: Budget<(u64, usize), diff::ComputedDiff>,
    read_files: HashMap<String, CachedReadFile>,
}

impl MdCache {
    /// 创建空的多级渲染缓存。
    pub fn new() -> Self {
        Self {
            scope: 0,
            focus: None,
            source_modes: HashMap::new(),
            clock: 0,
            resume: None,
            entries: Budget::new(MD_CACHE_MAX, MD_CACHE_BUDGET, footprint::markdown),
            users: Budget::new(
                USER_CACHE_MAX,
                USER_CACHE_BUDGET,
                user_preview::UserPreview::bytes,
            ),
            thoughts: HashMap::new(),
            diffs: Budget::new(DIFF_CACHE_MAX, DIFF_CACHE_BUDGET, footprint::diff),
            read_files: HashMap::new(),
        }
    }

    /// 【终端】【预览隔离】用当前会话 session 和子标签 worker 区分相同的消息编号。
    pub(crate) fn set_scope(&mut self, session: Option<&str>, worker: Option<&str>) {
        let mut h = DefaultHasher::new();
        (session, worker).hash(&mut h);
        let scope = h.finish();
        if self.scope != scope {
            self.scope = scope;
            self.focus = None;
        }
    }

    /// 【终端】【预览焦点】返回当前会话选中的消息编号和块编号。
    pub(crate) fn preview_focus(&self) -> Option<(u64, usize)> {
        self.focus
    }

    /// 【终端】【预览焦点】将键盘焦点移至 entry_id 对应的 block，不改变排版。
    pub(crate) fn focus_preview(&mut self, entry_id: u64, block: usize) {
        self.focus = Some((entry_id, block));
    }

    /// 【终端】【切换预览】设置消息 entry_id 中 block 的源码模式，清除该消息各宽度的旧排版。
    pub(crate) fn set_source(&mut self, entry_id: u64, block: usize, source: bool) {
        self.focus_preview(entry_id, block);
        let key = (self.scope, entry_id);
        if source {
            if self.source_modes.len() >= MD_CACHE_MAX
                && !self.source_modes.contains_key(&key)
                && let Some(old) = self
                    .source_modes
                    .keys()
                    .copied()
                    .min_by_key(|k| (k.0 == self.scope, k.1))
            {
                self.source_modes.remove(&old);
                self.entries.remove(&old);
            }
            self.source_modes.entry(key).or_default().insert(block);
        } else if let Some(modes) = self.source_modes.get_mut(&key) {
            modes.remove(&block);
            if modes.is_empty() {
                self.source_modes.remove(&key);
            }
        }
        self.entries.remove(&key);
    }

    /// 【渲染缓存】【正文遍历】无参数，标记 Markdown 和差异缓存的新一帧起点，无返回值。
    pub(super) fn begin_frame(&mut self) {
        self.users.begin_frame();
        self.entries.begin_frame();
        self.diffs.begin_frame();
    }

    fn next_tick(&mut self) -> u64 {
        self.clock = self.clock.wrapping_add(1);
        self.clock
    }

    /// 读取并缓存本地文件按行切分结果，结合文件大小与 `mtime` 校验自动感知外部修改。
    ///
    /// 参数:
    /// - `path`: 本地文件路径
    ///
    /// 返回:
    /// - 文件可读且不超过 2MB 时返回按行切分的共享切片
    pub(super) fn read_local_file(&mut self, path: &str) -> Option<Arc<Vec<String>>> {
        let meta = std::fs::metadata(path).ok()?;
        if !meta.is_file() || meta.len() > MAX_CACHED_FILE_BYTES {
            return None;
        }
        let len = meta.len();
        let modified = meta.modified().ok();
        let tick = self.next_tick();

        // 1. 命中且文件大小与修改时间均一致时直接复用，避免重读磁盘
        if let Some(cached) = self.read_files.get_mut(path)
            && cached.len == len
            && cached.modified == modified
        {
            cached.last_used = tick;
            return cached.lines.clone();
        }

        // 2. 【渲染缓存】【限制文件预览】分行后的字符串表也计入预算，单项超限时只供本次使用
        self.read_files.remove(path);
        let loaded = std::fs::read_to_string(path).ok().map(|content| {
            let norm = crate::sanitize::normalize_line_endings(&content);
            Arc::new(norm.lines().map(String::from).collect::<Vec<_>>())
        });
        let bytes = loaded.as_ref().map_or(0, |lines| {
            lines.capacity() * std::mem::size_of::<String>()
                + lines.iter().map(String::capacity).sum::<usize>()
        });
        if bytes > FILE_CACHE_BUDGET {
            return loaded;
        }
        if self.read_files.len() >= READ_FILE_CACHE_MAX {
            evict_oldest_files(&mut self.read_files, READ_FILE_CACHE_MAX / 4);
        }
        let mut used = self
            .read_files
            .values()
            .map(|entry| entry.bytes)
            .sum::<usize>();
        while used + bytes > FILE_CACHE_BUDGET {
            let Some(key) = self
                .read_files
                .iter()
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            if let Some(entry) = self.read_files.remove(&key) {
                used -= entry.bytes;
            }
        }
        self.read_files.insert(
            path.to_owned(),
            CachedReadFile {
                len,
                modified,
                bytes,
                last_used: tick,
                lines: loaded.clone(),
            },
        );
        loaded
    }

    /// 渲染或命中缓存的 Markdown 行集合（内容哈希校验 + LRU 淘汰，流式增长原地覆盖）。
    ///
    /// 参数:
    /// - `entry_id`: 对话条目唯一 ID
    /// - `text`: Markdown 源码
    /// - `width`: 渲染宽度
    ///
    /// 返回:
    /// - 可由段间距判断和正文绘制共享的 `MdRenderResult`，单项超限时仅供本次绘制使用
    pub fn render(&mut self, entry_id: u64, text: &str, width: u16) -> Arc<MdRenderResult> {
        let key = (self.scope, entry_id);
        let fingerprint = markdown_fingerprint(text, width, theme::revision());
        self.entries.get_or_build(key, fingerprint, || {
            let empty = HashSet::new();
            let modes = self.source_modes.get(&key).unwrap_or(&empty);
            markdown::preview::render(text, width, modes)
        })
    }

    /// 缓存思考文本按宽度的折行结果，避免每帧重跑历史思考的字素切分与折行。
    ///
    /// 参数:
    /// - `entry_id`: 思考条目 ID
    /// - `trimmed`: 去除首尾空白后的思考文本
    /// - `inner_w`: 可用列宽
    /// - `limit`: 最多显示的末尾行数
    ///
    /// 返回:
    /// - 省略行数和当前显示的折行切片
    pub fn wrap_thought(
        &mut self,
        entry_id: u64,
        trimmed: &str,
        inner_w: usize,
        limit: usize,
    ) -> (usize, &[WrappedLine]) {
        let key = ThoughtCacheKey {
            entry_id,
            width: u16::try_from(inner_w).unwrap_or(u16::MAX),
        };
        if self.thoughts.len() >= THOUGHT_CACHE_MAX && !self.thoughts.contains_key(&key) {
            evict_oldest_entries(&mut self.thoughts, THOUGHT_CACHE_MAX / 4);
        }
        let fp = content_fingerprint(trimmed.as_bytes());
        let tick = self.next_tick();
        let slot = self.thoughts.entry(key).or_insert_with(|| CachedEntry {
            fingerprint: u64::MAX,
            last_used: tick,
            value: ThoughtWindow::default(),
        });
        slot.last_used = tick;
        if slot.fingerprint != fp || slot.value.limit != limit {
            slot.value = ThoughtWindow::new(trimmed, inner_w, limit);
            slot.fingerprint = fp;
        }
        (slot.value.omitted, &slot.value.lines)
    }

    /// 缓存工具调用的 Myers Diff 计算结果并以 `Arc` 零拷贝共享。
    ///
    /// 参数:
    /// - `entry_id`: 工具条目 ID
    /// - `diff_idx`: 条目内第几个文件 diff
    /// - `td`: 原始新旧文本
    ///
    /// 返回:
    /// - 共享引用 `Arc<diff::ComputedDiff>`
    pub fn compute_diff(
        &mut self,
        entry_id: u64,
        diff_idx: usize,
        td: &ToolDiff,
    ) -> Arc<diff::ComputedDiff> {
        let key = (entry_id, diff_idx);
        let fp = diff_fingerprint(&td.old_text, &td.new_text);
        self.diffs
            .get_or_build(key, fp, || diff::compute(&td.old_text, &td.new_text))
    }
}

/// 【渲染缓存】【排版版本】按 text、width、revision 和终端图像参数返回指纹，同一消息只保留一份排版。
fn markdown_fingerprint(text: &str, width: u16, revision: u64) -> u64 {
    let mut h = DefaultHasher::new();
    (
        width,
        revision,
        term_image::detect_protocol(),
        term_image::probe::cell_pixel_size(),
        text,
    )
        .hash(&mut h);
    h.finish()
}

fn content_fingerprint(bytes: &[u8]) -> u64 {
    let mut h = DefaultHasher::new();
    bytes.len().hash(&mut h);
    bytes.hash(&mut h);
    h.finish()
}

fn diff_fingerprint(old: &str, new: &str) -> u64 {
    let mut h = DefaultHasher::new();
    old.len().hash(&mut h);
    old.hash(&mut h);
    0xffu8.hash(&mut h);
    new.len().hash(&mut h);
    new.hash(&mut h);
    h.finish()
}

fn evict_oldest_entries<K, V>(map: &mut HashMap<K, CachedEntry<V>>, count: usize)
where
    K: Eq + Hash + Clone,
{
    let drop_n = count.max(1).min(map.len());
    let mut order: Vec<(u64, K)> = map.iter().map(|(k, v)| (v.last_used, k.clone())).collect();
    order.sort_unstable_by_key(|(ts, _)| *ts);
    for (_, k) in order.into_iter().take(drop_n) {
        map.remove(&k);
    }
}

fn evict_oldest_files(map: &mut HashMap<String, CachedReadFile>, count: usize) {
    let drop_n = count.max(1).min(map.len());
    let mut order: Vec<(u64, String)> = map.iter().map(|(k, v)| (v.last_used, k.clone())).collect();
    order.sort_unstable_by_key(|(ts, _)| *ts);
    for (_, k) in order.into_iter().take(drop_n) {
        map.remove(&k);
    }
}
