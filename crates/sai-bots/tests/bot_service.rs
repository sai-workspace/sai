//! 【本机 Bot 服务】【集成验证】隔离目录验证锁文件、鉴权、Web 登录、静态入口与启动不自动启用 Bot。

use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use sai_bots::BotService;
use sai_bots::auth::mac::{random_secret, sha256_hex};
use sai_bots::ipc::{ServerLockInfo, default_lock_path, read_lock_file};
use sai_core::kernel::personal::{BotConfig, BotStore};

const SANDBOX: &str = "SAI_TEST_BOT_HOME";

/// 【本机 Bot 服务】【隔离验证】从临时安装目录执行本测试，不修改测试进程的用户配置，也不依赖前端构建产物。
#[test]
fn bot_service_lock_auth_web_and_no_autostart() {
    if let Some(path) = std::env::var_os(SANDBOX) {
        let root = PathBuf::from(path);
        assert!(default_lock_path().starts_with(&root));
        assert!(sai_core::paths::kernel_bots_dir().starts_with(&root));
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                tokio::time::timeout(Duration::from_secs(40), verify_service(root))
                    .await
                    .unwrap();
            });
        return;
    }
    // 1. 在受信安装路径放置固定入口，在工作目录放置另一份内容，验证服务只使用前者
    let root = std::env::temp_dir().join(format!("sai_bots_it_{}", random_secret(8)));
    fs::create_dir(&root).unwrap();
    let root = root.canonicalize().unwrap();
    let install = root.join("bin");
    let work = root.join("project");
    let web = install.join("web");
    let hostile = work.join("apps/web/dist/web");
    fs::create_dir_all(&web).unwrap();
    fs::create_dir_all(&hostile).unwrap();
    fs::write(
        web.join("index.html"),
        "<script src='/web/assets/test.js'></script>",
    )
    .unwrap();
    fs::write(hostile.join("index.html"), "UNTRUSTED_CWD_STATIC").unwrap();
    let exe = install.join(format!("bot_service{}", std::env::consts::EXE_SUFFIX));
    fs::copy(std::env::current_exe().unwrap(), &exe).unwrap();
    let result = std::process::Command::new(exe)
        .env_clear()
        .env(SANDBOX, &root)
        .env("HOME", &root)
        .env("USERPROFILE", &root)
        .env("APPDATA", root.join("config"))
        .env("LOCALAPPDATA", root.join("data"))
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("XDG_DATA_HOME", root.join("data"))
        .env("XDG_CACHE_HOME", root.join("cache"))
        .env("PATH", "/usr/bin:/bin")
        .current_dir(work)
        .args([
            "--exact",
            std::thread::current().name().unwrap(),
            "--nocapture",
        ])
        .output()
        .unwrap();
    let _ = fs::remove_dir_all(root);
    assert!(
        result.status.success() && String::from_utf8_lossy(&result.stdout).contains("1 passed"),
        "{}\n{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
}

