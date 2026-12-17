//! 【侧边栏】【Git 工作区改动非阻塞识别与缓存】
//! 使用 `git --no-optional-locks status --porcelain=v1 -z` 与 `git diff --numstat -z HEAD`
//! 精准识别工作区全部新增、修改、删除、重命名与未跟踪文件及其净增删行数，全程通过
//! `tokio::task::spawn_blocking` 后台执行，零阻塞主渲染线程；在 Git 仓库内以 Git 为唯一
//! 真实来源（提交或还原后即时清空），并与对话内 `ToolDiff` 交联保留点击跳转展开 Diff 能力。

use std::collections::HashMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime};

use tokio::sync::mpsc;

use crate::transcript::{FileChangeKind, FileChangeSummary};

use super::App;

/// 单次 Git 扫描最多保留的改动文件数，防止极端未忽略产物目录拖垮侧栏。
const MAX_GIT_CHANGE_FILES: usize = 200;
/// 最多为前多少个未跟踪文本文件逐个统计行数。
const MAX_UNTRACKED_COUNT_FILES: usize = 64;
/// 单个未跟踪文件读取行数统计时的最大字节上限（256 KB）。
const MAX_UNTRACKED_READ_BYTES: usize = 256 * 1024;
/// 空闲时侧栏 Git 改动的自动后台刷新间隔（捕获外部编辑器保存或手工 `git commit`）。
const GIT_POLL_INTERVAL: Duration = Duration::from_secs(3);
/// 工具结束或回合完成后的防抖最小间隔，避免连续快速工具调用触发风暴。
const GIT_EVENT_DEBOUNCE: Duration = Duration::from_millis(250);

/// 单个 Git 工作区改动文件的原始探测结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitFileChange {
    /// 相对 Git 仓库根目录的归一化路径（`/` 分隔）
    pub rel_path: String,
    /// 净新增行数
    pub added: usize,
    /// 净删除行数
    pub removed: usize,
    /// 变更性质（新增 / 修改 / 删除）
    pub kind: FileChangeKind,
}

/// 一次工作区 Git 改动探测结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitChangesResult {
    /// 当前目录位于有效 Git 仓库中（`files` 为空表示工作区干净）
    Repo {
        /// 归一化后的 Git 仓库根目录路径（`/` 分隔，无尾斜杠）
        repo_root: String,
        /// 按最近修改时间倒序排列的改动文件清单
        files: Vec<GitFileChange>,
    },
    /// 当前目录不在 Git 仓库内（或系统未安装 `git`）
    NotRepo,
}

/// 后台 Git 探测线程回传给 TUI 主循环的事件。
#[derive(Debug)]
pub struct GitChangesEvent {
    /// 发起本次扫描时的工作区目录
    pub cwd: String,
    /// 扫描代际号（切换目录时递增，淘汰迟到批次）
    pub generation: u64,
    /// 本次 Git 探测快照
    pub result: GitChangesResult,
}

/// 挂在 [`App`] 上的非阻塞 Git 改动探测与缓存状态。
#[derive(Default)]
pub struct GitChangesAsyncState {
    tx: Option<mpsc::UnboundedSender<GitChangesEvent>>,
    in_flight: bool,
    generation: u64,
    cached_cwd: String,
    last_scanned_at: Option<Instant>,
    pending_refresh: bool,
    result: Option<GitChangesResult>,
}

impl GitChangesAsyncState {
    /// 判断是否已挂载主循环异步事件通道。
    pub fn has_async_channel(&self) -> bool {
        self.tx.is_some()
    }
}

