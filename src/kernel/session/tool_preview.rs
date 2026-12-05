//! 【内置内核】【6 级高熵结构索引预览与双水位图片卸载】
//! 融合 `dsh-compaction-weave` `tool-preview.js` 与掘金《六种武器》“结构索引 ≠ 内容残片”原则：
//! - 纯 Rust 零外部依赖、有界线性扫描（最多 256 KiB / 8000 行，无 ReDoS）；
//! - 按 6 级优先级提炼可寻址目录与高熵诊断（带物理 1-based `[L#]` 行号），绝不把易误引的残缺数据当摘要；
//! - 识别 `isError: false` 但包含非零退出码或致命异常特征的伪成功命令输出；
//! - 提供双水位（>16 MiB 或 >24 张图片，保留最新 6 张热图）批量图片卸载规划，保护 KV Cache 不震荡。

use std::collections::HashSet;
use std::path::Path;

use crate::kernel::ai::{ContentBlock, LlmMessage};

use super::{SessionEntry, SessionEntryKind};

/// 预览扫描上限：单条输出最多扫描 256 KiB 与 8000 行，避免极端巨型输出卡顿主循环。
pub const MAX_PREVIEW_SCAN_BYTES: usize = 256 * 1024;
pub const MAX_PREVIEW_SCAN_LINES: usize = 8_000;
/// JSON 浅层大纲解析字节上限（160 KiB）。
pub const MAX_JSON_PREVIEW_BYTES: usize = 160 * 1024;

/// 双水位图片卸载阈值（对齐 Weave v0.8.0：`>16 MiB` 或 `>24` 张触发，保留最新 `6` 张且总字节回落至 `<= 8 MiB` 低水位防逐轮震荡）。
pub const IMAGE_OFFLOAD_MAX_BYTES: usize = 16 * 1024 * 1024;
pub const IMAGE_OFFLOAD_LOW_BYTES: usize = 8 * 1024 * 1024;
pub const IMAGE_OFFLOAD_MAX_COUNT: usize = 24;
pub const IMAGE_OFFLOAD_KEEP_RECENT: usize = 6;

/// 判断一条工具返回是否实质失败（包括 `is_error == true` 以及 `is_error == false` 但末尾带非零退出码的命令输出）。
pub fn looks_like_tool_failure(text: &str, is_error: bool) -> bool {
    if is_error {
        return true;
    }
    let tail = slice_tail_chars(text, 2_000);
    for line in tail.lines().rev().take(24) {
        let trimmed = line.trim();
        let lower = trimmed.to_ascii_lowercase();
        if let Some(code) = extract_nonzero_exit_code(&lower)
            && code != 0
        {
            return true;
        }
        if lower.starts_with("error[e")
            || lower.starts_with("fatal:")
            || lower.starts_with("traceback (most recent call last)")
            || lower.contains("panicked at ")
            || lower.starts_with("test result: failed")
        {
            return true;
        }
    }
    false
}

/// 从常见退出码尾行中解析整数退出码（如 `[exit code: 1]`、`Command exited with code 2`、`exit status: 1`）。
fn extract_nonzero_exit_code(lower_line: &str) -> Option<i32> {
    for marker in [
        "exit code:",
        "exit code ",
        "exited with code ",
        "exit status:",
        "exit status ",
        "returncode=",
    ] {
        if let Some(pos) = lower_line.find(marker) {
            let rest = lower_line[pos + marker.len()..].trim_start();
            let digits: String = rest
                .chars()
                .take_while(|c| c.is_ascii_digit() || *c == '-')
                .collect();
            if let Ok(code) = digits.parse::<i32>() {
                return Some(code);
            }
        }
    }
    None
}

