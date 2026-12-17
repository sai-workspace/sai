//! 【代码检索】【全文正则搜索工具】基于 ripgrep 官方库族 `ignore` + `grep-searcher` + `grep-regex`
//! 实现进程内多线程全文搜索，支持完整 `.gitignore` 语义、大文件固定缓冲流式扫描、
//! SIMD 字面量加速、二进制 NUL 探测与非法正则显式报错。

use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use grep_regex::{ErrorKind as RegexErrorKind, RegexMatcher, RegexMatcherBuilder};
use grep_searcher::{BinaryDetection, Searcher, SearcherBuilder, Sink, SinkMatch};
use ignore::{DirEntry, Error, ParallelVisitor, ParallelVisitorBuilder, WalkState};
use serde_json::{Value, json};

use super::{build_glob_override, build_walker, cancel::ScanCancel, format_display_path};
use crate::kernel::tools::truncate::{DEFAULT_MAX_BYTES, DEFAULT_MAX_LINES, truncate_head};
use crate::kernel::tools::{
    BoxFuture, KernelTool, ToolContext, ToolOutput, ToolRisk, resolve_tool_path,
};

/// 单行文本允许分配的堆缓冲上限（32 MiB）；正常按行分段的数百 MB 文本文件仅占用约 64 KiB 缓冲流式扫过。
const MAX_GREP_LINE_HEAP_BYTES: usize = 32 * 1024 * 1024;
/// 正则自动机编译体积上限（10 MiB），防止病态复杂正则耗尽内存。
const MAX_REGEX_COMPILE_BYTES: usize = 10 * 1024 * 1024;
/// 单条命中行展示最大字符数，避免超长压缩行撑爆上下文。
const MAX_DISPLAY_LINE_CHARS: usize = 300;

/// 内置代码全文搜索工具（`grep`）。
pub struct GrepTool;

