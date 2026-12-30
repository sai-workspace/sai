//! 【个人助手】【后台宿主】显式计划执行与值守迁移到常驻后端，客户端退出不停止后台任务。

use anyhow::{Result, ensure};
use clap::Subcommand;
use sai_client::Client;
use sai_core::kernel::{
    BuiltinLaunchConfig,
    personal::{BotRuntimeScheduler, RunReceipt, RunStatus},
};
use sai_protocol::{
    Launch,
    schedules::{ScheduleJobSnapshot, ScheduleRequest, ScheduleResponse, ScheduleState},
};
use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

#[derive(Debug, Subcommand)]
pub enum ScheduleAction {
    /// 在常驻后端执行指定 Bot 的到期计划，可能调用模型；不启动远程服务
    Run {
        /// 仅处理这个 Bot
        #[arg(long, value_name = "ID")]
        bot: String,
        /// 授权使用的本地工作目录
        #[arg(short = 'C', long, value_name = "DIR")]
        cwd: PathBuf,
        /// 每 10 秒检查一次并持续值守，Ctrl+C 请求停止；默认仅检查一轮
        #[arg(long)]
        watch: bool,
    },
    /// 查看该 Bot 每项计划最近一次执行结果，不发起模型请求
    Results {
        #[arg(long, value_name = "ID")]
        bot: String,
    },
    /// 查询后台计划任务当前状态或终态；省略 Bot 时列出全部任务
    Status {
        /// 仅查询这个 Bot
        #[arg(long, value_name = "ID")]
        bot: Option<String>,
    },
    /// 请求停止指定 Bot 的后台值守任务，当前轮结算后不再领取计划
    Stop {
        /// 仅停止这个 Bot
        #[arg(long, value_name = "ID")]
        bot: String,
    },
}

/// 【个人助手】【打印回执】接收最新记录，输出受限的单行摘要，返回是否存在失败记录。
fn display(runs: &[RunReceipt]) -> bool {
    for run in runs {
        let label = match run.status {
            RunStatus::Completed => "已完成",
            RunStatus::Skipped => "已跳过",
            RunStatus::AwaitingApproval => "等待审批",
            RunStatus::Started => "结果未确认",
            RunStatus::Failed => "失败",
        };
        println!(
            "{} [{}] {} {}",
            run.scheduled_at.to_rfc3339(),
            label,
            plain(&run.automation_id),
            plain(&run.detail)
        );
    }
    runs.iter().any(|run| run.status == RunStatus::Failed)
}

/// 【个人助手】【终端文本】接收非可信回执正文，移除控制字符并压缩空白后返回。
fn plain(value: &str) -> String {
    value
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .filter(|c| !c.is_control())
        .collect()
}

/// 【个人助手】【状态文案】传入后台任务状态，返回可读的中文说明。
fn state_label(state: ScheduleState) -> &'static str {
    match state {
        ScheduleState::Running => "运行中",
        ScheduleState::Stopping => "等待本轮结束后停止",
        ScheduleState::Stopped => "已停止",
        ScheduleState::Completed => "已完成",
        ScheduleState::Failed => "失败",
    }
}

/// 【个人助手】【打印任务】传入任务快照，输出 Bot、模式、目录、状态、错误摘要和最新回执。
fn print_snapshot(snapshot: &ScheduleJobSnapshot) {
    println!(
        "{} [{}] {} 目录: {}",
        plain(&snapshot.bot),
        state_label(snapshot.state),
        if snapshot.watch { "值守" } else { "单轮" },
        plain(&snapshot.cwd.display().to_string())
    );
    if let Some(error) = &snapshot.error {
        println!("错误: {}", plain(error));
    }
    display(&snapshot.receipts);
}

/// 【个人助手】【查询判定】传入显式请求，返回是否属于可安全重试的只读查询。
fn is_query(request: &ScheduleRequest) -> bool {
    matches!(
        request,
        ScheduleRequest::Status { .. } | ScheduleRequest::Jobs | ScheduleRequest::Wait { .. }
    )
}