/// 为折叠的大体积工具输出生成高熵结构索引卡片（含物理 1-based `[L#]` 行号与 `history_read` 精确回查指针）。
///
/// 严守“结构索引 ≠ 内容残片”原则：代码留声明骨架、Markdown 留标题目录、TOML/YAML/JSON 仅留顶层键名、
/// 测试/编译输出留诊断聚簇与汇总，不截出易被误引为事实的中间业务数值。
pub fn build_structural_tool_card(
    tool_name: &str,
    target_hint: Option<&str>,
    entry_id: &str,
    raw_text: &str,
) -> String {
    let total_bytes = raw_text.len();
    let total_lines = raw_text.lines().count().max(1);
    let scan_slice = clip_utf8_bytes(raw_text, MAX_PREVIEW_SCAN_BYTES);
    let lines: Vec<&str> = scan_slice.lines().take(MAX_PREVIEW_SCAN_LINES).collect();

    let card_kind = match tool_name {
        "read" => "file_card",
        "grep" => "grep_card",
        "find" | "ls" => "glob_card",
        "bash" | "manage_task" => "exec_card",
        "edit" | "write" => "patch_card",
        _ => "tool_card",
    };

    let target_desc = target_hint
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| format!(" | target: {s}"))
        .unwrap_or_default();

    let mut sections: Vec<String> = Vec::new();
    sections.push(format!(
        "[{card_kind}] tool={tool_name}{target_desc} | {total_lines} lines | {} KB | entry={entry_id}",
        (total_bytes + 512) / 1024
    ));

    // Tier 1: 诊断/异常/编译错误聚簇（过滤 `0 errors` / `0 failed` 良性汇总）
    let diagnostics = extract_diagnostic_clusters(&lines, 8);
    if !diagnostics.is_empty() {
        sections.push(format!("diagnostics:\n{}", diagnostics.join("\n")));
    }

    // Tier 2: 测试输出汇总与失败用例行
    let test_summary = extract_test_summary(&lines, 8);
    if !test_summary.is_empty() {
        sections.push(format!("test_summary:\n{}", test_summary.join("\n")));
    }

    // Tier 3: Unified Diff 索引（仅标题与 hunk 坐标，明确标注非可直接应用补丁）
    let diff_outline = extract_diff_outline(&lines, 12);
    if !diff_outline.is_empty() {
        sections.push(format!(
            "diff_index (index only, not a complete patch):\n{}",
            diff_outline.join("\n")
        ));
    }

    // Tier 4 & Tier 5: 按文件扩展名或内容形态提取结构目录（仅符号/标题/顶层键，不含业务值）
    if let Some(outline) = extract_structural_outline(tool_name, target_hint, &lines, raw_text) {
        sections.push(outline);
    }

    // Tier 6: 仅当未能提取任何结构目录（或属 bash/grep/find/ls）时才补充极短首尾锚点，
    // 严守“结构索引 ≠ 内容残片”铁律（有 symbols/json_keys/top_keys/outline 的文件绝不再倾倒原值预览）
    let has_structured_index = sections.len() > 1;
    if !has_structured_index || matches!(tool_name, "bash" | "grep" | "find" | "ls") {
        let head = clip_single_block(raw_text, 260);
        let tail = slice_tail_chars(raw_text, 260);
        if !head.is_empty() {
            sections.push(format!("head_preview: {head}"));
        }
        if !tail.is_empty() && tail != head {
            sections.push(format!("tail_preview: {tail}"));
        }
    }

    sections.push(format!(
        "retrieve: call `history_read(entry_id=\"{entry_id}\", line_start=1, line_end=120)` or `history_read(entry_id=\"{entry_id}\", pattern=\"...\")` for exact lines [L1..L{total_lines}] (or re-read current file on disk)."
    ));

    sections.join("\n")
}

/// Tier 1: 提取带 `[L#]` 行号的强诊断/异常/编译报错行，严格排除 `0 errors` / `0 failed`。
fn extract_diagnostic_clusters(lines: &[&str], limit: usize) -> Vec<String> {
    let mut out = Vec::new();
    for (idx, line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let lower = trimmed.to_ascii_lowercase();
        if is_benign_zero_diagnostic(&lower) {
            continue;
        }
        let is_diag = lower.starts_with("error[")
            || lower.starts_with("error:")
            || lower.starts_with("fatal error:")
            || lower.contains("panicked at ")
            || lower.starts_with("traceback (most recent call last)")
            || lower.contains("assertionerror")
            || lower.contains("exception:")
            || lower.starts_with("--- fail:")
            || lower.contains("error ts");
        if is_diag {
            out.push(format!("  [L{}] {}", idx + 1, clip_inline(trimmed, 160)));
            if out.len() >= limit {
                break;
            }
        }
    }
    out
}

