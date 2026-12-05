//! 【内置内核】【只读代码检索工具】提供跨平台纯 Rust `grep`、`find`、`ls` 工具，
//! 自动跳过常见构建缓存与 `.gitignore` 目录并执行头截断，零外部二进制依赖。

use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::truncate::{DEFAULT_MAX_BYTES, DEFAULT_MAX_LINES, truncate_head};
use super::{BoxFuture, KernelTool, ToolContext, ToolOutput, ToolRisk, resolve_tool_path};

const IGNORED_DIRS: &[&str] = &[
    ".git",
    ".hg",
    ".svn",
    "target",
    "node_modules",
    "dist",
    "build",
    "out",
    ".next",
    ".venv",
    "venv",
    "__pycache__",
    ".cache",
    ".cargo",
];

/// 内置代码全文搜索工具（`grep`）。
pub struct GrepTool;

impl KernelTool for GrepTool {
    fn name(&self) -> &'static str {
        "grep"
    }

    fn description(&self) -> &'static str {
        "Search file contents for a text pattern in the workspace or a specific path. Returns matching file:line:content lines, ignoring common build/dependency directories."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "pattern": {
                    "type": "string",
                    "description": "Text pattern to search for"
                },
                "path": {
                    "type": "string",
                    "description": "Directory or file to search (defaults to current working directory)"
                },
                "glob": {
                    "type": "string",
                    "description": "Optional filename filter pattern (e.g. \"*.rs\" or \"*.ts\")"
                },
                "ignoreCase": {
                    "type": "boolean",
                    "description": "Case-insensitive search (default: false)"
                },
                "limit": {
                    "type": "integer",
                    "description": "Maximum number of matching lines to return (default: 100)"
                }
            },
            "required": ["pattern"]
        })
    }

    fn risk(&self) -> ToolRisk {
        ToolRisk::Search
    }

    fn title_for_args(&self, args: &Value) -> String {
        let pat = args["pattern"].as_str().unwrap_or("").trim();
        if pat.is_empty() {
            "grep".into()
        } else {
            format!("grep {pat}")
        }
    }

    fn execute<'a>(&'a self, _call_id: &'a str, args: Value, ctx: ToolContext) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            let Some(pattern) = args["pattern"].as_str().filter(|s| !s.is_empty()) else {
                return ToolOutput::err_text("grep 参数缺失: pattern 不能为空");
            };
            let target = args["path"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|p| resolve_tool_path(&ctx.cwd, p))
                .unwrap_or_else(|| ctx.cwd.clone());
            let glob_filter = args["glob"].as_str().map(str::trim).filter(|s| !s.is_empty()).map(String::from);
            let ignore_case = args["ignoreCase"].as_bool().unwrap_or(false);
            let limit = args["limit"].as_u64().unwrap_or(100).clamp(1, 1000) as usize;
            let pattern_owned = pattern.to_string();
            let cwd = ctx.cwd.clone();

            let res = tokio::task::spawn_blocking(move || {
                run_grep(&cwd, &target, &pattern_owned, glob_filter.as_deref(), ignore_case, limit)
            })
            .await;

            match res {
                Ok(Ok(text)) => ToolOutput::ok_text(text),
                Ok(Err(err)) => ToolOutput::err_text(err),
                Err(err) => ToolOutput::err_text(format!("grep 任务异常: {err}")),
            }
        })
    }
}

/// 内置按名称/通配查找文件工具（`find`）。
pub struct FindTool;

