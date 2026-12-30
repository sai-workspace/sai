//! 【Worker 编排】【CLI 子命令】供运行在 `agy-tui` 内部的 Agent 通过命令行调用：
//! `agy-tui worker spawn / attach / detach / send / wait / backends / merge / list / status / cancel / close`。

use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;

use super::backends::WorkerCapabilitiesSnapshot;
use super::{
    ENV_CALLER_SESSION, ENV_CTL_ADDR, ENV_CTL_TOKEN, ENV_WORKER_DEPTH, WorkerPermissionPolicy,
    WorkerRpcEnvelope, WorkerRpcRequest, WorkerRpcResponse, WorkerSummary,
};

/// `agy-tui worker` 顶层子命令参数。
#[derive(Args, Debug)]
pub struct WorkerCliArgs {
    /// 通过共享服务控制指定父会话的子任务，使用完整会话 ID
    #[arg(long, value_name = "SESSION_ID")]
    pub session: Option<String>,
    #[command(subcommand)]
    pub action: WorkerSubcommand,
}

#[derive(Subcommand, Debug)]
pub enum WorkerSubcommand {
    /// 在指定目录创建一个 Worker 并行会话，可选指派角色模板、分组、工作区隔离与超时护栏
    Spawn {
        /// Worker 工作目录（默认当前目录）
        #[arg(long)]
        cwd: Option<PathBuf>,
        /// 指定 ACP 协议别名（agy / codex / claude）或完整 ACP 启动命令
        #[arg(long)]
        acp: Option<String>,
        /// 指定模型 ID 或名称关键词（在目标 ACP 支持的模型中匹配）
        #[arg(long)]
        model: Option<String>,
        /// 指定思考等级（如 low / medium / high）
        #[arg(long)]
        effort: Option<String>,
        /// 指定会话模式 ID（如 code / plan / ask）
        #[arg(long)]
        mode: Option<String>,
        /// Worker 可读名称（不传时自动编号 worker-1 / worker-2 ...）
        #[arg(long)]
        name: Option<String>,
        /// 声明式角色模板名（内置 researcher / coder / reviewer / qa，或自定义 worker-roles.json）
        #[arg(long)]
        role: Option<String>,
        /// 批次分组名称（同组 Worker 完成后合批回调或供 `worker wait --group` 聚合等待）
        #[arg(long)]
        group: Option<String>,
        /// 初始任务指令（与 --prompt-file 二选一）
        #[arg(long, conflicts_with = "prompt_file")]
        prompt: Option<String>,
        /// 从文件读取初始任务指令（适合长上下文任务单）
        #[arg(long = "prompt-file", conflicts_with = "prompt")]
        prompt_file: Option<PathBuf>,
        /// 权限审批策略：ask（默认人工审批）/ readonly（只读放行）/ auto（自动放行）/ deny（自动拒绝）
        #[arg(long, value_enum)]
        permission: Option<WorkerPermissionPolicy>,
        /// 快捷开启只读权限策略（等价于 `--permission readonly`）
        #[arg(long)]
        readonly: bool,
        /// 写入目录白名单（越界写操作自动拦截）
        #[arg(long)]
        scope: Option<PathBuf>,
        /// 单轮硬超时秒数（超时自动中断并汇报 exit_reason=timeout）
        #[arg(long)]
        timeout: Option<u64>,
        /// 自动创建独立 Git Worktree 分支隔离代码修改，关闭时自动清理
        #[arg(long)]
        worktree: bool,
        /// 首轮任务完成并回传创建者后自动终止 Worker 进程（侧栏保留只读记录）
        #[arg(long)]
        oneshot: bool,
        /// 阻塞等待首轮 Turn 结束并直接打印最后一条正文（不重复推送给创建者）
        #[arg(long)]
        wait: bool,
        /// 显式指定创建者会话 ID（通常由宿主自动识别，无需手动填写）
        #[arg(long)]
        parent: Option<String>,
        /// 以 JSON 格式输出结构化结果
        #[arg(long)]
        json: bool,
    },
    /// 向已存活的 Worker 发送下一轮指令（复用其完整对话上下文）
    Send {
        /// Worker ID（如 w-1）或名称
        target: String,
        /// 位置参数形式的消息文本
        #[arg(value_name = "PROMPT")]
        prompt_pos: Option<String>,
        /// 选项形式的消息文本
        #[arg(long, conflicts_with = "prompt_file")]
        prompt: Option<String>,
        /// 从文件读取消息文本
        #[arg(long = "prompt-file", conflicts_with = "prompt")]
        prompt_file: Option<PathBuf>,
        /// 覆盖本轮硬超时秒数
        #[arg(long)]
        timeout: Option<u64>,
        /// 阻塞等待本轮 Turn 结束并直接打印最后一条正文
        #[arg(long)]
        wait: bool,
        /// 以 JSON 格式输出结构化结果
        #[arg(long)]
        json: bool,
    },
    /// Fan-in 聚合等待：阻塞等待多个指定 Worker 或整个分组全部完成后合并返回（同时抑制重复回调）
    Wait {
        /// 要等待的一个或多个 Worker ID / 名称
        targets: Vec<String>,
        /// 按批次分组名称等待整组 Worker
        #[arg(long)]
        group: Option<String>,
        /// 屏障等待超时秒数（到达超时后立即返回当前已完成与未完成状态）
        #[arg(long)]
        timeout: Option<u64>,
        /// 以 JSON 格式输出结构化汇总
        #[arg(long)]
        json: bool,
    },
    /// 自省本机可用的 ACP 后端、并发配额上限与内置/自定义角色预设
    Backends {
        /// 以 JSON 格式输出能力快照
        #[arg(long)]
        json: bool,
    },
    /// 将隔离 Worktree Worker 的代码变更安全合并回源仓库
    Merge {
        /// Worker ID 或名称
        target: String,
        /// 以 `--squash` 方式合入源仓库暂存区（不自动创建合并提交）
        #[arg(long)]
        squash: bool,
        /// 合并完成后保留 worktree 与 Worker（默认合并后自动清理关闭）
        #[arg(long)]
        keep: bool,
        /// 以 JSON 格式输出
        #[arg(long)]
        json: bool,
    },
    /// 列出当前 `agy-tui` 中所有 Worker 的状态、协议、模型、分组与工作区
    List {
        /// 以 JSON 格式输出
        #[arg(long)]
        json: bool,
    },
    /// 查询单个 Worker 的详细状态、统计指标及最后一条助手正文
    Status {
        /// Worker ID 或名称
        target: String,
        /// 在输出中包含最后一条助手正文（并标记已消费，避免异步回调重复推送）
        #[arg(long)]
        last: bool,
        /// 以 JSON 格式输出
        #[arg(long)]
        json: bool,
    },
    /// 中断指定 Worker 当前正在运行的 Turn
    Cancel {
        /// Worker ID 或名称
        target: String,
        /// 以 JSON 格式输出
        #[arg(long)]
        json: bool,
    },
    /// 关闭并回收指定 Worker（或使用 --all 关闭全部 Worker，同时清理关联 Worktree）
    Close {
        /// Worker ID 或名称（未指定 --all 时必填）
        target: Option<String>,
        /// 关闭全部 Worker
        #[arg(long)]
        all: bool,
        /// 以 JSON 格式输出
        #[arg(long)]
        json: bool,
    },
    /// 将内存中已打开的普通会话纳管为指定父会话的 Worker（保留全部历史上下文与后端连接）
    Attach {
        /// 目标普通会话 ID（支持唯一前缀匹配）
        session_id: String,
        /// 显式指定归属父会话 ID 或父 Worker（默认使用当前调用者会话）
        #[arg(long)]
        parent: Option<String>,
        /// Worker 可读名称（不传时沿用会话标题或自动编号）
        #[arg(long)]
        name: Option<String>,
        /// 可选角色预设名（用于继承分组提示词、只读策略与超时护栏）
        #[arg(long)]
        role: Option<String>,
        /// 批次分组名称（支持同组合批回传与 `worker wait --group`）
        #[arg(long)]
        group: Option<String>,
        /// 纳管后立即追加派发的任务指令（与 --prompt-file 二选一）
        #[arg(long, conflicts_with = "prompt_file")]
        prompt: Option<String>,
        /// 从文件读取纳管后的任务指令
        #[arg(long = "prompt-file", conflicts_with = "prompt")]
        prompt_file: Option<PathBuf>,
        /// 权限审批策略：ask（默认）/ readonly / deny（CLI 纳管禁止静默启用 auto）
        #[arg(long, value_enum)]
        permission: Option<WorkerPermissionPolicy>,
        /// 快捷开启只读权限策略（等价于 `--permission readonly`）
        #[arg(long)]
        readonly: bool,
        /// 写入目录白名单（越界写操作自动拦截）
        #[arg(long)]
        scope: Option<PathBuf>,
        /// 单轮硬超时秒数
        #[arg(long)]
        timeout: Option<u64>,
        /// 首轮完成后自动关闭 Worker
        #[arg(long)]
        oneshot: bool,
        /// 阻塞等待当前或新派发 Turn 结束并直接返回正文
        #[arg(long)]
        wait: bool,
        /// 以 JSON 格式输出结构化结果
        #[arg(long)]
        json: bool,
    },
    /// 将指定 Worker 脱离父子编排关系并转为独立普通会话（保留上下文、后端进程与 worktree）
    Detach {
        /// Worker ID（如 w-1）或名称
        target: String,
        /// 以 JSON 格式输出结构化结果
        #[arg(long)]
        json: bool,
    },
}