/// 【Git 改动】【在后台执行完整工作区探测】采集 `status -z`、`diff --numstat -z` 与未跟踪文件行数。
///
/// 参数:
/// - `cwd`: 当前工作目录
///
/// 返回:
/// - 若处于 Git 仓库则返回 `GitChangesResult::Repo`，否则返回 `GitChangesResult::NotRepo`
pub fn scan_git_changes_blocking(cwd: &Path) -> GitChangesResult {
    if !cwd.is_dir() {
        return GitChangesResult::NotRepo;
    }

    // 1. 解析 Git 仓库根目录（同时判定是否处于有效仓库）
    let Some(root_out) = run_git_bytes(cwd, &["rev-parse", "--show-toplevel"]) else {
        return GitChangesResult::NotRepo;
    };
    let root_raw = String::from_utf8_lossy(&root_out).trim().to_string();
    if root_raw.is_empty() {
        return GitChangesResult::NotRepo;
    }
    let repo_root_path = PathBuf::from(&root_raw);
    let repo_root_norm = normalize_slash(&root_raw);

    // 2. 拉取 porcelain v1 -z 列表（兼容 CJK/空格路径，--no-optional-locks 避免索引锁冲突）
    let Some(status_out) = run_git_bytes(
        &repo_root_path,
        &["status", "--porcelain=v1", "-z", "--untracked-files=all"],
    ) else {
        return GitChangesResult::NotRepo;
    };
    let status_entries = parse_porcelain_z(&status_out);
    if status_entries.is_empty() {
        return GitChangesResult::Repo {
            repo_root: repo_root_norm,
            files: Vec::new(),
        };
    }

    // 3. 拉取 HEAD 到工作区的净增删行数；无 HEAD（初始空仓）时回退 cached + worktree diff
    let numstats = collect_numstat_map(&repo_root_path);

    // 4. 合并状态分类、行统计与磁盘修改时间，按最近修改倒序排列
    let mut untracked_counted = 0usize;
    let mut rows: Vec<(Option<SystemTime>, GitFileChange)> =
        Vec::with_capacity(status_entries.len().min(MAX_GIT_CHANGE_FILES));

    for (xy, rel_path) in status_entries.into_iter().take(MAX_GIT_CHANGE_FILES) {
        let kind = classify_porcelain_xy(xy);
        let abs_path = repo_root_path.join(&rel_path);
        let mtime = fs::metadata(&abs_path).and_then(|m| m.modified()).ok();
        let (added, removed) = if let Some(&counts) = numstats.get(&rel_path) {
            counts
        } else if kind == FileChangeKind::Added && untracked_counted < MAX_UNTRACKED_COUNT_FILES {
            untracked_counted += 1;
            (count_text_file_lines(&abs_path), 0)
        } else {
            (0, 0)
        };
        rows.push((
            mtime,
            GitFileChange {
                rel_path,
                added,
                removed,
                kind,
            },
        ));
    }

    rows.sort_by(|(ma, fa), (mb, fb)| mb.cmp(ma).then_with(|| fa.rel_path.cmp(&fb.rel_path)));

    GitChangesResult::Repo {
        repo_root: repo_root_norm,
        files: rows.into_iter().map(|(_, f)| f).collect(),
    }
}

/// 执行带 `--no-optional-locks` 的只读 `git` 子进程并捕获标准输出字节。
fn run_git_bytes(cwd: &Path, args: &[&str]) -> Option<Vec<u8>> {
    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(cwd)
        .arg("--no-optional-locks")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let output = cmd.output().ok()?;
    output.status.success().then_some(output.stdout)
}

/// 采集工作区相对 `HEAD` 的净增删行统计表（初始空仓回退暂存区 + 工作区合并）。
fn collect_numstat_map(repo_root: &Path) -> HashMap<String, (usize, usize)> {
    if let Some(out) = run_git_bytes(repo_root, &["diff", "--numstat", "-z", "HEAD"]) {
        return parse_numstat_z(&out);
    }
    let mut merged: HashMap<String, (usize, usize)> = HashMap::new();
    for args in [
        &["diff", "--cached", "--numstat", "-z"][..],
        &["diff", "--numstat", "-z"][..],
    ] {
        if let Some(out) = run_git_bytes(repo_root, args) {
            for (path, (add, del)) in parse_numstat_z(&out) {
                let entry = merged.entry(path).or_insert((0, 0));
                entry.0 = entry.0.saturating_add(add);
                entry.1 = entry.1.saturating_add(del);
            }
        }
    }
    merged
}

/// 解析 `git status --porcelain=v1 -z` 的 NUL 分隔输出（重命名/复制跳过第二段原路径）。
///
/// 参数:
/// - `raw`: `git status --porcelain=v1 -z` 原始字节流
///
/// 返回:
/// - `(状态双字节 XY, 归一化相对路径)` 列表
pub(crate) fn parse_porcelain_z(raw: &[u8]) -> Vec<([u8; 2], String)> {
    let mut out = Vec::new();
    let mut iter = raw.split(|&b| b == 0);
    while let Some(rec) = iter.next() {
        if rec.len() < 4 || rec[2] != b' ' {
            continue;
        }
        let xy = [rec[0], rec[1]];
        // 跳过忽略条目 `!!`
        if xy == *b"!!" {
            continue;
        }
        let path = normalize_slash(&String::from_utf8_lossy(&rec[3..]));
        // porcelain v1 -z 中重命名/复制记录紧随一条 NUL 分隔的原路径，必须消耗避免错位
        if matches!(xy[0], b'R' | b'C') || matches!(xy[1], b'R' | b'C') {
            let _ = iter.next();
        }
        if !path.is_empty() {
            out.push((xy, path));
        }
    }
    out
}

