//! 【代码检索】【文件查找工具】基于 `ignore` 多线程目录遍历实现 `find`，
//! 完整遵循 `.gitignore`/`.ignore`/`.rgignore` 规则并支持 glob 与子串匹配。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use ignore::{DirEntry, Error, ParallelVisitor, ParallelVisitorBuilder, WalkState};
use serde_json::{Value, json};

use super::{build_walker, cancel::ScanCancel, format_display_path, glob_match};
use crate::kernel::tools::truncate::{DEFAULT_MAX_BYTES, DEFAULT_MAX_LINES, truncate_head};
use crate::kernel::tools::{
    BoxFuture, KernelTool, ToolContext, ToolOutput, ToolRisk, resolve_tool_path,
};

/// 内置按名称或通配符查找文件工具（`find`）。
pub struct FindTool;

impl KernelTool for FindTool {
    fn name(&self) -> &'static str {
        "find"
    }

    fn description(&self) -> &'static str {
        "Find files by glob or substring pattern under a directory using the ripgrep ignore engine (respects .gitignore/.ignore/.rgignore)."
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

    fn execute<'a>(
        &'a self,
        _call_id: &'a str,
        args: Value,
        ctx: ToolContext,
    ) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            let Some(pattern) = args["pattern"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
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

            let (cancel, _lifetime) = ScanCancel::new(ctx.cancel);
            let res =
                tokio::task::spawn_blocking(move || run_find(&root, &pat, limit, cancel)).await;
            match res {
                Ok(Ok(text)) => ToolOutput::ok_text(text),
                Ok(Err(err)) => ToolOutput::err_text(err),
                Err(err) => ToolOutput::err_text(format!("find 任务异常: {err}")),
            }
        })
    }
}

/// 【代码检索】【并行执行 find】通过 `ignore::WalkParallel` 并行枚举文件并按稳定顺序返回结果。
///
/// 参数:
/// - `root`: 搜索根目录
/// - `pattern`: 通配符或子串模式
/// - `limit`: 返回的最大路径条数
/// - `cancel`: 工具和遍历线程共享的取消信号
///
/// 返回:
/// - 成功返回换行分隔的相对路径列表，目录不存在时返回错误
fn run_find(
    root: &Path,
    pattern: &str,
    limit: usize,
    cancel: ScanCancel,
) -> Result<String, String> {
    cancel.check()?;
    if !root.is_dir() {
        return Err(format!("目录不存在: {}", root.display()));
    }

    // 1. 构建并行遍历器与无锁计数上限控制
    let walker = build_walker(root, None)?.build_parallel();
    let shared = Arc::new(FindShared {
        cancel,
        root: root.to_path_buf(),
        pattern: pattern.to_string(),
        lower_pat: pattern.to_ascii_lowercase(),
        has_glob: pattern.contains('*') || pattern.contains('?'),
        limit,
        found_count: AtomicUsize::new(0),
        reached_limit: AtomicBool::new(false),
        results: Mutex::new(Vec::new()),
    });

    // 2. 启动多线程并行扫盘，各线程在本地缓冲命中路径并于析构时批量合并
    let mut builder = FindVisitorBuilder {
        shared: Arc::clone(&shared),
    };
    walker.visit(&mut builder);
    shared.cancel.check()?;

    // 3. 确定性排序、截断并执行输出头截断
    let mut matched = shared.results.lock().map(|g| g.clone()).unwrap_or_default();
    if matched.is_empty() {
        return Ok("No files found matching pattern.".into());
    }
    matched.sort();
    matched.truncate(limit);
    let trunc = truncate_head(&matched.join("\n"), DEFAULT_MAX_LINES, DEFAULT_MAX_BYTES);
    Ok(trunc.text)
}

/// 并行文件查找的跨线程共享状态。
struct FindShared {
    cancel: ScanCancel,
    root: PathBuf,
    pattern: String,
    lower_pat: String,
    has_glob: bool,
    limit: usize,
    found_count: AtomicUsize,
    reached_limit: AtomicBool,
    results: Mutex<Vec<String>>,
}

/// 为每个并行遍历线程构造独立 `FindVisitor` 的工厂。
struct FindVisitorBuilder {
    shared: Arc<FindShared>,
}

impl<'s> ParallelVisitorBuilder<'s> for FindVisitorBuilder {
    fn build(&mut self) -> Box<dyn ParallelVisitor + 's> {
        Box::new(FindVisitor {
            shared: Arc::clone(&self.shared),
            local: Vec::new(),
        })
    }
}

/// 单个并行遍历线程持有的本地收集器，析构时一次性回写共享结果集以消除锁竞争。
struct FindVisitor {
    shared: Arc<FindShared>,
    local: Vec<String>,
}

impl ParallelVisitor for FindVisitor {
    fn visit(&mut self, entry: Result<DirEntry, Error>) -> WalkState {
        if self.shared.cancel.stopped() || self.shared.reached_limit.load(Ordering::Relaxed) {
            return WalkState::Quit;
        }
        let Ok(dent) = entry else {
            return WalkState::Continue;
        };
        if !dent.file_type().is_some_and(|ft| ft.is_file()) {
            return WalkState::Continue;
        }

        let path = dent.path();
        let rel = format_display_path(&self.shared.root, path);
        let name = path
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();

        let matched = if self.shared.has_glob {
            glob_match(&self.shared.pattern, &name) || glob_match(&self.shared.pattern, &rel)
        } else {
            rel.to_ascii_lowercase().contains(&self.shared.lower_pat)
        };

        if matched {
            let prev = self.shared.found_count.fetch_add(1, Ordering::Relaxed);
            if prev < self.shared.limit {
                self.local.push(rel);
            } else {
                self.shared.reached_limit.store(true, Ordering::Relaxed);
                return WalkState::Quit;
            }
        }
        WalkState::Continue
    }
}

impl Drop for FindVisitor {
    fn drop(&mut self) {
        if !self.local.is_empty()
            && let Ok(mut guard) = self.shared.results.lock()
        {
            guard.append(&mut self.local);
        }
    }
}