/// 【Worker 编排】【执行 CLI 子命令】连接当前宿主 `agy-tui` 控制端口发送请求并输出结果。
///
/// 参数:
/// - `args`: 解析后的 `WorkerCliArgs`
///
/// 返回:
/// - 成功返回 `Ok(())`，连接或业务失败返回带清晰原因的 `Err`
pub async fn run_cli(args: WorkerCliArgs) -> Result<()> {
    let addr = std::env::var(ENV_CTL_ADDR)
        .ok()
        .filter(|s| !s.trim().is_empty())
        .with_context(|| {
            format!(
                "未检测到环境变量 {ENV_CTL_ADDR}：请仅在运行中的 agy-tui 会话内调用 `agy-tui worker` 子命令"
            )
        })?;
    let token = std::env::var(ENV_CTL_TOKEN)
        .ok()
        .filter(|s| !s.trim().is_empty())
        .with_context(|| format!("未检测到环境变量 {ENV_CTL_TOKEN}，无法鉴权"))?;
    let env_parent = std::env::var(ENV_CALLER_SESSION)
        .ok()
        .filter(|s| !s.trim().is_empty());
    let env_depth = std::env::var(ENV_WORKER_DEPTH)
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .unwrap_or(0);

    let (req, as_json) = build_request(args, env_parent, env_depth)?;
    let resp = send_rpc(&addr, &token, req).await?;
    render_response(resp, as_json)
}

