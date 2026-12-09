//! 【内置内核】【压缩后记忆提炼提示词与解析器】在常规 L2 上下文压缩落盘后，
//! 从结构化压缩摘要中克制地提炼值得跨会话长期沉淀的「项目记忆」与「全局记忆」，
//! 负责构造防污染提示词、严格解析 JSON 计划与带溯源注释的双作用域落盘。

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::kernel::tools::memory::{
    MemoryEntrySummary, sanitize_memory_name, write_scoped_memory,
};
use crate::kernel::tools::memory_scope::MemoryScope;

/// 单次压缩提炼每个作用域（项目 / 全局）最多写入或更新的条目数，避免记忆碎片化膨胀。
pub const MAX_DISTILLED_ITEMS_PER_SCOPE: usize = 2;

/// 单条提炼记忆正文最大字节上限，保证跨会话记忆始终紧凑高信噪比。
pub const MAX_DISTILLED_CONTENT_BYTES: usize = 4096;

/// 传给旁路记忆提炼模型的压缩摘要最大字符数。
const MAX_DISTILL_SUMMARY_CHARS: usize = 12_000;

/// 传给旁路记忆提炼模型的单条提炼系统提示词（严格区分项目/全局与防污染原则）。
pub const MEMORY_DISTILL_SYSTEM_PROMPT: &str = r##"You are a strict cross-session memory distiller running asynchronously after conversation compaction.
Your job is to extract ONLY durable, verified, high-signal facts worth remembering in FUTURE sessions, separated into two scopes:
1. "project": repository-specific architecture invariants, build/test/deploy commands, module boundaries, non-obvious repo pitfalls, or settled design decisions specific to this codebase.
2. "global": cross-project user preferences, communication/coding style rules, toolchain habits, or recurring personal constraints explicitly expressed by the user.

STRICT ANTI-POLLUTION RULES:
- Return {"project":[],"global":[]} whenever nothing genuinely durable and reusable emerged. Empty output is strongly preferred over noisy or speculative notes.
- NEVER store transient task progress, TODO lists, temporary debugging steps, volatile line numbers, unverified hypotheses, or secrets/API keys/tokens/passwords.
- Reuse an existing memory's exact "name" when updating or enriching an already-existing topic instead of creating fragmented duplicates. Use "append": false when writing a clean consolidated note, or "append": true only when adding a brief new bullet.
- Keep at most 2 items in "project" and at most 2 items in "global". Keep each item's "content" concise (short Markdown heading + crisp factual bullets, matching the user's language).
- Memory "name" must be a short slug (letters, digits, `-`, `_`, or CJK characters; no slashes or `.md`).

Output ONLY one valid JSON object with no surrounding prose:
{"project":[{"name":"build-and-test","content":"# Build & Test\n- ...","append":false}],"global":[{"name":"user-preferences","content":"# Preferences\n- ...","append":false}]}"##;

/// 单条待落盘的提炼记忆操作项。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DistilledMemoryOp {
    pub name: String,
    pub content: String,
    pub append: bool,
}

/// 一次压缩提炼产出的双作用域记忆更新计划。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MemoryDistillPlan {
    pub project: Vec<DistilledMemoryOp>,
    pub global: Vec<DistilledMemoryOp>,
}

impl MemoryDistillPlan {
    /// 判断本次提炼计划是否为空（无任何项目或全局写入）。
    pub fn is_empty(&self) -> bool {
        self.project.is_empty() && self.global.is_empty()
    }

    /// 返回本次提炼计划的总写入条目数。
    pub fn total_count(&self) -> usize {
        self.project.len() + self.global.len()
    }
}

/// 单条已成功落盘的提炼记忆回执（用于向前端展示简洁摘要卡片）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DistilledMemoryApplied {
    pub scope: MemoryScope,
    pub name: String,
    pub path: PathBuf,
    pub append: bool,
}

#[derive(Debug, Default, Deserialize)]
struct RawDistillPlan {
    #[serde(default)]
    project: Vec<RawDistillOp>,
    #[serde(default)]
    global: Vec<RawDistillOp>,
}

#[derive(Debug, Deserialize)]
struct RawDistillOp {
    #[serde(default)]
    name: String,
    #[serde(default)]
    content: String,
    #[serde(default)]
    append: bool,
}

