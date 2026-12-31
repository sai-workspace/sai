//! 【共享服务】【隔离进程】测试自身在空环境的子进程中运行，不更改并行测试进程的用户目录。
use sai_client::Client;
use sai_core::{
    BuiltinLaunchConfig,
    acp::{AcpCommand as C, AcpEvent as E, BackendHandle, SessionUpdate as U, resolve_acp_spec},
    kernel::{
        agent::hooks::ExecutionMode,
        session::{memory_distill_config::MemoryDistillConfig, title_config::SessionTitleConfig},
    },
};
use sai_protocol::LiveSession;
use std::{fs, path::PathBuf, process::Command, time::Duration};
use tokio::{sync::mpsc, time::timeout};

pub const BIN: &str = env!("CARGO_BIN_EXE_sai");
const MARKER: &str = "SAI_TEST_APP_SERVER_HOME";
pub const LIMIT: Duration = Duration::from_secs(15);

struct Sandbox(PathBuf);
impl Sandbox {
    /// 【共享服务】【测试环境】为 cmd 设置独立目录和最小环境，返回待执行的命令。
    fn command(&self, cmd: impl AsRef<std::ffi::OsStr>) -> Command {
        let mut command = Command::new(cmd);
        command
            .env_clear()
            .env(MARKER, &self.0)
            .env("HOME", &self.0)
            .env("XDG_CONFIG_HOME", self.0.join("config"))
            .env("XDG_CACHE_HOME", self.0.join("cache"))
            .env("PATH", "/usr/bin:/bin")
            .env("SHELL", "/bin/sh")
            .current_dir(self.0.join("project"));
        command
    }
}
impl Drop for Sandbox {
    /// 【共享服务】【测试收尾】只在本次临时档案内停机，停止成功后删除测试数据。
    fn drop(&mut self) {
        if self
            .command(BIN)
            .args(["app-server", "stop"])
            .output()
            .is_ok_and(|p| p.status.success())
        {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
}

/// 【共享服务】【隔离运行】使用全新档案重启当前测试，在子进程中执行 scenario，返回时确保清理后台进程。
pub fn isolated(scenario: impl Future<Output = ()>) {
    if let Some(root) = std::env::var_os(MARKER) {
        let cwd = std::env::current_dir().unwrap();
        assert_eq!(
            cwd,
            PathBuf::from(root).join("project").canonicalize().unwrap()
        );
        assert!(
            sai_protocol::profile::directory()
                .unwrap()
                .starts_with(cwd.parent().unwrap())
        );
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                timeout(Duration::from_secs(75), scenario)
                    .await
                    .expect("服务测试超时");
            });
        return;
    }
    let root = std::env::temp_dir().join(format!("sai-app-test-{:016x}", rand::random::<u64>()));
    fs::create_dir(&root).unwrap();
    fs::create_dir(root.join("project")).unwrap();
    let sandbox = Sandbox(root);
    let result = sandbox
        .command(std::env::current_exe().unwrap())
        .args([
            "--exact",
            std::thread::current().name().unwrap(),
            "--nocapture",
        ])
        .output()
        .unwrap();
    assert!(
        result.status.success() && String::from_utf8_lossy(&result.stdout).contains("1 passed"),
        "{}\n{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
}

/// 【共享服务】【单实例竞争】同时启动两个独立 CLI，验证两者观察到同一个进程，返回该实例的客户端。
pub async fn start() -> Client {
    let run = || async {
        tokio::process::Command::new(BIN)
            .args(["app-server", "start"])
            .output()
            .await
            .unwrap()
    };
    let (a, b) = tokio::join!(run(), run());
    assert!(a.status.success() && b.status.success(), "{a:?} {b:?}");
    let client = Client::discover().await.unwrap();
    let pid = client.status().await.unwrap().pid;
    assert_eq!(a.stdout, b.stdout);
    assert!(String::from_utf8_lossy(&a.stdout).contains(&pid.to_string()));
    client
}

/// 【共享服务】【等待状态】按 id 查询真实服务的订阅和在途状态，返回满足条件 check 的快照。
pub async fn wait_for(
    client: &Client,
    id: &str,
    check: impl Fn(&LiveSession) -> bool,
) -> LiveSession {
    timeout(LIMIT, async {
        loop {
            let row = client
                .status()
                .await
                .unwrap()
                .sessions
                .into_iter()
                .find(|s| s.summary.session_id == id)
                .unwrap();
            if check(&row) {
                return row;
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    })
    .await
    .expect("等待会话状态超时")
}

pub struct Session {
    pub id: String,
    pub handle: BackendHandle,
    pub history: Vec<String>,
    pub persistent: bool,
    pub options: Vec<sai_core::acp::ConfigOption>,
    pub goal: Option<sai_core::acp::ThreadGoal>,
    rx: mpsc::UnboundedReceiver<E>,
}
impl Session {
    /// 【共享服务】【测试订阅】用 client 新建或按 id 接管会话，返回完整历史及事件接收端。
    pub async fn open(client: &Client, id: Option<&str>) -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        let launch = BuiltinLaunchConfig {
            default_mode: Some(ExecutionMode::Default),
            input_predictions: false,
            session_title: Some(SessionTitleConfig::disabled()),
            memory_distill: Some(MemoryDistillConfig::disabled()),
            ..Default::default()
        };
        let handle = client
            .backend(resolve_acp_spec(Some("builtin"), ""), &launch, tx)
            .unwrap();
        let mut result = Self {
            id: String::new(),
            handle,
            rx,
            history: vec![],
            persistent: false,
            options: vec![],
            goal: None,
        };
        assert!(matches!(result.next().await, E::Initialized { .. }));
        let cwd = std::env::current_dir()
            .unwrap()
            .to_str()
            .unwrap()
            .to_owned();
        result.handle.send(match id {
            Some(id) => C::LoadSession {
                session_id: id.into(),
                cwd,
            },
            None => C::NewSession { cwd },
        });
        loop {
            match result.next().await {
                E::SessionReady {
                    session_id,
                    is_load,
                    config_options,
                    ..
                } => {
                    assert_eq!(is_load, id.is_some());
                    if let Some(id) = id {
                        assert_eq!(session_id, id);
                    }
                    result.id = session_id;
                    result.persistent =
                        sai_core::kernel::goal::persistent::enabled(&config_options);
                    result.options = config_options;
                    return result;
                }
                E::Update {
                    update: U::GoalUpdated(goal),
                    ..
                } => result.goal = goal,
                E::Update {
                    update: U::UserMessageChunk { text, .. } | U::AgentMessageChunk(text),
                    ..
                } => result.history.push(text),
                E::Error(msg) => panic!("会话启动失败: {msg}"),
                _ => {}
            }
        }
    }
    /// 【共享服务】【接收更新】读取下一条事件，超时或意外断线时报告失败。
    pub async fn next(&mut self) -> E {
        let ev = timeout(LIMIT, self.rx.recv()).await.unwrap().unwrap();
        if let E::Disconnected(msg) | E::PromptRejected { message: msg, .. } = &ev {
            panic!("{msg}");
        }
        ev
    }
    /// 【共享服务】【测试输入】用局部编号 prompt_id 发送 text，不重试。
    pub fn prompt(&self, prompt_id: u64, text: &str) {
        self.handle.send(C::Prompt {
            session_id: self.id.clone(),
            prompt_id,
            text: text.into(),
            images: vec![],
        });
    }
    /// 【共享服务】【等待事件】按 check 提取目标事件数据；内核报告的意外错误直接导致测试失败。
    pub async fn until<T>(&mut self, check: impl Fn(E) -> Option<T>) -> T {
        loop {
            let ev = self.next().await;
            if let E::Error(message) = &ev {
                panic!("{message}");
            }
            if let Some(value) = check(ev) {
                return value;
            }
        }
    }
}
