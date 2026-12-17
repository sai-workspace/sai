//! 【微信接入】【扫码登录】二维码请求、状态轮询、终端 Unicode 半块二维码渲染以及 CLI/TUI 异步登录流程。

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use qrcode::QrCode;
use qrcode::render::unicode;
use serde::Deserialize;
use serde_json::json;
use tokio::sync::mpsc;

use super::client::{
    ILINK_APP_CLIENT_VERSION, ILINK_APP_ID, build_resilient_http_client, random_wechat_uin,
};
use super::store::{
    DEFAULT_BASE_URL, DEFAULT_BOT_TYPE, DEFAULT_CDN_BASE_URL, WechatAccount, save_account,
};

const QR_POLL_TIMEOUT: Duration = Duration::from_secs(40);
const TUI_LOGIN_TIMEOUT: Duration = Duration::from_secs(180);

/// 微信登录二维码响应。
#[derive(Debug, Deserialize)]
pub struct QrCodeResponse {
    pub qrcode: String,
    pub qrcode_img_content: String,
}

/// 微信二维码扫码状态轮询响应。
#[derive(Debug, Deserialize)]
pub struct QrStatusResponse {
    pub status: String,
    pub bot_token: Option<String>,
    pub ilink_bot_id: Option<String>,
    pub baseurl: Option<String>,
    pub ilink_user_id: Option<String>,
    pub redirect_host: Option<String>,
}

/// TUI 异步扫码登录阶段。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WechatLoginPhase {
    Loading,
    Waiting,
    Scanned,
    NeedVerifyCode,
    Expired,
    Failed,
}

/// TUI 异步登录后台任务发回主循环的状态事件。
#[derive(Debug, Clone)]
pub enum WechatLoginEvent {
    QrReady {
        qr_url: String,
        qr_lines: Vec<String>,
    },
    Phase {
        phase: WechatLoginPhase,
        message: String,
    },
    Confirmed(WechatAccount),
    Failed(String),
}

/// 将二维码链接渲染为紧凑 Unicode 半块字符行（适配深浅色终端与 TUI 弹窗直接扫码）。
///
/// 参数:
/// - `content`: 二维码原始内容（登录 URL）
///
/// 返回:
/// - 按行切分的 Unicode 半块字符串列表
pub fn render_qrcode_lines(content: &str) -> Result<Vec<String>> {
    let code = QrCode::new(content.as_bytes()).context("生成微信登录二维码失败")?;
    let rendered = code
        .render::<unicode::Dense1x2>()
        .dark_color(unicode::Dense1x2::Dark)
        .light_color(unicode::Dense1x2::Light)
        .quiet_zone(true)
        .build();
    Ok(rendered.lines().map(String::from).collect())
}

/// 【微信接入】【请求二维码】调用 `ilink/bot/get_bot_qrcode` 获取扫码登录凭据。
///
/// 参数:
/// - `http`: HTTP 客户端
/// - `base_url`: iLink API 基础地址
/// - `bot_type`: 机器人类型（默认 `"3"`）
///
/// 返回:
/// - 二维码 ID 与扫码内容 URL
pub async fn fetch_qrcode(
    http: &reqwest::Client,
    base_url: &str,
    bot_type: &str,
) -> Result<QrCodeResponse> {
    let url = format!(
        "{}/ilink/bot/get_bot_qrcode?bot_type={}",
        base_url.trim_end_matches('/'),
        urlencoding::encode(bot_type)
    );
    let response = http
        .post(&url)
        .headers(login_headers()?)
        .json(&json!({ "local_token_list": [] }))
        .timeout(Duration::from_secs(20))
        .send()
        .await
        .context("请求微信登录二维码失败")?;
    parse_json_response(response, "get_bot_qrcode").await
}

/// 【微信接入】【轮询扫码状态】调用 `ilink/bot/get_qrcode_status` 查询扫码/确认结果。
///
/// 参数:
/// - `http`: HTTP 客户端
/// - `base_url`: iLink API 基础地址
/// - `qrcode`: 二维码 ID
/// - `verify_code`: 可选验证码
///
/// 返回:
/// - 当前扫码状态响应
pub async fn poll_qrcode_status(
    http: &reqwest::Client,
    base_url: &str,
    qrcode: &str,
    verify_code: Option<&str>,
) -> Result<QrStatusResponse> {
    let mut url = format!(
        "{}/ilink/bot/get_qrcode_status?qrcode={}",
        base_url.trim_end_matches('/'),
        urlencoding::encode(qrcode)
    );
    if let Some(code) = verify_code.filter(|v| !v.trim().is_empty()) {
        url.push_str("&verify_code=");
        url.push_str(&urlencoding::encode(code));
    }
    let response = http
        .get(&url)
        .headers(login_headers()?)
        .timeout(QR_POLL_TIMEOUT)
        .send()
        .await
        .context("轮询微信二维码状态失败")?;
    parse_json_response(response, "get_qrcode_status").await
}

