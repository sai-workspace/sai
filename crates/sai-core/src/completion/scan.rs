//! Skills 目录扫描（`SKILL.md` frontmatter 解析）、工作区文件遍历与模糊匹配打分。

use std::collections::{HashSet, VecDeque};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use super::builtin_skills::builtin_skill_entries;
use super::{SkillEntry, SkillSource};

const MAX_INDEXED_FILES: usize = 4000;
const MAX_SCAN_DEPTH: usize = 8;
/// 单次后台扫描最多访问目录数上限，防止巨型仓/挂载盘无限遍历。
const MAX_SCANNED_DIRS: usize = 3000;
/// 单个平铺目录最多读取并排序的条目数上限，避免十万级单层目录拖死遍历。
const MAX_ENTRIES_PER_DIR: usize = 2000;
/// 单次后台扫描最长墙钟耗时上限。
const MAX_SCAN_DURATION: Duration = Duration::from_millis(2500);
/// 渐进首包提前推送阈值（达到文件数或耗时即刻推送首批候选，让 `@` 几乎瞬时出结果）。
const EARLY_BATCH_FILES: usize = 200;
const EARLY_BATCH_DELAY: Duration = Duration::from_millis(120);

/// 常见构建产物、包管理与巨型非源码目录黑名单，避免遍历耗时目录。
const IGNORED_DIRS: &[&str] = &[
    ".git",
    ".hg",
    ".svn",
    ".repo",
    "target",
    "node_modules",
    "dist",
    "build",
    "out",
    ".next",
    ".nuxt",
    ".venv",
    "venv",
    "__pycache__",
    ".pytest_cache",
    ".mypy_cache",
    ".idea",
    ".vscode",
    ".cache",
    ".gradle",
    ".cargo",
    "bazel-bin",
    "bazel-out",
    "bazel-testlogs",
    "buck-out",
    ".buck-out",
    "cmake-build-debug",
    "cmake-build-release",
    "DerivedData",
    "Pods",
    "coverage",
    ".tox",
    ".terraform",
    "zig-out",
    ".zig-cache",
];

/// 扫描跨 Agent 通用 Skills 目录（默认含 `agy` 内置目录），解析 `SKILL.md` frontmatter。
#[allow(dead_code)]
pub fn discover_skills(cwd: &str) -> Vec<SkillEntry> {
    discover_skills_with_options(cwd, true)
}

/// 扫描内置内核可用的 Skills 目录（不包含 `~/.gemini/antigravity-cli/builtin/skills`）。
///
/// 参数:
/// - `cwd`: 当前工作区目录
///
/// 返回:
/// - 发现的 `SkillEntry` 列表
pub fn discover_kernel_skills(cwd: &str) -> Vec<SkillEntry> {
    discover_skills_with_options(cwd, false)
}

/// 按选项发现全部技能：先注入 `sai` 内置技能（防外部同名覆盖），再扫描项目级与用户级外部目录。
///
/// 参数:
/// - `cwd`: 当前工作区目录
/// - `include_agy_builtin`: 为 `true` 时额外包含 `~/.gemini/antigravity-cli/builtin/skills`
///
/// 返回:
/// - 去重后的 `SkillEntry` 列表（`SaiBuiltin` 位于前部并带有独立 `SkillSource` 标记）
pub fn discover_skills_with_options(cwd: &str, include_agy_builtin: bool) -> Vec<SkillEntry> {
    // 1. 先登记全部 sai 内置技能，防止外部磁盘目录同名技能劫持或覆盖内置技能
    let mut out = builtin_skill_entries();
    let mut seen: HashSet<String> = out
        .iter()
        .map(|s| s.name.to_ascii_lowercase())
        .collect();

    // 2. 按优先级扫描外部工作区、用户全局及可选 agy 内置目录
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    let roots = tagged_skill_search_roots(Path::new(cwd), home.as_deref(), include_agy_builtin);
    for (root, source) in &roots {
        collect_skills_from_dir(root, *source, &mut seen, &mut out);
    }
    out
}