/// 解析 `git diff --numstat -z` 输出，正确处理普通路径与重命名双 NUL 路径记录。
///
/// 参数:
/// - `raw`: `git diff --numstat -z` 原始字节流
///
/// 返回:
/// - `相对路径 -> (新增行数, 删除行数)` 映射表
pub(crate) fn parse_numstat_z(raw: &[u8]) -> HashMap<String, (usize, usize)> {
    let mut map = HashMap::new();
    let mut iter = raw.split(|&b| b == 0);
    while let Some(rec) = iter.next() {
        if rec.is_empty() {
            continue;
        }
        let line = String::from_utf8_lossy(rec);
        let mut parts = line.splitn(3, '\t');
        let Some(add_s) = parts.next() else { continue };
        let Some(del_s) = parts.next() else { continue };
        let Some(path_part) = parts.next() else {
            continue;
        };
        let added = add_s.trim().parse::<usize>().unwrap_or(0);
        let removed = del_s.trim().parse::<usize>().unwrap_or(0);

        let target_path = if path_part.is_empty() {
            // 重命名记录格式：`<add>\t<del>\t\0<old_path>\0<new_path>\0`
            let _old = iter.next();
            let Some(new_raw) = iter.next() else { break };
            normalize_slash(&String::from_utf8_lossy(new_raw))
        } else {
            normalize_slash(path_part)
        };
        if !target_path.is_empty() {
            map.insert(target_path, (added, removed));
        }
    }
    map
}

/// 将 porcelain v1 状态双字节 `XY` 归类为 `Added` / `Modified` / `Deleted`。
fn classify_porcelain_xy(xy: [u8; 2]) -> FileChangeKind {
    match (xy[0], xy[1]) {
        (b'?', b'?') | (b'A', b' ') | (b' ', b'A') | (b'A', b'M') | (b'A', b'A') => {
            FileChangeKind::Added
        }
        (_, b'D') | (b'D', b' ') => FileChangeKind::Deleted,
        _ => FileChangeKind::Modified,
    }
}

/// 有界统计单个未跟踪文本文件的行数（自动跳过二进制文件与超大文件截断）。
fn count_text_file_lines(path: &Path) -> usize {
    let Ok(mut file) = fs::File::open(path) else {
        return 0;
    };
    let mut buf = Vec::with_capacity(8192);
    if file
        .by_ref()
        .take(MAX_UNTRACKED_READ_BYTES as u64)
        .read_to_end(&mut buf)
        .is_err()
        || buf.is_empty()
    {
        return 0;
    }
    // 首 8KB 含 NUL 字节视为二进制文件，不计入文本行数
    if buf[..buf.len().min(8192)].contains(&0) {
        return 0;
    }
    let newlines = buf.iter().filter(|&&b| b == b'\n').count();
    if *buf.last().unwrap_or(&b'\n') == b'\n' {
        newlines
    } else {
        newlines + 1
    }
}

fn normalize_slash(raw: &str) -> String {
    let s = raw.trim().replace('\\', "/");
    let stripped = s.strip_prefix("./").unwrap_or(&s);
    stripped.trim_end_matches('/').to_string()
}

impl App {
    /// 返回当前工作目录的 Git 分支名（按目录缓存 2 秒，零子进程开销）。
    pub(super) fn current_git_branch(&mut self) -> Option<String> {
        let now = Instant::now();
        if let Some((cached_cwd, at, branch)) = &self.git_branch_cache
            && cached_cwd == &self.cwd
            && now.duration_since(*at) < Duration::from_secs(2)
        {
            return branch.clone();
        }
        let detected = crate::paths::git_branch_in(Path::new(&self.cwd));
        self.git_branch_cache = Some((self.cwd.clone(), now, detected.clone()));
        detected
    }

    /// 挂载 TUI 主循环的 Git 改动异步事件发送端，并立即触发首次后台扫描。
    ///
    /// 参数:
    /// - `tx`: 指向主循环 `tokio::select!` 的无界事件发送端
    pub fn attach_git_changes_tx(&mut self, tx: mpsc::UnboundedSender<GitChangesEvent>) {
        self.git_changes.tx = Some(tx);
        self.request_git_changes_refresh(true);
    }

