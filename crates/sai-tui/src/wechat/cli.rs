//! 【微信接入】【CLI 子命令】提供 `agy-tui wechat <login|send-file|send-text|status>`，
//! 供用户终端扫码以及 `agy-cli` 结合 skills 通过命令行直接向微信用户发送文件或消息。

use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use clap::{Args, Subcommand};

use crate::app::UserPrefs;

use super::client::WechatClient;
use super::daemon::run_daemon;
use super::diag::{daemon_log_path, load_daemon_health};
use super::login::run_cli_login;
use super::media::{OutboundMediaKind, send_local_media};
use super::store::{default_state_dir, load_account, load_broker_endpoint, load_context};

/// `agy-tui wechat` 子命令集合。
#[derive(Args, Debug)]
pub struct WechatCliArgs {
    #[command(subcommand)]
    pub action: WechatCliAction,
}

/// 微信子命令操作。
#[derive(Subcommand, Debug)]
pub enum WechatCliAction {
    /// 运行共享微信 Broker 守护进程（通常由启用微信接入的 agy-tui 自动在后台拉起）
    Daemon,
    /// 终端打印二维码并扫码登录微信（登录成功后保存凭证）
    Login {
        /// 可选自定义 iLink API 基础地址
        #[arg(long)]
        base_url: Option<String>,
        /// 可选自定义 bot_type（默认 3）
        #[arg(long)]
        bot_type: Option<String>,
        /// 扫码等待超时秒数（默认 180 秒）
        #[arg(long, default_value_t = 180)]
        timeout: u64,
    },
    /// 向微信用户发送本地文件、图片或视频（供 agy-cli 结合 skills 调用）
    SendFile {
        /// 待发送的本地文件路径
        path: PathBuf,
        /// 可选随附文字说明
        #[arg(short, long)]
        caption: Option<String>,
        /// 发送媒体类型：auto（按后缀自动识别）/ file / image / video
        #[arg(short, long, default_value = "auto")]
        kind: String,
        /// 可选目标微信用户 ID（默认使用最近交互的用户）
        #[arg(long)]
        to: Option<String>,
    },
    /// 向微信用户发送纯文本消息
    SendText {
        /// 待发送的文本正文
        text: String,
        /// 可选目标微信用户 ID（默认使用最近交互的用户）
        #[arg(long)]
        to: Option<String>,
    },
    /// 查看当前微信接入配置、登录账号与最近会话目标状态
    Status,
}

/// 【微信接入】【执行 CLI 子命令】独立执行一次性微信管理或文件发送命令，不进入 TUI 备用屏。
///
/// 参数:
/// - `args`: 解析后的 `wechat` 子命令参数
///
/// 返回:
/// - 执行结果
pub async fn run_cli(args: WechatCliArgs) -> Result<()> {
    let state_dir = default_state_dir()?;
    match args.action {
        WechatCliAction::Daemon => run_daemon(&state_dir).await,
        WechatCliAction::Login {
            base_url,
            bot_type,
            timeout,
        } => {
            let _account = run_cli_login(
                &state_dir,
                base_url.as_deref(),
                bot_type.as_deref(),
                timeout,
            )
            .await?;
            println!(
                "登录凭证已保存。可在启动时传 `--wechat` 或在会话内运行 `/wechat on` 接入微信守护。"
            );
            Ok(())
        }
        WechatCliAction::SendFile {
            path,
            caption,
            kind,
            to,
        } => {
            let (client, to_user_id, context_token) = resolve_outbound_client(&state_dir, to)?;
            let media_kind = OutboundMediaKind::parse_or_infer(&kind, &path)?;
            let client_id = send_local_media(
                &client,
                &to_user_id,
                context_token.as_deref(),
                &path,
                caption.as_deref(),
                media_kind,
            )
            .await?;
            println!(
                "已通过微信发送文件：{} -> {} (client_id={client_id})",
                path.display(),
                to_user_id
            );
            Ok(())
        }
        WechatCliAction::SendText { text, to } => {
            let (client, to_user_id, context_token) = resolve_outbound_client(&state_dir, to)?;
            client
                .send_text(&to_user_id, &text, context_token.as_deref())
                .await?;
            println!("已通过微信发送文本 -> {to_user_id}");
            Ok(())
        }
        WechatCliAction::Status => {
            let prefs = UserPrefs::load();
            let account = load_account(&state_dir)?;
            let context = load_context(&state_dir)?;
            let endpoint = load_broker_endpoint(&state_dir)?;
            let health = load_daemon_health(&state_dir).ok().flatten();
            println!(
                "启动时默认自动接入：{}",
                if prefs.wechat_enabled {
                    "是"
                } else {
                    "否（需传 --wechat 或会话内 /wechat on）"
                }
            );
            match endpoint {
                Some(ep) => println!("本地共享守护端点：127.0.0.1:{} (pid={})", ep.port, ep.pid),
                None => println!("本地共享守护端点：未运行（将在有会话接入时自动拉起）"),
            }
            if let Some(h) = health {
                println!(
                    "守护健康快照：状态={}，长轮询超时={}ms，连续失败={}，更新于 {}",
                    h.status, h.poll_timeout_ms, h.consecutive_failures, h.updated_at
                );
                if let Some(ok_at) = h.last_ok_at {
                    println!("最近轮询正常：{ok_at}");
                }
                if let Some(err) = h.last_error {
                    let at = h.last_error_at.unwrap_or_default();
                    println!("最近异常记录：{err} ({at})");
                }
            }
            println!("守护诊断日志：{}", daemon_log_path(&state_dir).display());
            match account {
                Some(acc) => {
                    println!("已登录账号：{}", acc.account_id);
                    println!("登录时间：{}", acc.saved_at);
                    if let Some(uid) = acc.user_id {
                        println!("绑定用户：{uid}");
                    }
                }
                None => println!(
                    "已登录账号：未登录（运行 `agy-tui wechat login` 或在 TUI 中输入 `/wechat login`）"
                ),
            }
            match context {
                Some(ctx) => {
                    println!(
                        "最近会话目标：{}（context_token: {}，更新于 {}）",
                        ctx.to_user_id,
                        if ctx.context_token.is_some() {
                            "有效"
                        } else {
                            "缺失"
                        },
                        ctx.updated_at
                    );
                }
                None => {
                    println!("最近会话目标：暂无（请在微信中先给机器人发一条消息建立会话上下文）")
                }
            }
            Ok(())
        }
    }
}

/// 加载本地账号凭证并解析出站接收人与上下文 token。
fn resolve_outbound_client(
    state_dir: &Path,
    explicit_to: Option<String>,
) -> Result<(WechatClient, String, Option<String>)> {
    let account = load_account(state_dir)?.ok_or_else(|| {
        anyhow::anyhow!(
            "尚未登录微信账号，请先运行 `agy-tui wechat login` 或在 TUI 中输入 `/wechat login`"
        )
    })?;
    let ctx = load_context(state_dir)?;
    let to_user_id = explicit_to
        .filter(|v| !v.trim().is_empty())
        .or_else(|| ctx.as_ref().map(|c| c.to_user_id.clone()))
        .or_else(|| account.user_id.clone())
        .filter(|v| !v.trim().is_empty());
    let Some(to_user_id) = to_user_id else {
        bail!("未找到微信接收人，请先在微信中给机器人发一条消息，或通过 `--to <USER_ID>` 指定");
    };
    let context_token = ctx
        .filter(|c| c.to_user_id == to_user_id)
        .and_then(|c| c.context_token);
    let client = WechatClient::from_account(&account, Some(state_dir.to_path_buf()));
    Ok((client, to_user_id, context_token))
}
