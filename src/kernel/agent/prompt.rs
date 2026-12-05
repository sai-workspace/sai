//! 【内置内核】【系统提示词组装】集成平台 Shell 引导（Windows PowerShell / POSIX）、
//! 执行模式约束（Plan 只读 / YOLO 免审批提示）、按显式配置注入的单个指令文件以及 `SKILL.md` 索引。
//! 默认不自动扫描或读取任何 `AGENT.md` / `AGENTS.md` / `CLAUDE.md`，仅在用户通过配置显式指定路径时加载。

use std::path::{Path, PathBuf};

use crate::completion::{SkillEntry, discover_kernel_skills};
use crate::kernel::tools::shell::prompt_shell_label;

use super::hooks::ExecutionMode;

/// 单个显式配置指令文件的最大读取字符数，防止超大文档挤占上下文窗口。
const MAX_INSTRUCTION_CHARS: usize = 32_000;

/// 【内置内核】【构建系统提示词】按工作区、工具清单、执行模式与可选单文件指令路径组装系统提示词。
///
/// 参数:
/// - `cwd`: 当前会话工作目录
/// - `tool_names`: 当前启用的工具名列表
/// - `mode`: 当前执行模式（`default` / `accept-edits` / `yolo` / `plan`）
/// - `instruction_file`: 用户显式配置的单个指令文件路径（`None` 时不注入任何指令文件）
///
/// 返回:
/// - 组装后的系统提示词字符串
pub fn build_system_prompt(
    cwd: &str,
    tool_names: &[&str],
    mode: ExecutionMode,
    instruction_file: Option<&Path>,
) -> String {
    let mut sections: Vec<String> = Vec::new();

    // 1. 核心角色、工具准则与运行环境（Windows 自动注入 PowerShell 语法引导）
    let tools_line = if tool_names.is_empty() {
        "(none)".to_string()
    } else {
        tool_names.join(", ")
    };
    let date_str = chrono::Local::now().format("%Y-%m-%d").to_string();
    let os_name = std::env::consts::OS;
    let shell_label = prompt_shell_label();
    let shell_guideline = if cfg!(windows) {
        "- The `bash` tool runs non-interactive PowerShell directly on Windows (pwsh/powershell, cmd only as last fallback). \
         Write PowerShell syntax directly without prefixing `pwsh`, `powershell -Command`, or `cmd /c`; quote paths with spaces and avoid POSIX-only syntax like `ls -la`, `grep -n`, `sed`, `awk`, or bash heredocs. \
         Never hand-roll background jobs via `Start-Job` / `Start-Process` or poll with `Start-Sleep`; use `bash`'s `background` / `is_daemon` / `wait_seconds` parameters and `manage_task` instead.\n"
    } else {
        ""
    };

    sections.push(format!(
        "You are an expert coding assistant operating inside sai (built-in kernel).\n\
         Available tools: {tools_line}.\n\
         Guidelines:\n\
         - Inspect files with `read`, `grep`, `find`, and `ls` before editing.\n\
         - Use `edit` for surgical targeted modifications and `write` for new files or full rewrites.\n\
         - Use `bash` for builds, tests, git operations, and CLI commands. For long-running commands or dev servers/watchers, pass `background: true` / `is_daemon: true` or `wait_seconds`, and use `manage_task` to inspect, wait for, or stop background tasks instead of polling.\n\
         {shell_guideline}\
         - For multi-step work, keep `update_plan` up to date; use `ask_user` when critical requirements are ambiguous.\n\
         - Thread goals (`get_goal`, `create_goal`, `update_goal`): create a goal only when explicitly requested by the user. When a thread goal is active, persist across turns toward the full requested end state without shrinking scope, verify every requirement against authoritative current evidence before calling `update_goal(complete)`, and only set `blocked` after the same blocking condition recurs for 3 consecutive goal turns.\n\
         - Lossless history recall (`history_search`, `history_read`): when earlier turns or tool outputs were compacted into checkpoints or folded into structural cards, batch up to 4 queries in `history_search` and slice exact `[L#]` lines with `history_read` only when missing details are truly needed; avoid repeated recall loops and always verify current disk state before editing files.\n\
         - Be concise, accurate, and verify changes with tests/checks whenever feasible.\n\
         Environment: os={os_name}, shell={shell_label}, date={date_str}, cwd={cwd}"
    ));

    // 2. 注入当前执行模式提示（Plan 只读拦截 / YOLO 免确认提醒）
    match mode {
        ExecutionMode::Plan => {
            sections.push(
                "Execution Mode: PLAN (read-only). Do NOT invoke `edit`, `write`, or mutating `bash` commands. \
                 Analyze the codebase, formulate a concrete implementation plan, and present it clearly to the user."
                    .into(),
            );
        }
        ExecutionMode::Yolo => {
            sections.push(
                "Execution Mode: YOLO (auto-approve). File edits, writes, and shell commands execute immediately \
                 without confirmation prompts. Exercise extra care before destructive commands or broad rewrites."
                    .into(),
            );
        }
        ExecutionMode::Default | ExecutionMode::AcceptEdits => {}
    }

    // 3. 仅当用户通过配置显式指定单个指令文件时，读取并注入该文件正文
    if let Some(configured) = instruction_file
        && let Some((resolved_path, content)) =
            load_configured_instruction_file(configured, Path::new(cwd))
    {
        sections.push(format!(
            "<instruction-file path=\"{}\">\n{content}\n</instruction-file>",
            resolved_path.display()
        ));
    }

    // 4. 发现并按 agentskills.io 规范注入可用 SKILL.md 索引（不读取 antigravity-cli 内置目录）
    let skills = discover_kernel_skills(cwd);
    let skills_xml = format_skills_xml(&skills);
    if !skills_xml.is_empty() {
        sections.push(skills_xml);
    }

    sections.join("\n\n")
}

