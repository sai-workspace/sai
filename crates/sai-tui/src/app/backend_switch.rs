//! 【后端热切换】【/acp 指令与主后端托管】支持在运行中零重启切换主后端（内置内核 `builtin`
//! 与 `agy` / `codex` / `claude` / `gemini` / `opencode` 或任意自定义 ACP v1 命令），
//! 并通过代际编号 `epoch` 彻底隔离旧后端退出产生的迟到事件。

use tokio::sync::mpsc;

use crate::acp::{AcpCommand, AcpEvent};
use crate::backend::BackendHandle;
use crate::kernel::BuiltinLaunchConfig;
use crate::transcript::Transcript;
use crate::ui::overlay::{PickerItem, PickerKind, PickerState};
use crate::worker::{binary_exists_in_path, resolve_acp_spec};

use super::App;

/// 挂载在 `App` 上的主后端宿主上下文（支持运行期热切换与 `/connect` 热重载）。
#[derive(Default)]
pub struct PrimaryBackendHost {
    /// 带代际标签的主后端事件聚合发送端 `(epoch, AcpEvent)`
    pub event_tx: Option<mpsc::UnboundedSender<(u64, AcpEvent)>>,
    /// 注入给主后端及内置 `bash` 的本地控制环境变量
    pub env: Vec<(String, String)>,
    /// 单调递增的主后端代际编号，用于丢弃已关闭旧后端的迟到事件
    pub epoch: u64,
    /// 当前主后端规范命令串（默认 `"builtin"`）
    pub current_spec: String,
    /// 当前主后端是否为进程内内置内核
    pub is_builtin: bool,
    /// 启动时继承的内置内核配置覆盖项
    pub builtin_launch: BuiltinLaunchConfig,
}

impl App {
    /// 【后端热切换】【绑定主后端宿主参数】在 `main.rs` 启动阶段登记主事件通道、环境与初始后端。
    pub fn configure_primary_host(
        &mut self,
        event_tx: mpsc::UnboundedSender<(u64, AcpEvent)>,
        env: Vec<(String, String)>,
        epoch: u64,
        current_spec: String,
        is_builtin: bool,
        builtin_launch: BuiltinLaunchConfig,
    ) {
        self.primary_host = PrimaryBackendHost {
            event_tx: Some(event_tx),
            env,
            epoch,
            current_spec,
            is_builtin,
            builtin_launch,
        };
    }

    /// 过滤代际后分发主后端 `AcpEvent`，确保旧后端退出时的迟到事件不会干扰新后端。
    pub fn handle_primary_acp_event(&mut self, epoch: u64, ev: AcpEvent) {
        if epoch != self.primary_host.epoch {
            return;
        }
        self.handle_acp_event(ev);
    }

