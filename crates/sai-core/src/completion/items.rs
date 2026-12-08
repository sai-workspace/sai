//! 补全菜单候选项构造模块（`/` 命令、`#` Skills、`@` 工作区文件排序与格式化）。

use std::collections::{HashMap, HashSet};

use crate::acp::SlashCommandInfo;

use super::scan::{score_file_path, score_skill};
use super::{CompletionItem, MAX_RESULTS, SkillEntry};

/// 构造 `/` 命令菜单候选项（排除已归类到 `#` 的本地已知 Skills）。
///
/// 当输入非空查询词时，按匹配紧密度稳定排序：
/// 精确命令名 > 命令名前缀 > 命令名子串 > 仅描述命中，防止输入 `/resume` 等精确命令时
/// 被描述中含同名关键词的其他命令（如 `/goal ... resume`）抢占第 0 项。
pub(super) fn build_command_items(
    query: &str,
    local_cmds: &[(&str, &str)],
    remote_cmds: &[SlashCommandInfo],
    skills: &[SkillEntry],
) -> Vec<CompletionItem> {
    // 1. 含空白符时属于子命令/参数阶段，基础命令检索不参与匹配，避免误命中描述文本
    if query.contains(char::is_whitespace) {
        return Vec::new();
    }
    let q = query.trim().to_ascii_lowercase();
    let skill_names: HashSet<String> = skills
        .iter()
        .map(|s| s.name.to_ascii_lowercase())
        .collect();
    let match_rank = |name: &str, desc: &str| -> Option<u8> {
        if q.is_empty() {
            return Some(0);
        }
        let n = name.to_ascii_lowercase();
        if n == q {
            Some(0)
        } else if n.starts_with(&q) {
            Some(1)
        } else if n.contains(&q) {
            Some(2)
        } else if desc.to_ascii_lowercase().contains(&q) {
            Some(3)
        } else {
            None
        }
    };
    let mut scored: Vec<(u8, CompletionItem)> = Vec::new();
    for &(name, desc) in local_cmds {
        if let Some(rank) = match_rank(name, desc) {
            scored.push((
                rank,
                CompletionItem {
                    label: format!("/{name}"),
                    insert_text: format!("/{name} "),
                    description: desc.to_string(),
                    badge: None,
                    accent_primary: true,
                    command_name: Some(name.to_string()),
                },
            ));
        }
    }
    for cmd in remote_cmds {
        if local_cmds.iter().any(|(n, _)| *n == cmd.name) {
            continue;
        }
        if skill_names.contains(&cmd.name.to_ascii_lowercase()) {
            continue;
        }
        if let Some(rank) = match_rank(&cmd.name, &cmd.description) {
            scored.push((
                rank,
                CompletionItem {
                    label: format!("/{}", cmd.name),
                    insert_text: format!("/{} ", cmd.name),
                    description: cmd.description.clone(),
                    badge: None,
                    accent_primary: false,
                    command_name: Some(cmd.name.clone()),
                },
            ));
        }
    }
    if !q.is_empty() {
        scored.sort_by_key(|(rank, _)| *rank);
    }
    scored.into_iter().map(|(_, item)| item).collect()
}

/// 构造 `#` Skills 搜索候选项：将 `sai` 内置技能与外部技能按独立徽标、主强调色与分组权重清晰区分。
pub(super) fn build_skill_items(
    query: &str,
    skills: &[SkillEntry],
    remote_cmds: &[SlashCommandInfo],
) -> Vec<CompletionItem> {
    let remote_desc: HashMap<String, &str> = remote_cmds
        .iter()
        .map(|c| (c.name.to_ascii_lowercase(), c.description.as_str()))
        .collect();
    let empty_query = query.trim().is_empty();
    let mut scored: Vec<(i32, bool, CompletionItem)> = Vec::new();
    for skill in skills {
        let lower_name = skill.name.to_ascii_lowercase();
        let in_remote = remote_desc.contains_key(&lower_name);
        let desc = if !skill.description.is_empty() {
            skill.description.clone()
        } else {
            remote_desc
                .get(&lower_name)
                .copied()
                .unwrap_or("")
                .to_string()
        };
        let score = score_skill(&skill.name, &desc, query);
        if let Some(sc) = score {
            let is_builtin = skill.is_sai_builtin();
            let boost = if is_builtin && empty_query {
                500
            } else if !is_builtin && in_remote {
                5
            } else {
                0
            };
            scored.push((
                sc + boost,
                is_builtin,
                CompletionItem {
                    label: format!("#{}", skill.name),
                    insert_text: format!("#{} ", skill.name),
                    description: desc,
                    badge: skill.source.completion_badge(),
                    accent_primary: is_builtin,
                    command_name: None,
                },
            ));
        }
    }
    scored.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| b.1.cmp(&a.1))
            .then_with(|| a.2.label.cmp(&b.2.label))
    });
    scored
        .into_iter()
        .take(MAX_RESULTS)
        .map(|(_, _, item)| item)
        .collect()
}

/// 构造 `@` 工作区文件搜索候选项，按文件名与路径模糊匹配打分排序。
pub(super) fn build_file_items(query: &str, files: &[String]) -> Vec<CompletionItem> {
    let mut scored: Vec<(i32, &str)> = files
        .iter()
        .filter_map(|path| score_file_path(path, query).map(|s| (s, path.as_str())))
        .collect();
    scored.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| a.1.len().cmp(&b.1.len()))
            .then_with(|| a.1.cmp(b.1))
    });
    scored
        .into_iter()
        .take(MAX_RESULTS)
        .map(|(_, path)| {
            let (file_name, parent_dir) = split_file_label(path);
            let insert_text = if path.contains(char::is_whitespace) {
                format!("@\"{path}\" ")
            } else {
                format!("@{path} ")
            };
            CompletionItem {
                label: format!("@{file_name}"),
                insert_text,
                description: parent_dir,
                badge: None,
                accent_primary: true,
                command_name: None,
            }
        })
        .collect()
}

fn split_file_label(rel_path: &str) -> (&str, String) {
    match rel_path.rsplit_once('/') {
        Some((dir, file)) => (file, dir.to_string()),
        None => (rel_path, ".".to_string()),
    }
}
