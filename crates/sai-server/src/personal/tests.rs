//! 【Personal Agent】【M4 守护网关集成单测】验证三向正交授权、HMAC-SHA256 Webhook 验签与离线队列，
//! 以及 `/api/v1/bots`、`/api/v1/inbox`、`/api/v1/up-next`、`/api/v1/webhooks/{bot_id}` 端到端 HTTP 闭环。

use std::net::{IpAddr, Ipv4Addr};

use chrono::Utc;
use serde_json::json;

use crate::auth::mac::random_secret;
use crate::{SaiServerConfig, SaiServerHandle};

use super::authz::{AuthzCheckRequest, AuthzDecision, OrthogonalPolicy, evaluate_orthogonal_authz};
use super::webhooks::{compute_webhook_signature, verify_webhook_request};

#[test]
fn orthogonal_authz_enforces_channel_workspace_and_connector_independently() {
    let ws_root = std::env::temp_dir().join("sai-authz-ws-demo");
    let _ = std::fs::create_dir_all(&ws_root);
    let child = ws_root.join("repo-a");
    let _ = std::fs::create_dir_all(&child);
    let outside = std::env::temp_dir().join("sai-authz-outside");
    let _ = std::fs::create_dir_all(&outside);

    let policy = OrthogonalPolicy {
        allowed_channels: vec!["wechat".into(), "mobile".into()],
        allowed_workspaces: vec![ws_root.clone()],
        allowed_connectors: vec!["github".into()],
    };

    // 1. 三维度全部匹配 -> 放行
    assert_eq!(
        evaluate_orthogonal_authz(
            &policy,
            &AuthzCheckRequest {
                channel: "wechat",
                workspace: Some(&child),
                connector: Some("github"),
            }
        ),
        AuthzDecision::Allow
    );

    // 2. 通道合法但工作区越界 -> 拒绝 workspace 维度
    assert!(matches!(
        evaluate_orthogonal_authz(
            &policy,
            &AuthzCheckRequest {
                channel: "wechat",
                workspace: Some(&outside),
                connector: Some("github"),
            }
        ),
        AuthzDecision::Deny {
            dimension: "workspace",
            ..
        }
    ));

    // 3. 通道与工作区合法但连接器未授权 -> 拒绝 connector 维度
    assert!(matches!(
        evaluate_orthogonal_authz(
            &policy,
            &AuthzCheckRequest {
                channel: "mobile",
                workspace: Some(&child),
                connector: Some("stripe"),
            }
        ),
        AuthzDecision::Deny {
            dimension: "connector",
            ..
        }
    ));

    // 4. 未授权通道 -> 拒绝 channel 维度
    assert!(matches!(
        evaluate_orthogonal_authz(
            &policy,
            &AuthzCheckRequest {
                channel: "webhook",
                workspace: None,
                connector: None,
            }
        ),
        AuthzDecision::Deny {
            dimension: "channel",
            ..
        }
    ));

    let _ = std::fs::remove_dir_all(&ws_root);
    let _ = std::fs::remove_dir_all(&outside);
}

#[test]
fn webhook_hmac_verification_blocks_invalid_signature_and_stale_replay() {
    let body = br#"{"event":"ci_failed","branch":"main"}"#;
    let secret = "whsec_unit_test_secret";
    let now = Utc::now().timestamp();
    let sig = compute_webhook_signature(secret, body);

    assert!(verify_webhook_request(secret, Some(&sig), Some(&now.to_string()), body, now).is_ok());
    assert!(verify_webhook_request(secret, Some("sha256=deadbeef"), None, body, now).is_err());
    assert!(verify_webhook_request(secret, None, None, body, now).is_err());
    assert!(
        verify_webhook_request(
            secret,
            Some(&sig),
            Some(&(now - 900).to_string()),
            body,
            now
        )
        .is_err()
    );
}

