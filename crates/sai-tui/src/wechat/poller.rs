//! 【微信接入】【长轮询与自愈引擎】负责 iLink `getupdates` 持续拉取、服务端动态超时适配、
//! `-14` 会话超时主动 `notifyStart` 恢复、指数退避、连续断网重建连接池、凭证热更新与恢复态广播。

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use tokio::sync::{Notify, mpsc, watch};

use super::client::{
    DEFAULT_LONG_POLL_TIMEOUT_MS, GetUpdatesOutcome, SESSION_EXPIRED_ERRCODE, WechatClient,
    compute_next_poll_timeout_ms, extract_api_error_code,
};
use super::daemon::{BrokerAlert, BrokerOutboundTask, BrokerState, OutboundPayload};
use super::diag::{DaemonHealth, log_error, log_info, save_daemon_health};
use super::inbound::{InboundMediaKind, download_inbound_media, parse_inbound_message};
use super::ipc::{BrokerToClient, TransferredImage};
use super::router::RouteDecision;
use super::store::{
    WechatAccount, WechatContext, clear_sync_buf, load_account, load_sync_buf, save_context,
    save_sync_buf,
};

const POLL_BACKOFF_BASE_SECS: u64 = 2;
const POLL_BACKOFF_MAX_SECS: u64 = 30;
const EXPIRED_SILENT_RECOVERY_ATTEMPTS: u32 = 2;
const EXPIRED_SILENT_DELAY_SECS: u64 = 3;
const EXPIRED_BACKOFF_BASE_SECS: u64 = 10;
const EXPIRED_BACKOFF_MAX_SECS: u64 = 120;
const CLIENT_REBUILD_FAILURE_THRESHOLD: u32 = 3;
const CLIENT_REBUILD_TIMEOUT_THRESHOLD: u32 = 3;
const ERROR_BROADCAST_THRESHOLD: u32 = 5;