    /// 【后端热切换】【打开 /acp 后端选择器】列出内置内核与主流 ACP v1 后端及其本机可用状态。
    pub(super) fn open_acp_picker(&mut self) {
        use crate::i18n::{is_en, t};
        let lang = self.tool_labels;
        let cur = self.primary_host.current_spec.trim();
        let cur_resolved = resolve_acp_spec(Some(cur), "builtin");

        let candidates: &[(&str, &str, &str, bool)] = &[
            (
                "builtin",
                t(lang, "内置内核 (sai-kernel)", "Built-in Kernel (sai-kernel)"),
                t(
                    lang,
                    "默认进程内多协议内核 · 零外部依赖 · 支持 /connect",
                    "Default in-process multi-protocol kernel · zero external deps · /connect",
                ),
                true,
            ),
            (
                "agy",
                "Antigravity CLI (agy acp)",
                if binary_exists_in_path("agy") {
                    t(lang, "本机已检测到 agy · 原生 ACP v1", "Found agy in PATH · Native ACP v1")
                } else {
                    t(lang, "PATH 未找到 agy，需先安装 Antigravity CLI", "agy not found in PATH")
                },
                binary_exists_in_path("agy"),
            ),
            (
                "codex",
                "OpenAI Codex ACP (codex-acp)",
                if binary_exists_in_path("codex-acp") {
                    t(lang, "本机已检测到 codex-acp", "Found codex-acp in PATH")
                } else {
                    t(
                        lang,
                        "未检测到本地 codex-acp（亦可用 /acp npx -y @agentclientprotocol/codex-acp）",
                        "codex-acp not found (or run /acp npx -y @agentclientprotocol/codex-acp)",
                    )
                },
                binary_exists_in_path("codex-acp"),
            ),
            (
                "claude",
                "Claude Agent ACP (claude-agent-acp)",
                if binary_exists_in_path("claude-agent-acp")
                    || binary_exists_in_path("claude-code-acp")
                {
                    t(lang, "本机已检测到 Claude ACP 适配器", "Found Claude ACP adapter in PATH")
                } else {
                    t(
                        lang,
                        "未检测到本地适配器（亦可用 /acp npx -y @agentclientprotocol/claude-agent-acp）",
                        "Adapter not found (or run /acp npx -y @agentclientprotocol/claude-agent-acp)",
                    )
                },
                binary_exists_in_path("claude-agent-acp")
                    || binary_exists_in_path("claude-code-acp"),
            ),
            (
                "gemini",
                "Gemini CLI (gemini --acp)",
                if binary_exists_in_path("gemini") {
                    t(lang, "本机已检测到 gemini", "Found gemini in PATH")
                } else {
                    t(lang, "PATH 未找到 gemini CLI", "gemini CLI not found in PATH")
                },
                binary_exists_in_path("gemini"),
            ),
            (
                "opencode",
                "OpenCode (opencode acp)",
                if binary_exists_in_path("opencode") {
                    t(lang, "本机已检测到 opencode", "Found opencode in PATH")
                } else {
                    t(lang, "PATH 未找到 opencode CLI", "opencode CLI not found in PATH")
                },
                binary_exists_in_path("opencode"),
            ),
        ];

        let mut items: Vec<PickerItem> = Vec::with_capacity(candidates.len() + 1);
        let mut active_idx = 0usize;
        let mut matched_known = false;

        for (i, &(id, label, desc, avail)) in candidates.iter().enumerate() {
            let is_cur = if id == "builtin" {
                self.primary_host.is_builtin
            } else {
                !self.primary_host.is_builtin && cur_resolved.label.eq_ignore_ascii_case(id)
            };
            if is_cur {
                active_idx = i;
                matched_known = true;
            }
            let mut item = PickerItem::simple(id, label, desc, is_cur);
            item.meta = if is_cur {
                t(lang, "当前", "Active").into()
            } else if avail {
                t(lang, "可用", "Ready").into()
            } else {
                t(lang, "未安装", "Missing").into()
            };
            items.push(item);
        }

        if !matched_known && !cur.is_empty() {
            active_idx = items.len();
            let mut custom = PickerItem::simple(
                cur,
                if is_en(lang) {
                    format!("Custom ACP: {cur}")
                } else {
                    format!("自定义 ACP: {cur}")
                },
                t(lang, "当前运行中的自定义命令", "Active custom ACP command"),
                true,
            );
            custom.meta = t(lang, "当前", "Active").into();
            items.push(custom);
        }

        self.picker = Some(PickerState::new(
            PickerKind::AcpBackend,
            t(
                lang,
                "切换主后端 (/acp [builtin|agy|codex|claude|自定义命令])",
                "Switch Primary Backend (/acp [builtin|agy|codex|claude|cmd])",
            ),
            items,
            active_idx,
        ));
    }

    /// 【后端热切换】【实时切换主后端】按给定别名或命令启动新后端，成功后释放旧主后端。
    ///
    /// 参数:
    /// - `raw_spec`: 目标后端别名（如 `builtin` / `agy` / `codex` / `claude`）或完整命令行
    ///
    /// 返回:
    /// - 切换成功返回 `true`，启动失败保持原后端不变并返回 `false`
    pub fn switch_primary_backend(&mut self, raw_spec: &str) -> bool {
        let Some(agg_tx) = self.primary_host.event_tx.clone() else {
            self.toast("当前离线预览模式不支持切换后端", true);
            return false;
        };
        let resolved = resolve_acp_spec(Some(raw_spec), "builtin");
        let next_epoch = self.primary_host.epoch.saturating_add(1);
        let (raw_tx, mut raw_rx) = mpsc::unbounded_channel::<AcpEvent>();

        // 1. 先尝试启动目标后端；若启动失败不破坏现有连接
        let spawn_res = if resolved.is_builtin {
            BackendHandle::spawn_builtin(
                self.cwd.clone(),
                self.primary_host.env.clone(),
                self.primary_host.builtin_launch.clone(),
                raw_tx,
            )
        } else {
            BackendHandle::spawn_external_with_env(
                resolved.program.clone(),
                resolved.args.clone(),
                self.cwd.clone(),
                self.primary_host.env.clone(),
                raw_tx,
            )
        };

        let new_client = match spawn_res {
            Ok(c) => c,
            Err(err) => {
                self.toast(format!("切换后端 `{}` 失败：{err}", resolved.raw_cmd), true);
                return false;
            }
        };

        // 2. 启动带新代际编号的事件转发协程
        tokio::spawn(async move {
            while let Some(ev) = raw_rx.recv().await {
                if agg_tx.send((next_epoch, ev)).is_err() {
                    break;
                }
            }
        });

        // 3. 优雅回收旧主后端并清理归属于旧主后端的并行槽位（保留独立 Worker）
        if let Some(old_client) = self.client.replace(new_client) {
            old_client.send(AcpCommand::Shutdown);
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                handle.spawn(async move {
                    old_client.shutdown().await;
                });
            }
        }
        self.parallel_sessions.retain(|_, s| s.backend_id != 0);

