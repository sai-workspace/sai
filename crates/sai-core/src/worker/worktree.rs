//! 【Worker 编排】【Git Worktree 工作区隔离】为并行写代码 Worker 创建独立分支与隔离工作树，
//! 完成后提取 `git diff --stat` / 变更文件清单，支持安全归并回源仓库并在关闭时自动清理。

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};

/// 已创建的隔离 Git Worktree 句柄信息。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeHandle {
    /// 原始源仓库根目录
    pub source_repo: PathBuf,
    /// 隔离工作树目录（作为 Worker 的 `cwd`）
    pub worktree_path: PathBuf,
    /// 隔离工作树创建的专用分支名
    pub branch: String,
    /// 创建时的基准提交 SHA
    pub base_head: String,
}

/// 单个 Worktree 的变更文件与 diff 统计摘要。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorktreeDiffSummary {
    pub changed_files: Vec<String>,
    pub diff_stat: Option<String>,
}

/// 【Worker 编排】【创建隔离 Worktree】基于源目录所在 Git 仓库的当前 HEAD 创建独立分支与工作树。
///
/// 参数:
/// - `requested_cwd`: 调用方期望的工作目录（必须位于 Git 仓库内）
/// - `worker_id`: Worker 唯一短 ID（如 `w-1`）
/// - `worker_name`: Worker 名称（用于生成可读分支后缀）
///
/// 返回:
/// - 创建成功的 `WorktreeHandle`
pub fn create_worktree(
    requested_cwd: &Path,
    worker_id: &str,
    worker_name: &str,
) -> Result<WorktreeHandle> {
    create_worktree_in_root(
        requested_cwd,
        &crate::paths::worker_worktrees_dir(),
        worker_id,
        worker_name,
    )
}

/// 在指定根目录下创建隔离 Git Worktree（供生产路径与单元测试共用）。
///
/// 参数:
/// - `requested_cwd`: 源 Git 仓库目录
/// - `worktrees_root`: 存放所有工作树的父目录
/// - `worker_id`: Worker 唯一短 ID
/// - `worker_name`: Worker 可读名称
///
/// 返回:
/// - 创建成功的 `WorktreeHandle`
pub fn create_worktree_in_root(
    requested_cwd: &Path,
    worktrees_root: &Path,
    worker_id: &str,
    worker_name: &str,
) -> Result<WorktreeHandle> {
    // 1. 解析源仓库根目录与基准 HEAD 提交
    let repo_root = PathBuf::from(
        run_git(requested_cwd, &["rev-parse", "--show-toplevel"])
            .context("启用 --worktree 需要工作目录位于 Git 仓库内")?
            .trim(),
    );
    let base_head = run_git(&repo_root, &["rev-parse", "HEAD"])
        .context("无法解析当前仓库 HEAD（请确保仓库已有至少一次提交）")?
        .trim()
        .to_string();

    // 2. 生成唯一且不污染源仓库的隔离路径与分支名
    let mut hasher = DefaultHasher::new();
    repo_root.to_string_lossy().hash(&mut hasher);
    let repo_hash = format!("{:08x}", hasher.finish() & 0xffff_ffff);
    let slug = sanitize_slug(worker_name);
    let stamp = chrono::Utc::now().timestamp_millis() % 100_000;
    let branch = format!("agy-worker/{worker_id}-{slug}-{stamp}");
    let wt_dir = worktrees_root
        .join(&repo_hash)
        .join(format!("{worker_id}-{slug}-{stamp}"));
    if let Some(parent) = wt_dir.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("创建 worktree 父目录失败: {}", parent.display()))?;
    }

    // 3. 调用 git worktree add 创建独立分支工作树
    let wt_str = wt_dir.to_string_lossy().into_owned();
    run_git(
        &repo_root,
        &["worktree", "add", "-b", &branch, &wt_str, &base_head],
    )
    .with_context(|| format!("创建隔离 worktree 失败: {wt_str}"))?;

    Ok(WorktreeHandle {
        source_repo: repo_root,
        worktree_path: wt_dir,
        branch,
        base_head,
    })
}

