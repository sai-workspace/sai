//! 【ACP 适配】【工具标题语义归一化】按工具类别清洗 Codex / Claude / agy 的展示标题：
//! 剥离重复动词前缀与反引号，结合 `locations`、`diffs` 与 `rawInput` 补全具体路径、命令或检索词。

use serde_json::Value;

use super::parse::decode_acp_cwd;
use super::tool_norm::{
    decode_location_path, extract_shell_command_from_input, file_basename, first_nonempty_str,
    is_placeholder_name, strip_prefix_ignore_ascii_case, strip_surrounding_backticks,
    unwrap_shell_command_string,
};
use super::types::ToolDiff;

/// 按归一化后的工具名与类别生成清晰紧凑、不与动词重复的工具展示标题。
///
/// 参数:
/// - `name`: 归一化后的工具名称
/// - `kind`: 归一化后的工具类别
/// - `raw_title`: 后端原始上报的标题
/// - `raw_input`: 工具入参 JSON
/// - `locations`: 已解码的文件位置列表
/// - `diffs`: 结构化文件差异列表
///
/// 返回:
/// - 清洗并补全语义后的标题字符串
pub(super) fn normalize_tool_title(
    name: &str,
    kind: &str,
    raw_title: Option<&str>,
    raw_input: Option<&Value>,
    locations: &[String],
    diffs: &[ToolDiff],
) -> String {
    let raw = raw_title.map(str::trim).unwrap_or("");
    let cleaned_raw = decode_windows_drive_if_needed(raw);

    match kind {
        "read" => normalize_read_title(&cleaned_raw, raw_input, locations),
        "edit" => normalize_edit_title(&cleaned_raw, raw_input, locations, diffs),
        "delete" => {
            let stripped = strip_leading_prefixes(
                &cleaned_raw,
                &["Delete ", "Deleting ", "Remove ", "Removing "],
            );
            if is_vague_title(stripped, name) {
                first_path(raw_input, locations, diffs).unwrap_or_else(|| name.to_string())
            } else {
                decode_windows_drive_if_needed(stripped)
            }
        }
        "move" => {
            let stripped =
                strip_leading_prefixes(&cleaned_raw, &["Move ", "Moving ", "Rename ", "Renaming "]);
            if is_vague_title(stripped, name) {
                first_path(raw_input, locations, diffs).unwrap_or_else(|| name.to_string())
            } else {
                decode_windows_drive_if_needed(stripped)
            }
        }
        "search" => normalize_search_title(&cleaned_raw, name, raw_input),
        "fetch" => normalize_fetch_title(&cleaned_raw, name, raw_input),
        "execute" => normalize_execute_title(&cleaned_raw, name, raw_input),
        "mcp" => normalize_mcp_title(&cleaned_raw, name, raw_input),
        "subagent" => normalize_subagent_title(&cleaned_raw, name, raw_input),
        "question" => normalize_question_title(&cleaned_raw, name, raw_input),
        "skill" => normalize_skill_title(&cleaned_raw, name, raw_input),
        "switch_mode" => normalize_switch_mode_title(&cleaned_raw, name, raw_input),
        "jev_route" | "jev_audit" | "code_mode" => cleaned_raw,
        _ => normalize_other_title(&cleaned_raw, name, raw_input),
    }
}

fn normalize_read_title(raw: &str, raw_input: Option<&Value>, locations: &[String]) -> String {
    let stripped = strip_leading_prefixes(
        raw,
        &[
            "Read File ",
            "Read ",
            "Reading ",
            "File ",
            "View ",
            "Viewing ",
            "List ",
            "Listing ",
        ],
    );
    let generic = matches!(
        stripped.to_ascii_lowercase().as_str(),
        "" | "file" | "read" | "read file" | "view" | "view file" | "tool" | "read_file"
    );
    if generic && let Some(p) = first_path(raw_input, locations, &[]) {
        return p;
    }
    let decoded = decode_windows_drive_if_needed(stripped);
    if decoded.is_empty() {
        first_path(raw_input, locations, &[]).unwrap_or_else(|| "file".to_string())
    } else {
        decoded
    }
}

