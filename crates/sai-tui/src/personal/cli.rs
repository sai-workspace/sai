//! 【Personal Agent】【CLI 子命令】提供 `sai bot`、`sai inbox` 与 `sai schedule` 无头命令行管理，
//! 支持脚本调用与终端快捷运维（创建/开关/安全导入/记忆回滚/密钥管理/审批裁决/计划查看）。

use std::io::Read;
use std::path::PathBuf;

use anyhow::{Result, bail};
use chrono::Utc;
use clap::{Args, Subcommand};

use sai_core::kernel::personal::{
    BotConfig, BotPermissionMode, BotRuntimeScheduler, ChannelApproveScope, ChannelInboundAction,
    ENV_SAI_BOT_ID, ENV_SAI_WORKER_ID, ENV_SAI_WORKER_NAME, execute_bot_import,
    execute_channel_action, format_needs_you_card, plan_bot_import, short_inbox_id,
};

/// `sai bot ...` 命令行参数。
#[derive(Args, Debug)]
pub struct BotCliArgs {
    #[command(subcommand)]
    pub action: BotCliAction,
}

#[derive(Subcommand, Debug)]
pub enum BotCliAction {
    /// 列出全部已配置 Bot
    List,
    /// 启动指定常驻 Bot（自动 ensure 本机 sai daemon 并连入已配置 IM）
    Start { id: String },
    /// 停止指定常驻 Bot（保留持久化会话与记忆）
    Stop { id: String },
    /// 查看守护进程内所有 Bot 的实时在线状态、活跃 Worker 与挂起审批数
    Status,
    /// 同屏进入指定常驻 Bot 会话（与微信 / Winc / 手机共享同一长期上下文）
    Chat { id: String },
    /// Worker 在轮次未结束时向父 Bot 上报实时进展、提问或阻塞（供 agy/codex/claude 等外部 ACP Worker 调用）
    Report {
        /// 目标父 Bot ID（缺省读取环境变量 SAI_BOT_ID）
        #[arg(long)]
        bot: Option<String>,
        /// 当前 Worker ID（缺省读取环境变量 SAI_WORKER_ID）
        #[arg(long)]
        worker: Option<String>,
        /// 可选 Worker 展示名称（缺省读取环境变量 SAI_WORKER_NAME）
        #[arg(long)]
        name: Option<String>,
        /// 上报类别（progress / question / blocker / done / error，默认 progress）
        #[arg(long, default_value = "progress")]
        kind: String,
        /// 汇报正文（支持多词位置参数，或传 `-` 从标准输入读取）
        #[arg(required = true, num_args = 1..)]
        message: Vec<String>,
    },
    /// 创建新 Bot（默认允许工作区内编辑）
    Create {
        /// 唯一短标识（小写字母、数字、连字符）
        id: String,
        /// 显示名称（省略时与 id 相同）
        #[arg(long)]
        name: Option<String>,
        /// 简短用途说明
        #[arg(long, default_value = "")]
        desc: String,
    },
    /// 查看指定 Bot 详情（配置、SOUL、MEMORY 与备份数量）
    Show { id: String },
    /// 启用指定 Bot
    Enable { id: String },
    /// 停用指定 Bot
    Disable { id: String },
    /// 修改指定 Bot 权限模式（ask / allow-edits / full-access）
    Mode { id: String, mode: String },
    /// 从 OpenClaw / Hermes / Markdown 目录安全导入（自动跳过凭据并脱敏）
    Import {
        /// 源目录路径
        source: PathBuf,
        /// 目标 Bot 标识
        #[arg(long)]
        id: String,
        /// 可选显示名称
        #[arg(long)]
        name: Option<String>,
        /// 仅预览导入计划，不实际落盘
        #[arg(long)]
        dry_run: bool,
    },
    /// 一键回滚指定 Bot 的最近一次 MEMORY.md 改动
    UndoMemory { id: String },
    /// 在隔离 0600 密钥保险库中为 Bot 写入或查看密钥名（不输出明文）
    SecretSet {
        /// 作用域（Bot ID 或 `global`）
        scope: String,
        /// 环境变量或密钥名
        key: String,
        /// 密钥值
        value: String,
    },
    /// 列出密钥保险库中已登记的键名（绝不打印明文）
    SecretList {
        /// 可选过滤作用域（Bot ID 或 `global`）
        #[arg(long)]
        scope: Option<String>,
    },
    /// 删除指定 Bot 目录（不触碰工作区与密钥库）
    Delete { id: String },
}

