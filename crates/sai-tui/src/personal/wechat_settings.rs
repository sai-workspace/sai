//! 【微信接入】【网页连接】管理本机网关的扫码、暂停及默认 Bot，不向浏览器返回微信账号凭据。

use super::daemon_wechat::{DaemonWechatGuard, start_daemon_wechat_bridge};
use crate::wechat::{
    WechatBridgeState,
    login::{WechatLoginEvent, WechatLoginPhase, spawn_login},
    store,
};
use sai_core::kernel::{BuiltinLaunchConfig, personal::BotStore};
use sai_server::{
    SaiServerHandle,
    http::routes_wechat::{Command, Status},
    personal::supervisor::BotSupervisor,
    qr::QrMatrix,
};
use serde::{Deserialize, Serialize};
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
};
use tokio::sync::{mpsc, oneshot};

#[derive(Serialize, Deserialize, Clone)]
struct Preferences {
    enabled: bool,
    bot_id: Option<String>,
}

struct Login {
    device: String,
    phase: &'static str,
    qr: Option<Vec<bool>>,
    verify: mpsc::UnboundedSender<String>,
    _cancel: oneshot::Sender<()>,
}

struct Panel {
    dir: PathBuf,
    cwd: PathBuf,
    launch: BuiltinLaunchConfig,
    supervisor: Arc<BotSupervisor>,
    prefs: Preferences,
    bridge: Option<DaemonWechatGuard>,
    login: Option<Login>,
}

/// 【微信接入】【装配面板】传入网关、工作目录、模型配置和自动连接开关，挂载配对设备的微信设置。
pub fn install(
    handle: &SaiServerHandle,
    cwd: PathBuf,
    launch: BuiltinLaunchConfig,
    auto_connect: bool,
) {
    let Ok(dir) = store::default_state_dir() else {
        return;
    };
    install_at(handle, cwd, launch, auto_connect, dir);
}

/// 【微信接入】【恢复设置】传入宿主、工作目录、模型配置、自动连接开关和微信目录，恢复本次启动状态。
fn install_at(
    handle: &SaiServerHandle,
    cwd: PathBuf,
    launch: BuiltinLaunchConfig,
    auto_connect: bool,
    dir: PathBuf,
) {
    let mut prefs = match std::fs::read(dir.join("gateway.json")) {
        Ok(raw) => serde_json::from_slice(&raw).unwrap_or(Preferences {
            enabled: false,
            bot_id: None,
        }),
        Err(e) => Preferences {
            enabled: e.kind() == std::io::ErrorKind::NotFound,
            bot_id: None,
        },
    };
    // 1. 【微信接入】【启动暂停】本次不自动连接时仍保留面板和默认机器人，不改写磁盘偏好
    prefs.enabled &= auto_connect;
    let mut panel = Panel {
        dir,
        cwd,
        launch,
        supervisor: handle.bot_supervisor(),
        prefs,
        bridge: None,
        login: None,
    };
    panel.connect();
    let panel = Arc::new(Mutex::new(panel));
    handle.register_wechat(Arc::new(move |device, cmd| {
        let mut state = panel.lock().map_err(|_| "微信状态不可用")?;
        if let Some(command) = cmd {
            state.apply(&panel, device, command)?;
        }
        Ok(state.snapshot(device))
    }));
}

impl Panel {
    /// 【微信接入】【连接路由】无参数，根据本机设置停止旧连接并按需注册新实例。
    fn connect(&mut self) {
        self.bridge = None;
        if self.prefs.enabled {
            self.bridge = start_daemon_wechat_bridge(
                self.cwd.clone(),
                self.launch.clone(),
                self.supervisor.clone(),
                self.prefs.bot_id.clone(),
            );
        }
    }