fn normalize_edit_title(
    raw: &str,
    raw_input: Option<&Value>,
    locations: &[String],
    diffs: &[ToolDiff],
) -> String {
    let stripped = strip_leading_prefixes(
        raw,
        &[
            "Edit File ",
            "Edit ",
            "Editing ",
            "Write File ",
            "Write ",
            "Writing ",
            "Create File ",
            "Create ",
            "Creating ",
            "Update File ",
            "Update ",
            "Updating ",
            "Modify ",
            "Modifying ",
            "Patch ",
            "Patching ",
        ],
    );
    let vague = matches!(
        stripped.to_ascii_lowercase().as_str(),
        "" | "file"
            | "files"
            | "edit"
            | "editing"
            | "editing files"
            | "write"
            | "writing"
            | "multiedit"
            | "multi_edit"
            | "apply patch"
            | "apply_patch"
            | "file_change"
            | "filechange"
            | "tool"
    );
    if vague {
        if !diffs.is_empty() {
            let unique_paths = collect_unique_diff_paths(diffs);
            if unique_paths.len() == 1 {
                return unique_paths[0].to_string();
            }
            if unique_paths.len() > 1 {
                let first = file_basename(unique_paths[0]);
                return format!("{first} (+{} files)", unique_paths.len() - 1);
            }
        }
        if let Some(p) = first_path(raw_input, locations, diffs) {
            return p;
        }
    }
    let decoded = decode_windows_drive_if_needed(stripped);
    if decoded.is_empty() {
        "files".to_string()
    } else {
        decoded
    }
}

fn normalize_search_title(raw: &str, name: &str, raw_input: Option<&Value>) -> String {
    let stripped = strip_leading_prefixes(
        raw,
        &[
            "Web search: ",
            "WebSearch: ",
            "Web Search: ",
            "Search: ",
            "Search ",
            "Searching ",
            "Grep ",
            "Glob ",
            "Find ",
        ],
    );
    if !is_vague_title(stripped, name)
        && !matches!(
            stripped.to_ascii_lowercase().as_str(),
            "grep" | "glob" | "websearch" | "web_search" | "search" | "find"
        )
    {
        return stripped.to_string();
    }
    if let Some(inp) = raw_input {
        if let Some(q) = first_nonempty_str(inp, &["query", "Query", "q", "search_term"]) {
            return q.to_string();
        }
        if let Some(pat) = first_nonempty_str(inp, &["pattern", "Pattern", "regex", "glob"]) {
            if let Some(scope) = first_nonempty_str(inp, &["path", "Path", "directory", "dir"]) {
                return format!("{pat} ({})", file_basename(scope));
            }
            return pat.to_string();
        }
    }
    if !stripped.is_empty() {
        stripped.to_string()
    } else {
        name.to_string()
    }
}

fn normalize_fetch_title(raw: &str, name: &str, raw_input: Option<&Value>) -> String {
    let stripped = strip_leading_prefixes(raw, &["Fetch ", "Fetching ", "WebFetch ", "Get "]);
    if !is_vague_title(stripped, name)
        && !matches!(
            stripped.to_ascii_lowercase().as_str(),
            "webfetch" | "web_fetch" | "fetch" | "url"
        )
    {
        return stripped.to_string();
    }
    if let Some(inp) = raw_input
        && let Some(url) = first_nonempty_str(inp, &["url", "Url", "uri", "Uri"])
    {
        return url.to_string();
    }
    if !stripped.is_empty() {
        stripped.to_string()
    } else {
        name.to_string()
    }
}