/// 【微信接入】【运行长轮询自愈主循环】持续拉取入站消息并自动处理超时、断网、会话重建与凭证热更新。
///
/// 参数:
/// - `state_dir`: 微信状态持久化目录
/// - `initial_account`: 启动时加载的微信账号凭证
/// - `shared_client`: 与出站协程共享的可热替换 `WechatClient`
/// - `state`: Broker 共享路由与连接表
/// - `outbound_tx`: 出站文本发送队列
/// - `idle_notify`: 客户端空表检测唤醒信号
/// - `reload_notify`: 凭证热重载即时唤醒信号
/// - `shutdown_rx`: 守护优雅退出信号
#[allow(clippy::too_many_arguments)]
pub(super) async fn run_poll_loop(
    state_dir: PathBuf,
    initial_account: WechatAccount,
    shared_client: Arc<RwLock<WechatClient>>,
    state: Arc<Mutex<BrokerState>>,
    outbound_tx: mpsc::UnboundedSender<BrokerOutboundTask>,
    idle_notify: Arc<Notify>,
    reload_notify: Arc<Notify>,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    let mut account = initial_account;
    let mut client = shared_client
        .read()
        .expect("wechat client lock poisoned")
        .clone();
    let mut updates_buf = load_sync_buf(&state_dir, &account.account_id)
        .ok()
        .flatten();
    let mut poll_timeout_ms = DEFAULT_LONG_POLL_TIMEOUT_MS;
    let mut consecutive_failures: u32 = 0;
    let mut consecutive_timeouts: u32 = 0;
    let mut session_expired_attempts: u32 = 0;
    let mut health = DaemonHealth::starting(account.account_id.clone(), poll_timeout_ms);
    let _ = save_daemon_health(&state_dir, &health);

    // 1. 启动阶段主动调用 notifyStart 建立服务端渠道会话，失败仅记录日志不阻断轮询
    log_info(
        &state_dir,
        "守护启动",
        &format!(
            "开始长轮询，账号={}，已加载历史游标={}",
            account.account_id,
            updates_buf.is_some()
        ),
    );
    notify_start_best_effort(&state_dir, &client, "启动建连").await;

    loop {
        if *shutdown_rx.borrow() {
            break;
        }

        // 2. 每轮前检查磁盘凭证是否已通过扫码更新，支持免重启热切换账号与令牌
        if try_hot_reload_account(
            &state_dir,
            &mut account,
            &mut client,
            &shared_client,
            &state,
            &mut updates_buf,
            &mut health,
            poll_timeout_ms,
        )
        .await
        {
            consecutive_failures = 0;
            consecutive_timeouts = 0;
            session_expired_attempts = 0;
        }

        // 3. 发起单次长轮询，允许被优雅停机或凭证热重载信号即时打断
        let poll_outcome = tokio::select! {
            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() {
                    break;
                }
                continue;
            }
            _ = reload_notify.notified() => {
                if account_changed_on_disk(&state_dir, &account) {
                    continue;
                }
                // 磁盘凭证未变更时继续进入下一轮，避免无谓等待
                continue;
            }
            res = client.get_updates(updates_buf.as_deref(), Duration::from_millis(poll_timeout_ms)) => res,
        };

        match poll_outcome {
            Ok(GetUpdatesOutcome::PollTimeout) => {
                // 4a. 客户端长轮询超时属于空闲正常结束，保留原游标无感续询；连续多次超时则重建连接池防半开黑洞
                consecutive_timeouts = consecutive_timeouts.saturating_add(1);
                if consecutive_timeouts >= CLIENT_REBUILD_TIMEOUT_THRESHOLD {
                    consecutive_timeouts = 0;
                    client = rebuild_shared_client(&shared_client, &client);
                    log_info(
                        &state_dir,
                        "连接池自愈",
                        &format!(
                            "连续 {CLIENT_REBUILD_TIMEOUT_THRESHOLD} 次长轮询超时无响应，已重建 HTTP 连接池防半开断链"
                        ),
                    );
                }
            }
            Ok(GetUpdatesOutcome::Response(resp)) => {
                consecutive_timeouts = 0;
                // 4b. 动态适配服务端下发的 longpolling_timeout_ms
                if let Some(server_ms) = resp
                    .get("longpolling_timeout_ms")
                    .and_then(serde_json::Value::as_i64)
                    && let Some(next_ms) = compute_next_poll_timeout_ms(server_ms)
                    && next_ms != poll_timeout_ms
                {
                    poll_timeout_ms = next_ms;
                    log_info(
                        &state_dir,
                        "超时适配",
                        &format!(
                            "服务端建议长轮询超时 {server_ms}ms，已调整客户端超时为 {next_ms}ms"
                        ),
                    );
                }

                if let Some(code) = extract_api_error_code(&resp) {
                    let errmsg = resp
                        .get("errmsg")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("");
                    if code == SESSION_EXPIRED_ERRCODE {
                        session_expired_attempts = session_expired_attempts.saturating_add(1);
                        consecutive_failures = consecutive_failures.saturating_add(1);
                        log_error(
                            &state_dir,
                            "会话超时",
                            &format!(
                                "getupdates 返回 -14（第 {session_expired_attempts} 次），errmsg={errmsg}"
                            ),
                        );

                        // 5a. 先检查是否已有扫码写入的新凭证，若已更新则立刻切换恢复
                        if try_hot_reload_account(
                            &state_dir,
                            &mut account,
                            &mut client,
                            &shared_client,
                            &state,
                            &mut updates_buf,
                            &mut health,
                            poll_timeout_ms,
                        )
                        .await
                        {
                            consecutive_failures = 0;
                            session_expired_attempts = 0;
                            continue;
                        }

                        // 5b. 重建 HTTP 连接池并主动调用 notifyStart 尝试重建服务端会话
                        client = rebuild_shared_client(&shared_client, &client);
                        let recovered_start =
                            notify_start_best_effort(&state_dir, &client, "会话自愈").await;
                        if session_expired_attempts >= EXPIRED_SILENT_RECOVERY_ATTEMPTS {
                            updates_buf = None;
                            clear_sync_buf(&state_dir);
                        }

                        if recovered_start
                            && session_expired_attempts <= EXPIRED_SILENT_RECOVERY_ATTEMPTS
                        {
                            health.mark_failure(
                                "recovering",
                                format!("收到 -14，已执行 notifyStart 自愈重试（第 {session_expired_attempts} 次）"),
                                consecutive_failures,
                            );
                            let _ = save_daemon_health(&state_dir, &health);
                            sleep_interruptible(
                                &mut shutdown_rx,
                                &reload_notify,
                                Duration::from_secs(EXPIRED_SILENT_DELAY_SECS),
                            )
                            .await;
                        } else {
                            let alert_msg = format!(
                                "微信登录会话已过期（{}），请重新扫码（守护将持续尝试自动恢复）",
                                account.account_id
                            );
                            health.mark_failure(
                                "session_expired",
                                alert_msg.clone(),
                                consecutive_failures,
                            );
                            let _ = save_daemon_health(&state_dir, &health);
                            broadcast_alert_once(&state, true, alert_msg);
                            let delay = compute_expired_backoff(session_expired_attempts);
                            sleep_interruptible(&mut shutdown_rx, &reload_notify, delay).await;
                        }
                        continue;
                    }

                    // 5c. 其他非零业务错误码按指数退避重试，连续失败时重建 HTTP 连接池
                    consecutive_failures = consecutive_failures.saturating_add(1);
                    let err_summary = format!("iLink 接口返回业务错误 code={code} errmsg={errmsg}");
                    log_error(&state_dir, "轮询异常", &err_summary);
                    health.mark_failure("error", err_summary.clone(), consecutive_failures);
                    let _ = save_daemon_health(&state_dir, &health);
                    if consecutive_failures.is_multiple_of(CLIENT_REBUILD_FAILURE_THRESHOLD) {
                        client = rebuild_shared_client(&shared_client, &client);
                        log_info(
                            &state_dir,
                            "连接池自愈",
                            "连续业务错误达到阈值，已重建 HTTP 连接池",
                        );
                    }
                    if consecutive_failures == ERROR_BROADCAST_THRESHOLD {
                        broadcast_alert_once(
                            &state,
                            false,
                            format!("微信长轮询连续异常：{err_summary}"),
                        );
                    }
                    let delay = compute_retry_backoff(consecutive_failures);
                    sleep_interruptible(&mut shutdown_rx, &reload_notify, delay).await;
                    continue;
                }

                // 6. 轮询成功：归零故障计数，若此前处于降级/过期态则向所有 TUI 实例广播自动恢复
                if consecutive_failures > 0 || session_expired_attempts > 0 {
                    log_info(
                        &state_dir,
                        "连接恢复",
                        &format!("长轮询恢复正常（此前连续失败 {consecutive_failures} 次）"),
                    );
                }
                consecutive_failures = 0;
                session_expired_attempts = 0;
                health.mark_running(poll_timeout_ms);
                let _ = save_daemon_health(&state_dir, &health);
                broadcast_recovery_if_needed(&state, &account.account_id, "微信连接已自动恢复");

                // 7. 持久化非空同步游标，防止守护重启后游标回退
                if let Some(next_buf) = resp
                    .get("get_updates_buf")
                    .and_then(serde_json::Value::as_str)
                    .filter(|s| !s.is_empty())
                    && updates_buf.as_deref() != Some(next_buf)
                {
                    updates_buf = Some(next_buf.to_string());
                    let _ = save_sync_buf(&state_dir, &account.account_id, next_buf);
                }

                let Some(msgs) = resp.get("msgs").and_then(serde_json::Value::as_array) else {
                    continue;
                };
                for raw in msgs {
                    handle_inbound_raw_message(
                        &state_dir,
                        &client,
                        &state,
                        &outbound_tx,
                        &idle_notify,
                        raw,
                    )
                    .await;
                }
            }
            Err(err) => {
                // 8. 底层网络/TLS/解析异常：记录错误、按指数退避重试，连续失败后重建连接池
                consecutive_timeouts = 0;
                consecutive_failures = consecutive_failures.saturating_add(1);
                let err_summary = format!("{err:#}");
                log_error(
                    &state_dir,
                    "网络异常",
                    &format!("第 {consecutive_failures} 次长轮询失败：{err_summary}"),
                );
                health.mark_failure("error", err_summary.clone(), consecutive_failures);
                let _ = save_daemon_health(&state_dir, &health);
                if consecutive_failures.is_multiple_of(CLIENT_REBUILD_FAILURE_THRESHOLD) {
                    client = rebuild_shared_client(&shared_client, &client);
                    log_info(
                        &state_dir,
                        "连接池自愈",
                        &format!("连续 {consecutive_failures} 次网络异常，已重建 HTTP 连接池"),
                    );
                }
                if consecutive_failures == ERROR_BROADCAST_THRESHOLD {
                    broadcast_alert_once(
                        &state,
                        false,
                        format!("微信网络连接中断，正在重试：{err_summary}"),
                    );
                }
                let delay = compute_retry_backoff(consecutive_failures);
                sleep_interruptible(&mut shutdown_rx, &reload_notify, delay).await;
            }
        }
    }

    // 9. 守护优雅退出时向服务端发送 notifyStop 通知下线
    match client.notify_stop().await {
        Ok(_) => log_info(&state_dir, "守护停止", "已调用 notifyStop 通知服务端下线"),
        Err(err) => log_error(
            &state_dir,
            "守护停止",
            &format!("notifyStop 调用失败：{err:#}"),
        ),
    }
}

