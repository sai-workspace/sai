//! 【内置内核】【Edit 工具】参考 pi 实现多块精确非重叠文本替换、BOM/CRLF 行尾无损保留、
//! 并发文件写锁保护与 `ToolDiff` 结构化差异生成。

use serde_json::{Value, json};
use similar::TextDiff;

use crate::acp::ToolDiff;
use crate::kernel::ai::ContentBlock;

use super::{BoxFuture, KernelTool, ToolContext, ToolOutput, ToolRisk};

/// 单条目标替换片段。
#[derive(Debug, Clone)]
pub struct EditPatch {
    pub old_text: String,
    pub new_text: String,
}

/// 内置文件精确编辑工具。
pub struct EditTool;

impl KernelTool for EditTool {
    fn name(&self) -> &'static str {
        "edit"
    }

    fn description(&self) -> &'static str {
        "Edit a single file using exact text replacement. Every edits[].oldText must match a unique, non-overlapping region of the original file. Also accepts legacy top-level oldText/newText fields for single-block replacement."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": {
                    "type": "string",
                    "description": "Path to the file to edit (relative or absolute)"
                },
                "edits": {
                    "type": "array",
                    "description": "One or more targeted non-overlapping replacements against the original file",
                    "items": {
                        "type": "object",
                        "properties": {
                            "oldText": {
                                "type": "string",
                                "description": "Exact unique text in the original file to replace"
                            },
                            "newText": {
                                "type": "string",
                                "description": "Replacement text"
                            }
                        },
                        "required": ["oldText", "newText"]
                    }
                },
                "oldText": {
                    "type": "string",
                    "description": "Optional single-edit shorthand: exact text to replace"
                },
                "newText": {
                    "type": "string",
                    "description": "Optional single-edit shorthand: replacement text"
                }
            },
            "required": ["path"]
        })
    }

    fn risk(&self) -> ToolRisk {
        ToolRisk::Edit
    }

    fn title_for_args(&self, args: &Value) -> String {
        args["path"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("edit")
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
                return ToolOutput::err_text("edit 参数缺失: path 不能为空");
            };
            let patches = match parse_edit_patches(&args) {
                Ok(p) => p,
                Err(msg) => return ToolOutput::err_text(msg),
            };
            let abs = match ctx.write_scope.resolve(&ctx.cwd, raw_path) {
                Ok(p) => p,
                Err(msg) => return ToolOutput::err_text(format!("edit 路径校验失败: {msg}")),
            };

            // 1. 获取目标路径写锁并读取原文
            let file_lock = ctx.file_locks.lock_for(&abs);
            let _guard = file_lock.lock().await;
            if *ctx.cancel.borrow() {
                return ToolOutput::err_text("操作已取消");
            }

            let raw_content = match tokio::fs::read_to_string(&abs).await {
                Ok(c) => c,
                Err(err) => {
                    return ToolOutput::err_text(format!("无法读取待编辑文件 `{raw_path}`: {err}"));
                }
            };

            // 2. 剥离 BOM 并记录原始行尾，在统一 LF 空间下应用全部非重叠替换
            let (bom, body) = strip_bom(&raw_content);
            let original_crlf = detect_crlf(body);
            let base_lf = normalize_to_lf(body);
            let new_lf = match apply_edits_normalized(&base_lf, &patches, raw_path) {
                Ok(updated) => updated,
                Err(msg) => return ToolOutput::err_text(msg),
            };
            if new_lf == base_lf {
                return ToolOutput::err_text(format!(
                    "编辑未对 `{raw_path}` 产生任何变化（替换内容与原文完全相同）"
                ));
            }

            // 3. 还原 BOM 与原始换行符写回磁盘
            let final_content = format!("{bom}{}", restore_line_endings(&new_lf, original_crlf));
            if ctx.write_scope.resolve(&ctx.cwd, raw_path).as_ref() != Ok(&abs) {
                return ToolOutput::err_text("编辑目标已变化，请重新发起操作");
            }
            if let Err(err) = tokio::fs::write(&abs, final_content).await {
                return ToolOutput::err_text(format!("写回文件 `{raw_path}` 失败: {err}"));
            }

            let patch_summary = render_compact_diff(&base_lf, &new_lf, 40);
            let msg = format!(
                "Successfully replaced {} block(s) in {raw_path}.\n{patch_summary}",
                patches.len()
            );
            ToolOutput {
                content: vec![ContentBlock::Text { text: msg.clone() }],
                is_error: false,
                display_output: msg,
                diffs: vec![ToolDiff {
                    path: raw_path.to_string(),
                    old_text: base_lf,
                    new_text: new_lf,
                }],
                images: Vec::new(),
                terminate: false,
                keep_open: false,
            }
        })
    }
}

