//! 【个人助手】【本地宿主】默认仅查询，显式指定 Bot 和工作目录后才执行计划。

use anyhow::{Result, ensure};
use clap::Subcommand;
use sai_core::kernel::{
    BuiltinLaunchConfig,
    ai::HttpLlmClient,
    personal::{BotRuntimeScheduler, RunReceipt, RunStatus},
};
use std::{path::PathBuf, sync::Arc, time::Duration};

#[derive(Debug, Subcommand)]
pub enum ScheduleAction {
    /// 执行指定 Bot 的到期计划，可能调用模型；不启动远程服务
    Run {
        /// 仅处理这个 Bot
        #[arg(long, value_name = "ID")]
        bot: String,
        /// 授权使用的本地工作目录
        #[arg(short = 'C', long, value_name = "DIR")]
        cwd: PathBuf,
        /// 每 10 秒检查一次，Ctrl+C 退出；默认仅检查一轮
        #[arg(long)]
        watch: bool,
    },
    /// 查看该 Bot 每项计划最近一次执行结果，不发起模型请求
    Results {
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
        ScheduleAction::Run { bot, cwd, watch } => (bot, cwd, watch),
    };
    let path = sai_core::paths::canonicalize_clean(&cwd)?;
    let cwd = path
        .to_str()
        .ok_or_else(|| anyhow::anyhow!("工作目录不是有效的 UTF-8 路径"))?;
    let client = Arc::new(HttpLlmClient::new());
    let launch = BuiltinLaunchConfig::default();
    let stop = tokio::signal::ctrl_c();
    tokio::pin!(stop);
    if watch {
        println!(
            "【个人助手】【本地值守】{}，目录 {}，按 Ctrl+C 停止",
            plain(&bot),
            plain(cwd)
        );
    }
    loop {
        let runs = scheduler
            .run_due_once(&bot, cwd, client.clone(), launch.clone())
            .await?;
        let failed = display(&runs);
        if !watch {
            if runs.is_empty() {
                println!("无新增到期任务。");
            }
            ensure!(!failed, "存在未完成的计划，请检查执行回执");
            return Ok(());
        }
        // 1. 不在认领与写入结果之间直接丢弃任务，结束信号在安全边界生效
        tokio::select! {
            result=&mut stop => {result?;return Ok(());}
            ()=tokio::time::sleep(Duration::from_secs(10))=>{}
        }
    }
}