impl KernelTool for FindTool {
    fn name(&self) -> &'static str {
        "find"
    }

    fn description(&self) -> &'static str {
        "Find files by glob or name pattern under a directory (ignoring .git, target, node_modules, etc.)."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "pattern": {
                    "type": "string",
                    "description": "Glob or substring pattern to match relative paths (e.g. \"*.rs\", \"*test*\")"
                },
                "path": {
                    "type": "string",
                    "description": "Directory to search in (defaults to current working directory)"
                },
                "limit": {
                    "type": "integer",
                    "description": "Maximum number of results (default: 200)"
                }
            },
            "required": ["pattern"]
        })
    }

    fn risk(&self) -> ToolRisk {
        ToolRisk::Search
    }

    fn title_for_args(&self, args: &Value) -> String {
        let pat = args["pattern"].as_str().unwrap_or("").trim();
        if pat.is_empty() {
            "find".into()
        } else {
            format!("find {pat}")
        }
    }

    fn execute<'a>(&'a self, _call_id: &'a str, args: Value, ctx: ToolContext) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            let Some(pattern) = args["pattern"].as_str().map(str::trim).filter(|s| !s.is_empty()) else {
                return ToolOutput::err_text("find 参数缺失: pattern 不能为空");
            };
            let root = args["path"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|p| resolve_tool_path(&ctx.cwd, p))
                .unwrap_or_else(|| ctx.cwd.clone());
            let limit = args["limit"].as_u64().unwrap_or(200).clamp(1, 2000) as usize;
            let pat = pattern.to_string();

            let res = tokio::task::spawn_blocking(move || run_find(&root, &pat, limit)).await;
            match res {
                Ok(Ok(text)) => ToolOutput::ok_text(text),
                Ok(Err(err)) => ToolOutput::err_text(err),
                Err(err) => ToolOutput::err_text(format!("find 任务异常: {err}")),
            }
        })
    }
}

/// 内置目录列举工具（`ls`）。
pub struct LsTool;

impl KernelTool for LsTool {
    fn name(&self) -> &'static str {
        "ls"
    }

    fn description(&self) -> &'static str {
        "List files and subdirectories in a directory, sorted alphabetically with trailing '/' on directories."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": {
                    "type": "string",
                    "description": "Directory path to list (defaults to current working directory)"
                },
                "limit": {
                    "type": "integer",
                    "description": "Maximum number of entries to return (default: 500)"
                }
            }
        })
    }

    fn risk(&self) -> ToolRisk {
        ToolRisk::Read
    }

    fn title_for_args(&self, args: &Value) -> String {
        args["path"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(".")
            .to_string()
    }

    fn execute<'a>(&'a self, _call_id: &'a str, args: Value, ctx: ToolContext) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            let dir = args["path"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|p| resolve_tool_path(&ctx.cwd, p))
                .unwrap_or_else(|| ctx.cwd.clone());
            let limit = args["limit"].as_u64().unwrap_or(500).clamp(1, 2000) as usize;

            let mut entries = match tokio::fs::read_dir(&dir).await {
                Ok(rd) => rd,
                Err(err) => {
                    return ToolOutput::err_text(format!("无法读取目录 `{}`: {err}", dir.display()));
                }
            };
            let mut names = Vec::new();
            while let Ok(Some(entry)) = entries.next_entry().await {
                let mut name = entry.file_name().to_string_lossy().into_owned();
                if let Ok(ft) = entry.file_type().await
                    && ft.is_dir()
                {
                    name.push('/');
                }
                names.push(name);
            }
            names.sort_by_key(|a| a.to_ascii_lowercase());
            let total = names.len();
            let truncated_by_limit = total > limit;
            names.truncate(limit);
            if names.is_empty() {
                return ToolOutput::ok_text("(empty directory)");
            }
            let joined = names.join("\n");
            let trunc = truncate_head(&joined, DEFAULT_MAX_LINES, DEFAULT_MAX_BYTES);
            let mut out = trunc.text;
            if truncated_by_limit {
                out.push_str(&format!("\n\n[Showing {limit} of {total} entries]"));
            }
            ToolOutput::ok_text(out)
        })
    }
}

