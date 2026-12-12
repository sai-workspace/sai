//! 【内置内核】【ApplyPatch 工具】迁移自 Codex 多文件结构化补丁编辑引擎，支持
//! `*** Begin Patch` / `*** Add File:` / `*** Update File:` / `*** Delete File:` / `*** Move to:`
//! 语法，具备全文件原子预校验、按规范路径排序多文件锁防死锁、BOM/CRLF 保留与 `ToolDiff` 渲染。

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use similar::TextDiff;

use crate::acp::ToolDiff;
use crate::kernel::ai::ContentBlock;

use super::exposure::ToolSearchMeta;
use super::{BoxFuture, KernelTool, ToolContext, ToolOutput, ToolRisk, resolve_safe_write_path};

/// 补丁单文件操作类型。
#[derive(Debug, Clone)]
enum PatchOp {
    Add {
        path: String,
        content: String,
    },
    Delete {
        path: String,
    },
    Update {
        path: String,
        move_to: Option<String>,
        hunks: Vec<UpdateHunk>,
    },
}

/// 单个 `@@` 补丁块（包含可选定位锚点与增删上下文行）。
#[derive(Debug, Clone, Default)]
struct UpdateHunk {
    anchor: Option<String>,
    lines: Vec<HunkLine>,
    is_end_of_file: bool,
}

#[derive(Debug, Clone)]
enum HunkLine {
    Context(String),
    Remove(String),
    Add(String),
}

/// 预校验通过后待落盘的单个文件变更计划。
struct StagedFileChange {
    display_path: String,
    abs_path: PathBuf,
    move_to_abs: Option<PathBuf>,
    delete_only: bool,
    old_lf: String,
    new_lf: String,
    final_disk_content: Option<String>,
}

/// 对标 Codex 的多文件原子补丁编辑工具。
pub struct ApplyPatchTool;

