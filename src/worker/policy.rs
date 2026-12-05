//! 【Worker 编排】【权限分级与路径护栏】提供 `readonly` 自动放行只读工具的策略判定，
//! 以及 `--scope <DIR>` 写入目录白名单越界拦截，兼顾无人值守效率与安全底线。

use std::path::{Component, Path, PathBuf};

use serde_json::Value;

use crate::acp::PermissionRequest;

use super::WorkerPermissionPolicy;

/// 针对单次权限请求的最终裁决结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PermissionDecision {
    /// 自动放行，返回建议选用的 `option_id`
    Allow(Option<String>),
    /// 自动拒绝，附带人类可读的拦截原因
    Deny(String),
    /// 交由用户在侧栏人工审批
    Ask,
}

/// 【Worker 编排】【评估权限请求】结合策略档位与写入范围白名单，计算本次权限请求的裁决。
///
/// 参数:
/// - `policy`: Worker 配置的权限策略（`ask` / `readonly` / `auto` / `deny`）
/// - `scope`: 可选的允许写入目录前缀（`--scope`）
/// - `worker_cwd`: Worker 当前工作目录（用于解析相对路径）
/// - `req`: ACP 后端发来的权限请求详情
///
/// 返回:
/// - `PermissionDecision::Allow` / `Deny` / `Ask`
pub fn evaluate_permission(
    policy: WorkerPermissionPolicy,
    scope: Option<&str>,
    worker_cwd: &str,
    req: &PermissionRequest,
) -> PermissionDecision {
    let readonly_op = is_readonly_permission(req);
    let mutating_op = is_mutating_permission(req);

    // 1. 优先校验 `--scope` 目录白名单：越界写操作无条件拦截（即使策略为 auto 也不放行）
    if let Some(scope_dir) = scope.map(str::trim).filter(|s| !s.is_empty())
        && mutating_op
        && let Some(outside) = find_out_of_scope_path(req, scope_dir, worker_cwd)
    {
        return PermissionDecision::Deny(format!(
            "写入目标 `{outside}` 超出允许范围 `{scope_dir}`，已自动拒绝"
        ));
    }

    // 2. 按权限策略档位裁决
    match policy {
        WorkerPermissionPolicy::Auto => PermissionDecision::Allow(pick_allow_option(req)),
        WorkerPermissionPolicy::Deny => PermissionDecision::Deny("Worker 策略为 deny".into()),
        WorkerPermissionPolicy::Readonly => {
            if readonly_op && !mutating_op {
                PermissionDecision::Allow(pick_allow_option(req))
            } else {
                PermissionDecision::Ask
            }
        }
        WorkerPermissionPolicy::Ask => PermissionDecision::Ask,
    }
}

/// 从权限选项列表中选择首个“允许/批准”项的 `option_id`。
///
/// 参数:
/// - `req`: ACP 权限请求
///
/// 返回:
/// - 匹配的 `option_id`（若选项为空则返回 `None`）
pub fn pick_allow_option(req: &PermissionRequest) -> Option<String> {
    req.options
        .iter()
        .find(|o| {
            let k = o.kind.to_ascii_lowercase();
            let n = o.name.to_ascii_lowercase();
            k.contains("allow")
                || k.contains("approve")
                || n.contains("allow")
                || n.contains("approve")
        })
        .or_else(|| req.options.first())
        .map(|o| o.option_id.clone())
}

/// 判断一次权限请求是否属于纯只读/检索类操作（不修改文件、不执行任意写入命令）。
///
/// 参数:
/// - `req`: ACP 权限请求
///
/// 返回:
/// - 确认只读返回 `true`
pub fn is_readonly_permission(req: &PermissionRequest) -> bool {
    let kind = req.kind.trim().to_ascii_lowercase();
    let title = req.title.trim().to_ascii_lowercase();
    if matches!(
        kind.as_str(),
        "read" | "search" | "fetch" | "think" | "list" | "glob" | "grep" | "inspect"
    ) {
        return true;
    }
    if matches!(
        kind.as_str(),
        "edit" | "write" | "delete" | "move" | "execute" | "shell" | "terminal"
    ) {
        return false;
    }
    let readonly_hints = [
        "read_file",
        "read ",
        "list_dir",
        "find_by_name",
        "grep",
        "search",
        "glob",
        "view_file",
        "cat ",
        "git status",
        "git diff",
        "git log",
    ];
    readonly_hints.iter().any(|h| title.contains(h))
}