#[tokio::test]
async fn personal_http_endpoints_and_hmac_webhook_end_to_end() {
    let tmp = std::env::temp_dir().join(format!("sai_personal_srv_{}", random_secret(6)));
    std::fs::create_dir_all(&tmp).unwrap();

    let server = SaiServerHandle::start(SaiServerConfig {
        bind_addr: IpAddr::V4(Ipv4Addr::LOCALHOST),
        port: 0,
        enable_lan_relocate: false,
        write_lock_file: false,
        device_store_path: Some(tmp.join("devices.json")),
        personal_root: Some(tmp.join("personal")),
        h5_dir: None,
        default_cwd: tmp.clone(),
        ..SaiServerConfig::default()
    })
    .await
    .expect("启动 Personal Agent 测试网关失败");

    let base = format!("http://127.0.0.1:{}", server.gateway_port());
    let token = server.local_control_token().to_owned();
    let http = reqwest::Client::new();

    // 1. 通过 POST /api/v1/bots 创建 Bot
    let resp = http
        .post(format!("{base}/api/v1/bots"))
        .bearer_auth(&token)
        .json(&json!({
            "id": "ci-watcher",
            "name": "CI Watcher",
            "description": "监控 CI 失败",
            "soul": "仅在构建失败时提醒",
            "memory": "初始记忆"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::CREATED);

    // 2. 配置该 Bot 的 WEBHOOK_SECRET，验证错误签名被 401 拒绝、正确签名入队并写入 Needs You
    server
        .state
        .personal
        .scheduler
        .secrets
        .set_secret("bot:ci-watcher", "WEBHOOK_SECRET", "whsec_live_123")
        .unwrap();

    let payload = br#"{"workflow":"windows-release","conclusion":"failure"}"#;
    let bad = http
        .post(format!("{base}/api/v1/webhooks/ci-watcher"))
        .header("x-sai-signature", "sha256=0000")
        .body(payload.to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(bad.status(), reqwest::StatusCode::UNAUTHORIZED);

    let good_sig = compute_webhook_signature("whsec_live_123", payload);
    let ok = http
        .post(format!("{base}/api/v1/webhooks/ci-watcher"))
        .header("x-sai-signature", good_sig)
        .header("x-sai-source", "github")
        .header("x-sai-event", "workflow_run")
        .body(payload.to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(ok.status(), reqwest::StatusCode::ACCEPTED);
    assert_eq!(
        server
            .state
            .personal
            .webhooks
            .pending_count(Some("ci-watcher"))
            .unwrap(),
        1
    );

    // 3. 查询 GET /api/v1/inbox 并通过 POST /api/v1/inbox/{id}/resolve 采纳
    let inbox: serde_json::Value = http
        .get(format!("{base}/api/v1/inbox"))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let items = inbox["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    let item_id = items[0]["id"].as_str().unwrap();

    let resolved = http
        .post(format!("{base}/api/v1/inbox/{item_id}/resolve"))
        .bearer_auth(&token)
        .json(&json!({ "action": "accept" }))
        .send()
        .await
        .unwrap();
    assert_eq!(resolved.status(), reqwest::StatusCode::OK);

    // 4. 查询 GET /api/v1/up-next 与离线队列回放 drain_pending
    let up_next: serde_json::Value = http
        .get(format!("{base}/api/v1/up-next"))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(!up_next["items"].as_array().unwrap().is_empty());

    let drained = server
        .state
        .personal
        .webhooks
        .drain_pending(Some("ci-watcher"))
        .unwrap();
    assert_eq!(drained.len(), 1);
    assert_eq!(
        server
            .state
            .personal
            .webhooks
            .pending_count(Some("ci-watcher"))
            .unwrap(),
        0
    );

    server.shutdown().await;
    let _ = std::fs::remove_dir_all(&tmp);
}

struct StubDaemonLlm {
    reply: String,
}

impl sai_core::kernel::ai::LlmClient for StubDaemonLlm {
    fn stream<'a>(
        &'a self,
        model: &'a sai_core::kernel::ai::ModelSpec,
        _context: &'a sai_core::kernel::ai::LlmContext,
        _options: &'a sai_core::kernel::ai::StreamOptions,
        delta_tx: Option<tokio::sync::mpsc::UnboundedSender<sai_core::kernel::ai::StreamDelta>>,
        _cancel: tokio::sync::watch::Receiver<bool>,
    ) -> sai_core::kernel::ai::StreamFuture<'a> {
        let reply = self.reply.clone();
        Box::pin(async move {
            if let Some(tx) = delta_tx {
                let _ = tx.send(sai_core::kernel::ai::StreamDelta::Text(reply.clone()));
            }
            sai_core::kernel::ai::AssistantMessage {
                content: vec![sai_core::kernel::ai::ContentBlock::Text { text: reply }],
                api: model.api,
                provider: model.provider.clone(),
                model: model.id.clone(),
                usage: sai_core::kernel::ai::LlmUsage::default(),
                stop_reason: sai_core::kernel::ai::StopReason::Stop,
                error_message: None,
                timestamp: 1,
            }
        })
    }
}

#[tokio::test]
async fn daemon_automatically_executes_due_look_around_and_broadcasts_mobile_push() {
    let tmp = std::env::temp_dir().join(format!("sai_personal_auto_{}", random_secret(6)));
    let personal_root = tmp.join("personal");
    std::fs::create_dir_all(&personal_root).unwrap();

    // 1. 预先写入一个存在已到期 LookAround 任务的 Bot（不触发任何 HTTP 调用）
    let svc = super::PersonalDaemonService::with_root(personal_root.clone());
    let mut cfg =
        sai_core::kernel::personal::BotConfig::new_safe("auto-bot", "Auto Bot", "定时巡检")
            .unwrap();
    cfg.look_around.enabled = true;
    cfg.look_around.weekdays_only = false;
    cfg.look_around.interval_hours = 1;
    cfg.look_around.last_run_at = Some(Utc::now() - chrono::Duration::hours(3));
    cfg.memory_upkeep.enabled = false;
    svc.scheduler
        .bots
        .create_bot(cfg, "只读巡检仓库问题", "")
        .unwrap();

    // 2. 启动带桩 LLM 与 40ms 巡检周期的守护进程，并注册一台模拟手机推送设备
    let server = SaiServerHandle::start(SaiServerConfig {
        bind_addr: IpAddr::V4(Ipv4Addr::LOCALHOST),
        port: 0,
        enable_lan_relocate: false,
        write_lock_file: false,
        device_store_path: Some(tmp.join("devices.json")),
        personal_root: Some(personal_root),
        personal_tick_interval: Some(std::time::Duration::from_millis(40)),
        llm_override: Some(std::sync::Arc::new(StubDaemonLlm {
            reply: "自动巡检发现 README 中的失效链接，建议修复。".into(),
        })),
        launch: sai_core::kernel::BuiltinLaunchConfig {
            ephemeral: true,
            models_path: Some(tmp.join("models.json")),
            ..sai_core::kernel::BuiltinLaunchConfig::default()
        },
        h5_dir: None,
        default_cwd: tmp.clone(),
        ..SaiServerConfig::default()
    })
    .await
    .expect("启动自动调度测试守护进程失败");

    server.state.push.register("dev-phone-1", "Pixel".into());

    // 3. 等待守护进程自主触发 LookAround -> 自动写入 Needs You 收件箱
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(4);
    let mut found_item = None;
    while tokio::time::Instant::now() < deadline {
        if let Ok(items) = server
            .state
            .personal
            .scheduler
            .inbox
            .list_pending_now(Some("auto-bot"))
            && let Some(first) = items.into_iter().next()
        {
            found_item = Some(first);
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(40)).await;
    }
    let item = found_item.expect("sai daemon 应自动执行到期 LookAround 并将发现写入 Needs You");
    assert!(item.detail.contains("失效链接"));

    // 4. 验证手机端推送队列已自动收到对应通知
    let pulled = server
        .state
        .push
        .pull("dev-phone-1", 0, Some(1))
        .await
        .expect("设备已注册应返回推送拉取结果");
    assert!(
        !pulled.items.is_empty(),
        "新产生的 Needs You 巡检建议应自动广播至移动端推送队列"
    );

    server.shutdown().await;
    let _ = std::fs::remove_dir_all(&tmp);
}
