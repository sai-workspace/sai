//! 【内置内核】【Read 工具】支持单文件与多文件批量读取、文本按行分页、超长截断续读提示，以及图片多模态读取。

use base64::Engine;
use serde_json::{Value, json};

use crate::acp::ToolImage;
use crate::completion::{is_sai_builtin_uri, read_builtin_skill_by_uri};
use crate::kernel::ai::ContentBlock;

use super::image_norm::normalize_image_for_llm;
use super::truncate::{DEFAULT_MAX_BYTES, DEFAULT_MAX_LINES, format_size, truncate_head};
use super::{BoxFuture, KernelTool, ToolContext, ToolOutput, ToolRisk, resolve_tool_path};

/// 单次 read 调用允许读取的最大文件数量，避免批量请求耗尽文件句柄或上下文。
const MAX_READ_PATHS: usize = 64;

/// 内置文件读取工具（支持文本分页、多文件批量与多模态图片）。
pub struct ReadTool;

impl KernelTool for ReadTool {
    fn name(&self) -> &'static str {
        "read"
    }

    fn description(&self) -> &'static str {
        "Read the contents of one or more files. Supports text files and images (jpg, png, gif, webp, bmp). Pass `paths` to read multiple files in one call. For text files, output is truncated to 2000 lines or 50KB per file (whichever is hit first). Use offset (1-based line number) and limit to read large files in chunks."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": {
                    "type": "string",
                    "description": "Path to a single file to read (relative or absolute). Use `paths` for multiple files."
                },
                "paths": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": format!("Paths of multiple files to read in one call (text and/or images, up to {MAX_READ_PATHS} files).")
                },
                "offset": {
                    "type": "integer",
                    "description": "Line number to start reading from (1-indexed, applied to each text file)"
                },
                "limit": {
                    "type": "integer",
                    "description": "Maximum number of lines to read from each text file"
                }
            }
        })
    }

    fn risk(&self) -> ToolRisk {
        ToolRisk::Read
    }

    fn title_for_args(&self, args: &Value) -> String {
        if let Some(path) = args["path"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return path.to_string();
        }
        let mut paths = Vec::new();
        collect_paths(args, &mut paths);
        match paths.as_slice() {
            [] => "read".to_string(),
            [one] => one.clone(),
            [first, rest @ ..] => format!("{first} (+{} more)", rest.len()),
        }
    }

    fn execute<'a>(
        &'a self,
        _call_id: &'a str,
        args: Value,
        ctx: ToolContext,
    ) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            let paths = match collect_read_paths(&args) {
                Ok(paths) => paths,
                Err(err) => return ToolOutput::err_text(err),
            };
            // 1. 单文件沿用原有返回结构，批量路径聚合文本与图片块
            if paths.len() == 1 {
                return read_single(&paths[0], &args, &ctx).await;
            }
            read_multiple(paths, &args, &ctx).await
        })
    }
}

/// 【内置内核】【解析读取目标】从工具参数收集 path 与 paths 的字符串路径，按出现顺序去重追加到 paths。
fn collect_paths(args: &Value, paths: &mut Vec<String>) {
    let mut push = |raw: &str| {
        let raw = raw.trim();
        if !raw.is_empty() && !paths.iter().any(|existing| existing == raw) {
            paths.push(raw.to_string());
        }
    };
    match args.get("path") {
        Some(Value::String(raw)) => push(raw),
        Some(Value::Array(items)) => {
            for item in items {
                if let Some(raw) = item.as_str() {
                    push(raw);
                }
            }
        }
        _ => {}
    }
    if let Some(items) = args.get("paths").and_then(Value::as_array) {
        for item in items {
            if let Some(raw) = item.as_str() {
                push(raw);
            }
        }
    }
}

/// 【内置内核】【校验读取目标】解析并校验 read 参数中的全部路径，返回错误文本或去重后的路径列表。
pub(crate) fn collect_read_paths(args: &Value) -> Result<Vec<String>, String> {
    if let Some(path) = args.get("path")
        && !path.is_string()
        && !path.is_array()
    {
        return Err("read 参数错误: path 必须是字符串或字符串数组".into());
    }
    if let Some(paths) = args.get("paths")
        && !paths.is_array()
    {
        return Err("read 参数错误: paths 必须是字符串数组".into());
    }
    let mut paths = Vec::new();
    collect_paths(args, &mut paths);
    if paths.is_empty() {
        return Err("read 参数缺失: 需要提供 path 或 paths".into());
    }
    if paths.len() > MAX_READ_PATHS {
        return Err(format!(
            "read 一次最多读取 {MAX_READ_PATHS} 个文件，当前 {} 个",
            paths.len()
        ));
    }
    Ok(paths)
}

