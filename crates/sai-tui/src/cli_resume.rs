//! 【命令行】【会话恢复】查询本地历史、定位启动会话并在退出备用屏后生成恢复命令。

use std::io::{self, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use serde_json::json;

use crate::app::App;
use crate::cli_args::Cli;
use crate::i18n::t;
use crate::kernel::BuiltinLaunchConfig;
use crate::kernel::session::jsonl_store::{JsonlSessionStore, ResumeSnapshot};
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
pub async fn list(cwd: Option<PathBuf>, json: bool) -> Result<()> {
    let cwd = cwd.as_deref().map(directory).transpose()?;
    let launch = BuiltinLaunchConfig::default();
    let rows = if sai_client::running()? {
        sai_client::Client::discover()
            .await?
            .list(&launch, cwd)
            .await?
    } else {
        store(&launch).list(cwd.as_deref())
    };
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

/// 【命令行】【定位运行中会话】按 cli 的编号或当前工作目录 cwd 查找已加载会话，命中时更新完整编号和原目录。
/// 只查询运行中的服务，精确 ID 优先，前缀在内存与历史之间也必须唯一。
pub async fn loaded(cli: &mut Cli, launch: &BuiltinLaunchConfig, cwd: &mut String) -> Result<bool> {
    if cli.no_daemon || (cli.resume.is_none() && !cli.continue_last) || !sai_client::running()? {
        return Ok(false);
    }
    let client = sai_client::Client::discover().await?;
    let live = client.status().await?.sessions;
    let selected = if let Some(query) = cli.resume.as_deref() {
        let query = query.trim();
        if let Some(exact) = live
            .iter()
            .find(|s| s.summary.session_id == query && s.summary.backend == "builtin")
        {
            Some(&exact.summary)
        } else {
            let mut candidates = live.iter().filter(|s| {
                s.summary.backend == "builtin" && s.summary.session_id.starts_with(query)
            });
            let Some(first) = candidates.next() else {
                return Ok(false);
            };
            let disk = store(launch).snapshot_if_found(query, Some(cwd))?;
            if disk.as_ref().is_some_and(|tree| tree.header().id == query) {
                return Ok(false);
            }
            ensure!(
                candidates.next().is_none()
                    && disk.is_none_or(|tree| tree.header().id == first.summary.session_id),
                "会话前缀匹配多个结果，请提供完整 ID"
            );
            Some(&first.summary)
        }
    } else {
        let rows = client.list(launch, Some(cwd.clone())).await?;
        let Some(row) = rows.into_iter().find(|row| row.parent_session_id.is_none()) else {
            return Ok(false);
        };
        live.iter()
            .find(|s| s.summary.session_id == row.session_id)
            .map(|s| &s.summary)
    };
    let Some(row) = selected else {
        return Ok(false);
    };
    ensure!(
        cli.bot.is_none()
            && cli.instruction_file.is_none()
            && cli.target.provider.is_none()
            && cli.target.model.is_none()
            && cli.thinking.is_none()
            && !cli.yolo
            && !cli.plan
            && cli.mode.is_none(),
        "接管活动会话时保留原配置，请连接后再显式修改"
    );
    *cwd = directory(Path::new(&row.cwd))?;
    cli.resume = Some(row.session_id.clone());
    Ok(true)
}
/// 【命令行】【解析会话】按 cli 和 launch 查询本地历史，命中时用历史树更新完整 ID 与 cwd。
///
/// require_local 为假时，指定 ID 未命中返回空；歧义、读取错误及无可继续的主会话始终报错。
pub fn resolve(
    cli: &mut Cli,
    launch: &BuiltinLaunchConfig,
    cwd: &mut String,
    require_local: bool,
) -> Result<Option<ResumeSnapshot>> {
    let store = store(launch);
    // 1. 【命令行】【定位历史】最近会话只在当前目录查找，显式恢复可跨目录定位
    let tree = if cli.continue_last {
        store.latest_main_snapshot(cwd).with_context(|| {
            format!("目录 {cwd} 没有可继续的主会话，请用 `sai sessions` 查看其他目录")
        })?
    } else if let Some(id) = &cli.resume {
        match store.snapshot_if_found(id, Some(cwd))? {
            Some(snapshot) => snapshot,
            None if require_local => anyhow::bail!("未找到内置会话: {}", id.trim()),
            None => return Ok(None),
        }
    } else {
        return Ok(None);
    };
    // 2. 【命令行】【对齐工作区】终端与后端使用历史目录和完整会话 ID
    if !tree.header().cwd.is_empty() {
        *cwd = directory(Path::new(&tree.header().cwd))?;
    }
    cli.resume = Some(tree.header().id.clone());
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
        if app.primary_host.shared.is_none() {
            let (_, tree) = store(launch).load(id, Some(&app.cwd)).ok()?;
            if tree.header.id != id || !tree.has_substantive_content() {
                return None;
            }
        }
        "--builtin".to_owned()
    } else {
        external_resume_args(app, id)?
    };
    let label = if cfg!(windows) && !app.primary_host.is_builtin {
        t(
            app.tool_labels,
            "恢复会话（PowerShell）",
            "Resume session (PowerShell)",
        )
    } else {
        t(app.tool_labels, "恢复会话", "Resume session")
    };
    Some(format!("{label}  sai --resume {id} {backend}"))
}

/// 【终端退出】【外部恢复参数】根据 app 列出的 id 查找历史目录，返回可复制的别名和目录参数。
fn external_resume_args(app: &App, id: &str) -> Option<String> {
    // 1. 【终端退出】【确认来源】只采信已列出的会话和已登记的后端别名
    let alias = app.resume_backend_alias()?;
    let session = app
        .recent_sessions
        .iter()
        .find(|row| row.session_id == id)?;
    let cwd = if session.cwd.is_empty() {
        &app.cwd
    } else {
        &session.cwd
    };

    // 2. 【终端退出】【校验目录】明确提供的路径无效时不打印会指向其他目录的命令
    let path = Path::new(cwd);
    if !path.is_absolute() || sanitize_inline(cwd) != *cwd {
        return None;
    }
    let cwd = directory(path).ok()?;
    if sanitize_inline(&cwd) != cwd {
        return None;
    }
    Some(format!("--acp {alias} --cwd {}", quote_cwd(&cwd)))
}

/// 【终端退出】【目录引用】将 cwd 作为单个字面参数返回，Windows 使用 PowerShell 语法。
fn quote_cwd(cwd: &str) -> String {
    let mut quoted = String::from("'");
    for ch in cwd.chars() {
        if cfg!(windows) {
            if matches!(ch, '\'' | '\u{2018}'..='\u{201b}') {
                quoted.push(ch);
            }
            quoted.push(ch);
        } else {
            match ch {
                '\'' => quoted.push_str("'\\''"),
                '\\' => quoted.push_str("'\\\\'"),
                _ => quoted.push(ch),
            }
        }
    }
    quoted.push('\'');
    quoted
}