impl KernelTool for ApplyPatchTool {
    fn name(&self) -> &'static str {
        "apply_patch"
    }

    fn description(&self) -> &'static str {
        "Apply a multi-file Codex-format patch atomically (`*** Begin Patch` ... `*** End Patch`). Supports `*** Add File:`, `*** Update File:` (with optional `*** Move to:` and `@@` context hunks using ` `, `-`, `+` prefixes), and `*** Delete File:`. All hunks are validated before writing any file."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "patch": {
                    "type": "string",
                    "description": "Full patch text wrapped between `*** Begin Patch` and `*** End Patch`"
                }
            },
            "required": ["patch"]
        })
    }

    fn risk(&self) -> ToolRisk {
        ToolRisk::Edit
    }

    fn search_meta(&self) -> ToolSearchMeta {
        ToolSearchMeta {
            namespace: "coding",
            keywords: &["patch", "diff", "multi-file", "edit", "补丁", "批量修改"],
        }
    }

    fn title_for_args(&self, args: &Value) -> String {
        let Some(raw) = args["patch"].as_str() else {
            return "apply_patch".into();
        };
        let files: Vec<&str> = raw
            .lines()
            .filter_map(|line| {
                line.strip_prefix("*** Update File:")
                    .or_else(|| line.strip_prefix("*** Add File:"))
                    .or_else(|| line.strip_prefix("*** Delete File:"))
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            })
            .collect();
        match files.as_slice() {
            [] => "apply_patch".into(),
            [single] => (*single).to_string(),
            [first, rest @ ..] => format!("{first} (+{} files)", rest.len()),
        }
    }

    fn execute<'a>(
        &'a self,
        _call_id: &'a str,
        args: Value,
        ctx: ToolContext,
    ) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            let Some(raw_patch) = args["patch"]
                .as_str()
                .or_else(|| args["input"].as_str())
                .filter(|s| !s.trim().is_empty())
            else {
                return ToolOutput::err_text("apply_patch 参数缺失: patch 不能为空");
            };

            // 1. 解析并校验补丁语法结构
            let ops = match parse_patch(raw_patch) {
                Ok(parsed) if !parsed.is_empty() => parsed,
                Ok(_) => return ToolOutput::err_text("apply_patch 补丁未包含任何文件操作"),
                Err(msg) => return ToolOutput::err_text(format!("apply_patch 解析失败: {msg}")),
            };

            // 2. 校验所有涉及路径均严格位于工作区内（阻断 .. 穿越与符号链接逃逸），并按字典序加锁防死锁
            let mut lock_paths: BTreeSet<PathBuf> = BTreeSet::new();
            for op in &ops {
                match op {
                    PatchOp::Add { path, .. } | PatchOp::Delete { path } => {
                        match resolve_safe_write_path(&ctx.cwd, path) {
                            Ok(abs) => {
                                lock_paths.insert(abs);
                            }
                            Err(msg) => {
                                return ToolOutput::err_text(format!(
                                    "apply_patch 路径校验失败: {msg}"
                                ));
                            }
                        }
                    }
                    PatchOp::Update { path, move_to, .. } => {
                        match resolve_safe_write_path(&ctx.cwd, path) {
                            Ok(abs) => {
                                lock_paths.insert(abs);
                            }
                            Err(msg) => {
                                return ToolOutput::err_text(format!(
                                    "apply_patch 路径校验失败: {msg}"
                                ));
                            }
                        }
                        if let Some(dst) = move_to {
                            match resolve_safe_write_path(&ctx.cwd, dst) {
                                Ok(abs) => {
                                    lock_paths.insert(abs);
                                }
                                Err(msg) => {
                                    return ToolOutput::err_text(format!(
                                        "apply_patch 目标路径校验失败: {msg}"
                                    ));
                                }
                            }
                        }
                    }
                }
            }
            let lock_arcs: Vec<_> = lock_paths
                .iter()
                .map(|p| ctx.file_locks.lock_for(p))
                .collect();
            let mut guards = Vec::with_capacity(lock_arcs.len());
            for arc in &lock_arcs {
                guards.push(arc.lock().await);
            }
            if *ctx.cancel.borrow() {
                return ToolOutput::err_text("操作已取消");
            }

            // 3. 在内存中对全部文件变更执行原子预校验，任一文件失败均不落盘
            let staged = match stage_patch_ops(&ctx.cwd, &ops).await {
                Ok(list) => list,
                Err(msg) => return ToolOutput::err_text(format!("apply_patch 预校验失败: {msg}")),
            };

            // 4. 全部校验通过后依次落盘并组装结构化 ToolDiff 与摘要
            let mut diffs = Vec::with_capacity(staged.len());
            let mut summary_lines = Vec::with_capacity(staged.len() + 1);
            summary_lines.push(format!("Applied patch to {} file(s):", staged.len()));

            for change in staged {
                if change.delete_only {
                    if let Err(err) = tokio::fs::remove_file(&change.abs_path).await {
                        return ToolOutput::err_text(format!(
                            "删除文件 `{}` 失败: {err}",
                            change.display_path
                        ));
                    }
                    summary_lines.push(format!("D {}", change.display_path));
                } else if let Some(content) = change.final_disk_content {
                    let target = change.move_to_abs.as_deref().unwrap_or(&change.abs_path);
                    if let Some(parent) = target.parent()
                        && let Err(err) = tokio::fs::create_dir_all(parent).await
                    {
                        return ToolOutput::err_text(format!(
                            "创建目录 `{}` 失败: {err}",
                            parent.display()
                        ));
                    }
                    if let Err(err) = tokio::fs::write(target, content).await {
                        return ToolOutput::err_text(format!(
                            "写入文件 `{}` 失败: {err}",
                            change.display_path
                        ));
                    }
                    if let Some(dst) = &change.move_to_abs
                        && *dst != change.abs_path
                    {
                        let _ = tokio::fs::remove_file(&change.abs_path).await;
                    }
                    let tag = if change.old_lf.is_empty() { "A" } else { "M" };
                    let snippet = render_compact_diff(&change.old_lf, &change.new_lf, 24);
                    summary_lines.push(format!("{tag} {}\n{snippet}", change.display_path));
                }
                diffs.push(ToolDiff {
                    path: change.display_path,
                    old_text: change.old_lf,
                    new_text: change.new_lf,
                });
            }
            drop(guards);

            let text = summary_lines.join("\n");
            ToolOutput {
                content: vec![ContentBlock::Text { text: text.clone() }],
                is_error: false,
                display_output: text,
                diffs,
                images: Vec::new(),
                terminate: false,
                keep_open: false,
            }
        })
    }
}