/// 【Worker 编排】【采集变更摘要】汇总隔离工作树相对基准提交（含未暂存与未跟踪文件）的改动。
///
/// 参数:
/// - `handle`: Worktree 句柄
///
/// 返回:
/// - 包含 `changed_files` 与紧凑 `diff_stat` 的摘要
pub fn collect_git_diff_summary(handle: &WorktreeHandle) -> WorktreeDiffSummary {
    let mut files = Vec::new();
    // 1. 已提交改动 + 工作区已追踪改动（相对 base_head）
    if let Ok(out) = run_git(
        &handle.worktree_path,
        &["diff", "--name-only", &handle.base_head],
    ) {
        for line in out.lines().map(str::trim).filter(|l| !l.is_empty()) {
            if !files.iter().any(|f| f == line) {
                files.push(line.to_string());
            }
        }
    }
    // 2. 未跟踪的新建文件
    if let Ok(out) = run_git(
        &handle.worktree_path,
        &["ls-files", "--others", "--exclude-standard"],
    ) {
        for line in out.lines().map(str::trim).filter(|l| !l.is_empty()) {
            if !files.iter().any(|f| f == line) {
                files.push(line.to_string());
            }
        }
    }
    // 3. 紧凑 diff --stat 统计
    let diff_stat = run_git(
        &handle.worktree_path,
        &["diff", "--stat", &handle.base_head],
    )
    .ok()
    .map(|s| s.trim().to_string())
    .filter(|s| !s.is_empty());

    WorktreeDiffSummary {
        changed_files: files,
        diff_stat,
    }
}

/// 【Worker 编排】【合并 Worktree】将隔离工作树的未提交更改自动暂存提交后，合并回源仓库当前分支。
///
/// 参数:
/// - `handle`: Worktree 句柄
/// - `worker_name`: Worker 名称（用于自动提交信息）
/// - `squash`: 是否以 `--squash` 方式合入源仓库工作区（不产生合并提交）
///
/// 返回:
/// - 合并结果描述文本；若源仓库存在冲突或无变更则返回清晰说明
pub fn merge_worktree(handle: &WorktreeHandle, worker_name: &str, squash: bool) -> Result<String> {
    // 1. 若隔离工作树存在未提交改动，先在其独立分支上创建快照提交
    let dirty = run_git(&handle.worktree_path, &["status", "--porcelain"])?;
    if !dirty.trim().is_empty() {
        run_git(&handle.worktree_path, &["add", "-A"])?;
        let msg = format!("chore(worker): snapshot changes from {worker_name}");
        run_git(
            &handle.worktree_path,
            &[
                "-c",
                "user.name=agy-tui-worker",
                "-c",
                "user.email=worker@local",
                "commit",
                "-m",
                &msg,
            ],
        )
        .context("提交隔离 worktree 变更快照失败")?;
    }

    // 2. 检查相对 base_head 是否有实际提交可合入
    let rev_count = run_git(
        &handle.worktree_path,
        &[
            "rev-list",
            "--count",
            &format!("{}..HEAD", handle.base_head),
        ],
    )?;
    if rev_count.trim() == "0" {
        return Ok(format!(
            "分支 {} 相对基准提交无变更，无需合并",
            handle.branch
        ));
    }

    // 3. 在源仓库执行合并或 squash 合并（遇冲突立即报错并提示处理）
    let args: Vec<&str> = if squash {
        vec!["merge", "--squash", &handle.branch]
    } else {
        vec![
            "merge",
            "--no-edit",
            "-m",
            "merge(worker): integrate worktree changes",
            &handle.branch,
        ]
    };
    let output = run_git(&handle.source_repo, &args).with_context(|| {
        format!(
            "合并分支 {} 到源仓库 {} 失败（可能存在冲突，请在源仓库检查 `git status`）",
            handle.branch,
            handle.source_repo.display()
        )
    })?;
    let summary = output.trim();
    if squash {
        Ok(format!(
            "已将分支 {} 的变更 squash 暂存到源仓库（请检查 diff 后提交）{}",
            handle.branch,
            if summary.is_empty() {
                String::new()
            } else {
                format!("\n{summary}")
            }
        ))
    } else {
        Ok(format!(
            "已将分支 {} 合并到源仓库{}",
            handle.branch,
            if summary.is_empty() {
                String::new()
            } else {
                format!("\n{summary}")
            }
        ))
    }
}