/// 处理单条入站消息：保存最新上下文、下载解密图片/附件并按会话路由分发给目标实例。
async fn handle_inbound_raw_message(
    state_dir: &Path,
    client: &WechatClient,
    state: &Arc<Mutex<BrokerState>>,
    outbound_tx: &mpsc::UnboundedSender<BrokerOutboundTask>,
    idle_notify: &Arc<Notify>,
    raw: &serde_json::Value,
) {
    let Some(parsed) = parse_inbound_message(raw) else {
        return;
    };
    // 1. 立即持久化最新 context_token，供回合推送与 CLI 发文件复用
    let ctx = WechatContext {
        to_user_id: parsed.from_user_id.clone(),
        context_token: parsed.context_token.clone(),
        updated_at: chrono::Utc::now().to_rfc3339(),
    };
    let _ = save_context(state_dir, &ctx);
    {
        let mut guard = state.lock().expect("broker state lock poisoned");
        guard.last_peer = Some(ctx);
    }

    // 2. 下载并解密入站图片（非图片附件落盘；下载有 30s 超时保护防止拖死长轮询）
    let mut images = Vec::new();
    let mut media_errors = Vec::new();
    for item in &parsed.media {
        if item.kind == InboundMediaKind::Image {
            match download_inbound_media(client, item).await {
                Ok(dl) => {
                    if let Some(img) = dl.image {
                        images.push(img);
                    } else {
                        media_errors.push(format!("微信图片无法识别格式：{}", dl.path.display()));
                    }
                }
                Err(err) => {
                    log_error(state_dir, "媒体下载", &format!("图片下载解密失败：{err:#}"));
                    media_errors.push(format!("微信图片下载解密失败：{err:#}"));
                }
            }
        } else if let Err(err) = download_inbound_media(client, item).await {
            log_error(state_dir, "媒体下载", &format!("附件下载失败：{err:#}"));
            media_errors.push(format!("微信附件下载失败：{err:#}"));
        }
    }
    if !media_errors.is_empty() {
        let _ = outbound_tx.send(BrokerOutboundTask {
            to_user_id: parsed.from_user_id.clone(),
            context_token: parsed.context_token.clone(),
            payload: OutboundPayload::Text(media_errors.join("\n")),
            source_instance: None,
        });
    }

    // 3. 经由路由器分发：管理指令/暂存回执直接回微信，用户正文原样送达目标实例
    let decision = {
        let mut guard = state.lock().expect("broker state lock poisoned");
        guard
            .router
            .route_inbound(&parsed.from_user_id, parsed.text, images)
    };
    match decision {
        RouteDecision::ReplyUser(reply) => {
            let _ = outbound_tx.send(BrokerOutboundTask {
                to_user_id: parsed.from_user_id,
                context_token: parsed.context_token,
                payload: OutboundPayload::Text(reply),
                source_instance: None,
            });
        }
        RouteDecision::DeliverToInstance {
            instance_id,
            text,
            images,
        } => {
            let payload = BrokerToClient::Inbound {
                from_user_id: parsed.from_user_id.clone(),
                context_token: parsed.context_token.clone(),
                text,
                images: images.into_iter().map(TransferredImage::from).collect(),
            };
            let delivered = {
                let mut guard = state.lock().expect("broker state lock poisoned");
                let ok = guard
                    .clients
                    .get(&instance_id)
                    .is_some_and(|tx| tx.send(payload).is_ok());
                if !ok {
                    guard.clients.remove(&instance_id);
                    guard.router.unregister(instance_id);
                }
                ok
            };
            if !delivered {
                idle_notify.notify_one();
                let _ = outbound_tx.send(BrokerOutboundTask {
                    to_user_id: parsed.from_user_id,
                    context_token: parsed.context_token,
                    payload: OutboundPayload::Text(format!(
                        "目标会话 #{instance_id} 已断开连接，请发送 /ls 查看当前在线会话。"
                    )),
                    source_instance: None,
                });
            }
        }
    }
}