fn is_benign_zero_diagnostic(lower: &str) -> bool {
    lower.contains("0 failed")
        || lower.contains("0 errors")
        || lower.contains("0 error")
        || lower.contains("0 warnings")
        || lower.contains("failed: 0")
        || lower.contains("errors: 0")
}

/// Tier 2: 提取主流测试框架（cargo / pytest / jest / vitest / go test）汇总与失败项。
fn extract_test_summary(lines: &[&str], limit: usize) -> Vec<String> {
    let mut out = Vec::new();
    for (idx, line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        let lower = trimmed.to_ascii_lowercase();
        let interesting = lower.starts_with("test result:")
            || (lower.starts_with("test ") && lower.ends_with("... failed"))
            || lower.starts_with("fail ")
            || lower.starts_with("failed ")
            || lower.starts_with("tests:")
            || lower.starts_with("test suites:")
            || (lower.contains("passed") && lower.contains("failed") && trimmed.len() <= 140)
            || extract_nonzero_exit_code(&lower).is_some();
        if interesting {
            out.push(format!("  [L{}] {}", idx + 1, clip_inline(trimmed, 160)));
            if out.len() >= limit {
                break;
            }
        }
    }
    out
}

/// Tier 3: 提取 unified diff 文件头与 `@@` hunk 位置索引。
fn extract_diff_outline(lines: &[&str], limit: usize) -> Vec<String> {
    let mut out = Vec::new();
    let has_diff = lines
        .iter()
        .take(200)
        .any(|l| l.starts_with("diff --git ") || l.starts_with("@@ "));
    if !has_diff {
        return out;
    }
    for (idx, line) in lines.iter().enumerate() {
        if line.starts_with("diff --git ")
            || line.starts_with("+++ ")
            || line.starts_with("@@ ")
        {
            out.push(format!("  [L{}] {}", idx + 1, clip_inline(line.trim(), 140)));
            if out.len() >= limit {
                break;
            }
        }
    }
    out
}

/// Tier 4 & Tier 5: 按扩展名或内容形态提取纯目录级结构索引（代码符号、Markdown 标题、TOML/YAML/JSON 顶层键）。
fn extract_structural_outline(
    tool_name: &str,
    target_hint: Option<&str>,
    lines: &[&str],
    raw_text: &str,
) -> Option<String> {
    // grep 卡片：汇总命中文件清单与匹配条数
    if tool_name == "grep" {
        let mut files: Vec<String> = Vec::new();
        let mut seen = HashSet::new();
        for line in lines {
            if let Some(colon) = line.find(':') {
                let candidate = line[..colon].trim();
                if !candidate.is_empty()
                    && !candidate.contains(' ')
                    && seen.insert(candidate.to_string())
                {
                    files.push(candidate.to_string());
                    if files.len() >= 12 {
                        break;
                    }
                }
            }
        }
        if !files.is_empty() {
            return Some(format!("matched_files: {}", files.join(", ")));
        }
        return None;
    }

    let ext = target_hint
        .and_then(|p| Path::new(p).extension())
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase());

    // JSON 浅层 2 级键大纲（仅键名与数组长度，绝不暴露字段值）
    if ext.as_deref() == Some("json")
        || (raw_text.len() <= MAX_JSON_PREVIEW_BYTES
            && raw_text.trim_start().starts_with('{')
            && raw_text.trim_end().ends_with('}'))
    {
        if raw_text.len() <= MAX_JSON_PREVIEW_BYTES
            && let Ok(val) = serde_json::from_str::<serde_json::Value>(raw_text)
        {
            if let Some(outline) = format_shallow_json_keys(&val) {
                return Some(format!("json_keys: {outline}"));
            }
        }
    }

    // Markdown 标题目录
    if matches!(ext.as_deref(), Some("md" | "markdown" | "mdx")) {
        let mut headings = Vec::new();
        for (idx, line) in lines.iter().enumerate() {
            let trimmed = strip_line_number_gutter(line).trim();
            if trimmed.starts_with('#')
                && trimmed
                    .trim_start_matches('#')
                    .starts_with(|c: char| c.is_whitespace())
            {
                headings.push(format!("[L{}] {}", idx + 1, clip_inline(trimmed, 80)));
                if headings.len() >= 18 {
                    break;
                }
            }
        }
        if !headings.is_empty() {
            return Some(format!("outline: {}", headings.join(" / ")));
        }
        return None;
    }

    // TOML / YAML 顶层键目录（仅键名/节名，绝不暴露配置值）
    if matches!(ext.as_deref(), Some("toml" | "yaml" | "yml")) {
        let mut keys = Vec::new();
        let mut seen = HashSet::new();
        for (idx, line) in lines.iter().enumerate() {
            let raw = strip_line_number_gutter(line);
            if raw.starts_with(' ') || raw.starts_with('\t') || raw.trim().starts_with('#') {
                continue;
            }
            let trimmed = raw.trim();
            if trimmed.starts_with('[') && trimmed.ends_with(']') {
                let k = trimmed.to_string();
                if seen.insert(k.clone()) {
                    keys.push(format!("[L{}] {k}", idx + 1));
                }
            } else if let Some(sep) = trimmed.find([':', '=']) {
                let k = trimmed[..sep].trim();
                if !k.is_empty()
                    && k.len() <= 48
                    && k.chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
                    && seen.insert(k.to_string())
                {
                    keys.push(format!("[L{}] {k}", idx + 1));
                }
            }
            if keys.len() >= 20 {
                break;
            }
        }
        if !keys.is_empty() {
            return Some(format!("top_keys: {}", keys.join(", ")));
        }
        return None;
    }

    // 代码声明骨架（带物理 [L#] 行号）
    let family = ext.as_deref().and_then(code_family_for_ext);
    if let Some(fam) = family {
        let symbols = extract_code_skeleton(lines, fam, 24);
        if !symbols.is_empty() {
            return Some(format!("symbols:\n{}", symbols.join("\n")));
        }
    }

    None
}