impl KernelTool for GrepTool {
    fn name(&self) -> &'static str {
        "grep"
    }

    fn description(&self) -> &'static str {
        "Search file contents using the in-process ripgrep engine (ignore + grep-searcher + grep-regex). Supports full regex (or fixed string when literal=true), respects .gitignore/.ignore/.rgignore, streams large files with binary detection, and rejects invalid regexes explicitly."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "pattern": {
                    "type": "string",
                    "description": "Regular expression pattern to search for (or literal text when literal=true)"
                },
                "path": {
                    "type": "string",
                    "description": "Directory or file to search (defaults to current working directory)"
                },
                "glob": {
                    "type": "string",
                    "description": "Optional ripgrep glob filter (e.g. \"*.rs\", \"src/**/*.ts\", \"!*.min.js\")"
                },
                "ignoreCase": {
                    "type": "boolean",
                    "description": "Case-insensitive search (default: false)"
                },
                "literal": {
                    "type": "boolean",
                    "description": "Treat pattern as a literal fixed string instead of regex (default: false)"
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

    fn execute<'a>(
        &'a self,
        _call_id: &'a str,
        args: Value,
        ctx: ToolContext,
    ) -> BoxFuture<'a, ToolOutput> {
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
            let glob_filter = args["glob"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from);
            let ignore_case = args["ignoreCase"].as_bool().unwrap_or(false);
            let literal = args["literal"]
                .as_bool()
                .or_else(|| args["fixedStrings"].as_bool())
                .unwrap_or(false);
            let limit = args["limit"].as_u64().unwrap_or(100).clamp(1, 1000) as usize;
            let pattern_owned = pattern.to_string();
            let cwd = ctx.cwd.clone();

            let (cancel, _lifetime) = ScanCancel::new(ctx.cancel);
            let res = tokio::task::spawn_blocking(move || {
                run_grep(
                    &cwd,
                    &target,
                    &pattern_owned,
                    glob_filter.as_deref(),
                    ignore_case,
                    literal,
                    limit,
                    cancel,
                )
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

/// 单条检索命中记录（用于并行汇总后按路径与行号确定性排序）。
#[derive(Clone, Debug)]
struct GrepHit {
    display_path: String,
    line_no: u64,
    line_text: String,
}

/// 编译 `grep-regex` 匹配器，优先启用换行符边界优化以触发内部字面量快路径。
///
/// 参数:
/// - `pattern`: 正则或字面量模式
/// - `ignore_case`: 是否忽略大小写
/// - `literal`: 是否以固定字符串模式匹配
///
/// 返回:
/// - 成功返回 `RegexMatcher`，语法错误或编译超限时返回明确中文错误
fn build_regex_matcher(
    pattern: &str,
    ignore_case: bool,
    literal: bool,
) -> Result<RegexMatcher, String> {
    let mut builder = RegexMatcherBuilder::new();
    builder
        .case_insensitive(ignore_case)
        .fixed_strings(literal)
        .size_limit(MAX_REGEX_COMPILE_BYTES)
        .line_terminator(Some(b'\n'));

    match builder.build(pattern) {
        Ok(m) => Ok(m),
        Err(err) if matches!(err.kind(), RegexErrorKind::NotAllowed(_)) => {
            // 模式显式包含换行符时回退到无行终止符限制模式，确保合法正则不被误杀
            let mut fallback = RegexMatcherBuilder::new();
            fallback
                .case_insensitive(ignore_case)
                .fixed_strings(literal)
                .size_limit(MAX_REGEX_COMPILE_BYTES)
                .line_terminator(None);
            fallback
                .build(pattern)
                .map_err(|e| format!("grep 正则表达式无效 `{pattern}`: {e}"))
        }
        Err(err) => Err(format!("grep 正则表达式无效 `{pattern}`: {err}")),
    }
}

/// 构造单个工作线程可复用的 `grep-searcher::Searcher` 实例。
///
/// 返回:
/// - 开启行号、BOM 探测、NUL 二进制快速退出与单行堆上限的流式搜索器
fn build_searcher() -> Searcher {
    SearcherBuilder::new()
        .line_number(true)
        .binary_detection(BinaryDetection::quit(b'\x00'))
        .bom_sniffing(true)
        .heap_limit(Some(MAX_GREP_LINE_HEAP_BYTES))
        .build()
}

/// 【代码检索】【执行 ripgrep 引擎搜索】支持单文件流式检索与目录多线程并行检索。
///
/// 参数:
/// - `cwd`: 当前工作区根目录（用于生成相对展示路径）
/// - `target`: 目标文件或目录路径
/// - `pattern`: 正则或字面量检索表达式
/// - `glob_filter`: 可选 ripgrep glob 过滤条件
/// - `ignore_case`: 是否忽略大小写
/// - `literal`: 是否按固定字符串匹配
/// - `limit`: 返回的最大命中行数
/// - `cancel`: 工具和遍历线程共享的取消信号
///
/// 返回:
/// - 成功返回格式化的命中行文本；路径不存在、正则非法或单文件读取失败时返回错误
#[allow(clippy::too_many_arguments)]
fn run_grep(
    cwd: &Path,
    target: &Path,
    pattern: &str,
    glob_filter: Option<&str>,
    ignore_case: bool,
    literal: bool,
    limit: usize,
    cancel: ScanCancel,
) -> Result<String, String> {
    cancel.check()?;
    if !target.exists() {
        return Err(format!("路径不存在: {}", target.display()));
    }

    // 1. 先编译并严格校验正则或固定字符串匹配器
    let matcher = Arc::new(build_regex_matcher(pattern, ignore_case, literal)?);
    let global_count = Arc::new(AtomicUsize::new(0));
    let hit_limit = Arc::new(AtomicBool::new(false));

    // 2. 分流处理单文件直搜与目录多线程并行遍历
    if target.is_file() {
        if let Some(glob) = glob_filter {
            let base = target.parent().unwrap_or(cwd);
            let ov = build_glob_override(base, glob)?;
            if ov.matched(target, false).is_ignore() {
                return Ok("No matches found.".into());
            }
        }
        let display = format_display_path(cwd, target);
        let mut searcher = build_searcher();
        let mut local_hits = Vec::new();
        let mut sink = MatchCollectorSink {
            display: &display,
            limit,
            global_count: &global_count,
            hit_limit: &hit_limit,
            local_hits: &mut local_hits,
            detected_binary: false,
        };
        if let Err(err) = cancel
            .open(target)
            .and_then(|file| searcher.search_reader(&*matcher, file, &mut sink))
        {
            return Err(format!("grep 扫描文件 `{display}` 失败: {err}"));
        }
        cancel.check()?;
        let binary_single = sink.detected_binary;
        return Ok(format_grep_output(
            local_hits,
            limit,
            hit_limit.load(Ordering::Relaxed),
            if binary_single { Some(display) } else { None },
            Vec::new(),
        ));
    }

    // 3. 目录模式使用 ignore::WalkParallel 多线程扫描，每线程独立复用 Searcher
    let walker = build_walker(target, glob_filter)?.build_parallel();
    let shared = Arc::new(GrepShared {
        cancel,
        cwd: cwd.to_path_buf(),
        matcher,
        limit,
        global_count,
        hit_limit,
        all_hits: Mutex::new(Vec::new()),
        skipped_errors: Mutex::new(Vec::new()),
    });
    let mut builder = GrepVisitorBuilder {
        shared: Arc::clone(&shared),
    };
    walker.visit(&mut builder);
    shared.cancel.check()?;

    let hits = shared
        .all_hits
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default();
    let skipped = shared
        .skipped_errors
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default();

    Ok(format_grep_output(
        hits,
        limit,
        shared.hit_limit.load(Ordering::Relaxed),
        None,
        skipped,
    ))
}

/// 将收集到的命中结果按路径与行号确定性排序并格式化输出。
///
/// 参数:
/// - `hits`: 命中行集合
/// - `limit`: 条数上限
/// - `hit_limit`: 是否触发了条数上限提前停止
/// - `binary_single`: 单文件模式下检测到二进制文件时的展示路径
/// - `skipped_errors`: 目录扫描中因单行超限或读权限失败跳过的文件说明列表
///
/// 返回:
/// - 最终呈现给模型的检索输出文本
fn format_grep_output(
    mut hits: Vec<GrepHit>,
    limit: usize,
    hit_limit: bool,
    binary_single: Option<String>,
    mut skipped_errors: Vec<String>,
) -> String {
    let mut out = if hits.is_empty() {
        if let Some(bin_path) = binary_single {
            format!("No matches found. (Skipped binary file: {bin_path})")
        } else {
            "No matches found.".to_string()
        }
    } else {
        hits.sort_by(|a, b| {
            a.display_path
                .cmp(&b.display_path)
                .then_with(|| a.line_no.cmp(&b.line_no))
        });
        hits.truncate(limit);
        let joined = hits
            .into_iter()
            .map(|h| format!("{}:{}:{}", h.display_path, h.line_no, h.line_text))
            .collect::<Vec<_>>()
            .join("\n");
        let trunc = truncate_head(&joined, DEFAULT_MAX_LINES, DEFAULT_MAX_BYTES);
        let mut text = trunc.text;
        if hit_limit {
            text.push_str(&format!(
                "\n\n[Reached match limit ({limit}). Narrow path or pattern for more.]"
            ));
        }
        text
    };

    if !skipped_errors.is_empty() {
        skipped_errors.sort();
        let sample: Vec<String> = skipped_errors.iter().take(5).cloned().collect();
        let more = if skipped_errors.len() > 5 {
            format!(" 等共 {} 个文件", skipped_errors.len())
        } else {
            String::new()
        };
        out.push_str(&format!(
            "\n\n[Note: Skipped unreadable or oversized-line file(s): {}{more}]",
            sample.join(", ")
        ));
    }
    out
}

/// `grep-searcher` 的流式行命中接收器，负责限流、去除换行与检测二进制退出信号。
struct MatchCollectorSink<'a> {
    display: &'a str,
    limit: usize,
    global_count: &'a AtomicUsize,
    hit_limit: &'a AtomicBool,
    local_hits: &'a mut Vec<GrepHit>,
    detected_binary: bool,
}

impl Sink for MatchCollectorSink<'_> {
    type Error = io::Error;

    fn matched(&mut self, _searcher: &Searcher, mat: &SinkMatch<'_>) -> Result<bool, io::Error> {
        let prev = self.global_count.fetch_add(1, Ordering::Relaxed);
        if prev >= self.limit {
            self.hit_limit.store(true, Ordering::Relaxed);
            return Ok(false);
        }

        let raw = mat.bytes();
        let trimmed = raw
            .strip_suffix(b"\r\n")
            .or_else(|| raw.strip_suffix(b"\n"))
            .unwrap_or(raw);
        let line_str = String::from_utf8_lossy(trimmed);
        let clipped: String = line_str.chars().take(MAX_DISPLAY_LINE_CHARS).collect();
        self.local_hits.push(GrepHit {
            display_path: self.display.to_string(),
            line_no: mat.line_number().unwrap_or(0),
            line_text: clipped,
        });
        Ok(true)
    }

    fn binary_data(
        &mut self,
        _searcher: &Searcher,
        _binary_byte_offset: u64,
    ) -> Result<bool, io::Error> {
        self.detected_binary = true;
        Ok(false)
    }
}

