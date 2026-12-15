//! 【代码检索】【模块入口】统一导出内置 `grep`、`find`、`ls` 工具，
//! 并封装基于 ripgrep `ignore` 库的目录遍历器与 `.gitignore`/`.ignore`/`.rgignore` 过滤规则。

mod cancel;
mod find;
mod grep;
mod ls;

use std::path::Path;

use ignore::WalkBuilder;
use ignore::gitignore::GitignoreBuilder;
use ignore::overrides::{Override, OverrideBuilder};

pub use find::FindTool;
pub use grep::GrepTool;
pub use ls::LsTool;

/// 始终跳过的版本控制内部目录（仅针对遍历根节点以下的子目录生效）。
const VCS_INTERNAL_DIRS: &[&str] = &[".git", ".hg", ".svn"];

/// 计算适合当前主机的并行搜索线程数（限制在 1..=8 之间避免抢占运行时线程）。
///
/// 返回:
/// - 并行目录遍历所使用的工作线程数
pub(crate) fn search_thread_count() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get().clamp(1, 8))
        .unwrap_or(4)
}

/// 【代码检索】【构建 glob 覆盖匹配器】按 ripgrep `-g` 语法构建路径包含/排除规则。
///
/// 参数:
/// - `root`: 相对路径匹配基准目录
/// - `glob`: 用户传入的通配模式（如 `"*.rs"`、`"src/**/*.ts"`、`"!*.min.js"`）
///
/// 返回:
/// - 成功返回编译后的 `Override`；语法非法时返回清晰中文错误
pub(crate) fn build_glob_override(root: &Path, glob: &str) -> Result<Override, String> {
    let mut ob = OverrideBuilder::new(root);
    ob.add(glob)
        .map_err(|err| format!("grep glob 模式无效 `{glob}`: {err}"))?;
    ob.build()
        .map_err(|err| format!("grep glob 模式构建失败 `{glob}`: {err}"))
}

/// 【代码检索】【构建目录遍历器】构造遵循 `.gitignore`/`.ignore`/`.rgignore` 的 `ignore::WalkBuilder`。
///
/// 参数:
/// - `root`: 本次遍历的目标根目录
/// - `glob_filter`: 可选的路径过滤 glob 模式
///
/// 返回:
/// - 成功返回配置完成的 `WalkBuilder`；若 glob 语法非法则返回错误
pub(crate) fn build_walker(root: &Path, glob_filter: Option<&str>) -> Result<WalkBuilder, String> {
    // 1. 判定目标目录是否位于 Git 仓库内，并检查用户显式传入的根目录自身是否被祖先 .gitignore 忽略
    let git_root = find_git_ancestor(root);
    let in_git_repo = git_root.is_some();
    let use_parents = match git_root {
        Some(ref repo_root) => !is_root_ignored_by_ancestor(root, repo_root),
        None => false,
    };

    // 2. 启用 .gitignore / .ignore / .rgignore，允许检索隐藏配置目录，同时显式屏蔽 VCS 内部目录
    let mut builder = WalkBuilder::new(root);
    builder
        .standard_filters(false)
        .hidden(false)
        .git_ignore(true)
        .git_exclude(in_git_repo)
        .ignore(true)
        .add_custom_ignore_filename(".rgignore")
        .git_global(false)
        .parents(use_parents)
        .require_git(use_parents)
        .follow_links(false)
        .threads(search_thread_count());

    if let Some(glob) = glob_filter {
        let overrides = build_glob_override(root, glob)?;
        builder.overrides(overrides);
    }

    builder.filter_entry(|entry| {
        if entry.depth() == 0 {
            return true;
        }
        if entry.file_type().is_some_and(|ft| ft.is_dir()) {
            let name = entry.file_name().to_string_lossy();
            if VCS_INTERNAL_DIRS.contains(&name.as_ref()) {
                return false;
            }
        }
        true
    });

    Ok(builder)
}

/// 向上查找包含 `.git` 条目的最近仓库根目录。
///
/// 参数:
/// - `path`: 起始检查路径
///
/// 返回:
/// - 若处于 Git 仓库中则返回仓库根目录，否则返回 `None`
fn find_git_ancestor(path: &Path) -> Option<std::path::PathBuf> {
    for dir in path.ancestors() {
        if dir.join(".git").exists() {
            return Some(dir.to_path_buf());
        }
    }
    None
}

/// 判断用户显式指定的搜索根目录是否已被上级 `.gitignore` 整目录忽略。
/// 若已被上级忽略则关闭 `parents` 向上继承，确保用户显式指定的目标目录仍可被正常检索。
///
/// 参数:
/// - `root`: 用户显式指定的目标根目录
/// - `git_root`: 所属 Git 仓库根目录
///
/// 返回:
/// - 若任一祖先 `.gitignore` 忽略了 `root` 自身则返回 `true`
fn is_root_ignored_by_ancestor(root: &Path, git_root: &Path) -> bool {
    for ancestor in root.ancestors().skip(1) {
        let gi_file = ancestor.join(".gitignore");
        if gi_file.is_file() && root.starts_with(ancestor) {
            let mut gb = GitignoreBuilder::new(ancestor);
            let _ = gb.add(&gi_file);
            if let Ok(gi) = gb.build()
                && gi.matched_path_or_any_parents(root, true).is_ignore()
            {
                return true;
            }
        }
        if ancestor == git_root {
            break;
        }
    }
    false
}

/// 将绝对路径格式化为相对工作区的正斜杠展示路径。
///
/// 参数:
/// - `cwd`: 当前工作区根目录
/// - `path`: 目标文件路径
///
/// 返回:
/// - 统一使用 `/` 分隔的相对或展示路径字符串
pub(crate) fn format_display_path(cwd: &Path, path: &Path) -> String {
    path.strip_prefix(cwd)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

/// 轻量通配符匹配（支持 `*` 与 `?`，忽略大小写）。
///
/// 参数:
/// - `pattern`: 通配符模板
/// - `text`: 待匹配文本
///
/// 返回:
/// - 匹配成功返回 `true`，否则返回 `false`
pub fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.to_ascii_lowercase().chars().collect();
    let t: Vec<char> = text.to_ascii_lowercase().chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star_p, mut star_t) = (None, 0usize);

    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_p = Some(pi);
            pi += 1;
            star_t = ti;
        } else if let Some(sp) = star_p {
            pi = sp + 1;
            star_t += 1;
            ti = star_t;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}