#[derive(Clone, Copy)]
enum CodeFamily {
    Rust,
    JsTs,
    Python,
    Go,
    CLike,
}

fn code_family_for_ext(ext: &str) -> Option<CodeFamily> {
    match ext {
        "rs" => Some(CodeFamily::Rust),
        "js" | "jsx" | "ts" | "tsx" | "mjs" | "cjs" => Some(CodeFamily::JsTs),
        "py" | "pyi" => Some(CodeFamily::Python),
        "go" => Some(CodeFamily::Go),
        "kt" | "kts" | "java" | "c" | "h" | "cc" | "cpp" | "hpp" | "cs" | "swift" => {
            Some(CodeFamily::CLike)
        }
        _ => None,
    }
}

fn extract_code_skeleton(lines: &[&str], family: CodeFamily, limit: usize) -> Vec<String> {
    let mut out = Vec::new();
    for (idx, line) in lines.iter().enumerate() {
        let cleaned = strip_line_number_gutter(line);
        let trimmed = cleaned.trim();
        if trimmed.is_empty()
            || trimmed.starts_with("//")
            || trimmed.starts_with('#')
            || trimmed.starts_with("/*")
            || trimmed.starts_with('*')
        {
            continue;
        }
        let is_decl = match family {
            CodeFamily::Rust => {
                let s = trimmed
                    .strip_prefix("pub(crate) ")
                    .or_else(|| trimmed.strip_prefix("pub(super) "))
                    .or_else(|| trimmed.strip_prefix("pub "))
                    .unwrap_or(trimmed);
                let s = s.strip_prefix("async ").unwrap_or(s);
                s.starts_with("fn ")
                    || s.starts_with("struct ")
                    || s.starts_with("enum ")
                    || s.starts_with("trait ")
                    || s.starts_with("impl ")
                    || s.starts_with("impl<")
                    || s.starts_with("mod ")
            }
            CodeFamily::JsTs => {
                let s = trimmed.strip_prefix("export ").unwrap_or(trimmed);
                let s = s.strip_prefix("default ").unwrap_or(s);
                let s = s.strip_prefix("async ").unwrap_or(s);
                s.starts_with("function ")
                    || s.starts_with("class ")
                    || s.starts_with("interface ")
                    || s.starts_with("type ")
                    || s.starts_with("enum ")
            }
            CodeFamily::Python => {
                let s = trimmed.strip_prefix("async ").unwrap_or(trimmed);
                s.starts_with("def ") || s.starts_with("class ")
            }
            CodeFamily::Go => trimmed.starts_with("func ") || trimmed.starts_with("type "),
            CodeFamily::CLike => {
                trimmed.starts_with("class ")
                    || trimmed.starts_with("interface ")
                    || trimmed.starts_with("data class ")
                    || trimmed.starts_with("object ")
                    || trimmed.starts_with("fun ")
                    || trimmed.starts_with("public class ")
                    || trimmed.starts_with("public interface ")
                    || trimmed.starts_with("struct ")
            }
        };
        if is_decl {
            // 只保留签名头（去掉大括号之后的单行函数体，严防残片泄露）
            let sig = trimmed.split('{').next().unwrap_or(trimmed).trim();
            out.push(format!("  [L{}] {}", idx + 1, clip_inline(sig, 120)));
            if out.len() >= limit {
                break;
            }
        }
    }
    out
}