/// 【微信接入】【凭证热更新检查】检测磁盘 `account.json` 是否发生变化，必要时重建客户端并调用 `notifyStart`。
#[allow(clippy::too_many_arguments)]
async fn try_hot_reload_account(
    state_dir: &Path,
    current_account: &mut WechatAccount,
    current_client: &mut WechatClient,
    shared_client: &Arc<RwLock<WechatClient>>,
    state: &Arc<Mutex<BrokerState>>,
    updates_buf: &mut Option<String>,
    health: &mut DaemonHealth,
    poll_timeout_ms: u64,
) -> bool {
    let Ok(Some(disk_account)) = load_account(state_dir) else {
        return false;
    };
    if !is_account_updated(current_account, &disk_account) {
        return false;
    }

    log_info(
        state_dir,
        "凭证热更新",
        &format!(
            "检测到新登录凭证（账号 {} -> {}），立即切换客户端并重置连接",
            current_account.account_id, disk_account.account_id
        ),
    );
    let new_client = WechatClient::from_account(&disk_account, Some(state_dir.to_path_buf()));
    {
        let mut guard = shared_client.write().expect("wechat client lock poisoned");
        *guard = new_client.clone();
    }
    let same_account = current_account.account_id == disk_account.account_id;
    *current_account = disk_account;
    *current_client = new_client;
    if !same_account {
        *updates_buf = load_sync_buf(state_dir, &current_account.account_id)
            .ok()
            .flatten();
    } else {
        *updates_buf = None;
        clear_sync_buf(state_dir);
    }

    {
        let mut guard = state.lock().expect("broker state lock poisoned");
        guard.account_id = current_account.account_id.clone();
        guard.account_saved_at = current_account.saved_at.clone();
    }
    health.account_id = current_account.account_id.clone();
    health.mark_running(poll_timeout_ms);
    let _ = save_daemon_health(state_dir, health);

    notify_start_best_effort(state_dir, current_client, "凭证热更新").await;
    broadcast_recovery_always(
        state,
        &current_account.account_id,
        "已热加载最新微信登录凭证",
    );
    true
}

