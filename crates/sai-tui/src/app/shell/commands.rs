//! 【本地终端】【Shell 设置】独立管理内置 Agent 命令程序与新建 Ctrl+/ 终端的程序。

use crate::acp::AcpCommand;
use crate::i18n::t;
use crate::kernel::config_store::{ConfigUpdate, read_models_file};
use crate::kernel::tools::shell::{ShellConfig, ShellSpec};

use super::App;

impl App {
    /// 【本地终端】【读取配置】按当前宿主的配置路径返回两项 Shell 设置，无配置时自动选择。
    pub(super) fn shell_config(&self) -> ShellConfig {
        self.effective_models_path()
            .as_deref()
            .and_then(read_models_file)
            .and_then(|doc| doc.shell)
            .unwrap_or_default()
    }

    /// 【本地终端】【命令入口】处理 /shell 后的参数 arg，显示程序、更新单项或恢复默认，无返回值。
    pub(in crate::app) fn handle_shell_command(&mut self, arg: &str) {
        let lang = self.tool_labels;
        let usage = t(
            lang,
            "/shell agent <程序名或路径|default>  ·  /shell terminal <程序名或路径|default>",
            "/shell agent <program or path|default>  ·  /shell terminal <program or path|default>",
        );
        let (target, value) = arg
            .trim()
            .split_once(char::is_whitespace)
            .unwrap_or((arg.trim(), ""));
        let target = target.to_ascii_lowercase();
        let value = value.trim();
        // 1. 【本地终端】【状态】显示实际程序和自动选择状态，不输出可能包含敏感信息的启动参数
        if matches!(target.as_str(), "" | "status") && value.is_empty() {
            let config = self.shell_config();
            let describe = |value: Option<&str>| {
                let shell = ShellSpec::resolve(value);
                let source = if value.is_none_or(|s| s.trim().is_empty()) {
                    t(lang, "自动", "auto")
                } else {
                    t(lang, "自定义", "custom")
                };
                format!("{} ({source})", shell.program.to_string_lossy())
            };
            self.transcript.push_notice(
                format!(
                    "{}  {}\nCtrl+/  {}\n{usage}",
                    t(lang, "内置 Agent", "Built-in agent"),
                    describe(config.agent.as_deref()),
                    describe(config.terminal.as_deref())
                ),
                false,
            );
            return;
        }
        let agent = target == "agent";
        if (!agent && target != "terminal") || value.is_empty() {
            self.toast(usage, true);
            return;
        }
        // 2. 【本地终端】【配置校验】程序名或路径整体传递，禁止把附带的命令当成解释器保存
        let next = (!value.eq_ignore_ascii_case("default")).then_some(value);
        if next.is_some() && !ShellSpec::resolve(next).available() {
            let msg = t(lang, "找不到可执行程序", "Executable not found");
            self.toast(format!("{msg}  {value}"), true);
            return;
        }
        let Some(path) = self.effective_models_path() else {
            self.toast(
                t(lang, "无法定位 agent.json", "Unable to locate agent.json"),
                true,
            );
            return;
        };
        let saved = ConfigUpdate::open(&path).and_then(|mut update| {
            let config = update.config.shell.get_or_insert_default();
            let field = if agent {
                &mut config.agent
            } else {
                &mut config.terminal
            };
            *field = next.map(str::to_owned);
            if config.agent.is_none() && config.terminal.is_none() {
                update.config.shell = None;
            }
            update.save()
        });
        if let Err(err) = saved {
            self.toast(format!("{err:#}"), true);
            return;
        }
        // 3. 【本地终端】【生效范围】仅刷新内置命令工具，保留已打开终端的进程、目录和历史
        if agent
            && self.active_backend_is_builtin()
            && let (Some(client), Some(sid)) =
                (self.active_client(), self.transcript.session_id.clone())
        {
            client.send(AcpCommand::SetConfigOption {
                session_id: sid,
                config_id: "__reload_shell__".into(),
                value: String::new(),
            });
        }
        let msg = if agent {
            t(
                lang,
                "已保存内置 Agent 的 Shell 设置",
                "Saved the built-in agent shell",
            )
        } else {
            t(
                lang,
                "已保存，新建 Ctrl+/ 终端时生效",
                "Saved for new Ctrl+/ terminals",
            )
        };
        self.toast(msg, false);
    }
}