pub(super) fn tagged_skill_search_roots(
    cwd_path: &Path,
    home: Option<&Path>,
    include_agy_builtin: bool,
) -> Vec<(PathBuf, SkillSource)> {
    let mut roots: Vec<(PathBuf, SkillSource)> = Vec::new();
    for rel in [".agents/skills", ".claude/skills", ".gemini/skills"] {
        roots.push((cwd_path.join(rel), SkillSource::Workspace));
    }
    if let Some(home) = home {
        for rel in [".agents/skills", ".claude/skills", ".gemini/skills"] {
            roots.push((home.join(rel), SkillSource::User));
        }
        if include_agy_builtin {
            roots.push((
                home.join(".gemini/antigravity-cli/builtin/skills"),
                SkillSource::AgyBuiltin,
            ));
        }
    }
    roots
}

#[cfg(test)]
pub(super) fn skill_search_roots(
    cwd_path: &Path,
    home: Option<&Path>,
    include_agy_builtin: bool,
) -> Vec<PathBuf> {
    tagged_skill_search_roots(cwd_path, home, include_agy_builtin)
        .into_iter()
        .map(|(p, _)| p)
        .collect()
}

#[cfg(test)]
pub(super) fn discover_skills_in_roots(roots: &[PathBuf]) -> Vec<SkillEntry> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for root in roots {
        collect_skills_from_dir(root, SkillSource::Workspace, &mut seen, &mut out);
    }
    out
}

/// 扫描单个磁盘 Skills 根目录并按指定 `SkillSource` 追加未重复条目。
fn collect_skills_from_dir(
    root: &Path,
    source: SkillSource,
    seen: &mut HashSet<String>,
    out: &mut Vec<SkillEntry>,
) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    let mut children: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .collect();
    children.sort();
    for dir in children {
        let skill_md = dir.join("SKILL.md");
        if !skill_md.is_file() {
            continue;
        }
        let fallback_name = dir
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let (name, description) = parse_skill_frontmatter(&skill_md, &fallback_name);
        if name.is_empty() {
            continue;
        }
        let key = name.to_ascii_lowercase();
        if seen.insert(key) {
            out.push(SkillEntry {
                name,
                description,
                path: skill_md,
                source,
                inline_content: None,
            });
        }
    }
}

/// 读取 `SKILL.md` 头部最多 4KB 并解析 YAML frontmatter 中的 `name` 与 `description`。
fn parse_skill_frontmatter(path: &Path, fallback_name: &str) -> (String, String) {
    let Ok(file) = std::fs::File::open(path) else {
        return (fallback_name.to_string(), String::new());
    };
    let mut buf = String::new();
    let _ = file.take(4096).read_to_string(&mut buf);
    parse_skill_frontmatter_str(&buf, fallback_name)
}

/// 从 `SKILL.md` 原文字符串解析 YAML frontmatter 中的 `name` 与 `description`（供磁盘与内嵌技能共用）。
///
/// 参数:
/// - `raw`: `SKILL.md` 原文（或其头部片段）
/// - `fallback_name`: frontmatter 未声明 `name` 时的默认名称
///
/// 返回:
/// - `(name, description)` 元组
pub(super) fn parse_skill_frontmatter_str(raw: &str, fallback_name: &str) -> (String, String) {
    let trimmed = raw.trim_start_matches('\u{feff}');
    let Some(rest) = trimmed
        .strip_prefix("---\n")
        .or_else(|| trimmed.strip_prefix("---\r\n"))
    else {
        return (fallback_name.to_string(), String::new());
    };

    let mut name = String::new();
    let mut description = String::new();
    let mut in_desc_block = false;

    for raw_line in rest.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.trim() == "---" {
            break;
        }
        if in_desc_block {
            if line.starts_with(' ') || line.starts_with('\t') {
                let piece = line.trim();
                if !piece.is_empty() {
                    if !description.is_empty() {
                        description.push(' ');
                    }
                    description.push_str(piece);
                }
                continue;
            }
            in_desc_block = false;
        }
        if let Some(val) = line.strip_prefix("name:") {
            name = unquote_yaml_scalar(val);
        } else if let Some(val) = line.strip_prefix("description:") {
            let v = val.trim();
            if matches!(v, "|" | ">" | "|-" | ">-") {
                in_desc_block = true;
            } else {
                description = unquote_yaml_scalar(v);
            }
        }
    }

    if name.is_empty() {
        name = fallback_name.to_string();
    }
    (name, description)
}