/// 解析并读取用户显式配置的单个指令文件（支持 `~/` 主目录展开与相对 `cwd` 路径解析）。
///
/// 参数:
/// - `configured`: 配置中指定的路径
/// - `cwd`: 当前会话工作目录
///
/// 返回:
/// - 文件存在且非空时返回 `(解析后路径, 截断后的正文)`，否则返回 `None`
pub fn load_configured_instruction_file(
    configured: &Path,
    cwd: &Path,
) -> Option<(PathBuf, String)> {
    let resolved = resolve_instruction_path(configured, cwd)?;
    if !resolved.is_file() {
        return None;
    }
    let raw = std::fs::read_to_string(&resolved).ok()?;
    let trimmed = trim_utf8_chars(&raw, MAX_INSTRUCTION_CHARS);
    if trimmed.is_empty() {
        return None;
    }
    Some((resolved, trimmed.to_string()))
}

/// 将配置中的原始路径规范化为实际磁盘路径（处理 `~/` 展开与相对路径拼接）。
pub fn resolve_instruction_path(configured: &Path, cwd: &Path) -> Option<PathBuf> {
    let raw = configured.to_string_lossy();
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let expanded = if let Some(rest) = trimmed
        .strip_prefix("~/")
        .or_else(|| trimmed.strip_prefix("~\\"))
    {
        crate::paths::home_dir()
            .map(|h| h.join(rest))
            .unwrap_or_else(|| PathBuf::from(trimmed))
    } else if trimmed == "~" {
        crate::paths::home_dir().unwrap_or_else(|| PathBuf::from(trimmed))
    } else {
        PathBuf::from(trimmed)
    };
    if expanded.is_absolute() {
        Some(expanded)
    } else {
        Some(cwd.join(expanded))
    }
}

fn trim_utf8_chars(raw: &str, max_chars: usize) -> &str {
    let trimmed = raw.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed;
    }
    let end = trimmed
        .char_indices()
        .nth(max_chars)
        .map(|(idx, _)| idx)
        .unwrap_or(trimmed.len());
    trimmed[..end].trim_end()
}

/// 参考 pi `formatSkillsForSystemPrompt` 生成 `<available_skills>` XML 清单。
fn format_skills_xml(skills: &[SkillEntry]) -> String {
    if skills.is_empty() {
        return String::new();
    }
    let mut lines = vec![
        "The following skills provide specialized instructions for specific tasks.".to_string(),
        "Read the full SKILL.md file with `read` when a task matches its description.".to_string(),
        "<available_skills>".to_string(),
    ];
    for skill in skills.iter().take(64) {
        lines.push("  <skill>".into());
        lines.push(format!("    <name>{}</name>", escape_xml(&skill.name)));
        lines.push(format!(
            "    <description>{}</description>",
            escape_xml(&skill.description)
        ));
        lines.push(format!(
            "    <location>{}</location>",
            escape_xml(&skill.path.to_string_lossy())
        ));
        lines.push("  </skill>".into());
    }
    lines.push("</available_skills>".into());
    lines.join("\n")
}

fn escape_xml(raw: &str) -> String {
    raw.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skips_workspace_agent_md_unless_explicitly_configured() {
        let dir = std::env::temp_dir().join(format!(
            "sai-prompt-explicit-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let _ = std::fs::create_dir_all(&dir);
        std::fs::write(dir.join("AGENT.md"), "DO_NOT_AUTO_READ").unwrap();
        std::fs::write(dir.join("custom-rules.md"), "ONLY_CONFIGURED_RULE").unwrap();

        let cwd = dir.to_string_lossy().into_owned();
        let prompt_none = build_system_prompt(&cwd, &["read"], ExecutionMode::Default, None);
        assert!(!prompt_none.contains("DO_NOT_AUTO_READ"));
        assert!(!prompt_none.contains("ONLY_CONFIGURED_RULE"));

        let prompt_rel = build_system_prompt(
            &cwd,
            &["read"],
            ExecutionMode::Default,
            Some(Path::new("custom-rules.md")),
        );
        assert!(prompt_rel.contains("<instruction-file"));
        assert!(prompt_rel.contains("ONLY_CONFIGURED_RULE"));
        assert!(!prompt_rel.contains("DO_NOT_AUTO_READ"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
