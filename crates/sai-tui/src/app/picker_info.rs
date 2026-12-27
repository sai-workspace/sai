//! 信息与偏好类模态弹窗（微信控制面板、快捷键与命令帮助、会话状态、语言/工具风格、思考与待办展示形态）构造逻辑。

use crate::i18n::{is_en, t};
use crate::ui::overlay::{PickerItem, PickerKind, PickerState};
use crate::ui::rows::ToolLabelStyle;

use super::App;

impl App {
    /// 打开微信接入控制弹窗（当前会话按需接入、启动默认策略、扫码登录二维码、注销凭证）。
    pub(super) fn open_wechat_picker(&mut self) {
        let lang = self.tool_labels;
        let en = is_en(lang);
        let state_label = self.wechat.state.label();
        let session_toggle_label = if self.wechat.enabled {
            t(
                lang,
                "当前会话断开微信守护",
                "Disconnect WeChat daemon for this session",
            )
        } else {
            t(
                lang,
                "当前会话接入微信守护（异步连接或拉起）",
                "Connect WeChat daemon for this session",
            )
        };
        let default_toggle_label = if self.wechat.persisted_enabled {
            t(
                lang,
                "启动默认自动接入：已开启（点击改为按需手动）",
                "Auto-connect on startup: On (click to disable)",
            )
        } else {
            t(
                lang,
                "启动默认自动接入：已关闭（点击改为启动自动接入）",
                "Auto-connect on startup: Off (click to enable)",
            )
        };
        let items = vec![
            PickerItem::simple(
                "session_toggle",
                session_toggle_label,
                if en {
                    format!("Status: {state_label} (disconnected sessions skip WeChat routing)")
                } else {
                    format!("当前状态：{state_label}（未接入的会话不参与微信路由）")
                },
                self.wechat.enabled,
            ),
            PickerItem::simple(
                "default_toggle",
                default_toggle_label,
                t(
                    lang,
                    "配置新启动 sai 是否自动接入；也可通过 --wechat / --no-wechat 按次覆盖",
                    "Auto-connect new sai launches; override with --wechat / --no-wechat",
                ),
                self.wechat.persisted_enabled,
            ),
            PickerItem::simple(
                "login",
                t(
                    lang,
                    "扫码登录 / 刷新微信二维码",
                    "QR Login / Refresh WeChat QR",
                ),
                t(
                    lang,
                    "在终端弹窗渲染二维码接入微信；微信端支持 /help、/model、/new、/ws、/resume、/ls、/use",
                    "Show QR code in terminal; WeChat supports /help, /model, /new, /ws, /resume, /ls, /use",
                ),
                false,
            ),
            PickerItem::simple(
                "logout",
                t(
                    lang,
                    "退出登录并清除微信凭证",
                    "Log out and clear WeChat credentials",
                ),
                t(
                    lang,
                    "断开当前会话并删除本地 account.json / context.json",
                    "Disconnect session and delete local account.json / context.json",
                ),
                false,
            ),
        ];
        let title = if en {
            format!("WeChat Bridge (/wechat) · {state_label}")
        } else {
            format!("微信接入 (/wechat) · {state_label}")
        };
        self.picker = Some(PickerState::new(PickerKind::Wechat, title, items, 0));
    }

    /// 打开快捷键与斜杠命令帮助弹窗。
    pub(super) fn open_help_picker(&mut self) {
        let lang = self.tool_labels;
        let items = crate::i18n::commands::help_rows(lang)
            .iter()
            .map(|(k, v)| PickerItem::simple(*k, format!("{k:<24}"), *v, false))
            .collect();
        self.picker = Some(PickerState::new(
            PickerKind::Help,
            t(
                lang,
                "sai 快捷键与命令帮助",
                "sai Keybindings & Slash Commands",
            ),
            items,
            0,
        ));
    }