fn format_shallow_json_keys(val: &serde_json::Value) -> Option<String> {
    match val {
        serde_json::Value::Object(map) if !map.is_empty() => {
            let mut parts = Vec::new();
            for (k, v) in map.iter().take(20) {
                let suffix = match v {
                    serde_json::Value::Array(a) => format!("(array:{})", a.len()),
                    serde_json::Value::Object(o) => {
                        let sub: Vec<&str> = o.keys().take(4).map(String::as_str).collect();
                        if sub.is_empty() {
                            "(object:0)".into()
                        } else {
                            format!("{{{}}}", sub.join(","))
                        }
                    }
                    _ => String::new(),
                };
                parts.push(format!("{k}{suffix}"));
            }
            if map.len() > 20 {
                parts.push(format!("...+{} keys", map.len() - 20));
            }
            Some(parts.join(", "))
        }
        serde_json::Value::Array(arr) => Some(format!("root array (len={})", arr.len())),
        _ => None,
    }
}

/// 剥离 `read` 工具常见的 `123\t` / `123: ` / `123 | ` 行号前缀，便于识别真实语法声明。
fn strip_line_number_gutter(line: &str) -> &str {
    let trimmed_start = line.trim_start_matches(' ');
    let digit_len = trimmed_start
        .bytes()
        .take_while(|b| b.is_ascii_digit())
        .count();
    if digit_len == 0 || digit_len > 7 {
        return line;
    }
    let after = &trimmed_start[digit_len..];
    if let Some(rest) = after.strip_prefix('\t') {
        return rest;
    }
    if let Some(rest) = after.strip_prefix(": ") {
        return rest;
    }
    if let Some(rest) = after.strip_prefix(" | ") {
        return rest;
    }
    if let Some(rest) = after.strip_prefix('→') {
        return rest;
    }
    line
}