fn run_grep(
    cwd: &Path,
    target: &Path,
    pattern: &str,
    glob_filter: Option<&str>,
    ignore_case: bool,
    limit: usize,
) -> Result<String, String> {
    if !target.exists() {
        return Err(format!("路径不存在: {}", target.display()));
    }
    let needle_lower = ignore_case.then(|| pattern.to_ascii_lowercase());
    let files = if target.is_file() {
        vec![target.to_path_buf()]
    } else {
        collect_walkable_files(target, 6000)
    };

    let mut matches = Vec::new();
    let mut hit_limit = false;

    for file in files {
        if let Some(glob) = glob_filter {
            let rel = file.strip_prefix(target).unwrap_or(&file);
            let rel_str = rel.to_string_lossy();
            let name_str = file
                .file_name()
                .map(|s| s.to_string_lossy())
                .unwrap_or_default();
            if !glob_match(glob, &name_str) && !glob_match(glob, &rel_str) {
                continue;
            }
        }
        let Ok(bytes) = std::fs::read(&file) else {
            continue;
        };
        // 跳过超大文件与二进制文件
        if bytes.len() > 2 * 1024 * 1024 || bytes.iter().take(4096).any(|&b| b == 0) {
            continue;
        }
        let content = String::from_utf8_lossy(&bytes);
        let display = file
            .strip_prefix(cwd)
            .unwrap_or(&file)
            .to_string_lossy()
            .replace('\\', "/");

        for (idx, line) in content.lines().enumerate() {
            let matched = match &needle_lower {
                Some(nl) => line.to_ascii_lowercase().contains(nl),
                None => line.contains(pattern),
            };
            if matched {
                let clipped: String = line.chars().take(300).collect();
                matches.push(format!("{display}:{}:{clipped}", idx + 1));
                if matches.len() >= limit {
                    hit_limit = true;
                    break;
                }
            }
        }
        if hit_limit {
            break;
        }
    }

    if matches.is_empty() {
        return Ok("No matches found.".into());
    }
    let joined = matches.join("\n");
    let trunc = truncate_head(&joined, DEFAULT_MAX_LINES, DEFAULT_MAX_BYTES);
    let mut out = trunc.text;
    if hit_limit {
        out.push_str(&format!("\n\n[Reached match limit ({limit}). Narrow path or pattern for more.]"));
    }
    Ok(out)
}

fn run_find(root: &Path, pattern: &str, limit: usize) -> Result<String, String> {
    if !root.is_dir() {
        return Err(format!("目录不存在: {}", root.display()));
    }
    let files = collect_walkable_files(root, 10_000);
    let has_glob = pattern.contains('*') || pattern.contains('?');
    let lower_pat = pattern.to_ascii_lowercase();
    let mut matched = Vec::new();

    for file in files {
        let rel = file
            .strip_prefix(root)
            .unwrap_or(&file)
            .to_string_lossy()
            .replace('\\', "/");
        let name = file
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let ok = if has_glob {
            glob_match(pattern, &name) || glob_match(pattern, &rel)
        } else {
            rel.to_ascii_lowercase().contains(&lower_pat)
        };
        if ok {
            matched.push(rel);
            if matched.len() >= limit {
                break;
            }
        }
    }
    if matched.is_empty() {
        return Ok("No files found matching pattern.".into());
    }
    let trunc = truncate_head(&matched.join("\n"), DEFAULT_MAX_LINES, DEFAULT_MAX_BYTES);
    Ok(trunc.text)
}

fn collect_walkable_files(root: &Path, max_files: usize) -> Vec<PathBuf> {
    let extra_ignored = read_simple_gitignore(root);
    let mut out = Vec::new();
    let mut queue: VecDeque<(PathBuf, usize)> = VecDeque::new();
    queue.push_back((root.to_path_buf(), 0));

    while let Some((dir, depth)) = queue.pop_front() {
        if out.len() >= max_files {
            break;
        }
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut entries: Vec<_> = rd.filter_map(Result::ok).collect();
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            if out.len() >= max_files {
                break;
            }
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_symlink() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            if ft.is_dir() {
                if depth < 12
                    && !IGNORED_DIRS.contains(&name.as_str())
                    && !extra_ignored.contains(&name)
                {
                    queue.push_back((entry.path(), depth + 1));
                }
            } else if ft.is_file() {
                out.push(entry.path());
            }
        }
    }
    out
}

fn read_simple_gitignore(root: &Path) -> HashSet<String> {
    let mut set = HashSet::new();
    let Ok(text) = std::fs::read_to_string(root.join(".gitignore")) else {
        return set;
    };
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty()
            || line.starts_with('#')
            || line.starts_with('!')
            || line.contains('*')
            || line.contains('?')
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

/// 轻量通配符匹配（支持 `*` 与 `?`，忽略大小写）。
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
