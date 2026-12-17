//! 【内置内核】【记忆作用域与项目隔离目录解析】为跨会话记忆提供 `project`（项目级）与 `global`（全局级）
//! 双层隔离存储：
//! 1. 全局记忆沿用根目录 `<memories_root>/*.md`（完全向后兼容既有文件）；
//! 2. 项目记忆按 Git 仓库根目录（或规范化 `cwd`）派生稳定哈希目录 `<memories_root>/projects/<repo-key>/*.md`，
//!    不向用户代码仓库写入任何跟踪或未跟踪文件，保持工作树绝对干净。

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// 跨会话持久化记忆的作用域分类。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryScope {
    /// 仅绑定当前项目/代码仓库的架构约定、构建命令与避坑记忆
    Project,
    /// 跨所有项目通用的用户偏好、写作规范与工具习惯记忆
    #[default]
    Global,
}

impl MemoryScope {
    /// 解析字符串形式的作用域标识（支持中英文常见写法）。
    ///
    /// 参数:
    /// - `raw`: 原始作用域字符串
    ///
    /// 返回:
    /// - 命中时返回 `Some(MemoryScope)`，无法识别返回 `None`
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "project" | "proj" | "repo" | "workspace" | "local" | "项目" => Some(Self::Project),
            "global" | "user" | "shared" | "全局" => Some(Self::Global),
            _ => None,
        }
    }

    /// 返回协议规范小写英文标识（`"project"` / `"global"`）。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Project => "project",
            Self::Global => "global",
        }
    }

    /// 返回紧凑中文展示标签。
    pub const fn label_zh(self) -> &'static str {
        match self {
            Self::Project => "项目",
            Self::Global => "全局",
        }
    }

    /// 返回紧凑英文展示标签。
    pub const fn label_en(self) -> &'static str {
        match self {
            Self::Project => "Project",
            Self::Global => "Global",
        }
    }

    /// 在 `Project` 与 `Global` 之间翻转。
    pub const fn toggled(self) -> Self {
        match self {
            Self::Project => Self::Global,
            Self::Global => Self::Project,
        }
    }

    /// 构造用于会话去重与精准定位的作用域前缀键（如 `project:build-guide`）。
    pub fn scoped_key(self, name: &str) -> String {
        format!("{}:{name}", self.as_str())
    }
}

/// 单个项目记忆隔离目录的持久化元信息（写入 `<project_dir>/.project.json`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectMemoryIdentity {
    /// 稳定目录键（`<slug>-<12位md5>`）
    pub key: String,
    /// 人类可读项目展示名（通常为 Git 仓库目录名）
    pub label: String,
    /// 规范化后的项目根目录路径
    pub root_path: String,
}

/// 项目记忆目录元信息文件名（隐藏点文件，不被 `*.md` 列表扫描）。
const PROJECT_META_FILE: &str = ".project.json";