/// `sai inbox ...` 命令行参数。
#[derive(Args, Debug)]
pub struct InboxCliArgs {
    #[command(subcommand)]
    pub action: Option<InboxCliAction>,
}

#[derive(Subcommand, Debug)]
pub enum InboxCliAction {
    /// 列出全部待处理 Needs You 条目
    List {
        /// 可选按 Bot ID 过滤
        #[arg(long)]
        bot: Option<String>,
        /// 以卡片样式展示详情
        #[arg(long)]
        cards: bool,
    },
    /// 批准一条待处理请求
    Approve {
        id: String,
        /// 授权作用域（once / session / routine）
        #[arg(long, default_value = "once")]
        scope: String,
    },
    /// 拒绝一条待处理请求
    Deny {
        id: String,
        #[arg(long)]
        reason: Option<String>,
    },
    /// 回复一条提问或阻塞提示
    Answer { id: String, text: String },
    /// 采纳一条只读巡检建议
    Accept { id: String },
    /// 忽略并关闭一条待处理条目
    Dismiss { id: String },
}

/// `sai schedule` 命令行参数。
#[derive(Args, Debug)]
pub struct ScheduleCliArgs {
    /// 仅展示已到期或需唤醒补跑的任务
    #[arg(long)]
    pub due_only: bool,
}

/// 执行 `sai bot ...` 子命令并将结果输出到标准输出。
///
/// 参数:
/// - `args`: 解析后的 CLI 参数
///
/// 返回:
/// - 执行成功返回 `Ok(())`
pub async fn run_bot_cli(args: BotCliArgs) -> Result<()> {
    match args.action {
        BotCliAction::Start { id } => {
            let client = super::daemon_ensure::ensure_daemon_running(None).await?;
            let sid = client.start_bot(&id).await?;
            println!(
                "常驻 Bot `{id}` 已上线（会话键: {sid}）。守护进程将保持在线并自动维护 IM 连接。"
            );
            return Ok(());
        }
        BotCliAction::Stop { id } => {
            let client = sai_server::ipc::attach::AttachClient::discover(None).await?;
            let stopped = client.stop_bot(&id).await?;
            if stopped {
                println!("已停止常驻 Bot `{id}`（历史会话与记忆已保留）。");
            } else {
                println!("Bot `{id}` 当前未处于在线状态。");
            }
            return Ok(());
        }
        BotCliAction::Status => {
            match sai_server::ipc::attach::AttachClient::discover(None).await {
                Ok(client) => {
                    let list = client.list_bot_runtimes().await?;
                    if list.is_empty() {
                        println!("当前未配置任何 Personal Bot。");
                    } else {
                        println!("sai daemon 在线 · Personal Bot 运行态（{}）：", list.len());
                        for b in list {
                            let state = if !b.online {
                                "离线"
                            } else if b.paused {
                                "已暂停"
                            } else {
                                "在线"
                            };
                            println!(
                                "- {} ({}) [{} | {:?}] session={} workers={} approvals={} entries={}",
                                b.bot_id,
                                b.name,
                                state,
                                b.role_mode,
                                b.session_id,
                                b.active_workers,
                                b.pending_approvals,
                                b.session_entries
                            );
                        }
                    }
                }
                Err(_) => {
                    println!(
                        "sai daemon 当前未运行。运行 `sai daemon` 或 `sai bot start <id>` 可立即上线。"
                    );
                }
            }
            return Ok(());
        }
        BotCliAction::Chat { id } => {
            return crate::attach_bot::run_bot_attach(&id, None).await;
        }
        BotCliAction::Report {
            bot,
            worker,
            name,
            kind,
            message,
        } => {
            let bot_id = bot
                .or_else(|| std::env::var(ENV_SAI_BOT_ID).ok())
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty());
            let Some(bot_id) = bot_id else {
                bail!("缺少目标 Bot ID，请通过 `--bot <id>` 或环境变量 {ENV_SAI_BOT_ID} 指定");
            };
            let worker_id = worker
                .or_else(|| std::env::var(ENV_SAI_WORKER_ID).ok())
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "external-worker".to_owned());
            let worker_name = name
                .or_else(|| std::env::var(ENV_SAI_WORKER_NAME).ok())
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty());
            let body = if message.len() == 1 && message[0] == "-" {
                let mut buf = String::new();
                std::io::stdin().read_to_string(&mut buf)?;
                buf.trim().to_owned()
            } else {
                message.join(" ").trim().to_owned()
            };
            if body.is_empty() {
                bail!("汇报正文不能为空");
            }
            let client = sai_server::ipc::attach::AttachClient::discover(None).await?;
            let reply = client
                .report_worker_to_bot(&bot_id, &worker_id, worker_name.as_deref(), &kind, &body)
                .await?;
            println!("{reply}");
            return Ok(());
        }
        _ => {}
    }
    let scheduler = BotRuntimeScheduler::default_scheduler();
    let out = execute_bot_cli(&scheduler, args)?;
    println!("{out}");
    Ok(())
}