/// 规划双水位图片卸载：当可见路径上尚未卸载的图片累计超过 16 MiB 或 24 张时，
/// 批量选出较早的节点 ID（保留最新 `IMAGE_OFFLOAD_KEEP_RECENT = 6` 张热图），零 LLM 成本释放多模态上下文。
pub fn plan_image_offload(
    active_entries: &[&SessionEntry],
    already_offloaded: &HashSet<String>,
) -> Option<(Vec<String>, u64)> {
    // 收集所有包含未卸载图片块的消息节点：(entry_id, image_count, base64_bytes)
    let mut image_entries: Vec<(String, usize, usize)> = Vec::new();
    let mut total_images = 0usize;
    let mut total_bytes = 0usize;

    for entry in active_entries {
        if already_offloaded.contains(&entry.id) {
            continue;
        }
        let SessionEntryKind::Message { message } = &entry.kind else {
            continue;
        };
        let blocks: &[ContentBlock] = match message {
            LlmMessage::User { content, .. } | LlmMessage::ToolResult { content, .. } => content,
            LlmMessage::Assistant(asst) => &asst.content,
        };
        let mut count = 0usize;
        let mut bytes = 0usize;
        for b in blocks {
            if let ContentBlock::Image { data, .. } = b {
                count += 1;
                bytes = bytes.saturating_add(data.len());
            }
        }
        if count > 0 {
            total_images += count;
            total_bytes = total_bytes.saturating_add(bytes);
            image_entries.push((entry.id.clone(), count, bytes));
        }
    }

    if total_bytes <= IMAGE_OFFLOAD_MAX_BYTES && total_images <= IMAGE_OFFLOAD_MAX_COUNT {
        return None;
    }

    // 1. 从尾向前按数量与低字节水位双重约束保留最新热图（至少保留最新 1 条图片节点），
    //    确保卸载后剩余字节严格回落至 IMAGE_OFFLOAD_LOW_BYTES 以下，避免高分大图每新增 1 张就击穿前缀缓存
    let mut kept_images = 0usize;
    let mut kept_bytes = 0usize;
    let mut keep_from_idx = image_entries.len();
    for (idx, (_, cnt, bytes)) in image_entries.iter().enumerate().rev() {
        let is_newest = idx + 1 == image_entries.len();
        if !is_newest
            && (kept_images >= IMAGE_OFFLOAD_KEEP_RECENT
                || kept_bytes.saturating_add(*bytes) > IMAGE_OFFLOAD_LOW_BYTES)
        {
            break;
        }
        kept_images += *cnt;
        kept_bytes = kept_bytes.saturating_add(*bytes);
        keep_from_idx = idx;
        if kept_images >= IMAGE_OFFLOAD_KEEP_RECENT {
            break;
        }
    }
    if keep_from_idx == 0 {
        return None;
    }

    let mut to_offload = Vec::with_capacity(keep_from_idx);
    let mut freed_images = 0u64;
    for (id, cnt, _) in &image_entries[..keep_from_idx] {
        to_offload.push(id.clone());
        freed_images += *cnt as u64;
    }
    // 每张图片在 `estimate_message_tokens` 中约占 1200 tokens（4800 / 4）
    let estimated_tokens_saved = freed_images.saturating_mul(1_150);
    Some((to_offload, estimated_tokens_saved))
}

/// 在上下文投影阶段将指定节点中的 `ContentBlock::Image` 替换为紧凑卸载占位文本（不修改磁盘原始消息）。
pub fn offload_images_in_message(entry_id: &str, msg: &LlmMessage) -> LlmMessage {
    let rewrite = |blocks: &[ContentBlock]| -> Vec<ContentBlock> {
        let mut out = Vec::with_capacity(blocks.len());
        let mut img_idx = 0usize;
        for b in blocks {
            match b {
                ContentBlock::Image { mime_type, data } => {
                    img_idx += 1;
                    let approx_kb = (data.len() * 3 / 4 + 512) / 1024;
                    out.push(ContentBlock::Text {
                        text: format!(
                            "[image #{img_idx} offloaded: {mime_type}, ~{approx_kb} KB; original preserved in session entry `{entry_id}`]"
                        ),
                    });
                }
                other => out.push(other.clone()),
            }
        }
        out
    };
    match msg {
        LlmMessage::User { content, timestamp } => LlmMessage::User {
            content: rewrite(content),
            timestamp: *timestamp,
        },
        LlmMessage::ToolResult {
            tool_call_id,
            tool_name,
            content,
            is_error,
            timestamp,
        } => LlmMessage::ToolResult {
            tool_call_id: tool_call_id.clone(),
            tool_name: tool_name.clone(),
            content: rewrite(content),
            is_error: *is_error,
            timestamp: *timestamp,
        },
        LlmMessage::Assistant(asst) => {
            let mut cloned = asst.clone();
            cloned.content = rewrite(&asst.content);
            LlmMessage::Assistant(cloned)
        }
    }
}

fn clip_utf8_bytes(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn clip_inline(s: &str, max_chars: usize) -> String {
    let compact = s.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out: String = compact.chars().take(max_chars).collect();
    if compact.chars().count() > max_chars {
        out.push('…');
    }
    out
}

fn clip_single_block(s: &str, max_chars: usize) -> String {
    let trimmed = s.trim();
    let mut out: String = trimmed.chars().take(max_chars).collect();
    if trimmed.chars().count() > max_chars {
        out.push('…');
    }
    out.replace('\n', " ↵ ")
}

fn slice_tail_chars(s: &str, max_chars: usize) -> String {
    let trimmed = s.trim();
    let total = trimmed.chars().count();
    if total <= max_chars {
        return trimmed.replace('\n', " ↵ ");
    }
    let tail: String = trimmed
        .chars()
        .skip(total.saturating_sub(max_chars))
        .collect();
    format!("…{}", tail.replace('\n', " ↵ "))
}
