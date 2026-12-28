//! 【网络搜索】【TUI `/web` 命令分发与热同步】支持无参/`ui` 打开 `[Web]` 全屏配置页、
//! `status` 查看当前默认搜索/抓取与密钥状态，以及 `provider <id>` / `fetch <id>` 快捷切换落盘并热重载内置内核。

use crate::i18n::{is_en, t};
use crate::kernel::config_store::{load_web_config, save_web_config};

use super::App;
use super::knowledge_manager::KnowledgeTab;

impl App {
    /// 【网络搜索】【TUI `/web` 入口】无参或 `ui` 打开 `[Web]` 配置页；
    /// `status` 展示当前默认供应商、回退链与密钥状态；`provider/fetch <id>` 快捷切换并持久化。
    ///
    /// 参数:
    /// - `arg`: `/web` 之后的命令参数
    ///
    /// 返回:
    /// - `true` 表示已由本地消费
    pub(super) fn handle_web_command(&mut self, arg: &str) -> bool {
        let lang = self.tool_labels;
        let trimmed = arg.trim();
        let (sub, rest) = split_first_word(trimmed);
        let lower = sub.to_ascii_lowercase();

        // 1. 无参或 ui/config/panel：打开全屏 [Web] 配置页
        if trimmed.is_empty() || matches!(lower.as_str(), "ui" | "config" | "panel") {
            self.open_knowledge_manager(KnowledgeTab::Web, None);
            return true;
        }

        let Some(path) = self.effective_models_path() else {
            self.toast(
                t(
                    lang,
                    "无法定位 models.json 配置路径",
                    "Unable to locate models.json",
                ),
                true,
            );
            return true;
        };

        // 2. status：本地展示当前默认搜索/抓取供应商与密钥状态
        if lower == "status" {
            let cfg = load_web_config(Some(&path));
            let search_key = cfg
                .provider_entry(&cfg.search_provider)
                .api_key
                .is_some()
                || (cfg.search_provider == "keenable"
                    && std::env::var("KEENABLE_API_KEY").is_ok())
                || (cfg.search_provider == "deepseek"
                    && (std::env::var("DEEPSEEK_API_KEY").is_ok()
                        || std::env::var("DEEPSEEK_SEARCH_API_KEY").is_ok()));
            let key_state = if cfg.search_provider == "keenable" && !search_key {
                t(lang, "免密/环境变量", "Keyless/Env")
            } else if search_key {
                t(lang, "已配置", "Configured")
            } else {
                t(lang, "未配置", "Unset")
            };
            let msg = if is_en(lang) {
                format!(
                    "Web search: {} ({key_state}) · fetch: {} · fallbacks: [{}] · direct fallback: {} · timeout: {}s",
                    cfg.search_provider,
                    cfg.fetch_provider,
                    cfg.fallback_search_providers.join(", "),
                    cfg.fallback_to_direct_fetch,
                    cfg.effective_timeout_secs()
                )
            } else {
                format!(
                    "网络搜索：{}（{key_state}）· 抓取：{} · 回退链：[{}] · 直连兜底：{} · 超时：{}s",
                    cfg.search_provider,
                    cfg.fetch_provider,
                    cfg.fallback_search_providers.join(", "),
                    cfg.fallback_to_direct_fetch,
                    cfg.effective_timeout_secs()
                )
            };
            self.transcript.push_notice(msg, false);
            return true;
        }

        // 3. provider/fetch <id>：校验供应商 ID，写入 models.json 并热重载内核
        if lower == "provider" || lower == "search" || lower == "fetch" {
            let id = rest.trim();
            let mut cfg = load_web_config(Some(&path));
            if id.is_empty() {
                self.toast(
                    t(
                        lang,
                        "用法：/web provider <deepseek|keenable> 或 /web fetch <deepseek|keenable|direct_http>",
                        "Usage: /web provider <id> or /web fetch <id>",
                    ),
                    true,
                );
                return true;
            }
            if lower == "fetch" {
                if !cfg.available_fetch_providers().iter().any(|p| p == id) {
                    self.toast(
                        format!(
                            "未知抓取供应商 `{id}`，可选：{}",
                            cfg.available_fetch_providers().join(", ")
                        ),
                        true,
                    );
                    return true;
                }
                cfg.fetch_provider = id.to_string();
            } else {
                if !cfg.available_search_providers().iter().any(|p| p == id) {
                    self.toast(
                        format!(
                            "未知搜索供应商 `{id}`，可选：{}",
                            cfg.available_search_providers().join(", ")
                        ),
                        true,
                    );
                    return true;
                }
                cfg.search_provider = id.to_string();
            }
            match save_web_config(&path, &cfg) {
                Ok(saved) => {
                    self.notify_kernel_web_reloaded();
                    let msg = if lower == "fetch" {
                        format!("已将默认抓取供应商设为 `{}`", saved.fetch_provider)
                    } else {
                        format!("已将默认搜索供应商设为 `{}`", saved.search_provider)
                    };
                    self.toast(msg, false);
                }
                Err(err) => self.toast(format!("保存 web 配置失败：{err}"), true),
            }
            return true;
        }

        self.toast(
            t(
                lang,
                "用法：/web [ui|status|provider <id>|fetch <id>]",
                "Usage: /web [ui|status|provider <id>|fetch <id>]",
            ),
            true,
        );
        true
    }
}

/// 拆分首词与剩余参数。
fn split_first_word(input: &str) -> (&str, &str) {
    let trimmed = input.trim();
    match trimmed.split_once(char::is_whitespace) {
        Some((head, tail)) => (head, tail.trim()),
        None => (trimmed, ""),
    }
}