/// 在指定调度器实例上执行 `sai bot` 命令（可复用于单测与无头脚本）。
///
/// 参数:
/// - `scheduler`: 目标调度协调器
/// - `args`: 解析后的 CLI 参数
///
/// 返回:
/// - 格式化后的输出文本
pub fn execute_bot_cli(scheduler: &BotRuntimeScheduler, args: BotCliArgs) -> Result<String> {
    match args.action {
        BotCliAction::List => {
            execute_channel_action(scheduler, ChannelInboundAction::ListBots, "cli")
        }
        BotCliAction::Start { .. }
        | BotCliAction::Stop { .. }
        | BotCliAction::Status
        | BotCliAction::Chat { .. }
        | BotCliAction::Report { .. } => {
            anyhow::bail!("该指令需通过异步守护进程客户端执行")
        }
        BotCliAction::Create { id, name, desc } => {
            let display_name = name.unwrap_or_else(|| id.clone());
            let config = BotConfig::new_workspace(&id, &display_name, &desc)?;
            let profile = scheduler.bots.create_bot(config, "", "")?;
            Ok(format!(
                "已创建 Bot `{}` ({})，默认权限模式: {:?}\n目录: {}",
                profile.config.id,
                profile.config.name,
                profile.config.permission_mode,
                profile.dir.display()
            ))
        }
        BotCliAction::Show { id } => {
            let Some(profile) = scheduler.bots.load_bot(&id)? else {
                anyhow::bail!("未找到 Bot `{id}`");
            };
            let backups = scheduler.bots.list_memory_backups(&id)?;
            Ok(format!(
                "Bot: {} ({})\n状态: {} | 权限: {:?}\n目录: {}\nLookAround: {} (每 {}h) | MemoryUpkeep: {}\n自动化任务数: {} | 记忆可回滚快照: {}\n--- SOUL.md ---\n{}\n--- MEMORY.md ---\n{}",
                profile.config.name,
                profile.config.id,
                if profile.config.enabled {
                    "启用"
                } else {
                    "停用"
                },
                profile.config.permission_mode,
                profile.dir.display(),
                if profile.config.look_around.enabled {
                    "开"
                } else {
                    "关"
                },
                profile.config.look_around.interval_hours,
                if profile.config.memory_upkeep.enabled {
                    "开"
                } else {
                    "关"
                },
                profile.config.automations.len(),
                backups.len(),
                profile.soul.trim(),
                profile.memory.trim(),
            ))
        }
        BotCliAction::Enable { id } => set_bot_enabled(scheduler, &id, true),
        BotCliAction::Disable { id } => set_bot_enabled(scheduler, &id, false),
        BotCliAction::Mode { id, mode } => {
            let Some(mut profile) = scheduler.bots.load_bot(&id)? else {
                anyhow::bail!("未找到 Bot `{id}`");
            };
            let parsed = match mode.trim().to_ascii_lowercase().as_str() {
                "read-only" | "read_only" | "readonly" => BotPermissionMode::ReadOnly,
                "ask" => BotPermissionMode::Ask,
                "accept-edits" | "accept_edits" | "edits" => BotPermissionMode::AcceptEdits,
                "full-access" | "full_access" | "full" => BotPermissionMode::FullAccess,
                other => anyhow::bail!(
                    "不支持的权限模式 `{other}`（可选: read-only / ask / accept-edits / full-access）"
                ),
            };
            profile.config.permission_mode = parsed;
            scheduler.bots.save_config(&mut profile.config)?;
            Ok(format!("已将 Bot `{id}` 权限模式更新为 {:?}", parsed))
        }
        BotCliAction::Import {
            source,
            id,
            name,
            dry_run,
        } => {
            let plan = plan_bot_import(&source, &id, name.as_deref())?;
            let mut summary = format!(
                "导入计划: {:?} -> `{}` ({})\n技能文件: {} 个 | 跳过敏感文件: {} 个 | 脱敏密钥: {} 处",
                plan.source_kind,
                plan.target_bot_id,
                plan.target_name,
                plan.skill_files.len(),
                plan.skipped_sensitive_files.len(),
                plan.redacted_secret_count
            );
            if !plan.skipped_sensitive_files.is_empty() {
                summary.push_str("\n已跳过的敏感文件:");
                for p in &plan.skipped_sensitive_files {
                    summary.push_str(&format!("\n  - {}", p.display()));
                }
            }
            if dry_run {
                summary.push_str("\n[Dry-Run] 未写入磁盘。去掉 --dry-run 可执行落地。");
                return Ok(summary);
            }
            let profile = execute_bot_import(&scheduler.bots, &plan)?;
            summary.push_str(&format!(
                "\n已完成安全导入，目录: {}（默认权限: Ask）",
                profile.dir.display()
            ));
            Ok(summary)
        }
        BotCliAction::UndoMemory { id } => match scheduler.bots.undo_memory(&id)? {
            Some(restored) => Ok(format!(
                "已将 Bot `{id}` 的 MEMORY.md 回滚至上一份快照（长度 {} 字节）。",
                restored.len()
            )),
            None => Ok(format!("Bot `{id}` 暂无可回滚的记忆备份快照。")),
        },
        BotCliAction::SecretSet { scope, key, value } => {
            let norm_scope = normalize_cli_secret_scope(&scope);
            scheduler.secrets.set_secret(&norm_scope, &key, &value)?;
            Ok(format!(
                "已在 0600 密钥保险库中保存 [{norm_scope}] `{key}`（明文不会出现在配置或日志中）。"
            ))
        }
        BotCliAction::SecretList { scope } => {
            let target_scope = scope
                .as_deref()
                .map(normalize_cli_secret_scope)
                .unwrap_or_else(|| "global".to_owned());
            let keys = scheduler.secrets.list_keys(&target_scope)?;
            if keys.is_empty() {
                return Ok(format!("作用域 [{target_scope}] 当前无已登记密钥键名。"));
            }
            let mut lines = vec![format!(
                "作用域 [{target_scope}] 已登记密钥键名 ({} 项，绝不回显明文):",
                keys.len()
            )];
            for k in keys {
                lines.push(format!("- {k}"));
            }
            Ok(lines.join("\n"))
        }
        BotCliAction::Delete { id } => {
            if scheduler.bots.delete_bot(&id)? {
                Ok(format!("已删除 Bot `{id}` 及其专属目录。"))
            } else {
                Ok(format!("Bot `{id}` 不存在，无需删除。"))
            }
        }
    }
}