/// 【个人助手】【单次调用】按请求类型区分只读查询与可能产生副作用的操作，后者绝不自动重发。
async fn call_schedule(client: &mut Client, request: ScheduleRequest) -> Result<ScheduleResponse> {
    let query = is_query(&request);
    if !query {
        let hint = match &request {
            ScheduleRequest::Start { bot, .. } => format!(
                "启动 {bot} 的请求结果未知，请使用 sai schedule status --bot {bot} 核对，不要重复启动"
            ),
            ScheduleRequest::Stop { bot, .. } => format!(
                "停止 {bot} 的请求结果未知，请使用 sai schedule status --bot {bot} 核对，不要重复停止"
            ),
            _ => "后台计划请求失败，请查询状态核对".to_owned(),
        };
        return client
            .schedule(request)
            .await
            .map_err(|error| anyhow::anyhow!("{hint}：{error}"));
    }
    let mut last_error = None;
    for attempt in 0..3 {
        match client.schedule(request.clone()).await {
            Ok(response) => return Ok(response),
            Err(error) => {
                last_error = Some(error);
                if attempt < 2 {
                    tokio::time::sleep(Duration::from_millis(150)).await;
                    if let Ok(next) = Client::discover().await {
                        *client = next;
                    }
                }
            }
        }
    }
    Err(last_error
        .map(|error| anyhow::anyhow!("{error}"))
        .unwrap_or_else(|| anyhow::anyhow!("后台计划请求失败")))
}

/// 【个人助手】【等待任务】传入客户端、Bot、初始快照、值守标记和停止标记，输出回执并等待终态。
async fn wait_for_job(
    client: &mut Client,
    bot: &str,
    mut snapshot: ScheduleJobSnapshot,
    watch: bool,
    stop_flag: Arc<AtomicBool>,
) -> Result<()> {
    let mut failed = false;
    let bound_job_id = snapshot.job_id.clone();
    let mut last_receipts = snapshot.receipts_revision;
    if last_receipts != 0 {
        failed |= display(&snapshot.receipts);
    }
    let mut stop_requested = false;
    let mut stop_sent = false;
    loop {
        // 1. 【个人助手】【安全停止】Ctrl+C 只发送停止请求，等待已认领执行结算后进入终态
        if stop_flag.load(Ordering::SeqCst) {
            stop_requested = true;
        }
        if stop_requested && !stop_sent {
            stop_sent = true;
            let response = call_schedule(
                client,
                ScheduleRequest::Stop {
                    bot: bot.to_owned(),
                    job_id: Some(bound_job_id.clone()),
                },
            )
            .await?;
            if let Some(updated) = response.into_snapshot() {
                snapshot = updated;
            }
        }
        if snapshot.receipts_revision != last_receipts {
            last_receipts = snapshot.receipts_revision;
            failed |= display(&snapshot.receipts);
        }
        if snapshot.job_id != bound_job_id {
            anyhow::bail!("后台计划任务已变化，请使用 sai schedule status 核对，不要重复启动");
        }
        if snapshot.is_terminal() {
            break;
        }
        // 2. 【个人助手】【等待变化】短轮询等待服务端版本变化，保持停止信号可及时送达
        let response = call_schedule(
            client,
            ScheduleRequest::Wait {
                bot: bot.to_owned(),
                revision: snapshot.revision,
                timeout_ms: 300,
                job_id: Some(bound_job_id.clone()),
            },
        )
        .await?;
        let Some(next) = response.into_snapshot() else {
            anyhow::bail!(
                "后台计划任务已变化或不存在，请使用 sai schedule status 核对，不要重复启动"
            );
        };
        snapshot = next;
    }
    if snapshot.state == ScheduleState::Failed {
        anyhow::bail!(
            "{}",
            snapshot
                .error
                .unwrap_or_else(|| "后台计划执行失败".to_owned())
        );
    }
    if !watch && snapshot.receipts.is_empty() {
        println!("无新增到期任务。");
    }
    ensure!(!failed, "存在未完成的计划，请检查执行回执");
    if stop_requested && watch {
        println!("值守已停止。");
    }
    Ok(())
}

/// 【个人助手】【查询状态】传入 Bot 过滤项，从已运行后台服务查询任务或任务列表。
async fn run_status(bot: Option<String>) -> Result<()> {
    let mut client = Client::discover()
        .await
        .map_err(|error| anyhow::anyhow!("后台计划服务未运行，请先显式启动计划或服务：{error}"))?;
    match bot {
        Some(bot) => {
            let response = call_schedule(&mut client, ScheduleRequest::Status { bot }).await?;
            let Some(snapshot) = response.into_snapshot() else {
                println!("该 Bot 暂无后台计划任务。");
                return Ok(());
            };
            print_snapshot(&snapshot);
        }
        None => {
            let response = call_schedule(&mut client, ScheduleRequest::Jobs).await?;
            let ScheduleResponse::Jobs { jobs } = response else {
                anyhow::bail!("后台服务返回了意外的任务列表响应");
            };
            if jobs.is_empty() {
                println!("暂无后台计划任务。");
                return Ok(());
            }
            for snapshot in &jobs {
                print_snapshot(snapshot);
            }
        }
    }
    Ok(())
}