/// 判断一次权限请求是否涉及文件修改或命令执行等可变副作用。
///
/// 参数:
/// - `req`: ACP 权限请求
///
/// 返回:
/// - 涉及写入/删除/执行时返回 `true`
pub fn is_mutating_permission(req: &PermissionRequest) -> bool {
    let kind = req.kind.trim().to_ascii_lowercase();
    if matches!(
        kind.as_str(),
        "edit" | "write" | "delete" | "move" | "execute" | "shell" | "terminal" | "patch"
    ) {
        return true;
    }
    let title = req.title.trim().to_ascii_lowercase();
    let write_hints = [
        "write", "edit", "delete", "remove", "replace", "patch", "apply", "mkdir", "mv ", "rm ",
    ];
    write_hints.iter().any(|h| title.contains(h))
}

/// 从 `raw_input` 提取可能涉及的目标文件路径，检查是否存在超出 `scope_dir` 的越界路径。
fn find_out_of_scope_path(
    req: &PermissionRequest,
    scope_dir: &str,
    worker_cwd: &str,
) -> Option<String> {
    let base_cwd = Path::new(worker_cwd);
    let scope_path = normalize_path(&resolve_against(base_cwd, Path::new(scope_dir)));
    let mut paths = Vec::new();
    if let Some(input) = &req.raw_input {
        collect_candidate_paths(input, &mut paths);
    }
    for raw in paths {
        let candidate = normalize_path(&resolve_against(base_cwd, Path::new(&raw)));
        if !candidate.starts_with(&scope_path) {
            return Some(raw);
        }
    }
    None
}

fn collect_candidate_paths(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::Object(map) => {
            for (k, v) in map {
                let kl = k.to_ascii_lowercase();
                let is_path_key = matches!(
                    kl.as_str(),
                    "path"
                        | "file"
                        | "file_path"
                        | "filepath"
                        | "target_file"
                        | "target_path"
                        | "absolute_path"
                        | "dest"
                        | "destination"
                ) || kl.ends_with("_path")
                    || kl.ends_with("_file");
                if is_path_key {
                    if let Some(s) = v.as_str()
                        && !s.trim().is_empty()
                    {
                        out.push(s.trim().to_string());
                    } else if let Some(arr) = v.as_array() {
                        for item in arr {
                            if let Some(s) = item.as_str()
                                && !s.trim().is_empty()
                            {
                                out.push(s.trim().to_string());
                            }
                        }
                    }
                } else {
                    collect_candidate_paths(v, out);
                }
            }
        }
        Value::Array(arr) => {
            for item in arr {
                collect_candidate_paths(item, out);
            }
        }
        _ => {}
    }
}

fn resolve_against(base: &Path, target: &Path) -> PathBuf {
    let joined = if target.is_absolute() {
        target.to_path_buf()
    } else {
        base.join(target)
    };
    std::fs::canonicalize(&joined).unwrap_or(joined)
}

fn normalize_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use crate::acp::PermissionOption;

    use super::*;

    fn sample_req(kind: &str, title: &str, raw_input: Option<Value>) -> PermissionRequest {
        PermissionRequest {
            rpc_id: json!(1),
            session_id: "s-1".into(),
            tool_call_id: "c-1".into(),
            title: title.into(),
            kind: kind.into(),
            raw_input,
            options: vec![
                PermissionOption {
                    option_id: "allow_once".into(),
                    name: "Allow once".into(),
                    kind: "allow_once".into(),
                },
                PermissionOption {
                    option_id: "reject".into(),
                    name: "Reject".into(),
                    kind: "reject_once".into(),
                },
            ],
            audit_escalation: None,
        }
    }

    #[test]
    fn readonly_allows_reads_and_asks_for_writes() {
        let read_req = sample_req("read", "read_file src/main.rs", None);
        assert_eq!(
            evaluate_permission(WorkerPermissionPolicy::Readonly, None, "/repo", &read_req),
            PermissionDecision::Allow(Some("allow_once".into()))
        );

        let edit_req = sample_req("edit", "edit_file src/main.rs", None);
        assert_eq!(
            evaluate_permission(WorkerPermissionPolicy::Readonly, None, "/repo", &edit_req),
            PermissionDecision::Ask
        );
    }

    #[test]
    fn scope_blocks_out_of_bounds_writes_even_under_auto() {
        let outside_req = sample_req(
            "write",
            "write_file",
            Some(json!({ "path": "/etc/passwd" })),
        );
        let decision = evaluate_permission(
            WorkerPermissionPolicy::Auto,
            Some("/repo/src"),
            "/repo",
            &outside_req,
        );
        assert!(matches!(decision, PermissionDecision::Deny(_)));

        let inside_req = sample_req(
            "edit",
            "edit_file",
            Some(json!({ "file_path": "src/worker/mod.rs" })),
        );
        assert_eq!(
            evaluate_permission(
                WorkerPermissionPolicy::Auto,
                Some("/repo/src"),
                "/repo",
                &inside_req,
            ),
            PermissionDecision::Allow(Some("allow_once".into()))
        );
    }
}