/// 【本机 Bot 服务】【接口验证】使用隔离目录 root 验证回环服务、审批边界和停机行为，不调用真实模型。
async fn verify_service(root: PathBuf) {
    // 2. 预置旧版远程设备存储，验证旧持久化设备不会自动获得本机权限
    let legacy_token = "legacy_remote_token";
    let legacy_devices = sai_core::paths::remote_server_dir().join("devices.json");
    fs::create_dir_all(legacy_devices.parent().unwrap()).unwrap();
    fs::write(
        &legacy_devices,
        serde_json::json!({
            "version": 1,
            "devices": [{
                "id": "legacy-browser",
                "name": "Legacy Browser",
                "clientType": "browser",
                "createdAt": 0,
                "expiresAt": 9_999_999_999_999i64,
                "tokenHash": sha256_hex(legacy_token),
            }]
        })
        .to_string(),
    )
    .unwrap();

    // 3. 预置一个 enabled && auto_start 的 Bot，服务启动不得自动上线
    let bots = BotStore::new(sai_core::paths::kernel_bots_dir());
    let mut cfg = BotConfig::new_workspace("demo", "Demo", "test").unwrap();
    cfg.enabled = true;
    cfg.auto_start = true;
    bots.create_bot(cfg, "", "").unwrap();

    let service = BotService::start(root.clone()).await.unwrap();
    let port = service.port();
    assert!(port > 0);
    let lock_path = default_lock_path();
    let lock: ServerLockInfo = read_lock_file(&lock_path).unwrap();
    assert_eq!(lock.gateway_port, port);
    assert_eq!(lock.pid, std::process::id());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&lock_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let dir_mode = fs::metadata(lock_path.parent().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(dir_mode, 0o700);
    }

    // 4. 活跃实例占用时第二个实例必须拒绝覆盖锁文件
    let conflict = BotService::start(root.clone()).await;
    assert!(conflict.is_err());

    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    let base = format!("http://127.0.0.1:{port}");

    // 5. 健康探针与未认证访问边界
    let health: serde_json::Value = client
        .get(format!("{base}/health"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(health["gatewayId"], lock.gateway_id);
    let unauth = client
        .get(format!("{base}/api/v1/bots"))
        .send()
        .await
        .unwrap();
    assert_eq!(unauth.status().as_u16(), 401);

    // 旧持久化设备 Cookie 与旧 Cookie 名不得获得本机权限
    for cookie in [
        format!("__Host-sai-remote={legacy_token}"),
        format!("sai_bots_local_api={legacy_token}"),
    ] {
        let legacy = client
            .get(format!("{base}/api/v1/bots"))
            .header("Cookie", &cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(legacy.status().as_u16(), 401);
        let status: serde_json::Value = client
            .get(format!("{base}/api/v1/public-access/session"))
            .header("Cookie", &cookie)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(status["authenticated"], false);
    }
    // 跨站访问会话状态必须被同源保护拒绝
    let cross_session = client
        .get(format!("{base}/api/v1/public-access/session"))
        .header("Sec-Fetch-Site", "cross-site")
        .send()
        .await
        .unwrap();
    assert_eq!(cross_session.status().as_u16(), 403);

    // 6. 本机控制令牌可驱动 AttachClient 所需接口，且 Bot 保持离线
    let runtime: serde_json::Value = client
        .get(format!("{base}/api/v1/bots/runtime"))
        .bearer_auth(&lock.local_control_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let bots_arr = runtime["bots"].as_array().unwrap();
    assert_eq!(bots_arr.len(), 1);
    assert_eq!(bots_arr[0]["bot_id"], "demo");
    assert_eq!(bots_arr[0]["online"], false);
    // 显式调用 start 才启动 Bot，且启动过程不触发任何计划领取
    let started = client
        .post(format!("{base}/api/v1/bots/demo/start"))
        .bearer_auth(&lock.local_control_token)
        .json(&serde_json::json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(started.status().as_u16(), 200);
    let started_body: serde_json::Value = started.json().await.unwrap();
    assert_eq!(started_body["session_id"], "bot_demo");
    let online: serde_json::Value = client
        .get(format!("{base}/api/v1/bots/runtime"))
        .bearer_auth(&lock.local_control_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(online["bots"][0]["online"], true);
    let sessions: serde_json::Value = client
        .get(format!("{base}/api/v1/sessions"))
        .bearer_auth(&lock.local_control_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(sessions["sessions"].is_array());
    let control_status = client
        .get(format!(
            "http://127.0.0.1:{}/api/v1/control/status",
            lock.control_port
        ))
        .header("X-Sai-Control-Token", &lock.local_control_token)
        .send()
        .await
        .unwrap();
    assert_eq!(control_status.status().as_u16(), 200);
    let forbidden_control = client
        .get(format!(
            "http://127.0.0.1:{}/api/v1/control/status",
            lock.control_port
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(forbidden_control.status().as_u16(), 403);

    // 7. 普通会话只能通过 hub 显式注册后访问，未注册会话不触发冷加载
    let unregistered = client
        .get(format!("{base}/api/v1/sessions/not-registered/history"))
        .bearer_auth(&lock.local_control_token)
        .send()
        .await
        .unwrap();
    assert_eq!(unregistered.status().as_u16(), 404);
    let hub = service.hub();
    let cwd = root.to_string_lossy().into_owned();
    hub.upsert_host_session(
        "test-host",
        "sai-tui",
        "sess-ordinary",
        "builtin",
        &cwd,
        "普通会话",
        false,
        None,
        None,
    );
    let registered = client
        .get(format!("{base}/api/v1/sessions/sess-ordinary/history"))
        .bearer_auth(&lock.local_control_token)
        .send()
        .await
        .unwrap();
    assert_eq!(registered.status().as_u16(), 200);

    // 8. 一次性 fragment 登录码兑换 HttpOnly 同源 Cookie，且不复用；跨站 Origin 拒绝
    let guarded_url = service.web_login().unwrap();
    let guarded_code = guarded_url.split("login=").nth(1).unwrap().to_owned();
    let guarded = client
        .post(format!("{base}/api/v1/auth/local-exchange"))
        .header("Origin", "http://127.0.0.1:1")
        .json(&serde_json::json!({ "code": guarded_code }))
        .send()
        .await
        .unwrap();
    assert_eq!(guarded.status().as_u16(), 403);
    let login_url = service.web_login().unwrap();
    let code = login_url.split("login=").nth(1).unwrap().to_owned();
    let page = client.get(format!("{base}/web/")).send().await.unwrap();
    assert_eq!(page.status().as_u16(), 200);
    let page_body = page.text().await.unwrap();
    assert!(page_body.contains("/web/assets/test.js"));
    assert!(!page_body.contains("UNTRUSTED_CWD_STATIC"));
    let login_page = client.get(format!("{base}/auth/web")).send().await.unwrap();
    assert!(login_page.text().await.unwrap().contains("local-exchange"));
    let exchanged = client
        .post(format!("{base}/api/v1/auth/local-exchange"))
        .json(&serde_json::json!({ "code": code }))
        .send()
        .await
        .unwrap();
    assert_eq!(exchanged.status().as_u16(), 200);
    let set_cookies: Vec<String> = exchanged
        .headers()
        .get_all("set-cookie")
        .iter()
        .map(|value| value.to_str().unwrap().to_owned())
        .collect();
    assert_eq!(set_cookies.len(), 2);
    let api_cookie = set_cookies
        .iter()
        .find(|value| value.starts_with("sai_bots_local_api="))
        .unwrap();
    let ws_cookie = set_cookies
        .iter()
        .find(|value| value.starts_with("sai_bots_local_ws="))
        .unwrap();
    assert!(api_cookie.contains("Path=/api/v1"));
    assert!(ws_cookie.contains("Path=/ws/v1"));
    for cookie in [api_cookie, ws_cookie] {
        assert!(cookie.contains("HttpOnly"));
        assert!(cookie.contains("SameSite=Strict"));
        assert!(!cookie.contains("Domain="));
        assert!(!cookie.contains(&lock.local_control_token));
    }
    let cookie_pair = api_cookie.split(';').next().unwrap().to_owned();
    let repeated = client
        .post(format!("{base}/api/v1/auth/local-exchange"))
        .json(&serde_json::json!({ "code": login_url.split("login=").nth(1).unwrap() }))
        .send()
        .await
        .unwrap();
    assert_eq!(repeated.status().as_u16(), 401);
    let authed_bots: serde_json::Value = client
        .get(format!("{base}/api/v1/bots"))
        .header("Cookie", cookie_pair)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(authed_bots["bots"].as_array().unwrap().len(), 1);

    // 9. 【个人助手】【代次交接】停止一经确认，旧入口必须已关闭，立即重启不能被上一代的注销覆盖
    let supervisor = service.supervisor();
    for _ in 0..3 {
        assert!(supervisor.stop_bot("demo").await.unwrap());
        assert!(!hub.inspect_live_session("bot_demo").unwrap().4);
        assert!(!supervisor.stop_bot("demo").await.unwrap());
        assert_eq!(supervisor.start_bot("demo").unwrap(), "bot_demo");
        assert!(supervisor.list_runtime_statuses().await[0].online);
        assert!(hub.inspect_live_session("bot_demo").unwrap().4);
    }
    assert!(supervisor.set_bot_paused("demo", true));
    assert!(supervisor.list_runtime_statuses().await[0].paused);

    // 10. 【个人助手】【会话隔离】模拟宿主接收纳管消息，不启动模型或实际执行任务
    let mut other = BotConfig::new_workspace("other", "Other", "test").unwrap();
    other.enabled = true;
    bots.create_bot(other, "", "").unwrap();
    supervisor.start_bot("other").unwrap();
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    hub.register_host_sink("test-host".into(), tx);
    let post = |path: &str, body: serde_json::Value| {
        client
            .post(format!("{base}/api/v1/bots/{path}"))
            .bearer_auth(&lock.local_control_token)
            .json(&body)
            .send()
    };
    let attached: serde_json::Value = post(
        "other/workers/attach",
        serde_json::json!({"session_id":"sess-ordinary"}),
    )
    .await
    .unwrap()
    .json()
    .await
    .unwrap();
    let worker = attached["worker"]["worker_id"].as_str().unwrap();
    for action in ["cancel", "close", "merge"] {
        let response = post(
            &format!("demo/workers/{worker}/action"),
            serde_json::json!({"action":action}),
        )
        .await
        .unwrap();
        assert_eq!(response.status().as_u16(), 404);
    }
    let detach = post("demo/workers/detach", serde_json::json!({"target":worker}))
        .await
        .unwrap();
    assert_eq!(detach.status().as_u16(), 404);
    let report = post(
        "demo/workers/report",
        serde_json::json!({"worker_id":worker,"worker_name":"demo","message":"test"}),
    )
    .await
    .unwrap();
    assert_eq!(report.status().as_u16(), 400);
    assert_eq!(
        supervisor
            .worker_bridge()
            .list_worker_summaries(Some("bot_other"))
            .len(),
        1
    );

    // 11. 【本机 Bot 服务】【停机】停止服务后不能通过旧句柄再次启动，陈旧锁文件可在重启时清理
    service.shutdown().await;
    assert!(supervisor.start_bot("demo").is_err());
    assert!(!hub.inspect_live_session("bot_demo").unwrap().4);
    assert!(!lock_path.exists());
    let stale = ServerLockInfo {
        pid: 999_999,
        host_kind: "sai-bots".to_owned(),
        gateway_port: 9,
        control_port: 10,
        local_control_token: "stale".to_owned(),
        gateway_id: "stale".to_owned(),
        started_at: 0,
    };
    fs::create_dir_all(lock_path.parent().unwrap()).unwrap();
    fs::write(&lock_path, serde_json::to_vec(&stale).unwrap()).unwrap();
    let restarted = BotService::start(root.clone()).await.unwrap();
    let new_lock = read_lock_file(&lock_path).unwrap();
    assert_ne!(new_lock.gateway_id, "stale");
    restarted.shutdown().await;
}
