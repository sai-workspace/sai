//! 【内置内核】【写类工具路径安全守卫】统一校验 `write`、`edit`、`apply_patch` 的目标文件路径，
//! 逐段解析 `..` 与符号链接，工作区外仅允许本次调用已授权的具体目标。

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

/// 符号链接递归展开最大跳数（防止循环符号链接导致死循环）。
const MAX_SYMLINK_HOPS: usize = 16;

/// 【路径守卫】【校验工作区写路径】将模型传入的目标路径解析为规范绝对路径，并严格限定在 `cwd` 工作区内。
///
/// 规则：
/// - 拒绝空路径、含 NUL 字节路径以及指向工作区根目录本身的路径；
/// - 逐段解析 `.` / `..` 与已存在目录/符号链接（包括悬空符号链接），防止 `../` 穿越、`link/..` 绕过与越界绝对路径写入；
/// - 工作区内部不存在的新建父目录允许通过，返回规范化绝对路径供后续锁表与落盘使用。
///
/// 参数:
/// - `cwd`: 当前会话工作区根目录
/// - `raw`: 模型传入的文件路径文本（支持相对路径、工作区内绝对路径及 `@` 前缀）
///
/// 返回:
/// - 校验通过时返回位于工作区内的规范绝对 `PathBuf`，越界或非法时返回可读错误原因
pub fn resolve_safe_write_path(cwd: &Path, raw: &str) -> Result<PathBuf, String> {
    WriteScope::default().resolve(cwd, raw)
}

/// 【文件工具】【写入范围】默认仅限工作区，预检时将每个原始路径绑定到具体目标。
#[derive(Clone, Default)]
pub struct WriteScope {
    targets: BTreeMap<String, PathBuf>,
    external: Vec<PathBuf>,
}

impl WriteScope {
    /// 【文件工具】【预检路径】按工作目录 cwd 解析本次调用的 paths，返回待审批的目标快照。
    pub(crate) fn inspect(cwd: &Path, paths: Vec<String>) -> Result<Self, String> {
        let mut scope = Self::default();
        for raw in paths {
            let (root, target) = resolve_target(cwd, &raw)?;
            if !target.starts_with(&root) {
                scope.external.push(target.clone());
            }
            scope.targets.insert(raw, target);
        }
        scope.external.sort();
        scope.external.dedup();
        Ok(scope)
    }

    /// 【文件工具】【审批目标】返回本次调用涉及的全部工作区外文件。
    pub(crate) fn external(&self) -> &[PathBuf] {
        &self.external
    }

    /// 【文件工具】【复核写入】在 cwd 下重新解析 raw，返回与审批一致的目标或拒绝原因。
    pub(crate) fn resolve(&self, cwd: &Path, raw: &str) -> Result<PathBuf, String> {
        let (root, target) = resolve_target(cwd, raw)?;
        if !self.targets.is_empty() {
            if self.targets.get(raw) != Some(&target) {
                return Err(format!("路径 `{raw}` 与预检目标不一致，请重新发起操作"));
            }
        } else if !target.starts_with(&root) {
            return Err(format!(
                "拒绝写入工作区之外的路径 `{raw}`（解析结果 `{}` 超出工作区 `{}`）",
                target.display(),
                root.display()
            ));
        }
        Ok(target)
    }
}