    /// 打开上下文与会话状态弹窗。
    pub(super) fn open_status_picker(&mut self) {
        use crate::transcript::format_short;
        let lang = self.tool_labels;
        let en = is_en(lang);
        let used = self.transcript.context_used;
        let win = self.transcript.context_window;
        let pct = if win > 0 {
            (used as f64 / win as f64) * 100.0
        } else {
            0.0
        };
        let denom = self.transcript.total_input + self.transcript.total_cached_read;
        let hit = (self.transcript.total_cached_read * 100)
            .checked_div(denom)
            .unwrap_or(0);
        let sid = self
            .transcript
            .session_id
            .as_deref()
            .unwrap_or(t(lang, "未连接", "Disconnected"))
            .to_string();

        let mut items = vec![
            PickerItem::simple(
                "compact",
                t(lang, "压缩上下文 (/compact)", "Compact Context (/compact)"),
                if en {
                    format!(
                        "Current {}/{} ({pct:.1}%) · Press Enter to compact context now",
                        format_short(used),
                        format_short(win),
                    )
                } else {
                    format!(
                        "当前 {}/{} ({pct:.1}%) · 回车立即压缩释放上下文",
                        format_short(used),
                        format_short(win),
                    )
                },
                true,
            ),
            PickerItem::simple(
                "model",
                if en {
                    format!("Switch Model (current: {})", self.model_label())
                } else {
                    format!("切换模型（当前 {}）", self.model_label())
                },
                if en {
                    format!(
                        "Total In {} · Out {} · Cache hit {}%",
                        format_short(self.transcript.total_input),
                        format_short(self.transcript.total_output),
                        hit
                    )
                } else {
                    format!(
                        "累计 输入 {} · 输出 {} · 缓存命中 {}%",
                        format_short(self.transcript.total_input),
                        format_short(self.transcript.total_output),
                        hit
                    )
                },
                false,
            ),
        ];
        if let Some((_, limit, capacity)) = self.current_context_option_info() {
            let eff = crate::kernel::context_budget::effective_context_tokens(limit, capacity);
            let eff_s = crate::kernel::context_budget::format_context_tokens(eff);
            let cap_s = crate::kernel::context_budget::format_context_tokens(capacity);
            let detail = match (en, limit) {
                (true, Some(_)) if eff < capacity => {
                    format!("Effective {eff_s} (custom cap · model max {cap_s}) · Enter to edit")
                }
                (true, _) => {
                    format!("Using model max {cap_s} · 300k/400k recommended for long sessions")
                }
                (false, Some(_)) if eff < capacity => {
                    format!("当前生效 {eff_s}（甜点覆盖 · 模型最大 {cap_s}）· 回车调整")
                }
                (false, _) => format!("当前按模型最大容量 {cap_s} 生效 · 长上下文推荐 300k/400k"),
            };
            items.push(PickerItem::simple(
                "context",
                t(
                    lang,
                    "配置上下文窗口 (/context)",
                    "Configure Context Window (/context)",
                ),
                detail,
                false,
            ));
        }
        items.push(PickerItem::simple(
            "copy_id",
            t(lang, "复制完整会话 ID", "Copy Full Session ID"),
            sid,
            false,
        ));
        items.push(PickerItem::simple(
            "stats",
            t(lang, "用量统计 (/stats)", "Usage statistics (/stats)"),
            t(
                lang,
                "本机内置会话的 Token、缓存、调用与估算费用",
                "Local built-in sessions · tokens, cache, calls and estimated cost",
            ),
            false,
        ));
        items.push(PickerItem::simple(
            "usage",
            format!(
                "{} {} (/usage)",
                t(lang, "查看", "Check"),
                self.usage_provider().heading(lang)
            ),
            self.status_usage_detail(),
            false,
        ));
        if self.active_backend_is_builtin() {
            items.push(PickerItem::simple(
                "title",
                t(
                    lang,
                    "会话自动命名与标题模型 (/title)",
                    "Session Auto-Naming & Title Model (/title)",
                ),
                self.title_status_picker_detail(),
                false,
            ));
        }
        items.push(PickerItem::simple(
            "context_info",
            t(
                lang,
                "上下文详情 (/ctx info)",
                "Context details (/ctx info)",
            ),
            t(
                lang,
                "查看用量、提示词、工具及对话明细",
                "Inspect token usage, prompt, tools and messages",
            ),
            false,
        ));
        self.picker = Some(PickerState::new(
            PickerKind::Status,
            t(lang, "上下文与会话状态", "Context & Session Status"),
            items,
            0,
        ));
    }

