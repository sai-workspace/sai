//! 【内置内核】【Read 工具】支持文本文件按行偏移分页读取、超长截断续读提示，以及图片文件多模态读取。

use base64::Engine;
use serde_json::{Value, json};

use crate::acp::ToolImage;
use crate::completion::{is_sai_builtin_uri, read_builtin_skill_by_uri};
use crate::kernel::ai::ContentBlock;

use super::image_norm::normalize_image_for_llm;
use super::truncate::{DEFAULT_MAX_BYTES, DEFAULT_MAX_LINES, format_size, truncate_head};
use super::{BoxFuture, KernelTool, ToolContext, ToolOutput, ToolRisk, resolve_tool_path};

/// 内置文件读取工具（支持文本分页与多模态图片）。
pub struct ReadTool;

impl KernelTool for ReadTool {
    fn name(&self) -> &'static str {
        "read"
    }

    fn description(&self) -> &'static str {
        "Read the contents of a file. Supports text files and images (jpg, png, gif, webp, bmp). For text files, output is truncated to 2000 lines or 50KB (whichever is hit first). Use offset (1-based line number) and limit to read large files in chunks."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": {
                    "type": "string",
                    "description": "Path to the file to read (relative or absolute)"
                },
                "offset": {
                    "type": "integer",
                    "description": "Line number to start reading from (1-indexed)"
                },
                "limit": {
                    "type": "integer",
                    "description": "Maximum number of lines to read"
                }
            },
            "required": ["path"]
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
            .unwrap_or("read")
            .to_string()
    }

    fn execute<'a>(
        &'a self,
        _call_id: &'a str,
        args: Value,
        ctx: ToolContext,
    ) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            let Some(raw_path) = args["path"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return ToolOutput::err_text("read 参数缺失: path 不能为空");
            };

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
                return format_paged_text(body, &args);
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
            format_paged_text(&text, &args)
        })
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