fn normalize_execute_title(raw: &str, name: &str, raw_input: Option<&Value>) -> String {
    let cleaned = strip_surrounding_backticks(raw)
        .trim_start_matches("$ ")
        .trim();
    if let Some(cmd) = extract_shell_command_from_input(raw_input) {
        return cmd;
    }
    if !is_vague_title(cleaned, name)
        && !matches!(
            cleaned.to_ascii_lowercase().as_str(),
            "bash" | "shell" | "execute" | "run" | "run_command" | "terminal"
        )
    {
        return unwrap_shell_command_string(cleaned);
    }
    if let Some(inp) = raw_input
        && let Some(desc) = first_nonempty_str(inp, &["description", "toolSummary"])
    {
        return desc.to_string();
    }
    cleaned.to_string()
}

fn normalize_mcp_title(raw: &str, name: &str, raw_input: Option<&Value>) -> String {
    // 1. 优先展示清晰的 `server/tool`（避免裸 `mcp__server__tool` 或冗余 `Tool: ` 前缀）
    let stripped = strip_leading_prefixes(raw, &["MCP: ", "Tool: ", "mcp: "]);
    let base = if is_vague_title(stripped, name) || stripped.starts_with("mcp__") {
        name.to_string()
    } else if let Some((srv, tool)) = stripped.split_once(": ")
        && !srv.contains(' ')
        && !tool.contains(' ')
    {
        format!("{srv}/{tool}")
    } else {
        stripped.to_string()
    };

    // 2. 若 `rawInput.arguments`（Codex）或顶层参数包含简短语义提示字段，可附带简短摘要
    if let Some(inp) = raw_input {
        let args = inp.get("arguments").unwrap_or(inp);
        if let Some(hint) = first_nonempty_str(
            args,
            &["query", "path", "file_path", "url", "name", "symbol"],
        ) {
            let short_hint: String = hint.chars().take(48).collect();
            if !base.contains(&short_hint) {
                return format!("{base} · {short_hint}");
            }
        }
    }
    base
}

fn normalize_subagent_title(raw: &str, name: &str, raw_input: Option<&Value>) -> String {
    if !is_vague_title(raw, name)
        && !matches!(
            raw.to_ascii_lowercase().as_str(),
            "agent" | "task" | "subagent" | "invoke_subagent"
        )
    {
        return raw.to_string();
    }
    if let Some(inp) = raw_input {
        let role = first_nonempty_str(inp, &["Role", "role", "subagent_type", "TypeName", "type"]);
        let desc = first_nonempty_str(inp, &["description", "Description", "title"]);
        match (role, desc) {
            (Some(r), Some(d)) if !d.eq_ignore_ascii_case(r) => return format!("{r}: {d}"),
            (_, Some(d)) => return d.to_string(),
            (Some(r), None) => return r.to_string(),
            (None, None) => {
                if let Some(prompt) = first_nonempty_str(inp, &["Prompt", "prompt"]) {
                    let first_line = prompt.lines().next().unwrap_or("").trim();
                    if !first_line.is_empty() {
                        return first_line.chars().take(64).collect();
                    }
                }
            }
        }
    }
    if !raw.is_empty() {
        raw.to_string()
    } else {
        name.to_string()
    }
}

fn normalize_question_title(raw: &str, name: &str, raw_input: Option<&Value>) -> String {
    if !is_vague_title(raw, name)
        && !matches!(
            raw.to_ascii_lowercase().as_str(),
            "ask_user"
                | "askuserquestion"
                | "ask_user_question"
                | "ask_question"
                | "ask user question"
        )
    {
        return raw.to_string();
    }
    if let Some(inp) = raw_input {
        if let Some(q) = inp["questions"]
            .as_array()
            .and_then(|arr| arr.first())
            .and_then(|item| item["question"].as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return q.to_string();
        }
        if let Some(q) = first_nonempty_str(inp, &["question", "message", "prompt"]) {
            return q.to_string();
        }
    }
    if !raw.is_empty() {
        raw.to_string()
    } else {
        "等待确认".to_string()
    }
}