/// 【Worker 编排】【清理 Worktree】强制移除隔离工作树目录并删除专用分支。
///
/// 参数:
/// - `handle`: 待清理的 Worktree 句柄
pub fn remove_worktree(handle: &WorktreeHandle) {
    let wt_str = handle.worktree_path.to_string_lossy().into_owned();
    let _ = run_git(
        &handle.source_repo,
        &["worktree", "remove", "--force", &wt_str],
    );
    let _ = std::fs::remove_dir_all(&handle.worktree_path);
    let _ = run_git(&handle.source_repo, &["branch", "-D", &handle.branch]);
}

fn run_git(cwd: &Path, args: &[&str]) -> Result<String> {
    let mut cmd = Command::new("git");
    cmd.args(args).current_dir(cwd);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let output = cmd
        .output()
        .with_context(|| format!("执行 git {} 失败", args.join(" ")))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
        let detail = if !stderr.is_empty() { stderr } else { stdout };
        bail!(
            "git {} 退出码 {:?}: {detail}",
            args.join(" "),
            output.status.code()
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn sanitize_slug(raw: &str) -> String {
    let slug: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = slug.trim_matches('-');
    if trimmed.is_empty() {
        "task".into()
    } else {
        trimmed.chars().take(24).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn creates_diffs_merges_and_cleans_worktree() {
        let root = std::env::temp_dir().join(format!(
            "agy_tui_wt_test_{}_{}",
            std::process::id(),
            rand::random::<u32>()
        ));
        let repo = root.join("repo");
        let wt_root = root.join("worktrees");
        std::fs::create_dir_all(&repo).unwrap();

        run_git(&repo, &["init"]).unwrap();
        run_git(&repo, &["config", "user.name", "tester"]).unwrap();
        run_git(&repo, &["config", "user.email", "tester@example.com"]).unwrap();
        run_git(&repo, &["config", "core.autocrlf", "false"]).unwrap();
        std::fs::write(repo.join("hello.txt"), "v1\n").unwrap();
        run_git(&repo, &["add", "."]).unwrap();
        run_git(&repo, &["commit", "-m", "init"]).unwrap();

        let handle = create_worktree_in_root(&repo, &wt_root, "w-1", "coder").unwrap();
        assert!(handle.worktree_path.is_dir());
        std::fs::write(handle.worktree_path.join("hello.txt"), "v2\n").unwrap();
        std::fs::write(handle.worktree_path.join("extra.rs"), "fn main() {}\n").unwrap();

        let diff = collect_git_diff_summary(&handle);
        assert!(diff.changed_files.iter().any(|f| f == "hello.txt"));
        assert!(diff.changed_files.iter().any(|f| f == "extra.rs"));
        assert!(diff.diff_stat.is_some());

        let merged = merge_worktree(&handle, "coder", true).unwrap();
        assert!(merged.contains("squash"));
        assert_eq!(
            std::fs::read_to_string(repo.join("hello.txt"))
                .unwrap()
                .replace("\r\n", "\n"),
            "v2\n"
        );
        assert!(repo.join("extra.rs").is_file());

        remove_worktree(&handle);
        assert!(!handle.worktree_path.exists());
        let _ = std::fs::remove_dir_all(&root);
    }
}
