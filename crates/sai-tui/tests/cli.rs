//! 【命令行】【进程回归】用隔离配置运行真实二进制，不依赖终端或外部供应商。

use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};

use sai_core::kernel::session::{SessionEntryKind, SessionTree, jsonl_store::JsonlSessionStore};
use serde_json::{Value, json};

struct Fixture {
    root: PathBuf,
    config: PathBuf,
}

impl Fixture {
    /// 【命令行】【准备目录】返回含重复 ID、私有请求头和自定义思考等级的独立配置。
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("sai-cli-{:x}", rand::random::<u64>()));
        let config = root.join("sai-agent");
        fs::create_dir_all(&config).unwrap();
        let models = json!({
            "defaultProvider": "alpha", "defaultModel": "org/reason:high",
            "providers": {
                "alpha": {
                    "baseUrl": "http://localhost:1234/v1", "apiKey": "hidden-key",
                    "headers": {"X-Private": "hidden-header"},
                    "models": [
                        {"id":"org/reason:high", "name":"推理模型", "thinkingLevels":["off","low","high"]},
                        {"id":"org/reason", "thinkingLevels":["off","medium"]},
                        {"id":"shared"}
                    ]
                },
                "beta": {"baseUrl":"http://localhost:4321/v1", "models":[{"id":"shared"}]}
            }
        });
        fs::write(config.join("models.json"), models.to_string()).unwrap();
        Self { root, config }
    }

    /// 【命令行】【执行程序】向隔离进程传入 args，返回状态码和两个输出流。
    fn run(&self, args: &[&str]) -> Output {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_sai"));
        cmd.current_dir(&self.root).args(args);
        // 1. 【命令行】【隔离目录】排除宿主环境中的供应商配置，避免影响自动选择测试
        for key in [
            "ANTHROPIC_API_KEY",
            "OPENAI_API_KEY",
            "GEMINI_API_KEY",
            "DEEPSEEK_API_KEY",
            "OPENROUTER_API_KEY",
            "ANTHROPIC_BASE_URL",
            "OPENAI_BASE_URL",
            "GEMINI_BASE_URL",
        ] {
            cmd.env_remove(key);
        }
        for key in [
            "HOME",
            "USERPROFILE",
            "XDG_CONFIG_HOME",
            "XDG_CACHE_HOME",
            "APPDATA",
            "LOCALAPPDATA",
        ] {
            cmd.env(key, &self.root);
        }
        // 2. 【命令行】【检查输出】确保查询和参数校验不会泄露配置或进入备用屏
        let result = cmd.output().unwrap();
        for stream in [&result.stdout, &result.stderr] {
            let text = String::from_utf8_lossy(stream);
            assert!(!text.contains("hidden-key") && !text.contains("hidden-header"));
            assert!(!text.contains("\x1b[?1049h"));
        }
        result
    }

    /// 【命令行】【读取结果】执行 args 指定的成功命令，返回 UTF-8 标准输出。
    fn ok(&self, args: &[&str]) -> String {
        let output = self.run(args);
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(output.stderr.is_empty());
        String::from_utf8(output.stdout).unwrap()
    }

    /// 【命令行】【验证失败】要求 args 触发用法错误且只向标准错误写入包含 expected 的说明。
    fn rejects(&self, args: &[&str], expected: &str) {
        let output = self.run(args);
        let error = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "{args:?}: {error}");
        assert!(output.stdout.is_empty());
        assert!(error.contains(expected), "{args:?}: {error}");
    }

    /// 【命令行】【验证预检】执行 args，要求所有参数有效且仅因无交互终端退出。
    fn reaches_terminal_check(&self, args: &[&str]) {
        let output = self.run(args);
        let error = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{args:?}: {error}");
        assert!(output.stdout.is_empty());
        assert!(error.contains("交互会话需要终端"), "{args:?}: {error}");
    }

    /// 【命令行】【准备历史】在 cwd 保存指定 id 的主会话，返回持久化路径。
    fn save(&self, id: &str, cwd: &str) -> PathBuf {
        let mut tree = SessionTree::new(cwd.into(), None);
        tree.header.id = id.into();
        tree.append(SessionEntryKind::SessionInfo {
            title: "example\nnext".into(),
            source: None,
        });
        tree.append(SessionEntryKind::ModelChange {
            provider: "alpha".into(),
            model_id: "shared".into(),
        });
        JsonlSessionStore::new(self.config.join("sessions"))
            .create(&tree)
            .unwrap()
    }
}

