//! 【会话标题】【TUI 配置与重命名命令】提供 `/title`（别名 `/title-config`、`/auto-title`）
//! 与 `/rename` 交互控制：支持交互式开关自动命名、可搜索标题模型选择器、快捷子命令、
//! `agent.json -> title` 持久化以及内置内核零中断热重载。

use crate::acp::AcpCommand;
use crate::i18n::{is_en, localize_builtin_choice_desc, t};
use crate::kernel::BuiltinLaunchConfig;
use crate::kernel::config::ModelRegistry;
use crate::kernel::session::title_config::{
    SessionTitleConfig, is_follow_current_keyword, load_session_title_config,
    parse_auto_title_toggle, save_session_title_config,
};
use crate::ui::overlay::{PickerItem, PickerKind, PickerState};

use super::App;

/// 标题模型选择器中“清除覆盖、跟随当前会话模型”条目的固定标识。
pub(super) const TITLE_MODEL_FOLLOW_CURRENT_ID: &str = "__follow_current__";

impl App {
    /// 读取当前有效 `agent.json -> title` 中的会话标题配置。
    ///
    /// 返回:
    /// - 规范化后的 [`SessionTitleConfig`]
    pub fn current_session_title_config(&self) -> SessionTitleConfig {
        load_session_title_config(self.effective_models_path().as_deref())
    }

    /// 构造供 `/status` 弹窗展示的会话自动命名摘要文案。
    ///
    /// 返回:
    /// - 符合当前界面语言的简洁状态描述
    pub(super) fn title_status_picker_detail(&self) -> String {
        let lang = self.tool_labels;
        let en = is_en(lang);
        let cfg = self.current_session_title_config();
        let state = if cfg.auto_enabled {
            t(lang, "已开启", "On")
        } else {
            t(lang, "已关闭", "Off")
        };
        let model_desc = match cfg.model.as_deref() {
            Some(key) => key.to_string(),
            None => t(lang, "跟随当前模型", "Follow current model").to_string(),
        };
        if en {
            format!("Auto naming: {state} · Title model: {model_desc} · Enter to configure")
        } else {
            format!("自动命名：{state} · 标题模型：{model_desc} · 回车配置")
        }
    }

    /// 通知内置内核热重载 `agent.json -> title`（不扰动主会话 KV Cache）。
    pub(super) fn notify_kernel_title_reloaded(&mut self) {
        if self.active_backend_is_builtin()
            && let (Some(client), Some(sid)) =
                (self.active_client(), self.transcript.session_id.clone())
        {
            client.send(AcpCommand::SetConfigOption {
                session_id: sid,
                config_id: "__reload_title__".into(),
                value: String::new(),
            });
        }
    }

    /// 【会话标题】【处理 `/title` 命令】支持无参打开配置弹窗，以及 `on`/`off`/`toggle`/
    /// `model [provider/model|auto]`/`status`/`reset` 快捷子命令。
    ///
    /// 参数:
    /// - `arg`: `/title` 后的可选参数文本
    pub(super) fn handle_title_command(&mut self, arg: &str) {
        let lang = self.tool_labels;
        let en = is_en(lang);
        let trimmed = arg.trim();
        if trimmed.is_empty()
            || trimmed.eq_ignore_ascii_case("ui")
            || trimmed.eq_ignore_ascii_case("config")
        {
            self.open_title_config_picker();
            return;
        }

        let mut parts = trimmed.splitn(2, char::is_whitespace);
        let sub = parts.next().unwrap_or("").to_ascii_lowercase();
        let tail = parts.next().unwrap_or("").trim();

        match sub.as_str() {
            "status" => {
                let cfg = self.current_session_title_config();
                let switch = if cfg.auto_enabled {
                    t(lang, "已开启", "On")
                } else {
                    t(lang, "已关闭", "Off")
                };
                let model = cfg
                    .model
                    .as_deref()
                    .unwrap_or_else(|| t(lang, "跟随当前会话模型", "Follow current session model"));
                let msg = if en {
                    format!(
                        "Session auto-naming: {switch} · Title model: {model} (built-in kernel)"
                    )
                } else {
                    format!("会话自动命名：{switch} · 标题模型：{model}（内置内核生效）")
                };
                self.transcript.push_notice(msg, false);
            }
            "toggle" => {
                let mut cfg = self.current_session_title_config();
                cfg.auto_enabled = !cfg.auto_enabled;
                self.persist_session_title_config(cfg);
            }
            "reset" => {
                self.persist_session_title_config(SessionTitleConfig::default());
            }
            "model" => {
                if tail.is_empty() {
                    self.open_title_model_picker();
                } else {
                    self.set_title_model_value(tail);
                }
            }
            other => {
                if let Some(enabled) = parse_auto_title_toggle(other) {
                    let mut cfg = self.current_session_title_config();
                    cfg.auto_enabled = enabled;
                    self.persist_session_title_config(cfg);
                } else {
                    self.toast(
                        t(
                            lang,
                            "用法: /title [on|off|toggle|model [provider/model|auto]|status|reset]",
                            "Usage: /title [on|off|toggle|model [provider/model|auto]|status|reset]",
                        ),
                        true,
                    );
                }
            }
        }
    }

