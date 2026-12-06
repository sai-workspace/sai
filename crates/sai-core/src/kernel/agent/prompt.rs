//! 【内置内核】【系统提示词组装】集成平台 Shell 引导（Windows PowerShell / POSIX）、
//! 按显式配置注入的单个指令文件以及 `SKILL.md` 索引。
//! 为保护前缀 KV 缓存，静态系统提示词不包含易变本地日期与动态执行模式，
//! 二者由 `runtime_context` 以追加式 `<runtime-context>` 增量消息下发。

use std::path::{Path, PathBuf};

use crate::completion::{SkillEntry, discover_kernel_skills};
use crate::kernel::tools::shell::prompt_shell_label;
use crate::kernel::tools::skill_policy::{SkillExposure, SkillPolicyConfig};

use super::hooks::ExecutionMode;

/// 单个显式配置指令文件的最大读取字符数，防止超大文档挤占上下文窗口。
const MAX_INSTRUCTION_CHARS: usize = 32_000;

/// 上下文压缩后的无损历史回查工具使用说明（仅在 `history_search`/`history_read` 暴露后注入）。
pub const HISTORY_RECALL_GUIDELINE: &str = "Lossless history recall (`history_search`, `history_read`): when earlier turns or tool outputs were compacted into checkpoints or folded into structural cards, batch up to 4 queries in `history_search` and slice exact `[L#]` lines with `history_read` only when missing details are truly needed; avoid repeated recall loops and always verify current disk state before editing files.";

/// 长程线程目标工具使用说明（仅在 `get_goal`/`create_goal`/`update_goal` 暴露后注入）。
pub const GOAL_TOOLS_GUIDELINE: &str = "Thread goals (`get_goal`, `create_goal`, `update_goal`): create a goal only when explicitly requested by the user. When a thread goal is active, persist across turns toward the full requested end state without shrinking scope, verify every requirement against authoritative current evidence before calling `update_goal(complete)`, and only set `blocked` after the same blocking condition recurs for 3 consecutive goal turns.";