/// 【子任务命令】【构建请求】传入命令行参数、父会话和派发深度，返回请求与 JSON 输出标志。
pub fn build_request(
    args: WorkerCliArgs,
    env_parent: Option<String>,
    env_depth: usize,
) -> Result<(WorkerRpcRequest, bool)> {
    let (req, as_json) = match args.action {
        WorkerSubcommand::Spawn {
            cwd,
            acp,
            model,
            effort,
            mode,
            name,
            role,
            group,
            prompt,
            prompt_file,
            permission,
            readonly,
            scope,
            timeout,
            worktree,
            oneshot,
            wait,
            parent,
            json,
        } => {
            let resolved_cwd = resolve_cli_cwd(cwd)?;
            let resolved_scope = match scope {
                Some(p) => Some(resolve_cli_scope(p)?),
                None => None,
            };
            let prompt_text = read_optional_prompt(prompt, prompt_file)?;
            if wait && prompt_text.as_deref().is_none_or(|p| p.trim().is_empty()) && role.is_none()
            {
                bail!("使用 --wait 时必须通过 --prompt 或 --prompt-file 提供初始任务");
            }
            (
                WorkerRpcRequest::Spawn {
                    cwd: resolved_cwd,
                    acp,
                    model,
                    effort,
                    mode,
                    name,
                    role,
                    group,
                    prompt: prompt_text,
                    permission,
                    readonly,
                    scope: resolved_scope,
                    timeout_secs: timeout,
                    worktree,
                    oneshot,
                    wait,
                    parent_session_id: parent.or(env_parent),
                    depth: env_depth,
                },
                json,
            )
        }
        WorkerSubcommand::Send {
            target,
            prompt_pos,
            prompt,
            prompt_file,
            timeout,
            wait,
            json,
        } => {
            let text = read_optional_prompt(prompt.or(prompt_pos), prompt_file)?
                .filter(|s| !s.trim().is_empty())
                .context(
                    "请提供要发送给 Worker 的消息内容（位置参数、--prompt 或 --prompt-file）",
                )?;
            (
                WorkerRpcRequest::Send {
                    target,
                    prompt: text,
                    timeout_secs: timeout,
                    wait,
                },
                json,
            )
        }
        WorkerSubcommand::Wait {
            targets,
            group,
            timeout,
            json,
        } => {
            if targets.is_empty() && group.as_deref().is_none_or(|g| g.trim().is_empty()) {
                bail!("请指定至少一个 Worker ID/名称，或通过 --group <NAME> 指定等待分组");
            }
            (
                WorkerRpcRequest::Wait {
                    targets,
                    group,
                    timeout_secs: timeout,
                },
                json,
            )
        }
        WorkerSubcommand::Backends { json } => (WorkerRpcRequest::Backends, json),
        WorkerSubcommand::Merge {
            target,
            squash,
            keep,
            json,
        } => (
            WorkerRpcRequest::Merge {
                target,
                squash,
                keep,
            },
            json,
        ),
        WorkerSubcommand::List { json } => (WorkerRpcRequest::List, json),
        WorkerSubcommand::Status { target, last, json } => (
            WorkerRpcRequest::Status {
                target,
                include_last: last,
            },
            json,
        ),
        WorkerSubcommand::Cancel { target, json } => (WorkerRpcRequest::Cancel { target }, json),
        WorkerSubcommand::Close { target, all, json } => {
            if !all && target.is_none() {
                bail!("请指定要关闭的 Worker ID/名称，或传入 --all");
            }
            (WorkerRpcRequest::Close { target, all }, json)
        }
        WorkerSubcommand::Attach {
            session_id,
            parent,
            name,
            role,
            group,
            prompt,
            prompt_file,
            permission,
            readonly,
            scope,
            timeout,
            oneshot,
            wait,
            json,
        } => {
            let resolved_scope = match scope {
                Some(p) => Some(resolve_cli_scope(p)?),
                None => None,
            };
            let prompt_text = read_optional_prompt(prompt, prompt_file)?;
            (
                WorkerRpcRequest::Attach {
                    session_id,
                    parent_session_id: parent.or(env_parent),
                    name,
                    role,
                    group,
                    prompt: prompt_text,
                    permission,
                    readonly,
                    scope: resolved_scope,
                    timeout_secs: timeout,
                    oneshot,
                    wait,
                    depth: env_depth,
                },
                json,
            )
        }
        WorkerSubcommand::Detach { target, json } => (
            WorkerRpcRequest::Detach {
                target: Some(target),
            },
            json,
        ),
    };
    Ok((req, as_json))
}