/// 【内置内核】【构造压缩后记忆提炼输入】把压缩摘要、读写文件列表以及既有项目/全局记忆索引
/// 组装成结构化用户提示词，帮助旁路模型优先合并更新已有条目而非重复造碎片。
///
/// 参数:
/// - `summary`: L2 压缩生成的结构化摘要文本
/// - `read_files`: 本阶段只读过的文件路径列表
/// - `modified_files`: 本阶段修改过的文件路径列表
/// - `project_label`: 当前工作区项目标签（无工作区时为 `None`）
/// - `existing_project`: 当前项目已有记忆摘要列表
/// - `existing_global`: 全局已有记忆摘要列表
///
/// 返回:
/// - 组装完毕的用户提示词文本
pub fn build_memory_distill_prompt(
    summary: &str,
    read_files: &[String],
    modified_files: &[String],
    project_label: Option<&str>,
    existing_project: &[MemoryEntrySummary],
    existing_global: &[MemoryEntrySummary],
) -> String {
    let mut out = String::new();
    // 1. 注入当前项目标识与已有双作用域记忆索引，方便模型去重与原地更新
    if let Some(label) = project_label {
        out.push_str(&format!("Current project: {label}\n"));
    } else {
        out.push_str("Current project: (none — omit project memories)\n");
    }

    out.push_str("\nExisting project memories (reuse name to update if overlapping):\n");
    if existing_project.is_empty() {
        out.push_str("- (none)\n");
    } else {
        for item in existing_project.iter().take(24) {
            out.push_str(&format!("- {}: {}\n", item.name, item.summary));
        }
    }

    out.push_str("\nExisting global memories (reuse name to update if overlapping):\n");
    if existing_global.is_empty() {
        out.push_str("- (none)\n");
    } else {
        for item in existing_global.iter().take(24) {
            out.push_str(&format!("- {}: {}\n", item.name, item.summary));
        }
    }

    // 2. 注入本阶段涉及的核心文件上下文（限量防膨胀）
    if !modified_files.is_empty() {
        out.push_str("\nModified files in compacted span:\n");
        for f in modified_files.iter().take(24) {
            out.push_str(&format!("- {f}\n"));
        }
    }
    if !read_files.is_empty() {
        out.push_str("\nKey read files in compacted span:\n");
        for f in read_files.iter().take(16) {
            out.push_str(&format!("- {f}\n"));
        }
    }

    // 3. 注入截断保护后的 L2 压缩摘要
    let clipped_summary = clip_chars(summary.trim(), MAX_DISTILL_SUMMARY_CHARS);
    out.push_str("\nCompaction summary to distill:\n<compaction-summary>\n");
    out.push_str(&clipped_summary);
    out.push_str("\n</compaction-summary>\n");
    out
}

/// 【内置内核】【解析旁路提炼 JSON 响应】自动剥离 `<think>` 与 Markdown 代码围栏，
/// 校验名称合法性、去重并严格钳制每作用域条目上限与单条字节上限。
///
/// 参数:
/// - `raw`: 旁路模型原始输出文本
///
/// 返回:
/// - 成功返回清洗后的 [`MemoryDistillPlan`]；JSON 无效返回错误说明
pub fn parse_memory_distill_response(raw: &str) -> Result<MemoryDistillPlan, String> {
    let cleaned = strip_think_and_fences(raw);
    let json_slice = extract_json_object(&cleaned)
        .ok_or_else(|| "提炼模型未返回合法 JSON 对象".to_string())?;
    let parsed: RawDistillPlan =
        serde_json::from_str(json_slice).map_err(|e| format!("解析提炼 JSON 失败: {e}"))?;

    Ok(MemoryDistillPlan {
        project: sanitize_ops(parsed.project),
        global: sanitize_ops(parsed.global),
    })
}

/// 【内置内核】【执行记忆提炼落盘】为每条内容附加可追溯注释标记并写入对应项目/全局记忆目录。
///
/// 参数:
/// - `memories_root`: 记忆总根目录
/// - `cwd`: 当前工作区路径（为空时跳过项目级写入）
/// - `session_id`: 触发本次压缩提炼的会话 ID
/// - `plan`: 已清洗的提炼计划
///
/// 返回:
/// - 实际写入成功的记忆条目回执列表
pub fn apply_memory_distill_plan(
    memories_root: &Path,
    cwd: Option<&str>,
    session_id: &str,
    plan: &MemoryDistillPlan,
) -> Vec<DistilledMemoryApplied> {
    let date = chrono::Utc::now().format("%Y-%m-%d").to_string();
    let short_sid: String = session_id.chars().take(18).collect();
    let provenance = format!("<!-- distilled: session={short_sid} date={date} -->");
    let mut applied = Vec::new();

    // 1. 落盘项目级记忆
    if cwd.is_some_and(|c| !c.trim().is_empty()) {
        for op in &plan.project {
            let stamped = stamp_provenance(&op.content, &provenance);
            if let Ok((scope, key, path)) = write_scoped_memory(
                memories_root,
                cwd,
                MemoryScope::Project,
                &op.name,
                &stamped,
                op.append,
            ) {
                applied.push(DistilledMemoryApplied {
                    scope,
                    name: key,
                    path,
                    append: op.append,
                });
            }
        }
    }

    // 2. 落盘全局级记忆
    for op in &plan.global {
        let stamped = stamp_provenance(&op.content, &provenance);
        if let Ok((scope, key, path)) = write_scoped_memory(
            memories_root,
            cwd,
            MemoryScope::Global,
            &op.name,
            &stamped,
            op.append,
        ) {
            applied.push(DistilledMemoryApplied {
                scope,
                name: key,
                path,
                append: op.append,
            });
        }
    }

    applied
}