/// 【个人助手】【审核补丁】解析工具参数，返回完整目标路径列表和是否包含删除或移动。
pub(crate) fn review_paths(args: &Value) -> Result<(Vec<String>, bool), String> {
    let patch = args["patch"].as_str().or_else(|| args["input"].as_str()).unwrap_or("");
    let mut paths = Vec::new();
    let mut removes = false;
    for op in parse_patch(patch)? {
        match op {
            PatchOp::Add { path, .. } => paths.push(path),
            PatchOp::Delete { path } => {
                paths.push(path);
                removes = true;
            }
            PatchOp::Update { path, move_to, .. } => {
                paths.push(path);
                if let Some(dest) = move_to {
                    paths.push(dest);
                    removes = true;
                }
            }
        }
    }
    Ok((paths, removes))
}

/// 解析 Codex `*** Begin Patch` ... `*** End Patch` 格式文本为结构化操作列表。
fn parse_patch(raw: &str) -> Result<Vec<PatchOp>, String> {
    let normalized = raw.replace("\r\n", "\n");
    let lines: Vec<&str> = normalized.lines().collect();

    // 1. 定位 Begin / End 边界（允许前后空行）
    let start_idx = lines
        .iter()
        .position(|l| l.trim() == "*** Begin Patch")
        .ok_or_else(|| "缺少 `*** Begin Patch` 起始标记".to_string())?;
    let end_idx = lines
        .iter()
        .rposition(|l| l.trim() == "*** End Patch")
        .ok_or_else(|| "缺少 `*** End Patch` 结束标记".to_string())?;
    if end_idx <= start_idx {
        return Err("`*** End Patch` 必须位于 `*** Begin Patch` 之后".into());
    }

    let mut ops = Vec::new();
    let mut i = start_idx + 1;
    while i < end_idx {
        let line = lines[i];
        if line.trim().is_empty() {
            i += 1;
            continue;
        }
        if let Some(rest) = line.strip_prefix("*** Add File:") {
            let path = rest.trim().to_string();
            if path.is_empty() {
                return Err("`*** Add File:` 缺少文件路径".into());
            }
            i += 1;
            let mut added_lines = Vec::new();
            while i < end_idx && !lines[i].starts_with("*** ") {
                let Some(content_line) = lines[i].strip_prefix('+') else {
                    return Err(format!(
                        "Add File `{path}` 第 {} 行必须以 `+` 开头",
                        i + 1
                    ));
                };
                added_lines.push(content_line);
                i += 1;
            }
            let mut content = added_lines.join("\n");
            if !added_lines.is_empty() {
                content.push('\n');
            }
            ops.push(PatchOp::Add { path, content });
        } else if let Some(rest) = line.strip_prefix("*** Delete File:") {
            let path = rest.trim().to_string();
            if path.is_empty() {
                return Err("`*** Delete File:` 缺少文件路径".into());
            }
            ops.push(PatchOp::Delete { path });
            i += 1;
        } else if let Some(rest) = line.strip_prefix("*** Update File:") {
            let path = rest.trim().to_string();
            if path.is_empty() {
                return Err("`*** Update File:` 缺少文件路径".into());
            }
            i += 1;
            let mut move_to = None;
            if i < end_idx
                && let Some(dst) = lines[i].strip_prefix("*** Move to:")
            {
                let dst_trimmed = dst.trim();
                if dst_trimmed.is_empty() {
                    return Err(format!("Update File `{path}` 的 `*** Move to:` 路径为空"));
                }
                move_to = Some(dst_trimmed.to_string());
                i += 1;
            }
            let mut hunks = Vec::new();
            let mut current: Option<UpdateHunk> = None;
            while i < end_idx && !lines[i].starts_with("*** ") {
                let cur_line = lines[i];
                if cur_line == "*** End of File" {
                    if let Some(h) = current.as_mut() {
                        h.is_end_of_file = true;
                    }
                    i += 1;
                    continue;
                }
                if let Some(after_at) = cur_line.strip_prefix("@@") {
                    if let Some(prev) = current.take()
                        && !prev.lines.is_empty()
                    {
                        hunks.push(prev);
                    }
                    let anchor_text = after_at.trim();
                    current = Some(UpdateHunk {
                        anchor: (!anchor_text.is_empty()).then(|| anchor_text.to_string()),
                        lines: Vec::new(),
                        is_end_of_file: false,
                    });
                } else {
                    let hunk = current.get_or_insert_with(UpdateHunk::default);
                    if let Some(body) = cur_line.strip_prefix(' ') {
                        hunk.lines.push(HunkLine::Context(body.to_string()));
                    } else if let Some(body) = cur_line.strip_prefix('-') {
                        hunk.lines.push(HunkLine::Remove(body.to_string()));
                    } else if let Some(body) = cur_line.strip_prefix('+') {
                        hunk.lines.push(HunkLine::Add(body.to_string()));
                    } else if cur_line.is_empty() {
                        hunk.lines.push(HunkLine::Context(String::new()));
                    } else {
                        return Err(format!(
                            "Update File `{path}` 第 {} 行前缀非法（需为 ` ` / `-` / `+` / `@@`）: {cur_line}",
                            i + 1
                        ));
                    }
                }
                i += 1;
            }
            if let Some(last) = current
                && !last.lines.is_empty()
            {
                hunks.push(last);
            }
            if hunks.is_empty() && move_to.is_none() {
                return Err(format!("Update File `{path}` 没有任何修改 hunk"));
            }
            ops.push(PatchOp::Update {
                path,
                move_to,
                hunks,
            });
        } else {
            return Err(format!("补丁第 {} 行包含未识别头部: {line}", i + 1));
        }
    }
    Ok(ops)
}