/// 【微信接入】【CLI 扫码登录】在终端直接打印二维码并阻塞轮询直至确认，保存账号凭证。
///
/// 参数:
/// - `state_dir`: 微信状态目录
/// - `base_url`: 可选自定义 iLink 地址
/// - `bot_type`: 可选自定义 bot_type
/// - `timeout_secs`: 登录超时秒数
///
/// 返回:
/// - 登录成功后的 `WechatAccount`
pub async fn run_cli_login(
    state_dir: &Path,
    base_url: Option<&str>,
    bot_type: Option<&str>,
    timeout_secs: u64,
) -> Result<WechatAccount> {
    let http = build_resilient_http_client(Duration::from_secs(45), 2);
    let mut active_base = base_url
        .filter(|v| !v.trim().is_empty())
        .unwrap_or(DEFAULT_BASE_URL)
        .trim_end_matches('/')
        .to_string();
    let active_bot_type = bot_type
        .filter(|v| !v.trim().is_empty())
        .unwrap_or(DEFAULT_BOT_TYPE);

    // 1. 拉取二维码并在终端输出半块矩阵与备用链接
    let qr = fetch_qrcode(&http, &active_base, active_bot_type).await?;
    let lines = render_qrcode_lines(&qr.qrcode_img_content)?;
    println!("微信扫码登录链接：\n{}\n", qr.qrcode_img_content);
    for line in &lines {
        println!("{line}");
    }
    println!("\n请使用手机微信扫描上方二维码并在手机端确认登录…");

    // 2. 轮询二维码状态直至确认或超时
    let deadline = Instant::now() + Duration::from_secs(timeout_secs.max(30));
    let mut verify_code: Option<String> = None;
    let mut printed_scanned = false;
    loop {
        if Instant::now() >= deadline {
            bail!("微信二维码登录超时，请重新执行登录");
        }
        let status =
            match poll_qrcode_status(&http, &active_base, &qr.qrcode, verify_code.as_deref()).await
            {
                Ok(st) => st,
                Err(_) => {
                    tokio::time::sleep(Duration::from_secs(2)).await;
                    continue;
                }
            };
        match status.status.as_str() {
            "wait" => {}
            "scaned" => {
                if !printed_scanned {
                    println!("已扫码，请在手机微信上点击确认登录…");
                    printed_scanned = true;
                }
            }
            "scaned_but_redirect" => {
                if let Some(host) = status.redirect_host.filter(|h| h.starts_with("http")) {
                    active_base = host.trim_end_matches('/').to_string();
                }
            }
            "need_verifycode" => {
                verify_code = Some(read_cli_verify_code()?);
            }
            "verify_code_blocked" => bail!("微信验证码被拒绝，请重新执行登录"),
            "expired" => bail!("微信二维码已过期，请重新执行登录"),
            "binded_redirect" => {
                bail!("该微信账号已绑定但本次未下发新 token，如本机已有凭证可直接启用微信接入");
            }
            "confirmed" => {
                let account = build_confirmed_account(status, &active_base)?;
                let saved_path = save_account(state_dir, &account)?;
                println!("微信登录成功，账号：{}", account.account_id);
                println!("凭证已保存至：{}", saved_path.display());
                return Ok(account);
            }
            other => bail!("未知微信登录状态：{other}"),
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

/// 【微信接入】【TUI 异步扫码登录】后台拉取二维码并持续轮询状态，不阻塞 TUI 渲染线程。
///
/// 参数:
/// - `state_dir`: 微信状态目录
/// - `event_tx`: 状态回传通道
/// - `verify_rx`: TUI 验证码输入通道
/// - `cancel_rx`: 关闭弹窗时取消轮询的通道
pub fn spawn_tui_login(
    state_dir: PathBuf,
    event_tx: mpsc::UnboundedSender<WechatLoginEvent>,
    verify_rx: mpsc::UnboundedReceiver<String>,
    cancel_rx: tokio::sync::oneshot::Receiver<()>,
) {
    spawn_login(Some(state_dir), event_tx, verify_rx, cancel_rx);
}

/// 【微信接入】【共享扫码】接收可选保存目录、事件、验证码和取消通道，网页在核对申请后自行保存。
pub fn spawn_login(
    state_dir: Option<PathBuf>,
    event_tx: mpsc::UnboundedSender<WechatLoginEvent>,
    mut verify_rx: mpsc::UnboundedReceiver<String>,
    mut cancel_rx: tokio::sync::oneshot::Receiver<()>,
) {
    tokio::spawn(async move {
        let http = build_resilient_http_client(Duration::from_secs(45), 2);
        let mut active_base = DEFAULT_BASE_URL.to_string();
        // 1. 异步获取二维码并生成终端半块矩阵
        let response = tokio::select! {
            _ = &mut cancel_rx => return,
            response = fetch_qrcode(&http, &active_base, DEFAULT_BOT_TYPE) => response,
        };
        let qr = match response {
            Ok(qr) => qr,
            Err(err) => {
                let _ = event_tx.send(WechatLoginEvent::Failed(format!("获取二维码失败：{err:#}")));
                return;
            }
        };
        let qr_lines = match render_qrcode_lines(&qr.qrcode_img_content) {
            Ok(lines) => lines,
            Err(err) => {
                let _ = event_tx.send(WechatLoginEvent::Failed(format!("渲染二维码失败：{err:#}")));
                return;
            }
        };
        if event_tx
            .send(WechatLoginEvent::QrReady {
                qr_url: qr.qrcode_img_content,
                qr_lines,
            })
            .is_err()
        {
            return;
        }

        // 2. 周期轮询扫码状态，同时响应弹窗关闭与验证码提交
        let deadline = Instant::now() + TUI_LOGIN_TIMEOUT;
        let mut verify_code: Option<String> = None;
        loop {
            if Instant::now() >= deadline {
                let _ = event_tx.send(WechatLoginEvent::Phase {
                    phase: WechatLoginPhase::Expired,
                    message: "二维码已过期，按 R 刷新二维码".into(),
                });
                return;
            }
            while let Ok(code) = verify_rx.try_recv() {
                if !code.trim().is_empty() {
                    verify_code = Some(code.trim().to_string());
                    let _ = event_tx.send(WechatLoginEvent::Phase {
                        phase: WechatLoginPhase::Waiting,
                        message: "已提交验证码，等待微信确认…".into(),
                    });
                }
            }
            let poll_res = tokio::select! {
                _ = &mut cancel_rx => return,
                Some(code) = verify_rx.recv() => {
                    if !code.trim().is_empty() {
                        verify_code = Some(code.trim().to_string());
                        let _ = event_tx.send(WechatLoginEvent::Phase {
                            phase: WechatLoginPhase::Waiting,
                            message: "已提交验证码，等待微信确认…".into(),
                        });
                    }
                    continue;
                }
                res = poll_qrcode_status(&http, &active_base, &qr.qrcode, verify_code.as_deref()) => res,
            };
            let status = match poll_res {
                Ok(st) => st,
                Err(_) => {
                    tokio::select! {
                        _ = &mut cancel_rx => return,
                        _ = tokio::time::sleep(Duration::from_secs(2)) => continue,
                    }
                }
            };
            match status.status.as_str() {
                "wait" => {}
                "scaned" => {
                    let _ = event_tx.send(WechatLoginEvent::Phase {
                        phase: WechatLoginPhase::Scanned,
                        message: "已扫码，请在手机微信上确认登录…".into(),
                    });
                }
                "scaned_but_redirect" => {
                    if let Some(host) = status.redirect_host.filter(|h| h.starts_with("http")) {
                        active_base = host.trim_end_matches('/').to_string();
                    }
                    let _ = event_tx.send(WechatLoginEvent::Phase {
                        phase: WechatLoginPhase::Scanned,
                        message: "已扫码，请在手机微信上确认登录…".into(),
                    });
                }
                "need_verifycode" => {
                    if verify_code.is_none() {
                        let _ = event_tx.send(WechatLoginEvent::Phase {
                            phase: WechatLoginPhase::NeedVerifyCode,
                            message: "需要验证码：直接输入验证码后按 Enter 提交".into(),
                        });
                    }
                }
                "verify_code_blocked" => {
                    verify_code = None;
                    let _ = event_tx.send(WechatLoginEvent::Phase {
                        phase: WechatLoginPhase::NeedVerifyCode,
                        message: "验证码错误，请重新输入并按 Enter 提交".into(),
                    });
                }
                "expired" => {
                    let _ = event_tx.send(WechatLoginEvent::Phase {
                        phase: WechatLoginPhase::Expired,
                        message: "二维码已过期，按 R 重新获取".into(),
                    });
                    return;
                }
                "binded_redirect" => {
                    let _ = event_tx.send(WechatLoginEvent::Failed(
                        "该微信账号已绑定但未返回新凭证；若本地已有凭证请直接开启 /wechat on"
                            .into(),
                    ));
                    return;
                }
                "confirmed" => match build_confirmed_account(status, &active_base) {
                    Ok(account) => {
                        if let Some(dir) = &state_dir
                            && let Err(err) = save_account(dir, &account)
                        {
                            let _ = event_tx.send(WechatLoginEvent::Failed(format!(
                                "保存微信凭证失败：{err:#}"
                            )));
                        } else {
                            let _ = event_tx.send(WechatLoginEvent::Confirmed(account));
                        }
                        return;
                    }
                    Err(err) => {
                        let _ = event_tx.send(WechatLoginEvent::Failed(format!("{err:#}")));
                        return;
                    }
                },
                other => {
                    let _ = event_tx.send(WechatLoginEvent::Failed(format!(
                        "未知微信登录状态：{other}"
                    )));
                    return;
                }
            }
            tokio::select! {
                _ = &mut cancel_rx => return,
                _ = tokio::time::sleep(Duration::from_secs(1)) => {}
            }
        }
    });
}

fn build_confirmed_account(status: QrStatusResponse, fallback_base: &str) -> Result<WechatAccount> {
    let token = status
        .bot_token
        .filter(|v| !v.trim().is_empty())
        .ok_or_else(|| anyhow::anyhow!("微信登录确认成功但缺少 bot_token"))?;
    let account_id = status
        .ilink_bot_id
        .filter(|v| !v.trim().is_empty())
        .ok_or_else(|| anyhow::anyhow!("微信登录确认成功但缺少 ilink_bot_id"))?;
    let base_url = status
        .baseurl
        .filter(|v| v.starts_with("http"))
        .unwrap_or_else(|| fallback_base.to_string())
        .trim_end_matches('/')
        .to_string();
    Ok(WechatAccount {
        account_id,
        token,
        base_url,
        cdn_base_url: DEFAULT_CDN_BASE_URL.to_string(),
        user_id: status.ilink_user_id.filter(|v| !v.trim().is_empty()),
        saved_at: chrono::Utc::now().to_rfc3339(),
    })
}

fn read_cli_verify_code() -> Result<String> {
    print!("需要输入微信验证码，请输入后回车：");
    io::stdout().flush()?;
    let mut line = String::new();
    io::stdin().read_line(&mut line)?;
    let code = line.trim().to_string();
    if code.is_empty() {
        bail!("验证码不能为空");
    }
    Ok(code)
}

async fn parse_json_response<T: for<'de> Deserialize<'de>>(
    response: reqwest::Response,
    label: &str,
) -> Result<T> {
    let status = response.status();
    let body = response.text().await.unwrap_or_default();
    if !status.is_success() {
        bail!("微信 {label} 返回 HTTP {status}: {body}");
    }
    serde_json::from_str::<T>(&body).with_context(|| format!("解析微信 {label} 响应失败：{body}"))
}

fn login_headers() -> Result<reqwest::header::HeaderMap> {
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert("Content-Type", "application/json".parse()?);
    headers.insert("X-WECHAT-UIN", random_wechat_uin().parse()?);
    headers.insert("iLink-App-Id", ILINK_APP_ID.parse()?);
    headers.insert("iLink-App-ClientVersion", ILINK_APP_CLIENT_VERSION.parse()?);
    Ok(headers)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_non_empty_unicode_qrcode_matrix() {
        let lines = render_qrcode_lines("https://ilinkai.weixin.qq.com/test-qr").unwrap();
        assert!(lines.len() >= 10);
        assert!(
            lines
                .iter()
                .any(|l| l.contains('█') || l.contains('▀') || l.contains('▄'))
        );
    }
}