fn sanitize_ops(raw_ops: Vec<RawDistillOp>) -> Vec<DistilledMemoryOp> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for item in raw_ops {
        if out.len() >= MAX_DISTILLED_ITEMS_PER_SCOPE {
            break;
        }
        let Ok(name) = sanitize_memory_name(&item.name) else {
            continue;
        };
        let content = item.content.trim();
        if content.is_empty() {
            continue;
        }
        if !seen.insert(name.to_ascii_lowercase()) {
            continue;
        }
        let clipped = clip_bytes_utf8(content, MAX_DISTILLED_CONTENT_BYTES);
        out.push(DistilledMemoryOp {
            name,
            content: clipped,
            append: item.append,
        });
    }
    out
}

fn stamp_provenance(content: &str, provenance: &str) -> String {
    let trimmed = content.trim();
    if trimmed.contains("<!-- distilled:") {
        format!("{trimmed}\n")
    } else {
        format!("{trimmed}\n\n{provenance}\n")
    }
}

fn strip_think_and_fences(raw: &str) -> String {
    let mut s = raw.trim().to_string();
    while let (Some(start), Some(end)) = (s.find("<think>"), s.find("</think>")) {
        if end > start {
            s.replace_range(start..end + "</think>".len(), "");
        } else {
            break;
        }
    }
    let trimmed = s.trim();
    if let Some(after) = trimmed.strip_prefix("```") {
        let body = after
            .split_once('\n')
            .map(|(_, rest)| rest)
            .unwrap_or(after);
        if let Some(stripped) = body.trim_end().strip_suffix("```") {
            return stripped.trim().to_string();
        }
    }
    trimmed.to_string()
}

fn extract_json_object(text: &str) -> Option<&str> {
    let start = text.find('{')?;
    let end = text.rfind('}')?;
    (end >= start).then_some(&text[start..=end])
}

fn clip_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        text.to_string()
    } else {
        let mut head: String = text.chars().take(max_chars).collect();
        head.push_str("\n…[truncated]");
        head
    }
}

fn clip_bytes_utf8(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].trim_end().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_fenced_json_and_clamps_items_per_scope() {
        let raw = r##"<think>checking durability</think>
```json
{
  "project": [
    {"name": "build-guide", "content": "# Build\n- Use cargo test -p sai-core", "append": false},
    {"name": "build-guide", "content": "duplicate ignored", "append": false},
    {"name": "../bad-path", "content": "rejected", "append": false},
    {"name": "arch-notes", "content": "# Arch\n- Kernel in sai-core", "append": true},
    {"name": "third-dropped", "content": "over cap", "append": false}
  ],
  "global": [
    {"name": "style-pref", "content": "# Style\n- Concise Chinese", "append": false}
  ]
}
```"##;
        let plan = parse_memory_distill_response(raw).unwrap();
        assert_eq!(plan.project.len(), 2);
        assert_eq!(plan.project[0].name, "build-guide");
        assert_eq!(plan.project[1].name, "arch-notes");
        assert!(plan.project[1].append);
        assert_eq!(plan.global.len(), 1);
        assert_eq!(plan.global[0].name, "style-pref");
    }

    #[test]
    fn applies_plan_into_isolated_project_and_global_dirs_with_provenance() {
        let root = std::env::temp_dir().join(format!(
            "sai-distill-apply-{}-{}",
            std::process::id(),
            rand::random::<u32>()
        ));
        let repo = root.join("demo-repo");
        let mem_root = root.join("memories");
        std::fs::create_dir_all(repo.join(".git")).unwrap();

        let plan = MemoryDistillPlan {
            project: vec![DistilledMemoryOp {
                name: "repo-rules".into(),
                content: "# Repo Rules\n- Keep files under 800 lines".into(),
                append: false,
            }],
            global: vec![DistilledMemoryOp {
                name: "user-style".into(),
                content: "# Style\n- Prefer pnpm".into(),
                append: false,
            }],
        };

        let applied = apply_memory_distill_plan(
            &mem_root,
            Some(&repo.to_string_lossy()),
            "sai-session-1234",
            &plan,
        );
        assert_eq!(applied.len(), 2);
        assert_eq!(applied[0].scope, MemoryScope::Project);
        assert_eq!(applied[1].scope, MemoryScope::Global);

        let proj_body = std::fs::read_to_string(&applied[0].path).unwrap();
        assert!(proj_body.contains("Keep files under 800 lines"));
        assert!(proj_body.contains("<!-- distilled: session=sai-session-1234"));
        assert!(applied[0].path.starts_with(mem_root.join("projects")));
        assert_eq!(applied[1].path, mem_root.join("user-style.md"));

        let _ = std::fs::remove_dir_all(&root);
    }
}