fn account_changed_on_disk(state_dir: &Path, current: &WechatAccount) -> bool {
    matches!(
        load_account(state_dir),
        Ok(Some(disk)) if is_account_updated(current, &disk)
    )
}

fn is_account_updated(current: &WechatAccount, disk: &WechatAccount) -> bool {
    current.token != disk.token
        || current.account_id != disk.account_id
        || current.base_url != disk.base_url
        || current.cdn_base_url != disk.cdn_base_url
}

fn rebuild_shared_client(
    shared_client: &Arc<RwLock<WechatClient>>,
    current: &WechatClient,
) -> WechatClient {
    let fresh = current.with_fresh_http();
    let mut guard = shared_client.write().expect("wechat client lock poisoned");
    *guard = fresh.clone();
    fresh
}

async fn notify_start_best_effort(state_dir: &Path, client: &WechatClient, scene: &str) -> bool {
    match client.notify_start().await {
        Ok(resp) => {
            if let Some(code) = extract_api_error_code(&resp) {
                log_error(
                    state_dir,
                    scene,
                    &format!("notifyStart 返回业务错误 code={code} resp={resp}"),
                );
                false
            } else {
                log_info(state_dir, scene, "notifyStart 成功");
                true
            }
        }
        Err(err) => {
            log_error(state_dir, scene, &format!("notifyStart 调用失败：{err:#}"));
            false
        }
    }
}

