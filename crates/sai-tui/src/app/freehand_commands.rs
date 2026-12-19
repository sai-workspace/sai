//! 【上下文自管理】【TUI `/freehand` 命令分发与热同步】支持本地开关持久化至 `agent.json`
//! 并热重载内置内核；空闲内置会话执行 `/freehand` 或 `/freehand status` 时透传内核输出完整遥测报告。

use crate::acp::AcpCommand;
use crate::i18n::{is_en, t};
use crate::kernel::config_store::{load_freehand_config, save_freehand_config};
use crate::kernel::session::freehand::ContextFreehandConfig;
use crate::kernel::session::freehand::config::parse_bool_toggle;

use super::App;

impl App {
    /// 通知内置内核热重载 `agent.json -> freehand`（同步 `context_freehand` 工具暴露面与自动压缩策略）。
    pub(super) fn notify_kernel_freehand_reloaded(&mut self) {
        if self.active_backend_is_builtin()
            && let (Some(client), Some(sid)) =
                (self.active_client(), self.transcript.session_id.clone())
        {
            client.send(AcpCommand::SetConfigOption {
                session_id: sid,
                config_id: "__reload_freehand__".into(),
                value: String::new(),
            });
        }
    }

    /// 【上下文自管理】【TUI `/freehand` 入口】无参或 `status` 在空闲内置会话直通内核输出详细统计，
    /// `on`/`off`/`toggle`/`auto-compact on|off` 落盘 `agent.json -> freehand` 并立即热重载内核。
    ///
    /// 参数:
    /// - `arg`: `/freehand` 后的原始参数文本
    ///
    /// 返回:
    /// - `true` 表示已在本地消费完成，`false` 表示透传给内置内核斜杠命令执行
    pub(super) fn handle_freehand_command(&mut self, arg: &str) -> bool {
        let lang = self.tool_labels;
        let trimmed = arg.trim();
        let lower = trimmed.to_ascii_lowercase();

        // 1. 无参或 `status`：空闲内置会话透传内核获取完整分支统计；其余场景本地展示持久化配置
        if lower.is_empty() || lower == "status" {
            if self.active_backend_is_builtin()
                && !self.connecting
                && !self.is_generating()
                && self.transcript.session_id.is_some()
            {
                return false;
            }
            let cfg = load_freehand_config(self.effective_models_path().as_deref());
            let msg = if is_en(lang) {
                format!(
                    "FreeHand (experimental): {} · autoCompact={} (built-in kernel only)",
                    if cfg.enabled { "on" } else { "off" },
                    cfg.auto_compact
                )
            } else {
                format!(
                    "实验性 FreeHand 上下文自管理：{} · 阈值自动压缩回退={}（仅内置内核生效）",
                    if cfg.enabled { "开启" } else { "关闭" },
                    cfg.auto_compact
                )
            };
            self.transcript.push_notice(msg, false);
            return true;
        }

        // 2. 解析切换子命令
        let Some(path) = self.effective_models_path() else {
            self.toast(
                t(
                    lang,
                    "无法定位 agent.json 配置路径",
                    "Unable to locate agent.json",
                ),
                true,
            );
            return true;
        };
        let current = load_freehand_config(Some(&path));
        let tokens: Vec<&str> = lower.split_whitespace().collect();
        let next = match tokens.as_slice() {
            ["toggle"] => ContextFreehandConfig {
                enabled: !current.enabled,
                ..current
            },
            [single] => match parse_bool_toggle(single) {
                Some(enabled) => ContextFreehandConfig { enabled, ..current },
                None => {
                    self.show_freehand_usage();
                    return true;
                }
            },
            [first, second]
                if matches!(*first, "auto-compact" | "auto_compact" | "autocompact") =>
            {
                match parse_bool_toggle(second) {
                    Some(auto_compact) => ContextFreehandConfig {
                        auto_compact,
                        ..current
                    },
                    None => {
                        self.show_freehand_usage();
                        return true;
                    }
                }
            }
            _ => {
                self.show_freehand_usage();
                return true;
            }
        };

        // 3. 写盘 `agent.json -> freehand` 并触发内置内核原地热重载
        match save_freehand_config(&path, next) {
            Ok(saved) => {
                self.notify_kernel_freehand_reloaded();
                let msg = if is_en(lang) {
                    format!(
                        "FreeHand {}: autoCompact={} (saved & hot-reloaded)",
                        if saved.enabled { "enabled" } else { "disabled" },
                        saved.auto_compact
                    )
                } else if saved.enabled {
                    format!(
                        "已开启实验性 FreeHand 上下文自管理（阈值自动压缩回退={}，已落盘并热重载）",
                        saved.auto_compact
                    )
                } else {
                    "已关闭实验性 FreeHand（已恢复 sai 核心自动压缩并热重载）".to_string()
                };
                self.toast(msg, false);
            }
            Err(err) => {
                self.toast(
                    format!(
                        "{}：{err}",
                        t(
                            lang,
                            "保存 FreeHand 配置失败",
                            "Failed to save FreeHand config"
                        )
                    ),
                    true,
                );
            }
        }
        true
    }

    fn show_freehand_usage(&mut self) {
        self.toast(
            t(
                self.tool_labels,
                "用法：/freehand [status|on|off|toggle|auto-compact on|auto-compact off]",
                "Usage: /freehand [status|on|off|toggle|auto-compact on|auto-compact off]",
            ),
            true,
        );
    }
}
