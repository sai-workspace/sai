//! 【Worker 编排】【声明式角色模板】内置 `researcher` / `coder` / `reviewer` / `qa` 预设，
//! 并支持从 `<config_dir>/worker-roles.json` 加载用户自定义角色覆盖，供 `--role <name>` 一键召唤。

use std::path::Path;

use serde::{Deserialize, Serialize};

use super::WorkerPermissionPolicy;

/// 单个可复用的 Worker 角色模板预设。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorkerRolePreset {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acp: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission: Option<WorkerPermissionPolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<u64>,
    #[serde(default)]
    pub oneshot: bool,
    #[serde(default)]
    pub worktree: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_prompt: Option<String>,
}

/// 返回内置的默认角色模板列表。
///
/// 返回:
/// - 包含 `researcher`、`coder`、`reviewer`、`qa` 的预设集合
pub fn builtin_role_presets() -> Vec<WorkerRolePreset> {
    vec![
        WorkerRolePreset {
            name: "researcher".into(),
            description: "只读代码库与文档调研，自动放行读取类工具，不改写工作区".into(),
            acp: None,
            model: None,
            effort: Some("medium".into()),
            mode: None,
            permission: Some(WorkerPermissionPolicy::Readonly),
            timeout_secs: Some(300),
            oneshot: false,
            worktree: false,
            system_prompt: Some(
                "你担任只读调研 Worker（researcher）。仅做检索与分析，禁止修改代码文件；输出请保持结构化（结论、关键文件与行号、风险点）。".into(),
            ),
        },
        WorkerRolePreset {
            name: "coder".into(),
            description: "在隔离 Git Worktree 中实施代码修改与本地测试，避免与其他 Worker 脏写冲突".into(),
            acp: None,
            model: None,
            effort: Some("high".into()),
            mode: None,
            permission: Some(WorkerPermissionPolicy::Ask),
            timeout_secs: Some(600),
            oneshot: false,
            worktree: true,
            system_prompt: Some(
                "你担任实现 Worker（coder）。请在当前隔离工作区内聚焦指定改动并运行最小必要验证，结束时汇报变更文件、测试结果与遗留风险。".into(),
            ),
        },
        WorkerRolePreset {
            name: "reviewer".into(),
            description: "独立只读代码审查，聚焦正确性、回归风险与边界条件".into(),
            acp: None,
            model: None,
            effort: Some("high".into()),
            mode: None,
            permission: Some(WorkerPermissionPolicy::Readonly),
            timeout_secs: Some(300),
            oneshot: false,
            worktree: false,
            system_prompt: Some(
                "你担任独立代码审查 Worker（reviewer）。严禁直接修改代码，仅按严重级别（高/中/低）列出具体缺陷、文件行号与最小修复建议。".into(),
            ),
        },
        WorkerRolePreset {
            name: "qa".into(),
            description: "边界验证、异常回归检查与安全审校".into(),
            acp: None,
            model: None,
            effort: Some("medium".into()),
            mode: None,
            permission: Some(WorkerPermissionPolicy::Readonly),
            timeout_secs: Some(300),
            oneshot: false,
            worktree: false,
            system_prompt: Some(
                "你担任质量与安全审校 Worker（qa）。聚焦竞态条件、权限越界、资源泄漏与错误处理缺失，给出可复现的验证建议。".into(),
            ),
        },
    ]
}

/// 加载全部可用角色模板（合并内置预设与自定义 `worker-roles.json`，同名自定义项覆盖内置）。
///
/// 参数:
/// - `custom_path`: 可选自定义 JSON 文件路径（缺省时读取默认配置路径）
///
/// 返回:
/// - 合并排序后的 `WorkerRolePreset` 列表
pub fn load_role_presets(custom_path: Option<&Path>) -> Vec<WorkerRolePreset> {
    let mut presets = builtin_role_presets();
    let owned_default = if custom_path.is_none() {
        crate::paths::worker_roles_path()
    } else {
        None
    };
    let path = custom_path.or(owned_default.as_deref());
    let Some(file_path) = path else {
        return presets;
    };
    let Ok(raw) = std::fs::read_to_string(file_path) else {
        return presets;
    };
    let Ok(custom) = serde_json::from_str::<Vec<WorkerRolePreset>>(&raw) else {
        return presets;
    };
    for item in custom {
        let key = item.name.trim();
        if key.is_empty() {
            continue;
        }
        if let Some(existing) = presets
            .iter_mut()
            .find(|p| p.name.eq_ignore_ascii_case(key))
        {
            *existing = item;
        } else {
            presets.push(item);
        }
    }
    presets
}

/// 按名称查找指定角色模板（不区分大小写）。
///
/// 参数:
/// - `name`: 角色模板名
/// - `custom_path`: 可选自定义 JSON 路径
///
/// 返回:
/// - 找到返回 `Ok(WorkerRolePreset)`，未找到返回带可用角色清单的 `Err`
pub fn resolve_role_preset(
    name: &str,
    custom_path: Option<&Path>,
) -> Result<WorkerRolePreset, String> {
    let presets = load_role_presets(custom_path);
    let needle = name.trim();
    if let Some(found) = presets
        .iter()
        .find(|p| p.name.eq_ignore_ascii_case(needle))
    {
        return Ok(found.clone());
    }
    let names: Vec<&str> = presets.iter().map(|p| p.name.as_str()).collect();
    Err(format!(
        "未找到 Worker 角色模板 '{needle}'，可用角色: {}",
        names.join(", ")
    ))
}

/// 将角色模板的 `system_prompt` 前置拼接到用户任务指令前。
///
/// 参数:
/// - `system_prompt`: 角色模板系统提示
/// - `user_prompt`: 用户任务正文
///
/// 返回:
/// - 合并后的任务正文
pub fn apply_role_prompt(
    system_prompt: Option<&str>,
    user_prompt: Option<String>,
) -> Option<String> {
    let sys = system_prompt.map(str::trim).filter(|s| !s.is_empty());
    match (sys, user_prompt) {
        (Some(prefix), Some(body)) if !body.trim().is_empty() => {
            Some(format!("[Role Instruction]\n{prefix}\n\n[Task]\n{body}"))
        }
        (Some(prefix), None) => Some(format!("[Role Instruction]\n{prefix}")),
        (_, other) => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_builtin_and_custom_role_override() {
        let dir = std::env::temp_dir().join(format!(
            "agy_tui_roles_test_{}_{}",
            std::process::id(),
            rand::random::<u32>()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let file = dir.join("worker-roles.json");
        std::fs::write(
            &file,
            r#"[{"name":"reviewer","description":"custom codex reviewer","acp":"codex","permission":"readonly","oneshot":true,"worktree":false}]"#,
        )
        .unwrap();

        let rev = resolve_role_preset("reviewer", Some(&file)).unwrap();
        assert!(rev.oneshot);
        assert_eq!(rev.acp.as_deref(), Some("codex"));
        assert_eq!(rev.permission, Some(WorkerPermissionPolicy::Readonly));

        let coder = resolve_role_preset("coder", Some(&file)).unwrap();
        assert!(coder.worktree);
        assert!(resolve_role_preset("nonexistent", Some(&file)).is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