    /// 【会话标题】【处理 `/rename` 命令】内置内核直接透传内核执行（支持手动改名与 `--auto` 重起）；
    /// 外部 ACP 后端支持本地手动更新标题，并在请求 `--auto` 时给出明确提示。
    ///
    /// 参数:
    /// - `arg`: `/rename` 后的可选新标题或 `--auto`
    ///
    /// 返回:
    /// - `true` 表示已在本地消费，`false` 表示透传给内置内核执行
    pub(super) fn handle_rename_command(&mut self, arg: &str) -> bool {
        if self.active_backend_is_builtin() {
            return false;
        }
        let lang = self.tool_labels;
        let trimmed = arg.trim();
        if trimmed.is_empty()
            || trimmed.eq_ignore_ascii_case("--auto")
            || trimmed.eq_ignore_ascii_case("auto")
        {
            self.toast(
                t(
                    lang,
                    "当前为外部 ACP 后端，自动重起标题仅内置内核支持；可输入 /rename <新标题> 手动修改",
                    "Auto title regeneration requires built-in kernel; use /rename <title> to set manually",
                ),
                true,
            );
            return true;
        }
        let cleaned: String = trimmed
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(80)
            .collect();
        if !cleaned.is_empty() {
            self.transcript.title = Some(cleaned.clone());
            if let Some(sid) = self.transcript.session_id.clone() {
                self.sync_session_title_in_recent(&sid, &cleaned);
            }
            let msg = if is_en(lang) {
                format!("Session title updated: {cleaned}")
            } else {
                format!("会话标题已更新：{cleaned}")
            };
            self.toast(msg, false);
        }
        true
    }

    /// 打开会话自动命名与标题模型配置主选择器（`/title`）。
    pub(super) fn open_title_config_picker(&mut self) {
        let lang = self.tool_labels;
        let en = is_en(lang);
        let cfg = self.current_session_title_config();
        let auto_label = if cfg.auto_enabled {
            t(
                lang,
                "自动命名会话标题：已开启（回车关闭）",
                "Auto Session Naming: On (Enter to disable)",
            )
        } else {
            t(
                lang,
                "自动命名会话标题：已关闭（回车开启）",
                "Auto Session Naming: Off (Enter to enable)",
            )
        };
        let model_value = cfg
            .model
            .as_deref()
            .unwrap_or_else(|| t(lang, "跟随当前会话模型", "Follow current session model"));
        let model_label = if en {
            format!("Title Model: {model_value}")
        } else {
            format!("标题模型：{model_value}")
        };
        let items = vec![
            PickerItem::simple(
                "toggle_auto",
                auto_label,
                t(
                    lang,
                    "首轮助手回复后独立旁路调用标题模型命名，零污染主对话 KV Cache（不覆盖手动改名）",
                    "Generate session titles asynchronously via isolated aside call after turn 1 (zero KV cache impact)",
                ),
                cfg.auto_enabled,
            ),
            PickerItem::simple(
                "pick_model",
                model_label,
                t(
                    lang,
                    "选择独立轻量模型（如 Haiku / Flash Lite / Mini）用于起标题，或保持跟随当前会话模型",
                    "Pick a dedicated lightweight model for titling, or follow the active session model",
                ),
                cfg.model.is_some(),
            ),
            PickerItem::simple(
                "regenerate",
                t(
                    lang,
                    "立即为当前会话重起标题 (/rename --auto)",
                    "Regenerate Title for Current Session (/rename --auto)",
                ),
                t(
                    lang,
                    "按最近 3 轮对话立即调用标题模型生成并保存新标题",
                    "Summarize the last 3 turns immediately using the configured title model",
                ),
                false,
            ),
            PickerItem::simple(
                "reset",
                t(lang, "重置标题配置为默认", "Reset Title Config to Defaults"),
                t(
                    lang,
                    "恢复自动命名开启，标题模型恢复为跟随当前会话模型",
                    "Restore auto-naming On and title model to follow current session model",
                ),
                false,
            ),
        ];
        self.picker = Some(PickerState::new(
            PickerKind::TitleConfig,
            t(
                lang,
                "会话标题配置 (/title)",
                "Session Title Config (/title)",
            ),
            items,
            0,
        ));
    }