fn resolve_cli_cwd(cwd: Option<PathBuf>) -> Result<String> {
    let path = match cwd {
        Some(p) if p.is_absolute() => p,
        Some(p) => std::env::current_dir()
            .context("无法读取当前工作目录")?
            .join(p),
        None => std::env::current_dir().context("无法读取当前工作目录")?,
    };
    let canonical = std::fs::canonicalize(&path).unwrap_or(path);
    if !canonical.is_dir() {
        bail!("指定目录不存在或不是文件夹: {}", canonical.display());
    }
    Ok(canonical.to_string_lossy().into_owned())
}

fn resolve_cli_scope(scope: PathBuf) -> Result<String> {
    let path = if scope.is_absolute() {
        scope
    } else {
        std::env::current_dir()
            .context("无法读取当前工作目录")?
            .join(scope)
    };
    let canonical = std::fs::canonicalize(&path).unwrap_or(path);
    Ok(canonical.to_string_lossy().into_owned())
}

fn read_optional_prompt(prompt: Option<String>, file: Option<PathBuf>) -> Result<Option<String>> {
    if let Some(p) = file {
        let content = std::fs::read_to_string(&p)
            .with_context(|| format!("读取任务文件失败: {}", p.display()))?;
        return Ok(Some(content));
    }
    Ok(prompt)
}