/// 【文件工具】【解析目标】接收工作目录 cwd 和原始路径 raw，返回规范工作目录与真实文件路径。
fn resolve_target(cwd: &Path, raw: &str) -> Result<(PathBuf, PathBuf), String> {
    let trimmed = raw.trim().trim_start_matches('@');
    if trimmed.is_empty() {
        return Err("路径不能为空".into());
    }
    if trimmed.contains('\0') {
        return Err("路径包含非法空字符".into());
    }

    // 1. 计算工作区根目录的规范基准路径（兼容工作区上层含符号链接如 /var -> /private/var）
    let canon_root = canonicalize_with_lexical_tail(cwd);

    // 2. 展开 `~` 并拼装待检原始路径，随后逐段解析 `..` 与符号链接目标
    let raw_expanded = expand_tilde_path(trimmed);
    let candidate = if raw_expanded.is_absolute() {
        raw_expanded
    } else {
        canon_root.join(&raw_expanded)
    };
    let resolved = resolve_components_following_symlinks(&candidate, 0)?;

    // 3. 工作区内的链接不能隐式取得外部写权限，外部目标必须显式指定
    if !resolved.starts_with(&canon_root) && normalize_lexical(&candidate).starts_with(&canon_root)
    {
        return Err(format!(
            "路径 `{raw}` 通过符号链接指向工作区外，请明确指定目标文件"
        ));
    }
    if resolved == canon_root {
        return Err(format!(
            "目标路径 `{raw}` 指向工作区根目录本身，无法作为文件写入"
        ));
    }
    if resolved.file_name().is_none() || resolved.is_dir() {
        return Err(format!("目标路径 `{raw}` 不是文件路径"));
    }
    Ok((canon_root, resolved))
}

/// 展开 `~` / `~/` 前缀为主目录路径（与 `resolve_tool_path` 保持一致）。
fn expand_tilde_path(trimmed: &str) -> PathBuf {
    if let Some(rest) = trimmed
        .strip_prefix("~/")
        .or_else(|| trimmed.strip_prefix("~\\"))
        && let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))
    {
        return PathBuf::from(home).join(rest);
    }
    if trimmed == "~"
        && let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))
    {
        return PathBuf::from(home);
    }
    PathBuf::from(trimmed)
}

/// 逐段解析路径分量：遇到已存在路径或符号链接（含悬空符号链接）即展开真实目标，再处理后续 `..`。
fn resolve_components_following_symlinks(path: &Path, depth: usize) -> Result<PathBuf, String> {
    if depth > MAX_SYMLINK_HOPS {
        return Err(format!(
            "符号链接嵌套层级过深或存在循环: {}",
            path.display()
        ));
    }
    let mut cur = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(p) => cur.push(p.as_os_str()),
            Component::RootDir => cur.push(Component::RootDir.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                // 处理 `..` 前先将当前已存在前缀规范化，防止 `symlink/..` 绕过工作区边界
                if let Ok(real) = crate::paths::canonicalize_clean(&cur) {
                    cur = real;
                }
                cur.pop();
            }
            Component::Normal(seg) => {
                cur.push(seg);
                if let Ok(meta) = std::fs::symlink_metadata(&cur)
                    && meta.file_type().is_symlink()
                {
                    let link_target = std::fs::read_link(&cur)
                        .map_err(|e| format!("无法读取符号链接 `{}`: {e}", cur.display()))?;
                    let next = if link_target.is_absolute() {
                        link_target
                    } else {
                        cur.parent()
                            .unwrap_or_else(|| Path::new(""))
                            .join(link_target)
                    };
                    cur = resolve_components_following_symlinks(&next, depth + 1)?;
                }
            }
        }
    }
    Ok(canonicalize_with_lexical_tail(&cur))
}

/// 对路径最长已存在祖先执行规范化，并将其后尚未创建的子路径按词法拼接。
fn canonicalize_with_lexical_tail(path: &Path) -> PathBuf {
    let normalized = normalize_lexical(path);
    let mut probe = normalized.as_path();
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    loop {
        if let Ok(real) = crate::paths::canonicalize_clean(probe) {
            let mut out = real;
            for seg in tail.into_iter().rev() {
                out.push(seg);
            }
            return out;
        }
        match (probe.parent(), probe.file_name()) {
            (Some(parent), Some(name)) if parent != probe => {
                tail.push(name.to_os_string());
                probe = parent;
            }
            _ => return normalized,
        }
    }
}

/// 纯词法归一化路径中的 `.` 与 `..`（保留根前缀，防止向上弹出越过根）。
fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(p) => out.push(p.as_os_str()),
            Component::RootDir => out.push(Component::RootDir.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                let can_pop = matches!(out.components().next_back(), Some(Component::Normal(_)));
                if can_pop {
                    out.pop();
                } else if !out.has_root() {
                    out.push(Component::ParentDir.as_os_str());
                }
            }
            Component::Normal(seg) => out.push(seg),
        }
    }
    out
}