fn unquote_yaml_scalar(raw: &str) -> String {
    let s = raw.trim();
    if s.len() >= 2
        && ((s.starts_with('"') && s.ends_with('"')) || (s.starts_with('\'') && s.ends_with('\'')))
    {
        return s[1..s.len() - 1].trim().to_string();
    }
    s.to_string()
}

/// 广度优先扫描工作区文件（自动跳过常见构建/缓存目录与根目录 `.gitignore` 简单目录项）。
///
/// 参数:
/// - `cwd`: 工作区根目录路径
///
/// 返回:
/// - 扫描到的相对文件路径列表（按广度优先、受目录与时间预算保护）
pub fn scan_workspace_files(cwd: &str) -> Vec<String> {
    let cancel = AtomicBool::new(false);
    scan_workspace_files_progressive(cwd, &cancel, |_, _| {})
}

/// 【工作区文件索引】【可取消渐进扫描】在后台线程广度优先遍历工作区文件，
/// 受目录数、单层条目数与墙钟时长三重保护，并在首批浅层文件就绪时提前回调推送，避免大目录长期等待。
///
/// 参数:
/// - `cwd`: 工作区根目录路径
/// - `cancel`: 取消标志（切换工作区或退出时置 `true` 立即中止）
/// - `on_batch`: 批次回调 `(当前累计文件快照, 是否已完成最终批次)`
///
/// 返回:
/// - 最终采集到的相对文件路径列表（被取消时返回已采集片段）
pub fn scan_workspace_files_progressive<F>(
    cwd: &str,
    cancel: &AtomicBool,
    mut on_batch: F,
) -> Vec<String>
where
    F: FnMut(Vec<String>, bool),
{
    let root = Path::new(cwd);
    if !root.is_dir() || cancel.load(Ordering::Relaxed) {
        if !cancel.load(Ordering::Relaxed) {
            on_batch(Vec::new(), true);
        }
        return Vec::new();
    }

    let started = Instant::now();
    let extra_ignored = read_simple_gitignore_dirs(root);
    let mut files = Vec::new();
    let mut queue: VecDeque<(PathBuf, String, usize)> = VecDeque::new();
    queue.push_back((root.to_path_buf(), String::new(), 0));
    let mut scanned_dirs = 0usize;
    let mut sent_early_batch = false;

    // 1. 广度优先逐层遍历，受文件上限、目录上限、单目录条目上限与时长预算保护
    while let Some((dir, rel_prefix, depth)) = queue.pop_front() {
        if cancel.load(Ordering::Relaxed)
            || files.len() >= MAX_INDEXED_FILES
            || scanned_dirs >= MAX_SCANNED_DIRS
            || started.elapsed() >= MAX_SCAN_DURATION
        {
            break;
        }
        scanned_dirs += 1;

        let Ok(read_dir) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut entries = Vec::new();
        for entry_res in read_dir {
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            if let Ok(entry) = entry_res {
                entries.push(entry);
                if entries.len() >= MAX_ENTRIES_PER_DIR {
                    break;
                }
            }
        }
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        entries.sort_by_key(|e| e.file_name());

        for entry in entries {
            if files.len() >= MAX_INDEXED_FILES || cancel.load(Ordering::Relaxed) {
                break;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.is_empty() || name == ".DS_Store" {
                continue;
            }
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            // 跳过符号链接防止循环引用
            if ft.is_symlink() {
                continue;
            }
            let rel = if rel_prefix.is_empty() {
                name.clone()
            } else {
                format!("{rel_prefix}/{name}")
            };
            if ft.is_dir() {
                if depth < MAX_SCAN_DEPTH
                    && !IGNORED_DIRS.contains(&name.as_str())
                    && !extra_ignored.contains(&name)
                    && !extra_ignored.contains(&rel)
                {
                    queue.push_back((entry.path(), rel, depth + 1));
                }
            } else if ft.is_file() {
                files.push(rel);
            }
        }

        // 2. 浅层首批文件就绪或超过 120ms 时提前回传一份增量快照，让 UI 立即可交互
        if !sent_early_batch
            && !files.is_empty()
            && !queue.is_empty()
            && (files.len() >= EARLY_BATCH_FILES || started.elapsed() >= EARLY_BATCH_DELAY)
        {
            sent_early_batch = true;
            on_batch(files.clone(), false);
        }
    }

    // 3. 未被取消时推送最终完整快照
    if !cancel.load(Ordering::Relaxed) {
        on_batch(files.clone(), true);
    }
    files
}

fn read_simple_gitignore_dirs(root: &Path) -> HashSet<String> {
    let mut set = HashSet::new();
    let Ok(content) = std::fs::read_to_string(root.join(".gitignore")) else {
        return set;
    };
    for raw in content.lines() {
        let line = raw.trim();
        if line.is_empty()
            || line.starts_with('#')
            || line.starts_with('!')
            || line.contains('*')
            || line.contains('?')
            || line.contains('[')
        {
            continue;
        }
        let cleaned = line.trim_start_matches('/').trim_end_matches('/');
        if !cleaned.is_empty() {
            set.insert(cleaned.to_string());
        }
    }
    set
}

pub(super) fn score_skill(name: &str, desc: &str, query: &str) -> Option<i32> {
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() {
        return Some(100);
    }
    let name_l = name.to_ascii_lowercase();
    if name_l == q {
        return Some(1000);
    }
    if name_l.starts_with(&q) {
        return Some(800 - (name_l.len() as i32));
    }
    if let Some(pos) = name_l.find(&q) {
        return Some(600 - (pos as i32 * 4));
    }
    if let Some(sc) = fuzzy_subsequence_score(&name_l, &q) {
        return Some(400 + sc);
    }
    let desc_l = desc.to_ascii_lowercase();
    if desc_l.contains(&q) {
        return Some(200);
    }
    None
}

pub(super) fn score_file_path(path: &str, query: &str) -> Option<i32> {
    let q = query.trim().replace('\\', "/").to_ascii_lowercase();
    if q.is_empty() {
        let depth = path.matches('/').count() as i32;
        return Some(100 - depth * 5);
    }
    let path_l = path.to_ascii_lowercase();
    let file_l = path_l.rsplit('/').next().unwrap_or(&path_l);
    if file_l == q {
        return Some(1000);
    }
    if file_l.starts_with(&q) {
        return Some(850 - (file_l.len() as i32));
    }
    if let Some(pos) = file_l.find(&q) {
        return Some(700 - (pos as i32 * 3));
    }
    if let Some(pos) = path_l.find(&q) {
        return Some(550 - (pos as i32 * 2));
    }
    if let Some(sc) = fuzzy_subsequence_score(file_l, &q) {
        return Some(450 + sc);
    }
    fuzzy_subsequence_score(&path_l, &q).map(|sc| 250 + sc)
}

/// 轻量字符子序列模糊匹配打分（连续匹配和路径分隔边界加分）。
fn fuzzy_subsequence_score(haystack: &str, needle: &str) -> Option<i32> {
    let mut h_chars = haystack.chars().enumerate().peekable();
    let mut score = 0i32;
    let mut prev_match: Option<usize> = None;
    let mut prev_char = '/';

    for nc in needle.chars() {
        let mut matched = None;
        for (idx, hc) in h_chars.by_ref() {
            if hc == nc {
                matched = Some((idx, prev_char));
                prev_char = hc;
                break;
            }
            prev_char = hc;
        }
        let (idx, before) = matched?;
        score += 10;
        if prev_match.is_some_and(|p| idx == p + 1) {
            score += 12;
        }
        if matches!(before, '/' | '_' | '-' | '.') {
            score += 8;
        }
        prev_match = Some(idx);
    }
    Some(score - (haystack.len() as i32 / 4))
}
