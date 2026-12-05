//! 【内置技能】【sai 内置技能注册表】维护编译期内嵌的 `sai` 专属技能，
//! 通过独立虚拟路径 `builtin://sai/<name>/SKILL.md` 与外部工作区/用户目录技能彻底隔离。

use std::path::PathBuf;

use super::scan::parse_skill_frontmatter_str;
use super::{SkillEntry, SkillSource};

/// `sai` 内置技能的虚拟路径前缀（供 Prompt 索引、`skills_list` 与 `read` 工具统一识别）。
pub const SAI_BUILTIN_URI_PREFIX: &str = "builtin://sai/";

/// 单条编译期内嵌技能定义。
struct EmbeddedBuiltinSkill {
    fallback_name: &'static str,
    raw_markdown: &'static str,
}

/// 所有随 `sai` 二进制内置发布的 Agent 技能清单。
const SAI_BUILTIN_SKILLS: &[EmbeddedBuiltinSkill] = &[EmbeddedBuiltinSkill {
    fallback_name: "sai-help",
    raw_markdown: include_str!("builtin/sai_help.md"),
}];

/// 【内置技能】【列出全部 sai 内置技能】解析内嵌 Markdown frontmatter 并构造只读 `SkillEntry` 列表。
///
/// 返回:
/// - 按声明顺序排列的 `SkillSource::SaiBuiltin` 技能条目列表
pub fn builtin_skill_entries() -> Vec<SkillEntry> {
    SAI_BUILTIN_SKILLS
        .iter()
        .map(|spec| {
            let (name, description) =
                parse_skill_frontmatter_str(spec.raw_markdown, spec.fallback_name);
            let uri = format!("{SAI_BUILTIN_URI_PREFIX}{name}/SKILL.md");
            SkillEntry {
                name,
                description,
                path: PathBuf::from(uri),
                source: SkillSource::SaiBuiltin,
                inline_content: Some(spec.raw_markdown),
            }
        })
        .collect()
}

/// 按虚拟 URI（`builtin://sai/<name>/SKILL.md` 或 `builtin://sai/<name>`）读取 `sai` 内置技能原文。
///
/// 参数:
/// - `uri`: 工具传入的虚拟路径字符串
///
/// 返回:
/// - 命中时返回 `Some((规范技能名, 原文切片))`，未命中返回 `None`
pub fn read_builtin_skill_by_uri(uri: &str) -> Option<(String, &'static str)> {
    let trimmed = uri.trim();
    let rest = trimmed.strip_prefix(SAI_BUILTIN_URI_PREFIX)?;
    let normalized = rest.trim_matches('/');
    let target_name = normalized
        .strip_suffix("/SKILL.md")
        .or_else(|| normalized.strip_suffix("/skill.md"))
        .unwrap_or(normalized);
    if target_name.is_empty() || target_name.contains('/') {
        return None;
    }
    builtin_skill_entries().into_iter().find_map(|entry| {
        if entry.name.eq_ignore_ascii_case(target_name) {
            entry.inline_content.map(|doc| (entry.name, doc))
        } else {
            None
        }
    })
}

/// 判断给定路径字符串是否指向 `sai` 内置技能虚拟 URI 命名空间。
///
/// 参数:
/// - `path`: 待检查路径或 URI
///
/// 返回:
/// - 以 `builtin://sai/` 开头时返回 `true`
pub fn is_sai_builtin_uri(path: &str) -> bool {
    path.trim().starts_with(SAI_BUILTIN_URI_PREFIX)
}