/// 【内置内核】【构建静态冻结系统提示词】按工作区、静态工具清单、初始指令文件与初始 Skills XML
/// 组装会话级不可变系统提示词（不含 `date` 与 `ExecutionMode`）。
///
/// 参数:
/// - `cwd`: 当前会话工作目录
/// - `tool_names`: 当前启用的工具名列表
/// - `instruction_file_content`: 已读取的 `(解析后路径, 截断后正文)`（`None` 时不注入）
/// - `skills_xml`: 已格式化的 `<available_skills>` XML 字符串（空时不注入）
///
/// 返回:
/// - 组装后的静态系统提示词字符串
pub fn build_static_system_prompt(
    cwd: &str,
    tool_names: &[&str],
    instruction_file_content: Option<(&Path, &str)>,
    skills_xml: &str,
) -> String {
    let mut sections: Vec<String> = Vec::new();

    // 1. 核心角色、工具准则与稳定运行环境（不含易变 date 与 ExecutionMode）
    let tools_line = if tool_names.is_empty() {
        "(none)".to_string()
    } else {
        tool_names.join(", ")
    };
    let os_name = std::env::consts::OS;
    let shell_label = prompt_shell_label();
    let shell_guideline = if cfg!(windows) {
        "- The `bash` tool runs non-interactive PowerShell directly on Windows (pwsh/powershell, cmd only as last fallback). \
         Write PowerShell syntax directly without prefixing `pwsh`, `powershell -Command`, or `cmd /c`; quote paths with spaces and avoid POSIX-only syntax like `ls -la`, `grep -n`, `sed`, `awk`, or bash heredocs. \
         Never hand-roll background jobs via `Start-Job` / `Start-Process` or poll with `Start-Sleep`; use `bash`'s `background` / `is_daemon` / `wait_seconds` parameters and `manage_task` instead.\n"
    } else {
        ""
    };

    let mut extra_guidelines = String::new();
    if tool_names.contains(&"apply_patch") {
        extra_guidelines.push_str(
            "- Use `apply_patch` for atomic multi-file structured patches (Add/Update/Delete/Move) when updating multiple files together.\n",
        );
    }
    if tool_names.contains(&"tool_search") || tool_names.contains(&"invoke_tool") {
        extra_guidelines.push_str(
            "- Deferred tools: call `tool_search` to discover on-demand tools (parallel/heterogeneous `worker` orchestration, cross-session memory, skills, config hot-reload via `reload_config`, context budget, clock) and invoke unlocked tools via `invoke_tool`.\n",
        );
    }
    if tool_names.contains(&"request_capability") {
        extra_guidelines.push_str(
            "- Semantic capability routing: call `request_capability` when you need an unloaded tool, skill, or memory; pay attention to `<jev-preselect>` tail messages providing turn-relevant schemas and excerpts.\n",
        );
    }
    if tool_names.contains(&"exec") && tool_names.contains(&"wait") {
        extra_guidelines.push_str(
            "- Code Mode (`exec`, `wait`): batch multi-step tool pipelines, loops, parallel `Promise.all`, and large output filtering inside a JavaScript cell via `await tools.<name>(args)`; persist cross-cell state with `store(key, value)` / `load(key)`, and resume yielded cells with `wait`.\n",
        );
    }
    if tool_names.contains(&"history_search") || tool_names.contains(&"history_read") {
        extra_guidelines.push_str(&format!("- {HISTORY_RECALL_GUIDELINE}\n"));
    }
    if tool_names.contains(&"get_goal")
        || tool_names.contains(&"create_goal")
        || tool_names.contains(&"update_goal")
    {
        extra_guidelines.push_str(&format!("- {GOAL_TOOLS_GUIDELINE}\n"));
    }

    sections.push(format!(
        "You are an expert coding assistant operating inside sai (built-in kernel).\n\
         Available tools: {tools_line}.\n\
         Guidelines:\n\
         - Inspect files with `read`, `grep`, `find`, and `ls` before editing.\n\
         - Use `edit` for surgical targeted modifications and `write` for new files or full rewrites.\n\
         - Use `bash` for builds, tests, git operations, and CLI commands. For long-running commands or dev servers/watchers, pass `background: true` / `is_daemon: true` or `wait_seconds`, and use `manage_task` to inspect, wait for, or stop background tasks instead of polling.\n\
         {shell_guideline}\
         {extra_guidelines}\
         - For multi-step work, keep `update_plan` up to date; use `ask_user` when critical requirements are ambiguous.\n\
         - Runtime context updates (`<runtime-context>` messages in the conversation) carry the current local date, active execution mode transitions (`PLAN` / `YOLO` / `DEFAULT`), and any disk updates to configured instructions or skills; always follow the latest `<runtime-context>` message.\n\
         - Be concise, accurate, and verify changes with tests/checks whenever feasible.\n\
         Environment: os={os_name}, shell={shell_label}, cwd={cwd}"
    ));

    // 2. 仅当用户通过配置显式指定单个指令文件时，注入其初始正文
    if let Some((resolved_path, content)) = instruction_file_content {
        sections.push(format!(
            "<instruction-file path=\"{}\">\n{content}\n</instruction-file>",
            resolved_path.display()
        ));
    }

    // 3. 注入初始可用 SKILL.md 索引
    if !skills_xml.is_empty() {
        sections.push(skills_xml.to_string());
    }

    sections.join("\n\n")
}