/// 【内置内核】【解析当前工作区对应的项目记忆身份与目录】向上探测 `.git` 根目录；
/// 若不在 Git 仓库内则退回规范化后的 `cwd`。仅做路径计算，不主动创建目录。
///
/// 参数:
/// - `memories_root`: 记忆存储总根目录（通常为 `~/.config/sai-agent/memories`）
/// - `cwd`: 当前工作区目录路径
///
/// 返回:
/// - 有效工作区返回 `Some((ProjectMemoryIdentity, 项目记忆目录路径))`；空路径返回 `None`
pub fn resolve_project_memory_dir(
    memories_root: &Path,
    cwd: &str,
) -> Option<(ProjectMemoryIdentity, PathBuf)> {
    let trimmed = cwd.trim();
    if trimmed.is_empty() {
        return None;
    }
    let root = detect_project_root(Path::new(trimmed));
    let canonical_str = normalize_root_for_hash(&root);
    let label = root
        .file_name()
        .and_then(|n| n.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("workspace")
        .to_string();
    let slug = sanitize_project_slug(&label);
    let digest = md5::compute(canonical_str.as_bytes());
    let hash_hex = hex::encode(digest.0);
    let short_hash = &hash_hex[..12];
    let key = format!("{slug}-{short_hash}");
    let dir = memories_root.join("projects").join(&key);

    Some((
        ProjectMemoryIdentity {
            key,
            label,
            root_path: root.to_string_lossy().into_owned(),
        },
        dir,
    ))
}

/// 仅在真正写入项目记忆时持久化 `.project.json` 元信息，方便人工辨识与管理面板展示。
///
/// 参数:
/// - `project_dir`: 目标项目记忆目录
/// - `identity`: 项目身份元数据
pub fn ensure_project_metadata(project_dir: &Path, identity: &ProjectMemoryIdentity) {
    let meta_path = project_dir.join(PROJECT_META_FILE);
    if meta_path.is_file() {
        return;
    }
    if let Ok(json) = serde_json::to_string_pretty(identity) {
        let _ = std::fs::create_dir_all(project_dir);
        let _ = std::fs::write(meta_path, json);
    }
}

/// 解析可能带有 `project:` / `global:` 前缀的记忆名，返回 `(可选作用域, 纯记忆名)`。
///
/// 参数:
/// - `raw`: 用户或工具传入的原始名称
///
/// 返回:
/// - `(Option<MemoryScope>, &str)`
pub fn split_scoped_name(raw: &str) -> (Option<MemoryScope>, &str) {
    let trimmed = raw.trim();
    if let Some((prefix, rest)) = trimmed.split_once(':')
        && let Some(scope) = MemoryScope::parse(prefix)
    {
        return (Some(scope), rest.trim());
    }
    (None, trimmed)
}

/// 向上遍历祖先目录探测 Git 仓库根（兼容 `.git` 目录与 worktree `.git` 文件）。
fn detect_project_root(start: &Path) -> PathBuf {
    let base = std::fs::canonicalize(start).unwrap_or_else(|_| start.to_path_buf());
    let mut cur = base.as_path();
    loop {
        if cur.join(".git").exists() {
            return cur.to_path_buf();
        }
        let Some(parent) = cur.parent() else {
            break;
        };
        if parent == cur {
            break;
        }
        cur = parent;
    }
    base
}

/// 将路径规范化为跨平台稳定哈希输入（统一斜杠、去末尾分隔符、Windows 下小写归一化）。
fn normalize_root_for_hash(path: &Path) -> String {
    let s = path.to_string_lossy().replace('\\', "/");
    let stripped = s.trim_end_matches('/');
    if cfg!(windows) {
        stripped.to_ascii_lowercase()
    } else {
        stripped.to_string()
    }
}

/// 生成安全可读的目录名前缀（最多 24 个小写 ASCII 字母数字与连字符）。
fn sanitize_project_slug(label: &str) -> String {
    let mut out = String::new();
    for ch in label.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        } else if matches!(ch, '-' | '_' | ' ' | '.') && !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
        if out.len() >= 24 {
            break;
        }
    }
    let trimmed = out.trim_matches('-');
    if trimmed.is_empty() {
        "proj".to_string()
    } else {
        trimmed.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_git_root_for_nested_subdirectories_consistently() {
        let root = std::env::temp_dir().join(format!(
            "sai-mem-scope-test-{}-{}",
            std::process::id(),
            rand::random::<u32>()
        ));
        let sub = root.join("crates").join("app");
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::create_dir_all(&sub).unwrap();

        let mem_root = root.join("_memories");
        let (id_root, dir_root) =
            resolve_project_memory_dir(&mem_root, &root.to_string_lossy()).unwrap();
        let (id_sub, dir_sub) =
            resolve_project_memory_dir(&mem_root, &sub.to_string_lossy()).unwrap();

        assert_eq!(id_root.key, id_sub.key);
        assert_eq!(dir_root, dir_sub);
        assert_eq!(
            split_scoped_name("project:build-guide"),
            (Some(MemoryScope::Project), "build-guide")
        );
        assert_eq!(
            split_scoped_name("global:style"),
            (Some(MemoryScope::Global), "style")
        );
        assert_eq!(split_scoped_name("plain-note"), (None, "plain-note"));

        let _ = std::fs::remove_dir_all(&root);
    }
}