/// 对统一 LF 内容应用多块非重叠替换（精确匹配失败时自动尝试去行尾空白宽松匹配）。
///
/// 参数:
/// - `base_lf`: 归一化为 LF 换行的原文
/// - `patches`: 替换块列表
/// - `display_path`: 用于错误提示的文件路径
///
/// 返回:
/// - 替换后的 LF 文本或清晰错误原因
pub fn apply_edits_normalized(
    base_lf: &str,
    patches: &[EditPatch],
    display_path: &str,
) -> Result<String, String> {
    let mut located: Vec<(usize, usize, String)> = Vec::with_capacity(patches.len());

    // 1. 针对每条替换块在原始文本中定位唯一匹配区间
    for (idx, patch) in patches.iter().enumerate() {
        let old_lf = normalize_to_lf(&patch.old_text);
        let new_lf = normalize_to_lf(&patch.new_text);
        if old_lf.is_empty() {
            return Err(format!("edits[{idx}].oldText 不能为空"));
        }
        let matches: Vec<(usize, usize)> = base_lf
            .match_indices(&old_lf)
            .map(|(start, s)| (start, start + s.len()))
            .collect();

        let span = match matches.len() {
            1 => matches[0],
            n if n > 1 => {
                return Err(format!(
                    "edits[{idx}] 在 `{display_path}` 中命中 {n} 处，请补充更多上下文行以保证唯一匹配"
                ));
            }
            _ => match find_unique_trimmed_line_match(base_lf, &old_lf) {
                Ok(span) => span,
                Err(reason) => {
                    return Err(format!(
                        "edits[{idx}] 未能在 `{display_path}` 中找到目标文本：{reason}"
                    ));
                }
            },
        };
        located.push((span.0, span.1, new_lf));
    }

    // 2. 按起始位置排序并拒绝重叠区间
    located.sort_by_key(|(start, _, _)| *start);
    for pair in located.windows(2) {
        if pair[0].1 > pair[1].0 {
            return Err(format!(
                "`{display_path}` 中存在相互重叠或嵌套的替换区间，请合并为单个 edit 块"
            ));
        }
    }

    // 3. 按原文区间一次性拼接新文本
    let mut out = String::with_capacity(base_lf.len());
    let mut cursor = 0usize;
    for (start, end, replacement) in located {
        out.push_str(&base_lf[cursor..start]);
        out.push_str(&replacement);
        cursor = end;
    }
    out.push_str(&base_lf[cursor..]);
    Ok(out)
}

fn find_unique_trimmed_line_match(base_lf: &str, old_lf: &str) -> Result<(usize, usize), String> {
    let base_lines = split_lines_with_offsets(base_lf);
    let needle: Vec<&str> = old_lf.split('\n').map(str::trim_end).collect();
    if needle.is_empty() || needle.len() > base_lines.len() {
        return Err("行尾空白归一化后仍无匹配".into());
    }
    let mut hits = Vec::new();
    for start_line in 0..=base_lines.len() - needle.len() {
        let matched = needle
            .iter()
            .enumerate()
            .all(|(i, n_line)| base_lines[start_line + i].text.trim_end() == *n_line);
        if matched {
            let byte_start = base_lines[start_line].start;
            let byte_end = base_lines[start_line + needle.len() - 1].end;
            hits.push((byte_start, byte_end));
        }
    }
    match hits.len() {
        1 => Ok(hits[0]),
        0 => Err("请先使用 `read` 核对当前文件精确内容".into()),
        n => Err(format!("忽略行尾空白后命中 {n} 处，请提供更多上下文行")),
    }
}

struct LineSpan<'a> {
    text: &'a str,
    start: usize,
    end: usize,
}

fn split_lines_with_offsets(s: &str) -> Vec<LineSpan<'_>> {
    let mut out = Vec::new();
    let mut start = 0usize;
    for part in s.split('\n') {
        let end = start + part.len();
        out.push(LineSpan {
            text: part,
            start,
            end,
        });
        start = end + 1;
    }
    out
}

fn parse_edit_patches(args: &Value) -> Result<Vec<EditPatch>, String> {
    let mut out = Vec::new();
    if let Some(arr) = args.get("edits").and_then(Value::as_array) {
        for (i, item) in arr.iter().enumerate() {
            let old_text = item["oldText"]
                .as_str()
                .or_else(|| item["old_text"].as_str())
                .ok_or_else(|| format!("edits[{i}] 缺少字符串字段 oldText"))?;
            let new_text = item["newText"]
                .as_str()
                .or_else(|| item["new_text"].as_str())
                .ok_or_else(|| format!("edits[{i}] 缺少字符串字段 newText"))?;
            out.push(EditPatch {
                old_text: old_text.to_string(),
                new_text: new_text.to_string(),
            });
        }
    }
    if let (Some(old_text), Some(new_text)) = (
        args.get("oldText")
            .or_else(|| args.get("old_text"))
            .and_then(Value::as_str),
        args.get("newText")
            .or_else(|| args.get("new_text"))
            .and_then(Value::as_str),
    ) {
        out.push(EditPatch {
            old_text: old_text.to_string(),
            new_text: new_text.to_string(),
        });
    }
    if out.is_empty() {
        return Err("edit 参数无效：请提供非空 edits 数组或 oldText/newText 字段".into());
    }
    Ok(out)
}

fn strip_bom(s: &str) -> (&str, &str) {
    if let Some(rest) = s.strip_prefix('\u{feff}') {
        ("\u{feff}", rest)
    } else {
        ("", s)
    }
}

fn detect_crlf(s: &str) -> bool {
    let crlf = s.matches("\r\n").count();
    let lf = s.matches('\n').count();
    crlf > 0 && crlf * 2 >= lf
}

fn normalize_to_lf(s: &str) -> String {
    s.replace("\r\n", "\n").replace('\r', "\n")
}

fn restore_line_endings(lf: &str, crlf: bool) -> String {
    if crlf {
        lf.replace('\n', "\r\n")
    } else {
        lf.to_string()
    }
}

fn render_compact_diff(old_lf: &str, new_lf: &str, max_lines: usize) -> String {
    let diff = TextDiff::from_lines(old_lf, new_lf);
    let unified = diff.unified_diff().context_radius(2).to_string();
    let lines: Vec<&str> = unified.lines().collect();
    if lines.len() <= max_lines {
        return unified;
    }
    let mut clipped = lines[..max_lines].join("\n");
    clipped.push_str(&format!(
        "\n... ({} more diff lines)",
        lines.len() - max_lines
    ));
    clipped
}
