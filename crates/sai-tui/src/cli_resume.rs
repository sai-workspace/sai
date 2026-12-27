//! 【命令行】【会话恢复】查询本地历史、定位启动会话并在退出备用屏后生成恢复命令。

use std::io::{self, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use serde_json::json;

use crate::app::App;
use crate::cli_args::Cli;
use crate::i18n::t;
use crate::kernel::BuiltinLaunchConfig;
use crate::kernel::session::{SessionTree, jsonl_store::JsonlSessionStore};
use crate::paths;
use crate::sanitize::sanitize_inline;

/// 【命令行】【会话目录】根据 launch 选择实际存储，隔离测试和自定义目录。
fn store(launch: &BuiltinLaunchConfig) -> JsonlSessionStore {
    JsonlSessionStore::new(
        launch
            .sessions_dir
            .clone()
            .unwrap_or_else(paths::kernel_sessions_dir),
    )
}

/// 【命令行】【工作目录】将用户输入 path 解析成可供终端与后端共同使用的绝对目录名。
pub fn directory(path: &Path) -> Result<String> {
    let dir = paths::canonicalize_clean(path)
        .with_context(|| format!("无法打开工作目录 {}", path.display()))?;
    ensure!(dir.is_dir(), "工作目录不是目录 {}", dir.display());
    dir.into_os_string()
        .into_string()
        .map_err(|_| anyhow::anyhow!("工作目录必须是有效的 UTF-8 路径"))
}

/// 【命令行】【历史查询】按 cwd 过滤可恢复的会话，按 json 选择输出格式并返回写入结果。
pub fn list(cwd: Option<PathBuf>, json: bool) -> Result<()> {
    let cwd = cwd.as_deref().map(directory).transpose()?;
    let rows = store(&BuiltinLaunchConfig::default()).list(cwd.as_deref());
    let mut out = io::stdout().lock();
    if json {
        let data: Vec<_> = rows
            .iter()
            .map(|row| {
                json!({
                    "id": row.session_id,
                    "cwd": row.cwd,
                    "title": row.title,
                    "updated_at": row.updated_at,
                    "parent_session_id": row.parent_session_id,
                })
            })
            .collect();
        writeln!(out, "{}", serde_json::to_string(&data)?)?;
    } else if rows.is_empty() {
        writeln!(out, "暂无可恢复的内置会话。")?;
    } else {
        writeln!(
            out,
            "使用 sai --resume <ID> --builtin 恢复会话，支持唯一前缀。"
        )?;
        for row in rows {
            writeln!(
                out,
                "{}  {}  {}  {}",
                sanitize_inline(&row.session_id),
                row.updated_at,
                sanitize_inline(&row.cwd),
                sanitize_inline(&row.title)
            )?;
        }
    }
    Ok(())
}

/// 【命令行】【解析会话】按 cli 与 launch 定位指定或最近的主会话，回填完整 ID 和 cwd，返回历史树。
pub fn resolve(
    cli: &mut Cli,
    launch: &BuiltinLaunchConfig,
    cwd: &mut String,
) -> Result<Option<SessionTree>> {
    let store = store(launch);
    // 1. 【命令行】【最近会话】只在当前项目中选择，排除独立 Worker 产生的子会话
    let tree = if cli.continue_last {
        store.latest_main(cwd).with_context(|| {
            format!("目录 {cwd} 没有可继续的主会话，请用 `sai sessions` 查看其他目录")
        })?
    } else if let Some(id) = &cli.resume {
        store.load(id, Some(cwd))?.1
    } else {
        return Ok(None);
    };
    // 2. 【命令行】【对齐工作区】内核按历史中的目录恢复，终端补全、指令文件和 Git 查询应使用相同目录
    if !tree.header.cwd.is_empty() {
        *cwd = directory(Path::new(&tree.header.cwd))?;
    }
    cli.resume = Some(tree.header.id.clone());
    Ok(Some(tree))
}

/// 【命令行】【退出提示】核对 app 当前前台会话可以恢复，返回可复制的命令或空值。
pub fn hint(app: &App) -> Option<String> {
    // 1. 【终端退出】【跳过空白会话】没有内容时无需遍历磁盘历史
    if app.active_backend_id != 0
        || app.active_worker.is_some()
        || app.connecting
        || app.pending_resume.is_some()
        || (app.transcript.entries.is_empty()
            && app.current_goal.is_none()
            && app.transcript.title.is_none())
    {
        return None;
    }
    let id = app.transcript.session_id.as_deref()?;
    if !paths::is_safe_session_id(id) || id.starts_with('-') {
        return None;
    }
    // 2. 【终端退出】【核实来源】内置会话核对磁盘，外部会话只采信该后端实际列出的 ID
    let backend = if app.primary_host.is_builtin {
        let launch = &app.primary_host.builtin_launch;
        if launch.ephemeral {
            return None;
        }
        let (_, tree) = store(launch).load(id, Some(&app.cwd)).ok()?;
        if tree.header.id != id || !tree.has_substantive_content() {
            return None;
        }
        "--builtin".to_owned()
    } else {
        if !app.recent_sessions.iter().any(|s| s.session_id == id) {
            return None;
        }
        format!("--acp {}", app.resume_backend_alias()?)
    };
    let label = t(app.tool_labels, "恢复会话", "Resume session");
    Some(format!("{label}  sai --resume {id} {backend}"))
}