    /// 打开可搜索标题模型选择器（`/title model`），置顶提供“跟随当前会话模型”选项。
    pub(super) fn open_title_model_picker(&mut self) {
        let lang = self.tool_labels;
        let cfg = self.current_session_title_config();
        let current_override = cfg.model.as_deref();

        let mut items = vec![PickerItem::simple(
            TITLE_MODEL_FOLLOW_CURRENT_ID,
            t(
                lang,
                "跟随当前会话模型（默认）",
                "Follow current session model (default)",
            ),
            t(
                lang,
                "不单独指定模型，自动复用当前会话激活模型以关闭思考模式起标题",
                "Reuse the active session model with minimal/off thinking when generating titles",
            ),
            current_override.is_none(),
        )];

        // 1. 内置内核在线时优先复用已下发的 `model` 选项列表；否则直接从共享 `models.json` 构建目录
        let builtin_choices = self
            .active_backend_is_builtin()
            .then(|| {
                self.config_options
                    .iter()
                    .find(|c| c.id == "model" || c.category == "model")
                    .map(|opt| opt.options.clone())
            })
            .flatten()
            .filter(|opts| !opts.is_empty());

        if let Some(choices) = builtin_choices {
            for choice in choices {
                let active =
                    current_override.is_some_and(|cur| cur.eq_ignore_ascii_case(&choice.value));
                let desc = localize_builtin_choice_desc(&choice.description, lang);
                items.push(PickerItem::simple(choice.value, choice.name, desc, active));
            }
        } else {
            let launch = BuiltinLaunchConfig {
                models_path: self.effective_models_path(),
                ..BuiltinLaunchConfig::default()
            };
            let registry = ModelRegistry::load(&launch);
            for m in registry.sorted_models() {
                if !m.is_configured() {
                    continue;
                }
                let key = m.full_key();
                let active = current_override.is_some_and(|cur| cur.eq_ignore_ascii_case(&key));
                let auth_tag = t(lang, "可用", "Ready");
                let desc = format!("{} [{}] · {auth_tag}", m.provider, m.api.as_str());
                items.push(PickerItem::simple(key, m.name.clone(), desc, active));
            }
        }

        // 2. 若用户手工配置了不在目录中的自定义 `provider/model`，保留回显便于识别与取消
        if let Some(cur) = current_override
            && !items.iter().any(|i| i.id.eq_ignore_ascii_case(cur))
        {
            items.insert(
                1,
                PickerItem::simple(
                    cur.to_string(),
                    cur.to_string(),
                    t(
                        lang,
                        "当前自定义标题模型覆盖",
                        "Current custom title model override",
                    ),
                    true,
                ),
            );
        }

        let selected = items.iter().position(|i| i.active).unwrap_or(0);
        self.picker = Some(PickerState::new(
            PickerKind::TitleModel,
            t(
                lang,
                "选择标题模型 (/title model)",
                "Select Title Model (/title model)",
            ),
            items,
            selected,
        ));
    }