        // 4. 更新主后端状态、Worker 默认命令与本地 agy 子代理监视器
        self.primary_host.epoch = next_epoch;
        self.primary_host.current_spec = resolved.raw_cmd.clone();
        self.primary_host.is_builtin = resolved.is_builtin;
        self.workers.default_acp_cmd = resolved.raw_cmd.clone();

        let is_local_agy = !resolved.is_builtin
            && resolved.args.first().is_some_and(|a| a == "acp")
            && std::path::Path::new(&resolved.program)
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.eq_ignore_ascii_case("agy") || n.eq_ignore_ascii_case("agy.exe"));
        self.completion_cache
            .set_include_agy_builtin_skills(is_local_agy);
        self.subagents = Default::default();
        if is_local_agy && let Some(root) = crate::paths::agy_brain_dir() {
            self.subagents.enable_local(root);
        }

        // 5. 重置前台主会话进入建连握手态，等待新后端返回 Initialized + SessionReady
        self.active_backend_id = 0;
        self.active_worker = None;
        self.active_worktree = None;
        self.connecting = true;
        self.busy = false;
        self.in_flight_prompts.clear();
        self.queued_messages.clear();
        self.permission = None;
        self.elicitation = None;
        self.model_config_modal = None;
        self.pending_model_config_followup = None;
        self.goal_modal = None;
        self.current_goal = None;
        self.background.clear();
        self.todo_call_ids.clear();
        self.async_turn_last_event = None;
        self.async_turn_saw_usage = false;
        self.config_options.clear();
        self.modes.clear();
        self.recent_sessions.clear();
        self.available_commands.clear();
        self.last_auto_applied_thought = None;
        self.agent_banner = if resolved.is_builtin {
            "sai-kernel (内置内核)".into()
        } else {
            format!("正在连接 {}…", resolved.label)
        };
        self.fallback_model_name = "连接中…".into();
        self.tier = None;
        self.transcript = Transcript::new();
        self.transcript.default_thought_display = if self.thought_compact {
            crate::transcript::ThoughtDisplay::Collapsed
        } else {
            crate::transcript::ThoughtDisplay::Preview
        };
        self.transcript.default_plan_expanded = !self.todos_compact;
        self.reset_transient_view_state();

        let notice = if resolved.is_builtin {
            "已切换至内置内核 (sai-kernel)".to_string()
        } else {
            format!("已切换至 ACP 后端：{} ({})", resolved.label, resolved.raw_cmd)
        };
        self.toast(notice, false);
        true
    }

    /// 在 `/connect` 保存新供应商与模型配置后，原地热重载内置内核模型目录并激活目标模型。
    pub(super) fn apply_connected_models(
        &mut self,
        provider_id: &str,
        default_model_id: &str,
        saved_count: usize,
    ) {
        let full_model_key = format!("{provider_id}/{default_model_id}");
        if self.primary_host.is_builtin {
            if self.active_backend_id != 0 {
                self.active_backend_id = 0;
                self.active_worker = None;
                self.active_worktree = None;
            }
            if let (Some(client), Some(sid)) = (self.client.as_ref(), self.transcript.session_id.clone()) {
                client.send(AcpCommand::SetConfigOption {
                    session_id: sid,
                    config_id: "__reload_models__".into(),
                    value: full_model_key.clone(),
                });
                self.toast(
                    format!("已接入 {provider_id}（{saved_count} 个模型），当前模型：{default_model_id}"),
                    false,
                );
                return;
            }
        }
        // 若当前处于外部 ACP 后端或主会话未就绪，直接切换至内置内核加载新配置
        self.primary_host.builtin_launch.provider = Some(provider_id.to_string());
        self.primary_host.builtin_launch.model = Some(default_model_id.to_string());
        self.workers.builtin_launch.provider = Some(provider_id.to_string());
        self.workers.builtin_launch.model = Some(default_model_id.to_string());
        if self.primary_host.event_tx.is_some() {
            let _ = self.switch_primary_backend("builtin");
        }
        self.toast(
            format!("已保存 {provider_id}（{saved_count} 个模型），默认模型：{full_model_key}"),
            false,
        );
    }
}
