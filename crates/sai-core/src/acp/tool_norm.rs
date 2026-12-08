//! 【ACP 适配】【Codex / Claude 工具语义归一化】统一解析不同 ACP 后端（agy、codex-acp、claude-agent-acp）
//! 上报的工具名称、类别、位置与命令参数，消除裸 `"tool"`、`mcp__acp__*` 及伪 Shell 命令展示问题。

use serde_json::Value;

use super::parse::decode_acp_cwd;
use super::tool_title::normalize_tool_title;
use super::types::ToolDiff;

/// 归一化后的工具核心身份信息（用于 `tool_call`、`tool_call_update` 与权限确认卡）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NormalizedTool {
    pub name: String,
    pub kind: String,
    pub title: String,
}

/// 从 ACP `tool_call` / `tool_call_update` / `permission` 报文提取最可信的程序化工具名。
///
/// 参数:
/// - `node`: 工具调用 JSON 对象
///
/// 返回:
/// - 提取到非占位工具名时返回 `Some(String)`；仅出现空值或泛型 `"tool"` 时返回 `None`
pub fn extract_raw_tool_name(node: &Value) -> Option<String> {
    // 1. 优先读取显式 `name` 字段（忽略空白与泛化占位符 `"tool"`）
    if let Some(name) = node["name"].as_str().map(str::trim)
        && !is_placeholder_name(name)
    {
        return Some(name.to_string());
    }
    // 2. 兼容 Claude ACP (`_meta.claudeCode.toolName`) 与通用 `_meta` 扩展字段
    let meta = node.get("_meta");
    if let Some(meta_name) = meta
        .and_then(|m| {
            m.pointer("/claudeCode/toolName")
                .or_else(|| m.get("toolName"))
                .or_else(|| m.get("tool_name"))
                .and_then(Value::as_str)
        })
        .map(str::trim)
        .filter(|s| !is_placeholder_name(s))
    {
        return Some(meta_name.to_string());
    }
    // 3. 兼容 Codex `mcpToolCall`（通过 `rawInput.{server, tool}` 识别具体 MCP 工具）
    let raw_input = node.get("rawInput").or_else(|| node.get("args"));
    if let Some((server, tool)) = extract_codex_mcp_pair(raw_input) {
        return Some(format!("mcp__{server}__{tool}"));
    }
    None
}

/// 提取 ACP `locations` 数组中的文件路径列表（已完成 Windows/URL 编码路径解码）。
///
/// 参数:
/// - `node`: 工具调用 JSON 对象
///
/// 返回:
/// - 非空文件路径列表
pub fn extract_locations(node: &Value) -> Vec<String> {
    let Some(arr) = node["locations"].as_array() else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(arr.len());
    for loc in arr {
        let raw = loc["path"]
            .as_str()
            .or_else(|| loc["uri"].as_str())
            .map(str::trim)
            .unwrap_or("");
        if raw.is_empty() {
            continue;
        }
        let decoded = decode_location_path(raw);
        if !decoded.is_empty() && !out.contains(&decoded) {
            out.push(decoded);
        }
    }
    out
}