    /// 处理 `PickerKind::TitleConfig` 确认动作。
    ///
    /// 参数:
    /// - `item_id`: 选中的动作项 ID
    pub(super) fn apply_title_config_choice(&mut self, item_id: &str) {
        match item_id {
            "toggle_auto" => {
                let mut cfg = self.current_session_title_config();
                cfg.auto_enabled = !cfg.auto_enabled;
                self.persist_session_title_config(cfg);
            }
            "pick_model" => {
                self.open_title_model_picker();
            }
            "regenerate" => {
                self.submit_text("/rename --auto".into());
            }
            "reset" => {
                self.persist_session_title_config(SessionTitleConfig::default());
            }
            _ => {}
        }
    }

    /// 处理 `PickerKind::TitleModel` 确认动作。
    ///
    /// 参数:
    /// - `item`: 选中的模型条目
    pub(super) fn apply_title_model_choice(&mut self, item: PickerItem) {
        if item.id == TITLE_MODEL_FOLLOW_CURRENT_ID {
            self.set_title_model_value("auto");
        } else {
            self.set_title_model_value(&item.id);
        }
    }

    /// 解析并保存独立标题模型覆盖值（支持 `auto`/`clear` 清除，或校验后写入 `provider/model`）。
    fn set_title_model_value(&mut self, raw: &str) {
        let lang = self.tool_labels;
        let mut cfg = self.current_session_title_config();
        if is_follow_current_keyword(raw) {
            cfg.model = None;
            self.persist_session_title_config(cfg);
            return;
        }
        let launch = BuiltinLaunchConfig {
            models_path: self.effective_models_path(),
            ..BuiltinLaunchConfig::default()
        };
        let registry = ModelRegistry::load(&launch);
        let Some(spec) = registry.find_or_derive(raw) else {
            let msg = if is_en(lang) {
                format!("Title model not found: {raw}")
            } else {
                format!("未找到标题模型：{raw}（请使用 provider/model 或 /title model 选择）")
            };
            self.toast(msg, true);
            return;
        };
        cfg.model = Some(spec.full_key());
        self.persist_session_title_config(cfg);
    }

    /// 将 `SessionTitleConfig` 持久化写入共享 `agent.json`、热重载内置内核并弹出双语提示。
    fn persist_session_title_config(&mut self, cfg: SessionTitleConfig) {
        let lang = self.tool_labels;
        let en = is_en(lang);
        let Some(path) = self.effective_models_path() else {
            self.toast(
                t(
                    lang,
                    "无法定位 agent.json 配置路径",
                    "Unable to locate agent.json",
                ),
                true,
            );
            return;
        };
        match save_session_title_config(&path, &cfg) {
            Ok(saved) => {
                self.notify_kernel_title_reloaded();
                let switch = if saved.auto_enabled {
                    t(lang, "开启", "On")
                } else {
                    t(lang, "关闭", "Off")
                };
                let model_lbl = saved
                    .model
                    .as_deref()
                    .unwrap_or_else(|| t(lang, "跟随当前模型", "follow current model"));
                let msg = if en {
                    format!("Session auto-naming: {switch} · Title model: {model_lbl} (saved)")
                } else {
                    format!("会话自动命名：{switch} · 标题模型：{model_lbl}（已保存并热重载）")
                };
                self.toast(msg, false);
            }
            Err(err) => {
                self.toast(
                    format!(
                        "{}：{err}",
                        t(lang, "保存标题配置失败", "Failed to save title config")
                    ),
                    true,
                );
            }
        }
    }

    /// 将最新收到的会话标题同步回 `recent_sessions` 并按需刷新 `/resume` 列表，避免标题更新后列表滞后。
    ///
    /// 参数:
    /// - `session_id`: 目标会话 ID
    /// - `title`: 最新会话标题
    pub(super) fn sync_session_title_in_recent(&mut self, session_id: &str, title: &str) {
        let trimmed = title.trim();
        if session_id.is_empty() || trimmed.is_empty() {
            return;
        }
        let mut updated = false;
        for row in &mut self.recent_sessions {
            if row.session_id == session_id {
                if row.title != trimmed {
                    row.title = trimmed.to_string();
                    updated = true;
                }
                break;
            }
        }
        if updated {
            self.refresh_resume_picker_items();
        }
    }
}

#[cfg(test)]
#[path = "title_tests.rs"]
mod tests;