fn normalize_skill_title(raw: &str, name: &str, raw_input: Option<&Value>) -> String {
    let stripped = strip_leading_prefixes(raw, &["Skill: ", "Skill ", "Run skill "]);
    if !is_vague_title(stripped, name) && !stripped.eq_ignore_ascii_case("skill") {
        return stripped.to_string();
    }
    if let Some(inp) = raw_input
        && let Some(skill) = first_nonempty_str(inp, &["skill", "name", "skill_name"])
    {
        return skill.to_string();
    }
    if !stripped.is_empty() {
        stripped.to_string()
    } else {
        name.to_string()
    }
}

fn normalize_switch_mode_title(raw: &str, name: &str, raw_input: Option<&Value>) -> String {
    if let Some(inp) = raw_input
        && let Some(mode) = first_nonempty_str(inp, &["mode", "modeId", "target_mode"])
    {
        return mode.to_string();
    }
    if name.eq_ignore_ascii_case("enter_plan_mode") {
        return "plan".to_string();
    }
    if name.eq_ignore_ascii_case("exit_plan_mode") {
        return "exit plan".to_string();
    }
    if !is_vague_title(raw, name) {
        raw.to_string()
    } else {
        name.to_string()
    }
}

fn normalize_other_title(raw: &str, name: &str, raw_input: Option<&Value>) -> String {
    if name == "kill_shell" {
        if let Some(inp) = raw_input
            && let Some(id) = first_nonempty_str(inp, &["shell_id", "bash_id", "task_id", "id"])
        {
            return id.to_string();
        }
        if !raw.is_empty() && !raw.eq_ignore_ascii_case("kill process") {
            return raw.to_string();
        }
        return "background shell".to_string();
    }
    if name == "bash_output" {
        if let Some(inp) = raw_input
            && let Some(id) = first_nonempty_str(inp, &["bash_id", "shell_id", "task_id", "id"])
        {
            return id.to_string();
        }
        if !raw.is_empty() && !raw.eq_ignore_ascii_case("tail logs") {
            return raw.to_string();
        }
        return "terminal output".to_string();
    }
    if !raw.is_empty() {
        raw.to_string()
    } else {
        name.to_string()
    }
}

fn strip_leading_prefixes<'a>(s: &'a str, prefixes: &[&str]) -> &'a str {
    let trimmed = s.trim();
    for p in prefixes {
        if let Some(rest) = strip_prefix_ignore_ascii_case(trimmed, p) {
            let r = rest.trim();
            if !r.is_empty() {
                return r;
            }
        }
    }
    trimmed
}

fn is_vague_title(title: &str, name: &str) -> bool {
    let t = title.trim();
    is_placeholder_name(t) || t.eq_ignore_ascii_case(name.trim())
}

fn first_path(
    raw_input: Option<&Value>,
    locations: &[String],
    diffs: &[ToolDiff],
) -> Option<String> {
    if let Some(first) = locations.first()
        && !first.is_empty()
    {
        return Some(first.clone());
    }
    if let Some(first_diff) = diffs.iter().find(|d| !d.path.trim().is_empty()) {
        return Some(first_diff.path.clone());
    }
    let inp = raw_input?;
    first_nonempty_str(
        inp,
        &[
            "Path",
            "path",
            "file_path",
            "filePath",
            "AbsolutePath",
            "FilePath",
            "target_file",
            "notebook_path",
            "directory",
            "uri",
            "Uri",
        ],
    )
    .map(decode_location_path)
}

fn collect_unique_diff_paths(diffs: &[ToolDiff]) -> Vec<&str> {
    let mut out = Vec::new();
    for d in diffs {
        let p = d.path.trim();
        if !p.is_empty() && !out.contains(&p) {
            out.push(p);
        }
    }
    out
}

fn decode_windows_drive_if_needed(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.starts_with('/') && trimmed.len() >= 3 && trimmed.as_bytes()[2] == b':' {
        return decode_acp_cwd(trimmed);
    }
    trimmed.to_string()
}