/// 【ACP 适配】【归一化完整工具调用】综合工具名、类别、标题、位置、入参与 Diff 输出清晰语义字段。
///
/// 参数:
/// - `raw_name`: 提取出的原始工具名（可能缺失）
/// - `raw_kind`: 原始 ACP `kind` 字段（可能缺失或为 `"other"`）
/// - `raw_title`: 原始 ACP `title` 字段（可能缺失、重复动词或为占位名）
/// - `raw_input`: 工具入参 JSON
/// - `locations`: ACP `locations` 路径列表
/// - `diffs`: 解析出的结构化文件差异列表
/// - `is_mcp_meta`: `_meta.is_mcp_tool_call` 是否显式标记为 MCP 调用
///
/// 返回:
/// - 归一化后的 `NormalizedTool`
#[allow(clippy::too_many_arguments)]
pub fn normalize_tool_call(
    raw_name: Option<&str>,
    raw_kind: Option<&str>,
    raw_title: Option<&str>,
    raw_input: Option<&Value>,
    locations: &[String],
    diffs: &[ToolDiff],
    is_mcp_meta: bool,
) -> NormalizedTool {
    // 1. 归一化工具名称与语义类别（拆解 `mcp__acp__*`、Codex MCP 与 Claude 内置工具）
    let (mut name, mut kind) = normalize_name_and_kind(
        raw_name,
        raw_kind,
        raw_title,
        raw_input,
        diffs,
        is_mcp_meta,
    );

    // 2. 当类别仍为 `other` 时结合 `rawInput` 字段做语义兜底推断
    if kind == "other"
        && let Some((inferred_name, inferred_kind)) = infer_from_raw_input(raw_input)
    {
        if is_placeholder_name(&name) {
            name = inferred_name.to_string();
        }
        kind = inferred_kind.to_string();
    }

    // 3. 若名称仍是泛化占位，则基于已确定类别赋予清晰语义工具名
    if is_placeholder_name(&name) {
        name = default_name_for_kind(&kind).to_string();
    }

    // 4. 归一化展示标题：剥离重复动词前缀与反引号，补全缺失的路径/命令/检索词/描述
    let title = normalize_tool_title(&name, &kind, raw_title, raw_input, locations, diffs);

    NormalizedTool { name, kind, title }
}

/// 【ACP 适配】【合并增量更新标题与类别】在 `transcript` 收到后续 `tool_call_update` 后，
/// 基于合并后的完整字段重新收敛标题与类别，防止早期占位标题（如 `"Read File"`、`"Editing files"`）滞留。
///
/// 参数:
/// - `name`: 合并后的工具名称
/// - `kind`: 合并后的工具类别
/// - `title`: 合并后的工具标题
/// - `raw_input`: 合并后的入参 JSON
/// - `diffs`: 合并后的结构化 Diff 列表
///
/// 返回:
/// - 重新归一化后的 `NormalizedTool`
pub fn refine_merged_tool(
    name: &str,
    kind: &str,
    title: &str,
    raw_input: Option<&Value>,
    diffs: &[ToolDiff],
) -> NormalizedTool {
    normalize_tool_call(
        (!is_placeholder_name(name)).then_some(name),
        (!kind.trim().is_empty()).then_some(kind),
        (!title.trim().is_empty()).then_some(title),
        raw_input,
        &[],
        diffs,
        false,
    )
}

/// 判断工具名称是否为无效或无语义的占位名（空串、`"tool"`、`"unknown"` 等）。
///
/// 参数:
/// - `raw`: 待检查的工具名
///
/// 返回:
/// - 属于无语义占位名时返回 `true`
pub fn is_placeholder_name(raw: &str) -> bool {
    let trimmed = raw.trim();
    trimmed.is_empty()
        || matches!(
            trimmed.to_ascii_lowercase().as_str(),
            "tool" | "unknown" | "unknown_tool" | "tool_call" | "other"
        )
}

/// 判断某工具是否属于不应按 `$ <shell命令>` 渲染的终端管理/MCP/非命令工具。
///
/// 参数:
/// - `name`: 工具名
/// - `kind`: 工具类别
///
/// 返回:
/// - 若禁止作为 `$ ` Shell 命令渲染则返回 `true`
pub fn is_non_shell_tool(name: &str, kind: &str) -> bool {
    if matches!(
        kind,
        "mcp" | "subagent" | "question" | "skill" | "jev_route" | "jev_audit" | "code_mode"
    ) {
        return true;
    }
    let lower = name.trim().to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "kill_shell"
            | "killshell"
            | "task_stop"
            | "taskstop"
            | "bash_output"
            | "bashoutput"
            | "task_output"
            | "taskoutput"
            | "manage_task"
            | "command_status"
            | "send_command_input"
            | "read_terminal"
    )
}