    /// 打开语言选择弹窗（统一控制界面文案与工具调用标签的中英文切换）。
    pub(super) fn open_tool_labels_picker(&mut self) {
        let lang = self.tool_labels;
        let items = vec![
            PickerItem::simple(
                ToolLabelStyle::Zh.id(),
                ToolLabelStyle::Zh.label_styled(lang),
                t(
                    lang,
                    "中文界面与中文工具标签（执行 · 读取 · 编辑 · 搜索 · 探索）",
                    "Chinese UI and tool labels (执行 · 读取 · 编辑 · 搜索 · 探索)",
                ),
                self.tool_labels == ToolLabelStyle::Zh,
            ),
            PickerItem::simple(
                ToolLabelStyle::Semantic.id(),
                ToolLabelStyle::Semantic.label_styled(lang),
                "English UI and tool labels (Ran · Read · Edited · Explored)",
                self.tool_labels == ToolLabelStyle::Semantic,
            ),
        ];
        let selected = items.iter().position(|i| i.active).unwrap_or(0);
        self.picker = Some(PickerState::new(
            PickerKind::ToolLabels,
            t(lang, "切换语言 (/lang)", "Language (/lang)"),
            items,
            selected,
        ));
    }

    /// 打开思考块展示形态选择弹窗（单行收起 / 末尾 3 行预览 / 展开全部）。
    pub(super) fn open_thought_picker(&mut self) {
        let lang = self.tool_labels;
        let cur = self.transcript.default_thought_display;
        let items = vec![
            PickerItem::simple(
                "compact",
                t(lang, "单行收起 (compact)", "Compact single line (compact)"),
                t(
                    lang,
                    "思考块默认折叠为单行摘要，点击可展开查看",
                    "Collapse thinking blocks to one line by default; click to expand",
                ),
                self.thought_compact || cur == crate::transcript::ThoughtDisplay::Collapsed,
            ),
            PickerItem::simple(
                "preview",
                t(
                    lang,
                    "末尾 3 行预览 (preview·默认)",
                    "Last 3 lines preview (default)",
                ),
                t(
                    lang,
                    "流式与完成后默认展示末尾 3 行思考，上方可步进展开",
                    "Show last 3 lines while streaming and done; expand upward on demand",
                ),
                !self.thought_compact && cur == crate::transcript::ThoughtDisplay::Preview,
            ),
            PickerItem::simple(
                "expanded",
                t(lang, "展开全部 (expanded)", "Always expanded (expanded)"),
                t(
                    lang,
                    "完整展示全部思考正文",
                    "Show full thinking text without folding",
                ),
                !self.thought_compact && cur == crate::transcript::ThoughtDisplay::Expanded,
            ),
        ];
        let selected = items.iter().position(|i| i.active).unwrap_or(0);
        self.picker = Some(PickerState::new(
            PickerKind::ThoughtDisplay,
            t(
                lang,
                "思考展示形态 (/thought)",
                "Thinking Display (/thought)",
            ),
            items,
            selected,
        ));
    }

    /// 打开待办 Todos 展示形态选择弹窗（默认单行收起 vs 展开清单）。
    pub(super) fn open_todos_picker(&mut self) {
        let lang = self.tool_labels;
        let items = vec![
            PickerItem::simple(
                "compact",
                t(
                    lang,
                    "单行收起 (compact·默认)",
                    "Compact single line (default)",
                ),
                t(
                    lang,
                    "时间线与底部停靠待办条默认收为单行摘要，右侧边栏始终保持多行清单",
                    "Collapse timeline and dock Todos bar to one line; sidebar keeps full list",
                ),
                self.todos_compact,
            ),
            PickerItem::simple(
                "expand",
                t(lang, "展开清单 (expand)", "Expanded checklist (expand)"),
                t(
                    lang,
                    "时间线与底部停靠待办条默认展开步骤列表与实时进度",
                    "Expand timeline and dock Todos checklist with live progress by default",
                ),
                !self.todos_compact,
            ),
        ];
        let selected = items.iter().position(|i| i.active).unwrap_or(0);
        self.picker = Some(PickerState::new(
            PickerKind::TodosDisplay,
            t(
                lang,
                "待办 Todos 展示形态 (/todos)",
                "Todos Display (/todos)",
            ),
            items,
            selected,
        ));
    }
}