/// 仅在状态发生变化时向所有在线实例广播异常告警，避免反复弹 Toast 刷屏。
fn broadcast_alert_once(state: &Arc<Mutex<BrokerState>>, expired: bool, message: String) {
    let clients = {
        let mut guard = state.lock().expect("broker state lock poisoned");
        let next = BrokerAlert {
            expired,
            message: message.clone(),
        };
        if guard.active_alert.as_ref() == Some(&next) {
            return;
        }
        guard.active_alert = Some(next);
        guard.clients.values().cloned().collect::<Vec<_>>()
    };
    for tx in clients {
        let _ = tx.send(BrokerToClient::DaemonStatus {
            healthy: false,
            expired,
            account_id: None,
            message: message.clone(),
        });
    }
}

/// 若此前存在异常告警，则在恢复正常后清除告警并通知所有在线 TUI 实例恢复 `Running` 状态。
fn broadcast_recovery_if_needed(state: &Arc<Mutex<BrokerState>>, account_id: &str, message: &str) {
    let clients = {
        let mut guard = state.lock().expect("broker state lock poisoned");
        if guard.active_alert.take().is_none() {
            return;
        }
        guard.clients.values().cloned().collect::<Vec<_>>()
    };
    for tx in clients {
        let _ = tx.send(BrokerToClient::DaemonStatus {
            healthy: true,
            expired: false,
            account_id: Some(account_id.to_string()),
            message: message.to_string(),
        });
    }
}

fn broadcast_recovery_always(state: &Arc<Mutex<BrokerState>>, account_id: &str, message: &str) {
    let clients = {
        let mut guard = state.lock().expect("broker state lock poisoned");
        guard.active_alert = None;
        guard.clients.values().cloned().collect::<Vec<_>>()
    };
    for tx in clients {
        let _ = tx.send(BrokerToClient::DaemonStatus {
            healthy: true,
            expired: false,
            account_id: Some(account_id.to_string()),
            message: message.to_string(),
        });
    }
}

/// 计算常规网络/接口异常的指数退避时长（2s -> 4s -> 8s -> 16s -> 30s）。
///
/// 参数:
/// - `failures`: 当前连续失败次数
///
/// 返回:
/// - 退避等待时长
pub(crate) fn compute_retry_backoff(failures: u32) -> Duration {
    let shift = failures.saturating_sub(1).min(4);
    let secs = POLL_BACKOFF_BASE_SECS
        .saturating_mul(1u64 << shift)
        .min(POLL_BACKOFF_MAX_SECS);
    Duration::from_secs(secs)
}

/// 计算持久 `-14` 会话过期的指数退避时长（10s -> 20s -> 40s -> 80s -> 120s）。
///
/// 参数:
/// - `attempts`: 连续 `-14` 次数
///
/// 返回:
/// - 退避等待时长
pub(crate) fn compute_expired_backoff(attempts: u32) -> Duration {
    let effective = attempts.saturating_sub(EXPIRED_SILENT_RECOVERY_ATTEMPTS);
    let shift = effective.saturating_sub(1).min(4);
    let secs = EXPIRED_BACKOFF_BASE_SECS
        .saturating_mul(1u64 << shift)
        .min(EXPIRED_BACKOFF_MAX_SECS);
    Duration::from_secs(secs)
}

async fn sleep_interruptible(
    shutdown_rx: &mut watch::Receiver<bool>,
    reload_notify: &Arc<Notify>,
    delay: Duration,
) {
    tokio::select! {
        _ = shutdown_rx.changed() => {}
        _ = reload_notify.notified() => {}
        _ = tokio::time::sleep(delay) => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn computes_bounded_exponential_backoffs() {
        assert_eq!(compute_retry_backoff(1), Duration::from_secs(2));
        assert_eq!(compute_retry_backoff(2), Duration::from_secs(4));
        assert_eq!(compute_retry_backoff(3), Duration::from_secs(8));
        assert_eq!(compute_retry_backoff(4), Duration::from_secs(16));
        assert_eq!(compute_retry_backoff(5), Duration::from_secs(30));
        assert_eq!(compute_retry_backoff(20), Duration::from_secs(30));

        assert_eq!(compute_expired_backoff(3), Duration::from_secs(10));
        assert_eq!(compute_expired_backoff(4), Duration::from_secs(20));
        assert_eq!(compute_expired_backoff(5), Duration::from_secs(40));
        assert_eq!(compute_expired_backoff(6), Duration::from_secs(80));
        assert_eq!(compute_expired_backoff(7), Duration::from_secs(120));
        assert_eq!(compute_expired_backoff(20), Duration::from_secs(120));
    }
}