impl Drop for Fixture {
    /// 【命令行】【清理夹具】仅移除当前测试创建的临时目录。
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// 【命令行】【查询目录】验证精确模型、内置目录、配置过滤及两种查询写法一致。
#[test]
fn models_and_thinking_are_read_only_and_scriptable() {
    let f = Fixture::new();
    let before = fs::read(f.config.join("models.json")).unwrap();
    let normal = f.ok(&["models", "--provider", "alpha", "--configured", "--json"]);
    assert_eq!(
        normal,
        f.ok(&["--list-models", "-p", "alpha", "--configured", "--json"])
    );
    let rows: Value = serde_json::from_str(&normal).unwrap();
    assert_eq!(rows.as_array().unwrap().len(), 3);
    let default = f.ok(&["thinking", "--json"]);
    assert_eq!(
        default,
        f.ok(&["--list-thinking", "org/reason:high", "--json"])
    );
    assert_eq!(
        default,
        f.ok(&[
            "--list-thinking-levels",
            "-m",
            "alpha/org/reason:high",
            "--json"
        ])
    );
    let row: Value = serde_json::from_str(&default).unwrap();
    assert_eq!(row["id"], "org/reason:high");
    assert_eq!(row["default"], true);
    assert_eq!(row["thinking_levels"], json!(["off", "low", "high"]));
    assert_eq!(
        f.ok(&["effort", "org/reason:med"]).trim(),
        "alpha/org/reason  off medium"
    );
    assert_eq!(
        f.ok(&["thinking", "openai/gpt-4.1"]).trim(),
        "openai/gpt-4.1  off"
    );
    assert!(
        f.ok(&["models", "shared", "-p", "beta"])
            .contains("beta/shared")
    );
    assert_eq!(fs::read(f.config.join("models.json")).unwrap(), before);
    assert!(!f.config.join("sessions").exists());
}

/// 【命令行】【默认模型】目录没有默认项时，等级查询与启动都应选中可用的本机或自定义请求头模型。
#[test]
fn default_selection_recognizes_configured_models_without_api_keys() {
    let f = Fixture::new();
    for provider in [
        json!({"baseUrl":"http://127.0.0.1:8081/v1"}),
        json!({"baseUrl":"https://relay.example.com/v1", "headers":{"X-Private":"hidden-header"}}),
    ] {
        let mut data = json!({"providers": {
            "relay": provider,
            "other": {"baseUrl":"https://other.example.com/v1", "models":[{"id":"one"}]}
        }});
        data["providers"]["relay"]["models"] =
            json!([{"id":"one", "thinkingLevels":["low","medium"]}]);
        fs::write(f.config.join("models.json"), data.to_string()).unwrap();
        let result = f.ok(&["thinking", "--configured", "--json"]);
        assert_eq!(result, f.ok(&["thinking", "one", "--json"]));
        let selected: Value = serde_json::from_str(&result).unwrap();
        assert_eq!(selected["full_id"], "relay/one");
        assert_eq!(selected["default"], true);
        f.rejects(&["-t", "high"], "relay/one");
    }
}

/// 【命令行】【查错】未知 ID、歧义、冲突、无效参数和失效路径均须在进入终端前报告。
#[test]
fn invalid_launches_are_rejected_before_starting_backends() {
    let f = Fixture::new();
    f.rejects(&["-m", "shared"], "beta/shared");
    f.rejects(&["thinking", "shared"], "alpha/shared");
    f.rejects(&["-p", "missing"], "未知供应商");
    f.rejects(&["-p", "beta", "-m", "alpha/shared"], "找不到模型");
    f.rejects(&["--model", "alpha/missing"], "sai models");
    f.rejects(
        &["-m", "org/reason:high", "--effort", "medium"],
        "off, low, high",
    );
    f.rejects(&["-m", "org/reason:medium", "-t", "off"], "冲突");
    f.rejects(&["--thinking-level", "unknown"], "xhigh");
    f.rejects(&["-m", "org/reason:typo"], "off, medium");
    f.rejects(&["--acp", "codex", "--thinking", "off"], "外部后端");
    f.rejects(&["--mode", "typo"], "accept-edits");
    f.rejects(&["--lang", "unknown"], "zh");
    f.rejects(&["--theme", "not-a-theme"], "未知主题");
    f.rejects(&["-C", "missing"], "工作目录");
    f.rejects(&["-C", "sai-agent/models.json"], "工作目录");
    f.rejects(&["--instruction-file", "missing"], "--instruction-file");
    f.rejects(&["-c"], "没有可继续");
    f.rejects(&["-r", "   "], "不能为空");
    f.rejects(&["-r", "missing"], "未找到");
    assert!(!f.config.join("sessions").exists());
}

/// 【命令行】【历史定位】校验恢复前检查历史模型、同名前缀、目录过滤和只读历史查询。
#[test]
fn resume_and_continue_validate_the_actual_historical_model() {
    let f = Fixture::new();
    let cwd = sai_core::paths::canonicalize_clean(&f.root).unwrap();
    let path = f.save("session-one", cwd.to_str().unwrap());
    let old = fs::read(&path).unwrap();
    f.save("session-two", f.config.to_str().unwrap());
    f.rejects(&["--resume", "session-"], "匹配多个");
    f.rejects(&["-r", "session-o", "--thinking", "high"], "alpha/shared");
    f.rejects(&["--continue", "-t", "high"], "alpha/shared");
    let list: Value = serde_json::from_str(&f.ok(&["sessions", "--json", "-C", "."])).unwrap();
    assert_eq!(list.as_array().unwrap().len(), 1);
    assert_eq!(list[0]["id"], "session-one");
    let text = f.ok(&["sessions"]);
    assert!(text.contains("session-two") && text.contains("session-one"));
    assert!(!text.contains("example\nnext"));
    assert_eq!(fs::read(path).unwrap(), old);
}

/// 【命令行】【默认后端恢复】本地命中和本地错误优先，只有未命中才交给默认外部后端。
#[test]
fn resume_checks_local_history_before_using_the_default_acp() {
    let f = Fixture::new();
    let config = json!({"defaultBackend":"fixture", "backends":[{
        "id":"fixture", "entryCommand":"sai-test-backend-not-installed"
    }]});
    fs::write(f.config.join("acp.json"), config.to_string()).unwrap();
    let cwd = sai_core::paths::canonicalize_clean(&f.root).unwrap();
    let recorded = cwd.join("recorded project");

    // 1. 【命令行】【确认来源】不存在的历史目录能区分本地命中和没有处理本地历史的外部启动
    f.save("history-one", recorded.to_str().unwrap());
    f.rejects(&["--resume", "history-one"], "recorded project");
    f.rejects(&["--resume", "history-o"], "recorded project");
    fs::create_dir(&recorded).unwrap();
    f.reaches_terminal_check(&["--resume", "history-one"]);
    f.reaches_terminal_check(&["--resume", "history-o"]);
    f.save("history-two", cwd.to_str().unwrap());
    f.rejects(&["--resume", "history-"], "匹配多个");

    // 2. 【命令行】【保持错误】即使文件头已损坏，也不能把可能的本地 ID 当作外部会话
    let damaged = f.save("broken-one", recorded.to_str().unwrap());
    fs::write(&damaged, b"invalid session header\n").unwrap();
    f.rejects(&["--resume", "broken-one"], "会话头");
    f.rejects(&["--resume", "broken-o"], "会话头");
    let malformed = f.save("malformed-entry", recorded.to_str().unwrap());
    let mut bytes = fs::read(&malformed).unwrap();
    let header = bytes.iter().position(|&b| b == b'\n').unwrap();
    bytes.truncate(header + 1);
    let mut value: Value = serde_json::from_slice(&bytes).unwrap();
    value["version"] = json!(4);
    fs::write(&malformed, format!("{value}\ninvalid entry\n")).unwrap();
    f.rejects(&["--resume", "malformed-entry"], "不可识别的完整记录");

    // 3. 【命令行】【显式选择】显式外部后端不读取本地历史，内置或内置专属选项不回退到外部
    f.reaches_terminal_check(&["--resume", "external-only"]);
    f.reaches_terminal_check(&["--acp", "fixture", "--resume", "history-"]);
    f.reaches_terminal_check(&["--acp", "fixture", "--resume", "broken-one"]);
    f.rejects(&["--builtin", "--resume", "external-only"], "未找到");
    f.rejects(&["--resume", "external-only", "-t", "off"], "未找到");
    f.reaches_terminal_check(&["--acp", "builtin", "--resume", "history-one"]);
}

/// 【命令行】【帮助与互斥】验证旧子命令仍能解析，互斥的顶层参数不会被静默忽略。
#[test]
fn help_and_conflicts_cover_interactive_and_management_modes() {
    let f = Fixture::new();
    let help = f.ok(&["--help"]);
    for name in [
        "--thinking",
        "--model",
        "models",
        "--resume",
        "--continue",
        "sessions",
    ] {
        assert!(help.contains(name));
    }
    for name in ["worker", "bot", "wechat", "config", "inbox", "schedule"] {
        assert!(f.ok(&[name, "--help"]).contains(name));
    }
    assert!(f.ok(&["worker", "spawn", "--help"]).contains("--effort"));
    for args in [
        &["--builtin", "--cmd", "fake"][..],
        &["--acp", "one", "--cmd", "two"],
        &["--demo", "-m", "shared"],
        &["--list-models", "--plan"],
        &["--list-thinking", "--list-models"],
        &["--json"],
        &["--yolo", "--plan"],
        &["-c", "-r", "x"],
        &["--demo", "--resume", "x"],
        &["--model", "x", "config", "check"],
    ] {
        f.rejects(args, "error:");
    }
}

/// 【个人助手】【本地宿主】使用隔离的真实 CLI 验证只读查询、显式启动、目录限制和空轮次，无模型访问。
#[test]
fn schedule_run_requires_an_explicit_bot_and_workspace() {
    use sai_core::kernel::personal::{BotConfig, BotStore};
    let f = Fixture::new();
    let mut cfg = BotConfig::new_safe("offline", "离线测试", "").unwrap();
    cfg.memory_upkeep.enabled = false;
    let project = f.root.join("project");
    fs::create_dir_all(&project).unwrap();
    cfg.workspaces = vec![project];
    let profile = BotStore::new(f.config.join("bots"))
        .create_bot(cfg, "", "")
        .unwrap();
    f.ok(&["schedule", "--due-only"]);
    f.rejects(&["schedule", "run", "--bot", "offline"], "--cwd");
    f.rejects(&["schedule", "run", "-C", "project"], "--bot");
    f.rejects(
        &[
            "schedule",
            "--due-only",
            "run",
            "--bot",
            "offline",
            "-C",
            "project",
        ],
        "error:",
    );
    assert!(!profile.dir.join("runtime").exists());
    assert!(
        !f.run(&["schedule", "run", "--bot", "offline", "-C", "."])
            .status
            .success()
    );
    assert!(
        f.ok(&["schedule", "run", "--bot", "offline", "-C", "project"])
            .contains("无新增")
    );
    assert!(
        f.ok(&["schedule", "results", "--bot", "offline"])
            .contains("暂无")
    );
    assert!(!profile.dir.join("runtime/runs.json").exists());
}

/// 【个人助手】【跨进程回执】用本地脚本产生申请，以独立 CLI 进程批准和恢复，核对重启后的结果与单次消费。
#[tokio::test]
async fn schedule_approval_survives_process_restart() {
    use sai_core::kernel::{BuiltinLaunchConfig, ai::*, personal::*};
    use std::sync::Arc;
    use tokio::sync::{mpsc, watch};

    struct RequestWrite;
    impl LlmClient for RequestWrite {
        /// 【个人助手】【脚本回复】根据上下文先申请写文件再结束回合，不访问真实供应商。
        fn stream<'a>(
            &'a self,
            model: &'a ModelSpec,
            context: &'a LlmContext,
            _: &'a StreamOptions,
            _: Option<mpsc::UnboundedSender<StreamDelta>>,
            _: watch::Receiver<bool>,
        ) -> StreamFuture<'a> {
            let done = context
                .messages
                .iter()
                .any(|m| matches!(m, LlmMessage::ToolResult { .. }));
            Box::pin(async move {
                let block = if done {
                    ContentBlock::Text {
                        text: "等待处理".into(),
                    }
                } else {
                    ContentBlock::ToolCall {
                        id: "c1".into(),
                        name: "write".into(),
                        arguments: json!({"path":"summary.txt","content":"only-once"}),
                        raw_arguments: None,
                    }
                };
                AssistantMessage {
                    content: vec![block],
                    api: model.api,
                    provider: model.provider.clone(),
                    model: model.id.clone(),
                    usage: Default::default(),
                    stop_reason: if done {
                        StopReason::Stop
                    } else {
                        StopReason::ToolUse
                    },
                    error_message: None,
                    timestamp: 1,
                }
            })
        }
    }
    let f = Fixture::new();
    let project = f.root.join("project");
    fs::create_dir_all(&project).unwrap();
    let file = project.join("summary.txt");
    let scheduler = BotRuntimeScheduler::new(
        BotStore::new(f.config.join("bots")),
        InboxStore::new(f.config.join("inbox.json")),
        SecretsBroker::new(f.config.join("secrets.vault.json")),
    );
    let mut cfg = BotConfig::new_workspace("offline", "offline", "").unwrap();
    cfg.memory_upkeep.enabled = false;
    cfg.workspaces = vec![project.clone()];
    cfg.automations.push(AutomationSpec {
        id: "report".into(),
        title: "日报".into(),
        prompt: "生成摘要".into(),
        kind: AutomationKind::Routine,
        schedule: ScheduleSpec::WakeAt {
            at: chrono::Utc::now(),
        },
        enabled: true,
        catch_up_on_wake: false,
        use_wake_gate: false,
        last_run_at: None,
    });
    scheduler.bots.create_bot(cfg, "", "").unwrap();
    let launch = BuiltinLaunchConfig {
        models_path: Some(f.config.join("models.json")),
        personal_root: Some(f.config.clone()),
        ..Default::default()
    };
    let runs = scheduler
        .run_due_once(
            "offline",
            project.to_str().unwrap(),
            Arc::new(RequestWrite),
            launch,
        )
        .await
        .unwrap();
    assert_eq!(runs[0].status, RunStatus::AwaitingApproval, "{runs:?}");
    let item = scheduler.inbox.list_pending_now(None).unwrap().remove(0);
    assert!(f.ok(&["inbox", "list", "--cards"]).contains("summary.txt"));
    let ack = f.ok(&["inbox", "approve", short_inbox_id(&item.id)]);
    assert!(ack.contains("尚未执行"), "{ack}");
    assert!(!file.exists());
    let args = ["schedule", "run", "--bot", "offline", "-C", "project"];
    let output = f.ok(&args);
    assert!(
        output.contains("已完成") && output.contains(&item.id),
        "{output}"
    );
    assert_eq!(fs::read_to_string(&file).unwrap(), "only-once");
    fs::write(&file, "changed").unwrap();
    assert!(f.ok(&args).contains("无新增"));
    assert!(
        f.ok(&["schedule", "results", "--bot", "offline"])
            .contains(&item.id)
    );
    assert_eq!(fs::read_to_string(&file).unwrap(), "changed");
}
