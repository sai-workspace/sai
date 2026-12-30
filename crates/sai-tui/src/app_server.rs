//! 【共享服务】【命令行管理】显式区分启动、状态查询、单会话取消、退出与重启。
use crate::sanitize::sanitize_inline;
use anyhow::Result;
use clap::Subcommand;
use sai_client::Client;
use sai_protocol::BotAction;
use std::path::PathBuf;

#[derive(Debug, Subcommand)]
pub enum Command {
    /// 启动或复用本机服务
    Start,
    /// 等待执行中的计划结算并停止服务
    Stop,
    /// 停止后重新启动，不重新提交在途操作
    Restart,
    /// 显示当前服务、已加载会话和订阅数量，不启动服务
    Status {
        #[arg(long)]
        json: bool,
    },
    /// 中断指定会话的当前回合，不影响其他会话或服务
    Interrupt {
        #[arg(value_name = "SESSION_ID")]
        id: String,
    },
    /// 签发本机浏览器一次性登录链接
    Web,
    /// 显式启停或查询常驻 Bot（不启动计划）
    #[command(subcommand)]
    Bot(Bot),
    /// 前台运行单实例服务，通常由客户端自动调用
    Serve {
        #[arg(short = 'C', long, default_value = ".")]
        cwd: PathBuf,
    },
}

#[derive(Debug, Subcommand)]
pub enum Bot {
    Start { id: String },
    Stop { id: String },
    List,
}

/// 【共享服务】【管理命令】传入用户指定的 command，返回真实进程操作结果；只读请求不创建后台进程。
pub async fn run(command: Command) -> Result<()> {
    let bin = std::env::current_exe()?;
    match command {
        Command::Serve { cwd } => sai_app_server::serve(cwd).await?,
        Command::Start | Command::Restart => {
            let cwd = std::env::current_dir()?;
            let client = if matches!(command, Command::Restart) {
                Client::restart(&bin, &cwd).await?
            } else {
                Client::ensure(&bin, &cwd).await?
            };
            println!("共享服务运行中，PID: {}", client.status().await?.pid);
        }
        Command::Status { json } => {
            if !sai_client::running()? {
                println!(
                    "{}",
                    if json {
                        r#"{"running":false}"#
                    } else {
                        "共享服务未运行"
                    }
                );
                return Ok(());
            }
            let status = Client::discover().await?.status().await?;
            if json {
                let mut record = serde_json::to_value(status)?;
                record["running"] = true.into();
                println!("{record}");
            } else {
                println!(
                    "共享服务运行中，PID: {}，版本: {}，已加载会话: {}",
                    status.pid,
                    status.version,
                    status.sessions.len()
                );
                for session in status.sessions {
                    let summary = session.summary;
                    println!(
                        "{}  {}  客户端: {}  待处理: {}  Worker: {}  {}  {}",
                        sanitize_inline(&summary.session_id),
                        if session.running {
                            "运行中"
                        } else {
                            "空闲"
                        },
                        session.clients,
                        session.pending,
                        session.workers,
                        sanitize_inline(&summary.cwd),
                        sanitize_inline(&summary.title)
                    );
                }
            }
        }
        Command::Stop => println!(
            "{}",
            if Client::stop().await? {
                "共享服务已停止"
            } else {
                "共享服务未运行"
            }
        ),
        Command::Interrupt { id } => {
            Client::discover().await?.interrupt(id).await?;
            println!("已发送回合中断请求");
        }
        Command::Web => println!(
            "{}",
            Client::ensure(&bin, &std::env::current_dir()?)
                .await?
                .web_login()
                .await?
        ),
        Command::Bot(action) => {
            let client = if matches!(action, Bot::Start { .. }) {
                Client::ensure(&bin, &std::env::current_dir()?).await?
            } else {
                Client::discover().await?
            };
            let action = match action {
                Bot::Start { id } => BotAction::Start(id),
                Bot::Stop { id } => BotAction::Stop(id),
                Bot::List => BotAction::List,
            };
            println!("{}", sanitize_inline(&client.bot(action).await?));
        }
    }
    Ok(())
}

/// 【共享服务】【子任务命令】传入解析后的 args，显式指定父会话时连接服务，其他情况沿用独立宿主控制通道。
pub async fn worker(args: crate::worker::cli::WorkerCliArgs) -> Result<()> {
    use crate::worker::cli;
    let Some(id) = args.session.clone() else {
        return cli::run_cli(args).await;
    };
    let (request, json) = cli::build_request(args, Some(id.clone()), 0)?;
    let response = Client::discover().await?.worker(&id, request).await?;
    cli::render_response(response, json)
}