/// 从 `rawInput` 提取并解包可执行命令文本（兼容字符串与 Codex 字符串数组，自动剥离外层 `bash -lc` 壳层）。
///
/// 参数:
/// - `raw_input`: 工具入参 JSON
///
/// 返回:
/// - 提取并清理后的命令文本
pub fn extract_shell_command_from_input(raw_input: Option<&Value>) -> Option<String> {
    let inp = raw_input?;
    // 1. 优先读取常见字符串字段
    for key in ["CommandLine", "command", "cmd", "script"] {
        if let Some(s) = inp.get(key).and_then(Value::as_str) {
            let trimmed = strip_surrounding_backticks(s.trim());
            if !trimmed.is_empty() {
                return Some(unwrap_shell_command_string(trimmed));
            }
        }
    }
    // 2. 兼容 Codex 数组形式命令（如 `["bash", "-lc", "cargo test"]` 或 `["git", "status"]`）
    for key in ["command", "cmd", "argv", "args"] {
        if let Some(arr) = inp.get(key).and_then(Value::as_array) {
            let parts: Vec<&str> = arr
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .collect();
            if !parts.is_empty() {
                return Some(unwrap_shell_argv(&parts));
            }
        }
    }
    None
}

/// 将数组形式的命令解包为人类易读的真实命令（自动剥离 `bash -lc`、`sh -c`、`powershell -Command`、`cmd /C`）。
///
/// 参数:
/// - `parts`: 命令参数切片
///
/// 返回:
/// - 解包或拼接后的命令字符串
pub fn unwrap_shell_argv(parts: &[&str]) -> String {
    if parts.len() >= 3 {
        let exe = file_basename(parts[0]).to_ascii_lowercase();
        let flag = parts[1].to_ascii_lowercase();
        let is_unix_shell = matches!(exe.as_str(), "sh" | "bash" | "zsh" | "fish" | "dash" | "ash")
            && matches!(flag.as_str(), "-c" | "-lc" | "-ic" | "-cl");
        let is_ps_shell = matches!(
            exe.as_str(),
            "powershell" | "powershell.exe" | "pwsh" | "pwsh.exe"
        ) && matches!(flag.as_str(), "-c" | "-command");
        let is_cmd_shell = matches!(exe.as_str(), "cmd" | "cmd.exe") && flag == "/c";
        if is_unix_shell || is_ps_shell || is_cmd_shell {
            let inner = parts[2..].join(" ");
            let trimmed = inner.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
    }
    parts
        .iter()
        .map(|p| {
            if p.contains(char::is_whitespace) && !p.starts_with('"') && !p.starts_with('\'') {
                format!("\"{p}\"")
            } else {
                (*p).to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// 剥离单字符串命令外层的 `bash -lc '...'` / `/bin/zsh -c "..."` 包装。
pub(super) fn unwrap_shell_command_string(cmd: &str) -> String {
    let trimmed = cmd.trim();
    for prefix in [
        "/bin/bash -lc ",
        "/bin/zsh -lc ",
        "/bin/sh -c ",
        "/usr/bin/bash -lc ",
        "/usr/bin/zsh -lc ",
        "bash -lc ",
        "bash -c ",
        "zsh -lc ",
        "zsh -c ",
        "sh -c ",
    ] {
        if let Some(rest) = trimmed.strip_prefix(prefix) {
            let inner = rest.trim();
            if inner.len() >= 2
                && ((inner.starts_with('\'') && inner.ends_with('\''))
                    || (inner.starts_with('"') && inner.ends_with('"')))
            {
                return inner[1..inner.len() - 1].trim().to_string();
            }
            return inner.to_string();
        }
    }
    trimmed.to_string()
}

fn normalize_name_and_kind(
    raw_name: Option<&str>,
    raw_kind: Option<&str>,
    raw_title: Option<&str>,
    raw_input: Option<&Value>,
    diffs: &[ToolDiff],
    is_mcp_meta: bool,
) -> (String, String) {
    let mut name = raw_name.map(str::trim).unwrap_or("").to_string();
    let incoming_kind = normalize_raw_kind(raw_kind.unwrap_or(""));

    // 1. 优先识别 Claude `mcp__acp__*` 内置桥接工具与通用 `mcp__<server>__<tool>`
    if let Some(acp_builtin) = strip_prefix_ignore_ascii_case(&name, "mcp__acp__") {
        if let Some((canon, k)) = map_known_tool_name(acp_builtin) {
            return (canon.to_string(), k.to_string());
        }
        name = acp_builtin.to_string();
    } else if let Some((server, tool)) = parse_mcp_double_underscore(&name) {
        return (format!("{server}/{tool}"), "mcp".to_string());
    }

    // 2. 识别 Codex `mcpToolCall`（`_meta.is_mcp_tool_call` 或 `rawInput.{server, tool}`）
    if let Some((server, tool)) = extract_codex_mcp_pair(raw_input) {
        return (format!("{server}/{tool}"), "mcp".to_string());
    }
    if is_mcp_meta {
        let clean = if is_placeholder_name(&name) {
            raw_title
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .unwrap_or("mcp")
                .to_string()
        } else {
            name
        };
        return (clean, "mcp".to_string());
    }

    // 2.5 优先识别 Code Mode 沙箱编排工具（`exec` 含 `code` 入参，或 `wait` 含 `cell_id` 入参，避免与 Shell 命令混淆）
    if name.eq_ignore_ascii_case("exec")
        && (incoming_kind == "code_mode"
            || raw_input.and_then(|v| v.get("code")).and_then(Value::as_str).is_some())
    {
        return ("exec".to_string(), "code_mode".to_string());
    }
    if name.eq_ignore_ascii_case("wait")
        && (incoming_kind == "code_mode"
            || raw_input.and_then(|v| v.get("cell_id")).and_then(Value::as_str).is_some())
    {
        return ("wait".to_string(), "code_mode".to_string());
    }

    // 3. 映射 Claude / Codex / agy 已知工具名称到规范名称与语义类别
    if !is_placeholder_name(&name)
        && let Some((canon, mapped_kind)) = map_known_tool_name(&name)
    {
        return (canon.to_string(), mapped_kind.to_string());
    }

    // 4. 若 `name` 缺失但 `title` 恰好暴露了已知工具名（如 Claude 早期帧仅发 `title: "Kill Process"`）
    if is_placeholder_name(&name)
        && let Some(t) = raw_title.map(str::trim)
        && let Some((canon, mapped_kind)) = map_known_title_hint(t)
    {
        return (canon.to_string(), mapped_kind.to_string());
    }

    // 5. 若存在 Diff，明确归为 `edit` 类别
    if !diffs.is_empty() && matches!(incoming_kind.as_str(), "" | "other") {
        let n = if is_placeholder_name(&name) {
            "edit_file".to_string()
        } else {
            name
        };
        return (n, "edit".to_string());
    }

    let kind = if incoming_kind.is_empty() {
        "other".to_string()
    } else {
        incoming_kind
    };
    (name, kind)
}

fn normalize_raw_kind(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "" => String::new(),
        "read" | "view" | "list" => "read".into(),
        "edit" | "write" | "patch" => "edit".into(),
        "delete" | "remove" => "delete".into(),
        "move" | "rename" => "move".into(),
        "search" | "grep" | "glob" | "find" => "search".into(),
        "execute" | "exec" | "shell" | "bash" | "command" | "run" => "execute".into(),
        "fetch" | "web_fetch" | "http" => "fetch".into(),
        "think" | "reasoning" | "plan" => "think".into(),
        "switch_mode" | "switchmode" | "mode" => "switch_mode".into(),
        "mcp" => "mcp".into(),
        "subagent" | "agent" => "subagent".into(),
        "question" | "ask" => "question".into(),
        "skill" => "skill".into(),
        "jev_route" => "jev_route".into(),
        "jev_audit" => "jev_audit".into(),
        "code_mode" | "codemode" => "code_mode".into(),
        "other" => "other".into(),
        custom if custom.starts_with('_') => "other".into(),
        _ => "other".into(),
    }
}

fn map_known_tool_name(raw: &str) -> Option<(&'static str, &'static str)> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "read" | "read_file" | "view_file" | "cat" | "read_resource" | "view_file_outline"
        | "view_code_item" => Some(("read_file", "read")),
        "jev_route" => Some(("jev_route", "jev_route")),
        "jev_audit" => Some(("jev_audit", "jev_audit")),
        "view_image" | "inspect_image" | "viewimage" => Some(("view_image", "read")),
        "ls" | "list_dir" | "list_files" | "list_resources" => Some(("list_dir", "read")),
        "write" | "write_file" | "write_to_file" | "create_file" => Some(("write_file", "edit")),
        "edit" | "edit_file" | "replace_file_content" | "multi_replace_file_content" => {
            Some(("edit_file", "edit"))
        }
        "multiedit" | "multi_edit" => Some(("multi_edit", "edit")),
        "notebookedit" | "notebook_edit" => Some(("notebook_edit", "edit")),
        "apply_patch" | "file_change" | "filechange" => Some(("apply_patch", "edit")),
        "delete" | "delete_file" | "remove_file" => Some(("delete_file", "delete")),
        "move" | "move_file" | "rename_file" => Some(("move_file", "move")),
        "grep" | "grep_search" | "ripgrep" => Some(("grep", "search")),
        "glob" | "find_by_name" | "find_files" => Some(("glob", "search")),
        "websearch" | "web_search" | "search_web" => Some(("web_search", "search")),
        "search_code" | "search_graph" | "codebase_search" | "toolsearch" | "tool_search" => {
            Some(("search", "search"))
        }
        "webfetch" | "web_fetch" | "fetch_url" | "read_url_content" => {
            Some(("web_fetch", "fetch"))
        }
        "bash" | "shell" | "run_command" | "exec_command" | "local_shell" | "terminal"
        | "powershell" | "command_execution" | "commandexecution" => Some(("run_command", "execute")),
        "killshell" | "kill_shell" | "taskstop" | "task_stop" | "stop_process" => {
            Some(("kill_shell", "other"))
        }
        "bashoutput" | "bash_output" | "taskoutput" | "task_output" | "command_status"
        | "read_terminal" => Some(("bash_output", "other")),
        "agent" | "task" => Some(("subagent", "subagent")),
        "invoke_subagent" => Some(("invoke_subagent", "subagent")),
        "swarm" => Some(("swarm", "subagent")),
        "run_workflow" => Some(("run_workflow", "subagent")),
        "askuserquestion" | "ask_user_question" | "ask_question" | "request_user_input" => {
            Some(("ask_question", "question"))
        }
        "enterplanmode" | "enter_plan_mode" => Some(("enter_plan_mode", "switch_mode")),
        "exitplanmode" | "exit_plan_mode" => Some(("exit_plan_mode", "switch_mode")),
        "switch_mode" => Some(("switch_mode", "switch_mode")),
        "skill" | "use_skill" => Some(("skill", "skill")),
        "think" | "reasoning" => Some(("think", "think")),
        _ => None,
    }
}

fn map_known_title_hint(title: &str) -> Option<(&'static str, &'static str)> {
    match title.trim().to_ascii_lowercase().as_str() {
        "kill process" | "kill shell" | "stop task" => Some(("kill_shell", "other")),
        "tail logs" | "bash output" | "task output" => Some(("bash_output", "other")),
        "enter plan mode" => Some(("enter_plan_mode", "switch_mode")),
        "exit plan mode" => Some(("exit_plan_mode", "switch_mode")),
        "ask user question" => Some(("ask_question", "question")),
        _ => None,
    }
}

fn infer_from_raw_input(raw_input: Option<&Value>) -> Option<(&'static str, &'static str)> {
    let inp = raw_input?;
    if extract_shell_command_from_input(Some(inp)).is_some() {
        return Some(("run_command", "execute"));
    }
    if inp.get("questions").is_some() || inp.get("question").and_then(Value::as_str).is_some() {
        return Some(("ask_question", "question"));
    }
    if inp.get("old_string").is_some()
        || inp.get("new_string").is_some()
        || inp.get("Target").is_some()
        || inp.get("Replacement").is_some()
        || inp.get("edits").is_some()
        || inp.get("patch").is_some()
    {
        return Some(("edit_file", "edit"));
    }
    if has_any_path_key(inp) && (inp.get("content").is_some() || inp.get("Content").is_some()) {
        return Some(("write_file", "edit"));
    }
    if inp.get("url").and_then(Value::as_str).is_some()
        || inp.get("Url").and_then(Value::as_str).is_some()
    {
        return Some(("web_fetch", "fetch"));
    }
    if inp.get("pattern").and_then(Value::as_str).is_some()
        || inp.get("query").and_then(Value::as_str).is_some()
    {
        return Some(("search", "search"));
    }
    if has_any_path_key(inp) {
        return Some(("read_file", "read"));
    }
    None
}

fn default_name_for_kind(kind: &str) -> &'static str {
    match kind {
        "read" => "read_file",
        "edit" => "edit_file",
        "delete" => "delete_file",
        "move" => "move_file",
        "search" => "search",
        "execute" => "run_command",
        "fetch" => "web_fetch",
        "think" => "think",
        "switch_mode" => "switch_mode",
        "mcp" => "mcp",
        "subagent" => "invoke_subagent",
        "question" => "ask_question",
        "skill" => "skill",
        _ => "tool",
    }
}

fn extract_codex_mcp_pair(raw_input: Option<&Value>) -> Option<(String, String)> {
    let inp = raw_input?;
    if inp.get("command").is_some() || inp.get("CommandLine").is_some() {
        return None;
    }
    let server = inp
        .get("server")
        .or_else(|| inp.get("serverName"))
        .or_else(|| inp.get("ServerName"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    let tool = inp
        .get("tool")
        .or_else(|| inp.get("toolName"))
        .or_else(|| inp.get("ToolName"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    Some((server.to_string(), tool.to_string()))
}

fn parse_mcp_double_underscore(name: &str) -> Option<(&str, &str)> {
    let rest = strip_prefix_ignore_ascii_case(name.trim(), "mcp__")?;
    let (server, tool) = rest.split_once("__")?;
    if server.is_empty() || tool.is_empty() {
        return None;
    }
    Some((server, tool))
}

pub(super) fn strip_prefix_ignore_ascii_case<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let head = s.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix).then_some(&s[prefix.len()..])
}

pub(super) fn strip_surrounding_backticks(s: &str) -> &str {
    let trimmed = s.trim();
    if trimmed.len() >= 2 && trimmed.starts_with('`') && trimmed.ends_with('`') {
        let inner = &trimmed[1..trimmed.len() - 1];
        if !inner.contains('`') {
            return inner.trim();
        }
    }
    trimmed
}

pub(super) fn first_nonempty_str<'a>(obj: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .find_map(|k| obj.get(*k).and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn has_any_path_key(inp: &Value) -> bool {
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
        ],
    )
    .is_some()
}

pub(super) fn decode_location_path(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.len() >= 7 && trimmed[..7].eq_ignore_ascii_case("file://") {
        return crate::paths::parse_file_uri(trimmed)
            .map(|pb| pb.to_string_lossy().into_owned())
            .unwrap_or_else(|| decode_acp_cwd(trimmed));
    }
    decode_acp_cwd(trimmed)
}

pub(super) fn file_basename(path: &str) -> &str {
    let trimmed = path.trim().trim_end_matches(['\\', '/']);
    trimmed.rsplit(['\\', '/']).next().unwrap_or(trimmed)
}