fn normalize_cli_secret_scope(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("global") || trimmed.starts_with("bot:") {
        trimmed.to_owned()
    } else {
        format!("bot:{trimmed}")
    }
}

fn set_bot_enabled(scheduler: &BotRuntimeScheduler, id: &str, enabled: bool) -> Result<String> {
    let Some(mut profile) = scheduler.bots.load_bot(id)? else {
        anyhow::bail!("未找到 Bot `{id}`");
    };
    profile.config.enabled = enabled;
    scheduler.bots.save_config(&mut profile.config)?;
    Ok(format!(
        "Bot `{id}` 已{}",
        if enabled { "启用" } else { "停用" }
    ))
}

/// 执行 `sai inbox ...` 子命令。
pub async fn run_inbox_cli(args: InboxCliArgs) -> Result<()> {
    let scheduler = BotRuntimeScheduler::default_scheduler();
    let out = execute_inbox_cli(&scheduler, args)?;
    println!("{out}");
    Ok(())
}

/// 在指定调度器上执行 `sai inbox` 命令。
pub fn execute_inbox_cli(scheduler: &BotRuntimeScheduler, args: InboxCliArgs) -> Result<String> {
    let action = args.action.unwrap_or(InboxCliAction::List {
        bot: None,
        cards: false,
    });
    match action {
        InboxCliAction::List { bot, cards } => {
            let items = scheduler.inbox.list_pending(bot.as_deref(), Utc::now())?;
            if items.is_empty() {
                return Ok("当前 Needs You 收件箱为空。".into());
            }
            if cards {
                return Ok(items
                    .iter()
                    .map(format_needs_you_card)
                    .collect::<Vec<_>>()
                    .join("\n\n"));
            }
            let mut lines = vec![format!("Needs You 待处理 ({} 项):", items.len())];
            for item in items {
                lines.push(format!(
                    "- #{} [{}] {} ({})",
                    short_inbox_id(&item.id),
                    item.bot_name,
                    item.title,
                    item.created_at.format("%m-%d %H:%M UTC")
                ));
            }
            Ok(lines.join("\n"))
        }
        InboxCliAction::Approve { id, scope } => {
            let parsed_scope = match scope.trim().to_ascii_lowercase().as_str() {
                "session" => ChannelApproveScope::Session,
                "routine" => ChannelApproveScope::Routine,
                _ => ChannelApproveScope::Once,
            };
            execute_channel_action(
                scheduler,
                ChannelInboundAction::Approve {
                    item_id_prefix: id,
                    scope: parsed_scope,
                },
                "cli",
            )
        }
        InboxCliAction::Deny { id, reason } => execute_channel_action(
            scheduler,
            ChannelInboundAction::Deny {
                item_id_prefix: id,
                reason,
            },
            "cli",
        ),
        InboxCliAction::Answer { id, text } => execute_channel_action(
            scheduler,
            ChannelInboundAction::Answer {
                item_id_prefix: id,
                text,
            },
            "cli",
        ),
        InboxCliAction::Accept { id } => execute_channel_action(
            scheduler,
            ChannelInboundAction::AcceptSuggestion { item_id_prefix: id },
            "cli",
        ),
        InboxCliAction::Dismiss { id } => execute_channel_action(
            scheduler,
            ChannelInboundAction::Dismiss { item_id_prefix: id },
            "cli",
        ),
    }
}