/// 【内置内核】【权限目标】提取 read 参数中全部待读取路径，缺失或无效时回退为当前目录以维持边界校验。
pub(crate) fn permission_targets(args: &Value) -> Vec<String> {
    let mut paths = Vec::new();
    collect_paths(args, &mut paths);
    if paths.is_empty() {
        vec![".".to_string()]
    } else {
        paths
    }
}

/// 【内置内核】【单文件读取】读取 raw_path 指定的文本、图片或内置技能文档，返回结构化工具产出。
async fn read_single(raw_path: &str, args: &Value, ctx: &ToolContext) -> ToolOutput {
    // 0. 原生支持读取 sai 内置技能只读虚拟路径（builtin://sai/<name>/SKILL.md），同步校验 Hidden 策略
    if is_sai_builtin_uri(raw_path) {
        let Some((skill_name, body)) = read_builtin_skill_by_uri(raw_path) else {
            return ToolOutput::err_text(format!(
                "未找到 sai 内置技能文档 `{raw_path}`，可调用 `skills_list` 查看所有内置技能"
            ));
        };
        if let Some(bridge) = &ctx.runtime_bridge {
            let (policy, jev_enabled) = bridge.skill_policy_state().await;
            if policy
                .resolve_exposure(&skill_name, true, jev_enabled)
                .is_hidden()
            {
                return ToolOutput::err_text(format!(
                    "内置技能 `{skill_name}` 已被当前 `skills` 策略配置为隐藏禁用（hidden）"
                ));
            }
            bridge.mark_skill_loaded(skill_name).await;
        }
        return format_paged_text(body, args);
    }

    let abs = resolve_tool_path(&ctx.cwd, raw_path);
    let meta = match tokio::fs::metadata(&abs).await {
        Ok(m) => m,
        Err(err) => {
            return ToolOutput::err_text(format!("无法访问文件 `{raw_path}`: {err}"));
        }
    };
    if meta.is_dir() {
        return ToolOutput::err_text(format!(
            "`{raw_path}` 是目录而非文件，请改用 `ls` 或 `find` 工具查看"
        ));
    }

    // 1. 若为常见栅格图片文件，先执行安全尺寸与体积降采样再按 Base64 多模态块返回
    if let Some(mime) = detect_image_mime(&abs) {
        if meta.len() > 20 * 1024 * 1024 {
            return ToolOutput::err_text(format!(
                "图片 `{raw_path}` 体积过大（{}），超过 20MB 限制",
                format_size(meta.len() as usize)
            ));
        }
        match tokio::fs::read(&abs).await {
            Ok(bytes) => {
                let orig_len = bytes.len();
                let norm = normalize_image_for_llm(&bytes, mime);
                let b64 = base64::engine::general_purpose::STANDARD.encode(&norm.bytes);
                let summary = match (norm.resized, norm.orig_dims, norm.final_dims) {
                    (true, Some((ow, oh)), Some((fw, fh))) => format!(
                        "Read image file `{raw_path}` ({}, {ow}×{oh} -> resized to {fw}×{fh}, {}; original {})",
                        norm.mime_type,
                        format_size(norm.bytes.len()),
                        format_size(orig_len),
                    ),
                    (_, Some((ow, oh)), _) => format!(
                        "Read image file `{raw_path}` ({}, {ow}×{oh}, {})",
                        norm.mime_type,
                        format_size(norm.bytes.len()),
                    ),
                    _ => format!(
                        "Read image file `{raw_path}` ({}, {})",
                        norm.mime_type,
                        format_size(norm.bytes.len()),
                    ),
                };
                return ToolOutput {
                    content: vec![
                        ContentBlock::Text {
                            text: summary.clone(),
                        },
                        ContentBlock::Image {
                            mime_type: norm.mime_type.clone(),
                            data: b64.clone(),
                        },
                    ],
                    is_error: false,
                    display_output: summary,
                    diffs: Vec::new(),
                    images: vec![ToolImage {
                        path: Some(abs.to_string_lossy().into_owned()),
                        mime_type: Some(norm.mime_type),
                        base64_data: Some(b64),
                    }],
                    terminate: false,
                    keep_open: false,
                };
            }
            Err(err) => {
                return ToolOutput::err_text(format!("读取图片 `{raw_path}` 失败: {err}"));
            }
        }
    }

    // 2. 读取文本文件并按 offset/limit 与默认行/字节上限截断
    let bytes = match tokio::fs::read(&abs).await {
        Ok(b) => b,
        Err(err) => {
            return ToolOutput::err_text(format!("读取文件 `{raw_path}` 失败: {err}"));
        }
    };
    if bytes.iter().take(8192).any(|&b| b == 0) {
        return ToolOutput::err_text(format!(
            "`{raw_path}` 疑似二进制文件（{}），无法按文本读取",
            format_size(bytes.len())
        ));
    }
    let text = String::from_utf8_lossy(&bytes);
    format_paged_text(&text, args)
}