/// 在内存中预校验并计算所有文件变更结果，全部通过后才统一落盘。
async fn stage_patch_ops(cwd: &Path, ops: &[PatchOp]) -> Result<Vec<StagedFileChange>, String> {
    let mut staged = Vec::with_capacity(ops.len());
    for op in ops {
        match op {
            PatchOp::Add { path, content } => {
                let abs = resolve_safe_write_path(cwd, path)?;
                if tokio::fs::try_exists(&abs).await.unwrap_or(false) {
                    return Err(format!("待新增文件 `{path}` 已存在，请改用 `*** Update File:`"));
                }
                staged.push(StagedFileChange {
                    display_path: path.clone(),
                    abs_path: abs,
                    move_to_abs: None,
                    delete_only: false,
                    old_lf: String::new(),
                    new_lf: content.clone(),
                    final_disk_content: Some(content.clone()),
                });
            }
            PatchOp::Delete { path } => {
                let abs = resolve_safe_write_path(cwd, path)?;
                let raw = tokio::fs::read_to_string(&abs)
                    .await
                    .map_err(|e| format!("无法读取待删除文件 `{path}`: {e}"))?;
                let (_, body) = strip_bom(&raw);
                staged.push(StagedFileChange {
                    display_path: path.clone(),
                    abs_path: abs,
                    move_to_abs: None,
                    delete_only: true,
                    old_lf: body.replace("\r\n", "\n"),
                    new_lf: String::new(),
                    final_disk_content: None,
                });
            }
            PatchOp::Update {
                path,
                move_to,
                hunks,
            } => {
                let abs = resolve_safe_write_path(cwd, path)?;
                let raw = tokio::fs::read_to_string(&abs)
                    .await
                    .map_err(|e| format!("无法读取待更新文件 `{path}`: {e}"))?;
                let (bom, body) = strip_bom(&raw);
                let had_crlf = body.contains("\r\n");
                let old_lf = body.replace("\r\n", "\n");
                let new_lf = apply_update_hunks(&old_lf, hunks, path)?;
                let restored = if had_crlf {
                    new_lf.replace('\n', "\r\n")
                } else {
                    new_lf.clone()
                };
                let display_path = move_to.clone().unwrap_or_else(|| path.clone());
                let move_to_abs = match move_to.as_deref() {
                    Some(dst) => Some(resolve_safe_write_path(cwd, dst)?),
                    None => None,
                };
                staged.push(StagedFileChange {
                    display_path,
                    abs_path: abs,
                    move_to_abs,
                    delete_only: false,
                    old_lf,
                    new_lf,
                    final_disk_content: Some(format!("{bom}{restored}")),
                });
            }
        }
    }
    Ok(staged)
}