/// 【个人助手】【请求停止】传入 Bot，向已运行后台服务请求停止任务但不中断当前执行。
async fn run_stop(bot: String) -> Result<()> {
    let mut client = Client::discover()
        .await
        .map_err(|error| anyhow::anyhow!("后台计划服务未运行，无需停止后台计划：{error}"))?;
    let response = call_schedule(&mut client, ScheduleRequest::Stop { bot, job_id: None }).await?;
    let Some(snapshot) = response.into_snapshot() else {
        println!("该 Bot 暂无后台计划任务。");
        return Ok(());
    };
    print_snapshot(&snapshot);
    if snapshot.state == ScheduleState::Running || snapshot.state == ScheduleState::Stopping {
        println!("已请求停止，本轮结束后不再领取计划。");
    }
    Ok(())
}

/// 【个人助手】【启动宿主】按用户显式选择的操作查询或执行计划，单轮运行失败时返回非零退出状态。
pub(super) async fn run(scheduler: &BotRuntimeScheduler, action: ScheduleAction) -> Result<()> {
    let (bot, cwd, watch) = match action {
        ScheduleAction::Results { bot } => {
            let receipts = scheduler.run_receipts(&bot)?;
            if receipts.is_empty() {
                println!("暂无计划执行记录。");
            }
            display(&receipts);
            return Ok(());
        }
        ScheduleAction::Status { bot } => return run_status(bot).await,
        ScheduleAction::Stop { bot } => return run_stop(bot).await,
        ScheduleAction::Run { bot, cwd, watch } => (bot, cwd, watch),
    };
    let path = sai_core::paths::canonicalize_clean(&cwd)?;
    let cwd_text = path
        .to_str()
        .ok_or_else(|| anyhow::anyhow!("工作目录不是有效的 UTF-8 路径"))?
        .to_owned();
    let profile = scheduler
        .bots
        .load_bot(&bot)?
        .ok_or_else(|| anyhow::anyhow!("未找到 Bot `{bot}`"))?;
    let config = profile.config;
    let launch = Launch::try_from(&BuiltinLaunchConfig::default())?;
    let bin = std::env::current_exe()?;
    let mut client = Client::ensure(&bin, &path)
        .await
        .map_err(|error| anyhow::anyhow!("连接后台计划服务失败：{error}"))?;
    let response = call_schedule(
        &mut client,
        ScheduleRequest::Start {
            bot: bot.clone(),
            config,
            cwd: path.clone(),
            watch,
            launch,
        },
    )
    .await?;
    let Some(snapshot) = response.into_snapshot() else {
        anyhow::bail!("后台服务未返回计划任务状态");
    };
    if watch {
        println!(
            "【个人助手】【后台值守】{}，目录 {}，按 Ctrl+C 请求停止",
            plain(&bot),
            plain(&cwd_text)
        );
    }
    let stop_flag = Arc::new(AtomicBool::new(false));
    let signal_flag = stop_flag.clone();
    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            signal_flag.store(true, Ordering::SeqCst);
        }
    });
    wait_for_job(&mut client, &bot, snapshot, watch, stop_flag).await
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 【个人助手】【重试边界】验证只有只读查询允许重试，启动和停止绝不归类为可重发请求。
    #[test]
    fn only_read_queries_are_retryable() {
        assert!(is_query(&ScheduleRequest::Status { bot: "a".into() }));
        assert!(is_query(&ScheduleRequest::Jobs));
        assert!(is_query(&ScheduleRequest::Wait {
            bot: "a".into(),
            revision: 1,
            timeout_ms: 10,
            job_id: None,
        }));
        assert!(!is_query(&ScheduleRequest::Stop {
            bot: "a".into(),
            job_id: None,
        }));
        assert!(!is_query(&ScheduleRequest::Start {
            bot: "a".into(),
            config: sai_core::kernel::personal::BotConfig::new_safe("a", "a", "").unwrap(),
            cwd: std::path::PathBuf::from("/tmp"),
            watch: false,
            launch: Launch::default(),
        }));
    }
}