/// 并行全文搜索的跨线程共享上下文。
struct GrepShared {
    cancel: ScanCancel,
    cwd: PathBuf,
    matcher: Arc<RegexMatcher>,
    limit: usize,
    global_count: Arc<AtomicUsize>,
    hit_limit: Arc<AtomicBool>,
    all_hits: Mutex<Vec<GrepHit>>,
    skipped_errors: Mutex<Vec<String>>,
}

/// 为每个并行遍历线程构造带独立 `Searcher` 的访问器工厂。
struct GrepVisitorBuilder {
    shared: Arc<GrepShared>,
}

impl<'s> ParallelVisitorBuilder<'s> for GrepVisitorBuilder {
    fn build(&mut self) -> Box<dyn ParallelVisitor + 's> {
        Box::new(GrepVisitor {
            shared: Arc::clone(&self.shared),
            searcher: build_searcher(),
            local_hits: Vec::new(),
            local_errors: Vec::new(),
        })
    }
}

/// 单个并行搜索线程持有的复用搜索器与本地缓冲，析构时一次性合并回共享集合。
struct GrepVisitor {
    shared: Arc<GrepShared>,
    searcher: Searcher,
    local_hits: Vec<GrepHit>,
    local_errors: Vec<String>,
}

impl ParallelVisitor for GrepVisitor {
    fn visit(&mut self, entry: Result<DirEntry, Error>) -> WalkState {
        if self.shared.cancel.stopped() || self.shared.hit_limit.load(Ordering::Relaxed) {
            return WalkState::Quit;
        }
        let Ok(dent) = entry else {
            return WalkState::Continue;
        };
        if !dent.file_type().is_some_and(|ft| ft.is_file()) {
            return WalkState::Continue;
        }

        let path = dent.path();
        let display = format_display_path(&self.shared.cwd, path);
        let mut sink = MatchCollectorSink {
            display: &display,
            limit: self.shared.limit,
            global_count: &self.shared.global_count,
            hit_limit: &self.shared.hit_limit,
            local_hits: &mut self.local_hits,
            detected_binary: false,
        };

        if let Err(err) = self.shared.cancel.open(path).and_then(|file| {
            self.searcher
                .search_reader(&*self.shared.matcher, file, &mut sink)
        }) && self.local_errors.len() < 32
        {
            self.local_errors.push(format!("{display} ({err})"));
        }

        if self.shared.hit_limit.load(Ordering::Relaxed) {
            WalkState::Quit
        } else {
            WalkState::Continue
        }
    }
}

impl Drop for GrepVisitor {
    fn drop(&mut self) {
        if !self.local_hits.is_empty()
            && let Ok(mut guard) = self.shared.all_hits.lock()
        {
            guard.append(&mut self.local_hits);
        }
        if !self.local_errors.is_empty()
            && let Ok(mut guard) = self.shared.skipped_errors.lock()
        {
            guard.append(&mut self.local_errors);
        }
    }
}