/// 将多个 `UpdateHunk` 按顺序应用到规范化 LF 文本上（支持精确行匹配与行尾空白宽松回退匹配）。
fn apply_update_hunks(base_lf: &str, hunks: &[UpdateHunk], path: &str) -> Result<String, String> {
    let had_trailing_newline = base_lf.ends_with('\n');
    let mut file_lines: Vec<String> = if base_lf.is_empty() {
        Vec::new()
    } else {
        base_lf.lines().map(String::from).collect()
    };

    let mut search_from = 0usize;
    for (hunk_idx, hunk) in hunks.iter().enumerate() {
        let mut old_seq: Vec<&str> = Vec::new();
        let mut new_seq: Vec<String> = Vec::new();
        for item in &hunk.lines {
            match item {
                HunkLine::Context(s) => {
                    old_seq.push(s.as_str());
                    new_seq.push(s.clone());
                }
                HunkLine::Remove(s) => {
                    old_seq.push(s.as_str());
                }
                HunkLine::Add(s) => {
                    new_seq.push(s.clone());
                }
            }
        }

        // 1. 若提供 `@@ anchor`，先从游标向后定位锚点行以缩小查找起点
        if let Some(anchor) = &hunk.anchor
            && let Some(pos) = find_anchor_line(&file_lines, anchor, search_from)
        {
            search_from = pos;
        }

        // 2. 纯新增 hunk 直接在文件末尾或锚点后追加；其余按精确 -> 去尾空白 -> 去首尾空白三档匹配
        if old_seq.is_empty() {
            let insert_at = if hunk.is_end_of_file {
                file_lines.len()
            } else {
                search_from.min(file_lines.len())
            };
            file_lines.splice(insert_at..insert_at, new_seq.clone());
            search_from = insert_at + new_seq.len();
            continue;
        }

        let Some(match_pos) = find_subsequence(&file_lines, &old_seq, search_from, hunk.is_end_of_file)
            .or_else(|| find_subsequence(&file_lines, &old_seq, 0, hunk.is_end_of_file))
        else {
            return Err(format!(
                "文件 `{path}` 第 {} 个 hunk 上下文未匹配，请先用 `read` 确认最新行内容",
                hunk_idx + 1
            ));
        };

        let end = match_pos + old_seq.len();
        file_lines.splice(match_pos..end, new_seq.clone());
        search_from = match_pos + new_seq.len();
    }

    let mut joined = file_lines.join("\n");
    if (had_trailing_newline || !file_lines.is_empty()) && !joined.is_empty() {
        joined.push('\n');
    }
    Ok(joined)
}

fn find_anchor_line(lines: &[String], anchor: &str, from: usize) -> Option<usize> {
    let trimmed = anchor.trim();
    lines
        .iter()
        .enumerate()
        .skip(from)
        .find(|(_, l)| l.trim() == trimmed)
        .or_else(|| {
            lines
                .iter()
                .enumerate()
                .skip(from)
                .find(|(_, l)| l.contains(trimmed))
        })
        .map(|(idx, _)| idx)
}

fn find_subsequence(
    haystack: &[String],
    needle: &[&str],
    start: usize,
    prefer_eof: bool,
) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    let last_start = haystack.len() - needle.len();
    if start > last_start {
        return None;
    }
    let candidates: Vec<usize> = if prefer_eof {
        (start..=last_start).rev().collect()
    } else {
        (start..=last_start).collect()
    };

    // 1. 严格逐行匹配
    for &pos in &candidates {
        if (0..needle.len()).all(|k| haystack[pos + k] == needle[k]) {
            return Some(pos);
        }
    }
    // 2. 忽略行尾空白匹配
    for &pos in &candidates {
        if (0..needle.len()).all(|k| haystack[pos + k].trim_end() == needle[k].trim_end()) {
            return Some(pos);
        }
    }
    // 3. 忽略首尾空白匹配（仅当全文唯一命中时启用，避免误改重复代码段）
    let loose_hits: Vec<usize> = candidates
        .into_iter()
        .filter(|&pos| (0..needle.len()).all(|k| haystack[pos + k].trim() == needle[k].trim()))
        .collect();
    if loose_hits.len() == 1 {
        Some(loose_hits[0])
    } else {
        None
    }
}

fn strip_bom(raw: &str) -> (&str, &str) {
    if let Some(rest) = raw.strip_prefix('\u{feff}') {
        ("\u{feff}", rest)
    } else {
        ("", raw)
    }
}

fn render_compact_diff(old_lf: &str, new_lf: &str, max_lines: usize) -> String {
    let diff = TextDiff::from_lines(old_lf, new_lf);
    let mut lines = Vec::new();
    for change in diff.iter_all_changes() {
        let sign = match change.tag() {
            similar::ChangeTag::Delete => "-",
            similar::ChangeTag::Insert => "+",
            similar::ChangeTag::Equal => continue,
        };
        let text = change.to_string();
        lines.push(format!("  {sign}{}", text.trim_end_matches('\n')));
        if lines.len() >= max_lines {
            lines.push("  ...(diff truncated)".into());
            break;
        }
    }
    lines.join("\n")
}