    /// 请求刷新当前工作区的 Git 改动快照（若正在扫描则置位 `pending_refresh` 结束后自动补扫）。
    ///
    /// 参数:
    /// - `force`: 为 `true` 时忽略防抖间隔立即触发；为 `false` 时遵循最小间隔防抖
    pub fn request_git_changes_refresh(&mut self, force: bool) {
        let cwd = self.cwd.clone();
        if cwd.trim().is_empty() {
            return;
        }
        if self.git_changes.cached_cwd != cwd {
            self.git_changes.cached_cwd = cwd.clone();
            self.git_changes.generation = self.git_changes.generation.wrapping_add(1);
            self.git_changes.result = None;
            self.git_changes.last_scanned_at = None;
            self.git_changes.in_flight = false;
            self.git_changes.pending_refresh = false;
        }
        let Some(tx) = self.git_changes.tx.clone() else {
            return;
        };
        if self.git_changes.in_flight {
            self.git_changes.pending_refresh = true;
            return;
        }
        if !force
            && let Some(at) = self.git_changes.last_scanned_at
            && at.elapsed() < GIT_EVENT_DEBOUNCE
        {
            self.git_changes.pending_refresh = true;
            return;
        }

        self.git_changes.in_flight = true;
        self.git_changes.pending_refresh = false;
        let generation = self.git_changes.generation;
        let task = move || {
            let result = scan_git_changes_blocking(Path::new(&cwd));
            let _ = tx.send(GitChangesEvent {
                cwd,
                generation,
                result,
            });
        };
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn_blocking(task);
        } else {
            let _ = std::thread::Builder::new()
                .name("sai-git-changes".into())
                .spawn(task);
        }
    }

    /// 同步刷新当前工作区的 Git 改动缓存（主要供离线测试或无事件通道场景使用）。
    #[cfg(test)]
    pub fn refresh_git_changes_sync(&mut self) {
        let cwd = self.cwd.clone();
        self.git_changes.cached_cwd = cwd.clone();
        self.git_changes.result = Some(scan_git_changes_blocking(Path::new(&cwd)));
        self.git_changes.last_scanned_at = Some(Instant::now());
    }

    /// 合入后台 Git 扫描回传快照；仅当结果确实变化时返回 `true` 触发重绘。
    ///
    /// 参数:
    /// - `ev`: 后台 Git 探测线程回传的事件
    ///
    /// 返回:
    /// - 侧栏展示数据发生变化时返回 `true`
    pub fn handle_git_changes_event(&mut self, ev: GitChangesEvent) -> bool {
        if ev.cwd != self.cwd || ev.generation != self.git_changes.generation {
            return false;
        }
        self.git_changes.in_flight = false;
        self.git_changes.last_scanned_at = Some(Instant::now());
        let changed = self.git_changes.result.as_ref() != Some(&ev.result);
        self.git_changes.result = Some(ev.result);
        if self.git_changes.pending_refresh {
            self.git_changes.pending_refresh = false;
            self.request_git_changes_refresh(false);
        }
        changed
    }

    /// 计算下一次 Git 侧栏自动轮询定时器延时（非 Git 仓库或侧栏关闭时返回 `None` 保持零唤醒）。
    pub(super) fn next_git_changes_timer_delay(&self) -> Option<Duration> {
        if !self.show_sidebar || !self.git_changes.has_async_channel() || self.git_changes.in_flight
        {
            return None;
        }
        if self.git_changes.pending_refresh {
            let elapsed = self
                .git_changes
                .last_scanned_at
                .map_or(GIT_EVENT_DEBOUNCE, |t| t.elapsed());
            return Some(GIT_EVENT_DEBOUNCE.saturating_sub(elapsed));
        }
        if matches!(self.git_changes.result, Some(GitChangesResult::Repo { .. })) {
            let elapsed = self
                .git_changes
                .last_scanned_at
                .map_or(GIT_POLL_INTERVAL, |t| t.elapsed());
            return Some(GIT_POLL_INTERVAL.saturating_sub(elapsed));
        }
        None
    }

    /// 在主循环定时节拍中触发到期的后台 Git 改动刷新（不会直接重绘，待后台回传变化时再重绘）。
    pub(super) fn tick_git_changes_timer(&mut self) {
        if !self.show_sidebar || !self.git_changes.has_async_channel() || self.git_changes.in_flight
        {
            return;
        }
        if self.git_changes.cached_cwd != self.cwd {
            self.request_git_changes_refresh(true);
            return;
        }
        if self.git_changes.pending_refresh
            && self
                .git_changes
                .last_scanned_at
                .is_none_or(|t| t.elapsed() >= GIT_EVENT_DEBOUNCE)
        {
            self.request_git_changes_refresh(true);
            return;
        }
        if matches!(self.git_changes.result, Some(GitChangesResult::Repo { .. }))
            && self
                .git_changes
                .last_scanned_at
                .is_none_or(|t| t.elapsed() >= GIT_POLL_INTERVAL)
        {
            self.request_git_changes_refresh(true);
        }
    }

    /// 【侧边栏】【解析当前生效改动清单】
    /// - 处于 Git 仓库时：以 Git 工作区真实变动为权威列表，并与对话内 `ToolDiff` 交联填充 `latest_entry_id`；
    /// - 非 Git 目录时：平滑回退至当前会话 `transcript.file_changes()`。
    ///
    /// 返回:
    /// - 供侧栏「改动」面板渲染的 [`FileChangeSummary`] 列表
    pub(super) fn resolve_sidebar_changes(&mut self) -> Vec<FileChangeSummary> {
        let cwd_changed = self.git_changes.cached_cwd != self.cwd;
        if self.git_changes.has_async_channel() {
            if cwd_changed || (self.git_changes.result.is_none() && !self.git_changes.in_flight) {
                self.request_git_changes_refresh(true);
            }
        } else if cwd_changed || self.git_changes.result.is_none() {
            // 无异步通道（单测模式）：仅在真实存在 `.git` 时执行一次同步探测，非 Git 路径零子进程开销
            self.git_changes.cached_cwd = self.cwd.clone();
            let probed = if crate::paths::git_branch_in(Path::new(&self.cwd)).is_some() {
                scan_git_changes_blocking(Path::new(&self.cwd))
            } else {
                GitChangesResult::NotRepo
            };
            self.git_changes.result = Some(probed);
            self.git_changes.last_scanned_at = Some(Instant::now());
        }

        match &self.git_changes.result {
            Some(GitChangesResult::Repo { repo_root, files }) => {
                let transcript_changes = self.transcript.file_changes();
                files
                    .iter()
                    .map(|gf| {
                        let linked = find_matching_transcript_change(
                            transcript_changes,
                            repo_root,
                            &self.cwd,
                            &gf.rel_path,
                        );
                        FileChangeSummary {
                            path: gf.rel_path.clone(),
                            norm_key: gf.rel_path.clone(),
                            added: gf.added,
                            removed: gf.removed,
                            kind: gf.kind,
                            latest_entry_id: linked.map_or(0, |c| c.latest_entry_id),
                            edit_count: linked.map_or(0, |c| c.edit_count),
                        }
                    })
                    .collect()
            }
            Some(GitChangesResult::NotRepo) | None => self.transcript.file_changes().to_vec(),
        }
    }
}