    /// 【微信接入】【保存设置】传入目标偏好，成功写入后再切换当前连接。
    fn configure(&mut self, prefs: Preferences) -> Result<(), &'static str> {
        if prefs.enabled
            && let Some(id) = &prefs.bot_id
        {
            let profile = BotStore::default_store()
                .load_bot(id)
                .ok()
                .flatten()
                .ok_or("找不到指定的机器人")?;
            if !profile.config.enabled
                || !profile.config.auto_connect_im
                || profile.config.id != *id
            {
                return Err("请先启用机器人及其消息接入");
            }
        }
        std::fs::create_dir_all(&self.dir).map_err(|_| "无法创建微信目录")?;
        store::write_json_atomic(&self.dir.join("gateway.json"), &prefs)
            .map_err(|_| "无法保存微信设置")?;
        self.prefs = prefs;
        if self.prefs.enabled
            && let Some(bridge) = &self.bridge
        {
            bridge.focus.send_replace(self.prefs.bot_id.clone());
        } else {
            self.connect();
        }
        Ok(())
    }

    /// 【微信接入】【处理动作】传入共享面板、配对设备和动作，返回提交结果，拒绝其他设备接管扫码。
    fn apply(
        &mut self,
        panel: &Arc<Mutex<Self>>,
        device: &str,
        cmd: Command,
    ) -> Result<(), &'static str> {
        if self
            .login
            .as_ref()
            .is_some_and(|l| l.device != device && !matches!(l.phase, "failed" | "expired"))
        {
            return Err("另一台设备正在扫码，请稍后再试");
        }
        match cmd {
            Command::Configure { enabled, bot_id } => {
                self.configure(Preferences { enabled, bot_id })?;
                self.login = None;
            }
            Command::Cancel {} => self.login = None,
            Command::Verify { code } => {
                let login = self
                    .login
                    .as_mut()
                    .filter(|l| l.phase == "verify")
                    .ok_or("当前无需验证码")?;
                if !(1..=16).contains(&code.len()) || !code.bytes().all(|b| b.is_ascii_digit()) {
                    return Err("验证码格式错误");
                }
                login.verify.send(code).map_err(|_| "请重新扫码")?;
                login.phase = "scanned";
            }
            Command::Login {} => {
                // 1. 为本次扫码创建独立通道，替换旧申请时自动取消轮询
                let (events, mut rx) = mpsc::unbounded_channel();
                let (verify, verify_rx) = mpsc::unbounded_channel();
                let (cancel, cancel_rx) = oneshot::channel();
                self.login = Some(Login {
                    device: device.into(),
                    phase: "loading",
                    qr: None,
                    verify: verify.clone(),
                    _cancel: cancel,
                });
                spawn_login(None, events, verify_rx, cancel_rx);
                let weak = Arc::downgrade(panel);
                tokio::spawn(async move {
                    while let Some(event) = rx.recv().await {
                        let Some(shared) = weak.upgrade() else { break };
                        let Ok(mut panel) = shared.lock() else { break };
                        if !panel
                            .login
                            .as_ref()
                            .is_some_and(|l| l.verify.same_channel(&verify))
                        {
                            break;
                        }
                        panel.receive(event);
                    }
                });
            }
        }
        Ok(())
    }

    /// 【微信接入】【扫码进度】传入当前扫码事件，确认成功后保存账号并即时连接，失败仅公开阶段。
    fn receive(&mut self, event: WechatLoginEvent) {
        let Some(login) = self.login.as_mut() else {
            return;
        };
        match event {
            WechatLoginEvent::QrReady { qr_url, .. } => {
                login.qr = QrMatrix::encode(&qr_url).ok().map(|q| q.modules);
                login.phase = if login.qr.is_some() {
                    "waiting"
                } else {
                    "failed"
                };
            }
            WechatLoginEvent::Phase { phase, .. } => {
                login.phase = match phase {
                    WechatLoginPhase::Waiting | WechatLoginPhase::Scanned => "scanned",
                    WechatLoginPhase::NeedVerifyCode => "verify",
                    WechatLoginPhase::Expired => "expired",
                    WechatLoginPhase::Loading => "loading",
                    WechatLoginPhase::Failed => "failed",
                }
            }
            WechatLoginEvent::Failed(_) => login.phase = "failed",
            WechatLoginEvent::Confirmed(account) => {
                let changed = store::load_account(&self.dir)
                    .ok()
                    .flatten()
                    .is_some_and(|old| old.account_id != account.account_id);
                if store::save_account(&self.dir, &account).is_err() {
                    login.phase = "failed";
                    return;
                }
                if changed {
                    store::clear_sync_buf(&self.dir);
                    let _ = std::fs::remove_file(self.dir.join("context.json"));
                }
                if self
                    .configure(Preferences {
                        enabled: true,
                        bot_id: self.prefs.bot_id.clone(),
                    })
                    .is_err()
                {
                    if let Some(login) = self.login.as_mut() {
                        login.phase = "failed";
                    }
                    return;
                }
                if let Some(guard) = &self.bridge {
                    guard.bridge.reload_account();
                }
                self.login = None;
            }
        }
    }

    /// 【微信接入】【面板快照】传入设备编号，返回遮蔽账号、实际桥接状态和仅申请设备可见的二维码。
    fn snapshot(&self, device: &str) -> Status {
        let account = store::load_account(&self.dir).ok().flatten().map(|a| {
            let chars: Vec<_> = a.account_id.chars().collect();
            format!(
                "••••{}",
                chars
                    .iter()
                    .skip(chars.len().saturating_sub(4).max(1))
                    .collect::<String>()
            )
        });
        let connection = match &self.bridge {
            None if account.is_none() => "offline",
            None if !self.prefs.enabled => "paused",
            None => "error",
            Some(guard) => match &*guard.status.borrow() {
                WechatBridgeState::Running { .. } => "online",
                WechatBridgeState::Starting => "starting",
                WechatBridgeState::SessionExpired { .. } => "expired",
                _ => "error",
            },
        };
        let login = self.login.as_ref().filter(|l| l.device == device);
        Status {
            available: true,
            enabled: self.prefs.enabled,
            bot_id: self.prefs.bot_id.clone(),
            account,
            connection,
            login: login.map(|l| l.phase),
            qr: login
                .filter(|l| l.phase == "waiting")
                .and_then(|l| l.qr.clone()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 【微信接入】【启动暂停】无参数，验证关闭自动连接时仍能通过已配对设备读取面板，且不改写已保存的偏好。
    #[tokio::test]
    async fn paused_start_keeps_the_paired_wechat_panel_available() {
        use sai_server::protocol::auth::{
            PairClaimRequest, PairClaimResponse, PairClientType, PairSubmitRequest,
            PairSubmitResponse,
        };
        let root = std::env::temp_dir().join(format!("sai-wx-paused-{}", rand::random::<u64>()));
        std::fs::create_dir_all(&root).unwrap();
        let server = SaiServerHandle::start(sai_server::SaiServerConfig {
            bind_addr: std::net::Ipv4Addr::LOCALHOST.into(),
            port: 0,
            enable_lan_relocate: false,
            write_lock_file: false,
            device_store_path: Some(root.join("devices.json")),
            personal_root: Some(root.join("state")),
            default_cwd: root.clone(),
            initial_tunnel_mode: sai_server::protocol::dto::TunnelMode::LocalOnly,
            ..Default::default()
        })
        .await
        .unwrap();
        let prefs_path = root.join("gateway.json");
        let saved = br#"{"enabled":true,"bot_id":"local"}"#;
        std::fs::write(&prefs_path, saved).unwrap();
        install_at(
            &server,
            root.clone(),
            Default::default(),
            false,
            root.clone(),
        );

        // 1. 通过真实配对流程获取本次测试设备的访问权限
        let url = format!("http://127.0.0.1:{}/api/v1", server.gateway_port());
        let client = reqwest::Client::new();
        let panel = format!("{url}/wechat");
        assert_eq!(client.get(&panel).send().await.unwrap().status(), 401);
        let submitted: PairSubmitResponse = client
            .post(format!("{url}/public-access/pair"))
            .json(&PairSubmitRequest {
                secret: server.issue_pairing().secret,
                name: Some("test".into()),
                client_type: Some(PairClientType::Native),
            })
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        server.approve_pair(&submitted.id).unwrap();
        let claim: PairClaimResponse = client
            .post(format!("{url}/public-access/claim"))
            .json(&PairClaimRequest {
                id: submitted.id,
                claim_secret: submitted.claim_secret,
            })
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let token = claim.token.unwrap();
        let view: serde_json::Value = client
            .get(&panel)
            .bearer_auth(&token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(view["available"], true);
        assert_eq!(view["connection"], "offline");
        assert_eq!(view["enabled"], false);
        assert_eq!(view["bot_id"], "local");

        // 2. 已有账号显示可恢复的暂停状态，读取面板不会触发登录或覆盖偏好
        store::save_account(
            &root,
            &store::WechatAccount {
                account_id: "test-1234".into(),
                token: "test-secret".into(),
                base_url: String::new(),
                cdn_base_url: String::new(),
                user_id: None,
                saved_at: String::new(),
            },
        )
        .unwrap();
        let view: serde_json::Value = client
            .get(&panel)
            .bearer_auth(&token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(view["connection"], "paused");
        assert_eq!(view["account"], "••••1234");
        assert!(!view.to_string().contains("test-secret"));
        assert_eq!(std::fs::read(&prefs_path).unwrap(), saved);
        let view: serde_json::Value = client
            .post(&panel)
            .bearer_auth(&token)
            .json(&serde_json::json!({"action":"configure","enabled":false,"bot_id":null}))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(view["enabled"], false);
        assert!(view["bot_id"].is_null());
        server.shutdown().await;
        let _ = std::fs::remove_dir_all(root);
    }

    /// 【微信接入】【扫码隔离】无参数，模拟扫码和验证码事件，核对设备隔离、取消、账号遮蔽与暂停持久化。
    #[tokio::test]
    async fn pairing_is_device_scoped_and_cancellable() {
        let root = std::env::temp_dir().join(format!("sai-web-wx-{}", rand::random::<u64>()));
        std::fs::create_dir_all(&root).unwrap();
        let server = SaiServerHandle::start(sai_server::SaiServerConfig {
            bind_addr: std::net::Ipv4Addr::LOCALHOST.into(),
            port: 0,
            enable_lan_relocate: false,
            write_lock_file: false,
            device_store_path: Some(root.join("devices.json")),
            personal_root: Some(root.join("state")),
            default_cwd: root.clone(),
            initial_tunnel_mode: sai_server::protocol::dto::TunnelMode::LocalOnly,
            ..Default::default()
        })
        .await
        .unwrap();
        let (cancel, mut cancelled) = oneshot::channel();
        let (verify, mut codes) = mpsc::unbounded_channel();
        let shared = Arc::new(Mutex::new(Panel {
            dir: root.clone(),
            cwd: root.clone(),
            launch: Default::default(),
            supervisor: server.bot_supervisor(),
            prefs: Preferences {
                enabled: false,
                bot_id: None,
            },
            bridge: None,
            login: Some(Login {
                device: "a".into(),
                phase: "loading",
                qr: None,
                verify,
                _cancel: cancel,
            }),
        }));
        {
            let mut p = shared.lock().unwrap();
            p.receive(WechatLoginEvent::QrReady {
                qr_url: "local-test".into(),
                qr_lines: vec![],
            });
            assert!(p.snapshot("a").qr.is_some());
            assert!(p.snapshot("b").qr.is_none());
            assert!(p.apply(&shared, "b", Command::Cancel {}).is_err());
            p.receive(WechatLoginEvent::Phase {
                phase: WechatLoginPhase::NeedVerifyCode,
                message: String::new(),
            });
            assert!(
                p.apply(
                    &shared,
                    "b",
                    Command::Verify {
                        code: "1212".into()
                    }
                )
                .is_err()
            );
            p.apply(
                &shared,
                "a",
                Command::Verify {
                    code: "1234".into(),
                },
            )
            .unwrap();
            assert_eq!(codes.try_recv().unwrap(), "1234");
            p.apply(&shared, "a", Command::Cancel {}).unwrap();
            assert!(matches!(
                cancelled.try_recv(),
                Err(oneshot::error::TryRecvError::Closed)
            ));
            let account = store::WechatAccount {
                account_id: "local-account-1234".into(),
                token: "test-only".into(),
                base_url: String::new(),
                cdn_base_url: String::new(),
                user_id: None,
                saved_at: String::new(),
            };
            p.receive(WechatLoginEvent::Confirmed(account.clone()));
            assert!(store::load_account(&root).unwrap().is_none());
            store::save_account(&root, &account).unwrap();
            p.apply(
                &shared,
                "a",
                Command::Configure {
                    enabled: false,
                    bot_id: None,
                },
            )
            .unwrap();
            let view = p.snapshot("a");
            assert_eq!(view.connection, "paused");
            assert_eq!(view.account.as_deref(), Some("••••1234"));
            assert!(!serde_json::to_string(&view).unwrap().contains("test-only"));
            let config: Preferences =
                serde_json::from_slice(&std::fs::read(root.join("gateway.json")).unwrap()).unwrap();
            assert!(!config.enabled);
        }
        server.shutdown().await;
        let _ = std::fs::remove_dir_all(root);
    }
}