async fn send_rpc(addr: &str, token: &str, request: WorkerRpcRequest) -> Result<WorkerRpcResponse> {
    let mut stream = TcpStream::connect(addr)
        .await
        .with_context(|| format!("无法连接 agy-tui 控制服务 {addr}"))?;
    let envelope = WorkerRpcEnvelope {
        token: token.to_string(),
        request,
    };
    let mut encoded = serde_json::to_vec(&envelope)?;
    encoded.push(b'\n');
    stream.write_all(&encoded).await?;
    stream.flush().await?;

    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    let n = reader.read_line(&mut line).await?;
    if n == 0 {
        bail!("agy-tui 控制服务关闭了连接且未返回结果");
    }
    serde_json::from_str::<WorkerRpcResponse>(line.trim()).context("解析控制服务响应失败")
}

/// 【子任务命令】【显示响应】按 as_json 输出响应 resp，业务失败时返回错误。
pub fn render_response(resp: WorkerRpcResponse, as_json: bool) -> Result<()> {
    if as_json {
        println!("{}", serde_json::to_string_pretty(&resp)?);
        return match resp {
            WorkerRpcResponse::Ok { .. } | WorkerRpcResponse::Sessions { .. } => Ok(()),
            WorkerRpcResponse::Err { message } => bail!("{message}"),
        };
    }
    match resp {
        WorkerRpcResponse::Ok {
            message,
            worker,
            workers,
            reply,
            capabilities,
        } => {
            if !message.is_empty() {
                println!("{message}");
            }
            if let Some(cap) = capabilities {
                print_capabilities(&cap);
            }
            if let Some(w) = worker {
                print_worker_detail(&w);
            }
            if !workers.is_empty() {
                for w in &workers {
                    print_worker_row(w);
                }
            }
            if let Some(text) = reply {
                if !message.is_empty() {
                    println!("---");
                }
                println!("{text}");
            }
            Ok(())
        }
        WorkerRpcResponse::Sessions { message, sessions } => {
            if !message.is_empty() {
                println!("{message}");
            }
            for s in sessions {
                let state = if s.running { "running" } else { "idle" };
                println!(
                    "- {} [{}|{}|{}] {} ({})",
                    s.session_id, s.backend, state, s.source, s.title, s.cwd
                );
            }
            Ok(())
        }
        WorkerRpcResponse::Err { message } => bail!("{message}"),
    }
}