/// 将路径归一化为跨平台比较键（去除 `\\?\` / `//?/` 前缀、统一 `/`、Windows/盘符路径转小写）。
///
/// 参数:
/// - `raw`: 原始路径字符串
///
/// 返回:
/// - 归一化后的比较键
fn compare_path_key(raw: &str) -> String {
    let mut s = raw.trim();
    if let Some(rest) = s.strip_prefix(r"\\?\").or_else(|| s.strip_prefix("//?/")) {
        s = rest;
    }
    let norm = normalize_slash(s);
    let is_win_drive =
        norm.len() >= 2 && norm.as_bytes()[0].is_ascii_alphabetic() && norm.as_bytes()[1] == b':';
    if cfg!(windows) || is_win_drive {
        norm.to_ascii_lowercase()
    } else {
        norm
    }
}

/// 判断两个路径键是否指向同一目标（兼容 Windows 盘符大小写、分隔符与长路径前缀）。
fn path_key_eq(a: &str, b: &str) -> bool {
    let ka = compare_path_key(a);
    let kb = compare_path_key(b);
    !ka.is_empty() && ka == kb
}

/// 将 Git 相对路径与对话内 `ToolDiff` 汇总记录做路径交联，以便点击改动文件时可精准跳回 Diff。
///
/// 参数:
/// - `transcript_changes`: 对话时间线汇总的受改动文件列表
/// - `repo_root`: `git rev-parse --show-toplevel` 返回的仓库根目录
/// - `cwd`: 当前会话工作目录
/// - `rel_path`: 相对仓库根目录的归一化路径
///
/// 返回:
/// - 命中的会话改动记录引用
fn find_matching_transcript_change<'a>(
    transcript_changes: &'a [FileChangeSummary],
    repo_root: &str,
    cwd: &str,
    rel_path: &str,
) -> Option<&'a FileChangeSummary> {
    // 1. 先按快速路径键匹配（覆盖相对路径、仓库根拼接、cwd 拼接及大小写/前缀差异）
    let full_from_root = format!("{repo_root}/{rel_path}");
    let norm_cwd = normalize_slash(cwd);
    let full_from_cwd = if norm_cwd.is_empty() {
        String::new()
    } else {
        format!("{norm_cwd}/{rel_path}")
    };
    let root_key = compare_path_key(&full_from_root);
    let cwd_key = compare_path_key(&norm_cwd);
    let cwd_rel = if !cwd_key.is_empty() {
        root_key
            .strip_prefix(&cwd_key)
            .and_then(|s| s.strip_prefix('/'))
    } else {
        None
    };

    if let Some(hit) = transcript_changes.iter().find(|tc| {
        path_key_eq(&tc.norm_key, rel_path)
            || path_key_eq(&tc.norm_key, &full_from_root)
            || (!full_from_cwd.is_empty() && path_key_eq(&tc.norm_key, &full_from_cwd))
            || cwd_rel.is_some_and(|cr| path_key_eq(&tc.norm_key, cr))
    }) {
        return Some(hit);
    }

    // 2. 兜底按真实磁盘规范路径比对（覆盖 Windows 8.3 短路径如 RUNNER~1 与符号链接别名）
    let target_canon = fs::canonicalize(Path::new(repo_root).join(rel_path)).ok()?;
    transcript_changes.iter().find(|tc| {
        let p = Path::new(&tc.path);
        let candidate = if p.is_absolute() {
            p.to_path_buf()
        } else {
            Path::new(cwd).join(p)
        };
        fs::canonicalize(candidate).is_ok_and(|c| c == target_canon)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_porcelain_z_and_numstat_z_including_renames_cjk_and_binary() {
        let porcelain = b" M src/main.rs\0?? \xE4\xB8\xAD\xE6\x96\x87 file.rs\0R  src/new_name.rs\0src/old_name.rs\0D  obsolete.rs\0!! ignored.log\0";
        let items = parse_porcelain_z(porcelain);
        assert_eq!(items.len(), 4);
        assert_eq!(items[0], (*b" M", "src/main.rs".into()));
        assert_eq!(items[1], (*b"??", "中文 file.rs".into()));
        assert_eq!(items[2], (*b"R ", "src/new_name.rs".into()));
        assert_eq!(items[3], (*b"D ", "obsolete.rs".into()));

        let numstat = [
            b"12\t3\tsrc/main.rs\0".as_slice(),
            b"5\t2\t\0src/old_name.rs\0src/new_name.rs\0-\t-\tlogo.png\0".as_slice(),
            b"0\t7\tobsolete.rs\0".as_slice(),
        ]
        .concat();
        let stats = parse_numstat_z(&numstat);
        assert_eq!(stats.get("src/main.rs"), Some(&(12, 3)));
        assert_eq!(stats.get("src/new_name.rs"), Some(&(5, 2)));
        assert_eq!(stats.get("logo.png"), Some(&(0, 0)));
        assert_eq!(stats.get("obsolete.rs"), Some(&(0, 7)));
    }

    #[test]
    fn matches_windows_short_path_drive_case_and_extended_prefix_variants() {
        let summaries = vec![FileChangeSummary {
            path: r"C:\Users\RUNNER~1\AppData\Local\Temp\repo\src\lib.rs".into(),
            norm_key: "C:/Users/RUNNER~1/AppData/Local/Temp/repo/src/lib.rs".into(),
            added: 2,
            removed: 1,
            kind: FileChangeKind::Modified,
            latest_entry_id: 42,
            edit_count: 1,
        }];
        let matched = find_matching_transcript_change(
            &summaries,
            "C:/Users/runneradmin/AppData/Local/Temp/repo",
            r"\\?\c:\Users\RUNNER~1\AppData\Local\Temp\repo",
            "src/lib.rs",
        );
        assert_eq!(matched.map(|m| m.latest_entry_id), Some(42));
    }
}