/// 【内置内核】【批量读取】按顺序读取 paths 中每个文件，聚合文本分节与多模态图片块，单文件失败不中断其余文件。
async fn read_multiple(paths: Vec<String>, args: &Value, ctx: &ToolContext) -> ToolOutput {
    let total = paths.len();
    let mut content: Vec<ContentBlock> = Vec::new();
    let mut images: Vec<ToolImage> = Vec::new();
    let mut summary: Vec<String> = Vec::new();
    let mut ok_files = 0usize;
    let mut image_files = 0usize;
    let mut error_files = 0usize;

    for raw in paths {
        let out = read_single(&raw, args, ctx).await;
        if out.is_error {
            error_files += 1;
            let err = out
                .content
                .iter()
                .filter_map(|block| match block {
                    ContentBlock::Text { text } => Some(text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n");
            let err = if err.trim().is_empty() {
                out.display_output.clone()
            } else {
                err
            };
            summary.push(format!("✕ {raw}: {}", clip_first_line(&err, 160)));
            content.push(ContentBlock::Text {
                text: format!("=== {raw} ===\n{err}"),
            });
            continue;
        }

        ok_files += 1;
        images.extend(out.images.iter().cloned());
        let has_image = out
            .content
            .iter()
            .any(|block| matches!(block, ContentBlock::Image { .. }));
        if has_image {
            image_files += 1;
        }
        // 1. 按文件拼接统一标题，保留文本正文与图片块的相对顺序
        let mut header = true;
        let mut text_lines = 0usize;
        let mut text_bytes = 0usize;
        for block in out.content {
            match block {
                ContentBlock::Text { text } => {
                    text_lines += text.lines().count().max(1);
                    text_bytes += text.len();
                    let text = if header {
                        format!("=== {raw} ===\n{text}")
                    } else {
                        text
                    };
                    header = false;
                    content.push(ContentBlock::Text { text });
                }
                ContentBlock::Image { mime_type, data } => {
                    if header {
                        content.push(ContentBlock::Text {
                            text: format!("=== {raw} ==="),
                        });
                        header = false;
                    }
                    content.push(ContentBlock::Image { mime_type, data });
                }
                other => content.push(other),
            }
        }
        if has_image {
            summary.push(clip_first_line(&out.display_output, 200));
        } else {
            summary.push(format!(
                "Read {raw}: {text_lines} lines, {}",
                format_size(text_bytes)
            ));
        }
    }

    // 2. 仅当全部文件都失败时标记错误，部分失败在摘要和文本分节中逐项提示
    let display_output = if ok_files == 0 {
        format!("Read {total} files failed:\n{}", summary.join("\n"))
    } else {
        format!(
            "Read {total} files ({ok_files} ok, {image_files} images, {error_files} failed):\n{}",
            summary.join("\n")
        )
    };
    ToolOutput {
        content,
        is_error: ok_files == 0,
        display_output,
        diffs: Vec::new(),
        images,
        terminate: false,
        keep_open: false,
    }
}

/// 【内置内核】【摘要压缩】取 text 的首个非空行并按字符数截断到 max_chars，返回单行摘要素材。
fn clip_first_line(text: &str, max_chars: usize) -> String {
    let line = text
        .lines()
        .find(|line| !line.trim().is_empty())
        .unwrap_or(text)
        .trim();
    if line.chars().count() <= max_chars {
        line.to_string()
    } else {
        format!("{}…", line.chars().take(max_chars).collect::<String>())
    }
}

/// 按 `offset`/`limit` 与行/字节上限格式化文本内容（供磁盘文件与 `builtin://sai/` 内置技能共用）。
fn format_paged_text(text: &str, args: &Value) -> ToolOutput {
    let all_lines: Vec<&str> = text.split('\n').collect();
    let total_lines = all_lines.len();

    let offset = args["offset"]
        .as_u64()
        .map(|n| n.max(1) as usize)
        .unwrap_or(1);
    if offset > total_lines {
        return ToolOutput::err_text(format!("offset={offset} 超出文件总行数 ({total_lines})"));
    }
    let start_idx = offset - 1;
    let user_limit = args["limit"].as_u64().map(|n| n.max(1) as usize);
    let end_idx = match user_limit {
        Some(lim) => (start_idx + lim).min(total_lines),
        None => total_lines,
    };

    let sliced = all_lines[start_idx..end_idx].join("\n");
    let trunc = truncate_head(&sliced, DEFAULT_MAX_LINES, DEFAULT_MAX_BYTES);
    let shown_end = offset + trunc.output_lines.saturating_sub(1);

    let mut out = trunc.text;
    if trunc.truncated {
        let next_offset = shown_end + 1;
        let reason = trunc.truncated_by.unwrap_or("bytes");
        out.push_str(&format!(
            "\n\n[Showing lines {offset}-{shown_end} of {total_lines} ({reason} limit, {}/{}). Use offset={next_offset} to continue.]",
            format_size(trunc.output_bytes),
            format_size(trunc.total_bytes),
        ));
    } else if end_idx < total_lines {
        let remaining = total_lines - end_idx;
        let next_offset = end_idx + 1;
        out.push_str(&format!(
            "\n\n[{remaining} more lines in file. Use offset={next_offset} to continue.]"
        ));
    }
    ToolOutput::ok_text(out)
}

fn detect_image_mime(path: &std::path::Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        "bmp" => Some("image/bmp"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kernel::tests_unit_helpers::make_tool_ctx;

    /// 【内置内核】【测试目录】创建带唯一进程与随机后缀的临时工作目录，返回目录路径。
    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "sai-read-test-{tag}-{}-{}",
            std::process::id(),
            rand::random::<u32>()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// 【内置内核】【批量读取】无参数，验证多文本与图片文件一次读取、图片块顺序和摘要内容，无返回值。
    #[tokio::test]
    async fn reads_multiple_text_and_image_files_in_one_call() {
        let ws = temp_dir("multi");
        std::fs::write(ws.join("one.txt"), "ONE_LINE_1\nONE_LINE_2").unwrap();
        std::fs::write(ws.join("two.txt"), "TWO_LINE").unwrap();
        std::fs::write(ws.join("shot.png"), b"fake-png-bytes").unwrap();
        std::fs::write(ws.join("second.jpg"), b"second-jpg-bytes").unwrap();
        let ctx = make_tool_ctx(ws.clone());

        let out = ReadTool
            .execute(
                "c1",
                json!({ "paths": ["one.txt", "two.txt", "shot.png", "second.jpg"] }),
                ctx,
            )
            .await;
        assert!(!out.is_error, "{}", out.display_output);
        assert!(out.display_output.contains("4 files"));
        assert!(out.display_output.contains("2 images"));
        assert_eq!(out.images.len(), 2);
        let texts = out
            .content
            .iter()
            .filter_map(|block| match block {
                ContentBlock::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(texts.contains("=== one.txt ===") && texts.contains("ONE_LINE_2"));
        assert!(texts.contains("=== two.txt ===") && texts.contains("TWO_LINE"));
        assert!(texts.contains("=== shot.png ===") && texts.contains("Read image file"));
        assert!(texts.contains("=== second.jpg ===") && texts.contains("second.jpg"));
        let image_mimes: Vec<_> = out
            .content
            .iter()
            .filter_map(|block| match block {
                ContentBlock::Image { mime_type, .. } => Some(mime_type.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(image_mimes, ["image/png", "image/jpeg"]);

        let _ = std::fs::remove_dir_all(&ws);
    }

    /// 【内置内核】【部分失败】无参数，验证缺失文件不阻断其余文件读取、全失败才返回错误，无返回值。
    #[tokio::test]
    async fn partial_failure_keeps_successful_files_and_all_failure_sets_error() {
        let ws = temp_dir("partial");
        std::fs::write(ws.join("ok.txt"), "OK_BODY").unwrap();
        let ctx = make_tool_ctx(ws.clone());

        let partial = ReadTool
            .execute(
                "c1",
                json!({ "paths": ["ok.txt", "missing.txt"] }),
                ctx.clone(),
            )
            .await;
        assert!(!partial.is_error);
        assert!(partial.display_output.contains("1 ok"));
        assert!(partial.display_output.contains("1 failed"));
        assert!(partial.display_output.contains("missing.txt"));

        let failed = ReadTool
            .execute(
                "c2",
                json!({ "paths": ["missing-a.txt", "missing-b.txt"] }),
                ctx.clone(),
            )
            .await;
        assert!(failed.is_error);

        let empty = ReadTool.execute("c3", json!({}), ctx).await;
        assert!(empty.is_error && empty.display_output.contains("path"));
        let _ = std::fs::remove_dir_all(&ws);
    }
}