fn print_worker_row(w: &WorkerSummary) {
    let mut extras = Vec::new();
    if let Some(progress) = &w.progress {
        extras.push(format!("progress={progress}"));
    }
    if let Some(r) = &w.role {
        extras.push(format!("role={r}"));
    }
    if let Some(g) = &w.group {
        extras.push(format!("group={g}"));
    }
    if let Some(br) = &w.worktree_branch {
        extras.push(format!("branch={br}"));
    }
    if let Some(ms) = w.duration_ms {
        extras.push(format!("duration={}ms", ms));
    }
    if let Some(reason) = &w.exit_reason {
        extras.push(format!("exit={reason}"));
    }
    let suffix = if extras.is_empty() {
        String::new()
    } else {
        format!("  {}", extras.join("  "))
    };
    println!(
        "{}  [{}]  {}  acp={}  model={}  perm={}  cwd={}{suffix}",
        w.worker_id,
        w.status,
        w.name,
        w.acp,
        w.model,
        w.permission.as_str(),
        w.cwd
    );
    if let Some(last) = &w.last_reply {
        println!("  --- {} ({}) reply ---\n{last}", w.worker_id, w.name);
    }
    if let Some(art) = &w.artifact_path {
        println!("  artifact={art}");
    }
}

fn print_worker_detail(w: &WorkerSummary) {
    println!(
        "worker_id={} name={} status={} acp={} model={} permission={} cwd={}",
        w.worker_id,
        w.name,
        w.status,
        w.acp,
        w.model,
        w.permission.as_str(),
        w.cwd
    );
    let mut meta = Vec::new();
    if let Some(progress) = &w.progress {
        meta.push(format!("progress={progress}"));
    }
    if let Some(r) = &w.role {
        meta.push(format!("role={r}"));
    }
    if let Some(g) = &w.group {
        meta.push(format!("group={g}"));
    }
    if let Some(s) = &w.scope {
        meta.push(format!("scope={s}"));
    }
    if let Some(t) = w.timeout_secs {
        meta.push(format!("timeout={t}s"));
    }
    if let Some(ms) = w.duration_ms {
        meta.push(format!("duration={ms}ms"));
    }
    if w.tool_calls_count > 0 {
        meta.push(format!("tool_calls={}", w.tool_calls_count));
    }
    if let Some(reason) = &w.exit_reason {
        meta.push(format!("exit_reason={reason}"));
    }
    if !meta.is_empty() {
        println!("{}", meta.join(" "));
    }
    if let Some(br) = &w.worktree_branch {
        println!("worktree_branch={br}");
    }
    if !w.changed_files.is_empty() {
        println!("changed_files={}", w.changed_files.join(", "));
    }
    if let Some(stat) = &w.diff_stat {
        println!("--- diff_stat ---\n{stat}");
    }
    if let Some(art) = &w.artifact_path {
        println!("artifact={art}");
    }
    if let Some(last) = &w.last_reply {
        println!("--- last_reply ---\n{last}");
    }
    if let Some(err) = &w.last_error {
        println!("last_error={err}");
    }
}

fn print_capabilities(cap: &WorkerCapabilitiesSnapshot) {
    println!(
        "默认后端: {}  并发配额: {}/{}  最大嵌套深度: {}",
        cap.default_acp_cmd, cap.active_workers, cap.max_workers, cap.max_depth
    );
    println!("可用 ACP 后端:");
    for b in &cap.backends {
        let status = if b.available { "可用" } else { "未安装" };
        let def = if b.is_host_default { " [默认]" } else { "" };
        println!(
            "  - {:8} [{}]{}  cmd=`{}`  {}",
            b.alias, status, def, b.command, b.note
        );
    }
    if !cap.roles.is_empty() {
        println!("角色模板 (--role):");
        for r in &cap.roles {
            let perm = r.permission.map(|p| p.as_str()).unwrap_or("ask");
            let wt = if r.worktree { " worktree" } else { "" };
            let one = if r.oneshot { " oneshot" } else { "" };
            println!("  - {:12} perm={perm}{wt}{one}  {}", r.name, r.description);
        }
    }
}