/// 执行 `sai schedule` 子命令。
pub async fn run_schedule_cli(args: ScheduleCliArgs) -> Result<()> {
    let scheduler = BotRuntimeScheduler::default_scheduler();
    let out = execute_schedule_cli(&scheduler, args)?;
    println!("{out}");
    Ok(())
}

/// 在指定调度器上执行 `sai schedule` 命令。
pub fn execute_schedule_cli(
    scheduler: &BotRuntimeScheduler,
    args: ScheduleCliArgs,
) -> Result<String> {
    let now = Utc::now();
    let items = if args.due_only {
        scheduler.collect_due_runs(now)?
    } else {
        scheduler.list_up_next(now)?
    };
    if items.is_empty() {
        return Ok(if args.due_only {
            "当前无到期或待补跑的计划任务。".into()
        } else {
            "当前 Up Next 计划队列为空。".into()
        });
    }
    let mut lines = vec![format!("Up Next ({} 项):", items.len())];
    for item in items {
        let tag = if item.catch_up_due {
            " [待补跑]"
        } else {
            ""
        };
        lines.push(format!(
            "- [{}] {} ({:?}) @ {}{}",
            item.bot_name,
            item.title,
            item.kind,
            item.next_fire_at.format("%Y-%m-%d %H:%M UTC"),
            tag
        ));
    }
    Ok(lines.join("\n"))
}
