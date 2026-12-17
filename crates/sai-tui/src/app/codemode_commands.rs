//! 【Code Mode】【TUI `/codemode` 命令分发与热同步】支持无参/`ui` 打开交互配置视图、
//! `off`/`on`/`only` 快捷落盘并热重载内置内核，以及 `status` 查询当前工具暴露与活跃 Cell 状态。

use crate::acp::AcpCommand;
use crate::i18n::{is_en, t};
use crate::kernel::config_store::{load_tool_policy, save_tool_policy};
use crate::kernel::tools::exposure::ToolMode;

use super::App;
use super::codemode_config_ui::format_tool_mode_short;
use super::knowledge_manager::KnowledgeTab;

impl App {
    /// 读取当前有效 `agent.json -> tools` 中的 `ToolMode`（用于侧栏与 `/status` 状态展示）。
    pub fn current_code_mode(&self) -> ToolMode {
        if !self.active_backend_is_builtin() {
            return ToolMode::Direct;
        }
        load_tool_policy(self.effective_models_path().as_deref()).mode
    }

    /// 通知内置内核热重载 `agent.json -> tools`（重建路由器并在切回 `Direct` 时关闭活跃 JS Cell）。
    pub(super) fn notify_kernel_tools_reloaded(&mut self) {
        if self.active_backend_is_builtin()
            && let (Some(client), Some(sid)) =
                (self.active_client(), self.transcript.session_id.clone())
        {
            client.send(AcpCommand::SetConfigOption {
                session_id: sid,
                config_id: "__reload_tools__".into(),
                value: String::new(),
            });
        }
    }

    /// 【Code Mode】【TUI `/codemode` 入口】无参或 `ui` 打开全屏离屏 `[CodeMode]` 配置页；
    /// `status` 在空闲内置内核直通内核查看实时 Cell 统计；`off`/`on`/`only` 落盘并热同步。
    ///
    /// 参数:
    /// - `arg`: `/codemode` 后的命令参数
    ///
    /// 返回:
    /// - `true` 表示已由本地消费，`false` 表示透传给内置内核斜杠命令执行
    pub(super) fn handle_codemode_command(&mut self, arg: &str) -> bool {
        let lang = self.tool_labels;
        let trimmed = arg.trim();
        let lower = trimmed.to_ascii_lowercase();

        // 1. 无参或 `ui` / `config`：直接打开全屏离屏 `[CodeMode]` 交互配置视图
        if lower.is_empty() || matches!(lower.as_str(), "ui" | "config" | "panel") {
            self.open_knowledge_manager(KnowledgeTab::CodeMode, None);
            return true;
        }

        // 2. `status`：空闲内置内核透传内核查看实时可编排工具数与常驻 Cell 数；否则本地展示当前配置
        if lower == "status" {
            if self.active_backend_is_builtin()
                && !self.connecting
                && !self.is_generating()
                && self.transcript.session_id.is_some()
            {
                return false;
            }
            let cfg = load_tool_policy(self.effective_models_path().as_deref());
            let mode_lbl = format_tool_mode_short(cfg.mode, lang);
            let msg = if is_en(lang) {
                format!(
                    "Code Mode: {mode_lbl} · deferNonCore={} · yield={}ms (applies to built-in kernel)",
                    cfg.defer_non_core,
                    cfg.effective_exec_yield_time_ms()
                )
            } else {
                format!(
                    "Code Mode：{mode_lbl} · 延迟非核心={} · 默认等待={}ms（仅内置内核生效）",
                    cfg.defer_non_core,
                    cfg.effective_exec_yield_time_ms()
                )
            };
            self.transcript.push_notice(msg, false);
            return true;
        }

        // 3. `off` / `on` / `only` 等模式快捷切换：校验、落盘 `agent.json -> tools` 并热重载内核
        let Some(target_mode) = ToolMode::parse(&lower) else {
            self.toast(
                t(
                    lang,
                    "用法：/codemode [ui|status|off|on|only]",
                    "Usage: /codemode [ui|status|off|on|only]",
                ),
                true,
            );
            return true;
        };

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
        let mut policy = load_tool_policy(Some(&path));
        policy.mode = target_mode;
        match save_tool_policy(&path, &policy) {
            Ok(saved) => {
                self.notify_kernel_tools_reloaded();
                let mode_lbl = format_tool_mode_short(saved.mode, lang);
                let msg = if is_en(lang) {
                    format!("Code Mode switched to {mode_lbl} (saved & hot-reloaded)")
                } else {
                    format!("Code Mode 已切换为 {mode_lbl}（已落盘并热重载）")
                };
                self.toast(msg, false);
            }
            Err(err) => {
                self.toast(
                    format!(
                        "{}：{err}",
                        t(lang, "保存 Code Mode 配置失败", "Failed to save Code Mode")
                    ),
                    true,
                );
            }
        }
        true
    }
}

#[cfg(test)]
#[path = "codemode_tests.rs"]
mod tests;