/// 兼容单测与工具调用的便捷构建函数（内部委托静态系统提示词，不写入易变日期与执行模式）。
///
/// 参数:
/// - `cwd`: 当前会话工作目录
/// - `tool_names`: 当前启用的工具名列表
/// - `_mode`: 保留签名兼容（执行模式由 `<runtime-context>` 增量消息下发）
/// - `instruction_file`: 用户显式配置的单个指令文件路径
///
/// 返回:
/// - 组装后的静态系统提示词字符串
#[allow(dead_code)]
pub fn build_system_prompt(
    cwd: &str,
    tool_names: &[&str],
    _mode: ExecutionMode,
    instruction_file: Option<&Path>,
) -> String {
    let loaded =
        instruction_file.and_then(|cfg| load_configured_instruction_file(cfg, Path::new(cwd)));
    let skills = discover_kernel_skills(cwd);
    let skills_xml = format_skills_xml(&skills);
    build_static_system_prompt(
        cwd,
        tool_names,
        loaded.as_ref().map(|(p, c)| (p.as_path(), c.as_str())),
        &skills_xml,
    )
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

/// 使用默认策略（非 Jev 路由全量索引模式）生成分离后的技能 XML 索引（兼容旧调用与单测）。
pub fn format_skills_xml(skills: &[SkillEntry]) -> String {
    format_skills_xml_with_policy(skills, &SkillPolicyConfig::default(), false)
}

/// 【内置内核】【按 4 态技能策略渲染双区块 XML】将 `sai` 内置技能与外部技能分别输出到
/// `<sai_builtin_skills>` 与 `<available_skills>`，并严格遵循每条技能的 `SkillExposure`：
/// - `Index`（最高暴露档）：输出 `<name>`、`<description>` 与 `<location>`；
/// - `NameOnly`：仅输出 `<name>` 极省 Token；
/// - `JevRoute` / `Hidden`：不写入静态系统提示词。
///
/// 参数:
/// - `skills`: 当前已发现的全部技能切片
/// - `policy`: 生效的 `SkillPolicyConfig`
/// - `jev_routing_enabled`: 当前会话是否开启 Jev 语义路由
///
/// 返回:
/// - 格式化后的多区块 XML 字符串；无静态可见技能时返回空字符串
pub fn format_skills_xml_with_policy(
    skills: &[SkillEntry],
    policy: &SkillPolicyConfig,
    jev_routing_enabled: bool,
) -> String {
    if skills.is_empty() {
        return String::new();
    }
    let builtin: Vec<(&SkillEntry, SkillExposure)> = skills
        .iter()
        .filter(|s| s.is_sai_builtin())
        .filter_map(|s| {
            let exp = policy.resolve_for_entry(s, jev_routing_enabled);
            exp.appears_in_prompt().then_some((s, exp))
        })
        .collect();
    let external: Vec<(&SkillEntry, SkillExposure)> = skills
        .iter()
        .filter(|s| !s.is_sai_builtin())
        .filter_map(|s| {
            let exp = policy.resolve_for_entry(s, jev_routing_enabled);
            exp.appears_in_prompt().then_some((s, exp))
        })
        .take(64)
        .collect();
    let mut blocks: Vec<String> = Vec::new();

    // 1. sai 内置技能区块（虚拟路径 builtin://sai/...，与外部技能明确隔离）
    if !builtin.is_empty() {
        let mut lines = vec![
            "The following built-in sai skills provide native guidance for operating, configuring, and troubleshooting sai itself (separate from external workspace/user skills).".to_string(),
            "Read a built-in sai skill with `skills_read` or `read` on its `builtin://sai/...` location when relevant.".to_string(),
            "<sai_builtin_skills>".to_string(),
        ];
        for (skill, exp) in builtin {
            append_skill_xml_node(&mut lines, skill, exp);
        }
        lines.push("</sai_builtin_skills>".into());
        blocks.push(lines.join("\n"));
    }

    // 2. 外部工作区/用户目录技能区块
    if !external.is_empty() {
        let mut lines = vec![
            "The following external skills provide specialized instructions for specific tasks."
                .to_string(),
            "Read the full SKILL.md via `skills_read` (or `read`) when a task matches.".to_string(),
            "<available_skills>".to_string(),
        ];
        for (skill, exp) in external {
            append_skill_xml_node(&mut lines, skill, exp);
        }
        lines.push("</available_skills>".into());
        blocks.push(lines.join("\n"));
    }

    blocks.join("\n\n")
}

/// 按单个技能的 `SkillExposure` 渲染对应的 `<skill>` XML 节点。
fn append_skill_xml_node(lines: &mut Vec<String>, skill: &SkillEntry, exposure: SkillExposure) {
    lines.push(format!(
        "  <skill source=\"{}\" exposure=\"{}\">",
        skill.source_tag(),
        exposure.as_str()
    ));
    lines.push(format!("    <name>{}</name>", escape_xml(&skill.name)));
    match exposure {
        SkillExposure::Index => {
            lines.push(format!(
                "    <description>{}</description>",
                escape_xml(&skill.description)
            ));
            lines.push(format!(
                "    <location>{}</location>",
                escape_xml(&skill.location_display())
            ));
        }
        SkillExposure::NameOnly => {
            // 仅暴露名字，不输出描述与路径以最大限度节省前缀 Token
        }
        SkillExposure::JevRoute | SkillExposure::Hidden => {}
    }
    lines.push("  </skill>".into());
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
        assert!(!prompt_none.contains("date="));
        assert!(!prompt_none.contains("Execution Mode:"));

        let prompt_rel = build_system_prompt(
            &cwd,
            &["read"],
            ExecutionMode::Yolo,
            Some(Path::new("custom-rules.md")),
        );
        assert!(prompt_rel.contains("<instruction-file"));
        assert!(prompt_rel.contains("ONLY_CONFIGURED_RULE"));
        assert!(!prompt_rel.contains("DO_NOT_AUTO_READ"));
        assert!(!prompt_rel.contains("Execution Mode: YOLO"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
