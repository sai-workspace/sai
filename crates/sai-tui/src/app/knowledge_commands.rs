//! 【知识与能力管理】【TUI `/skills` 与 `/memory` 双模式命令分发】负责无参唤起全屏离屏管理视图、
//! 空闲内置内核透传富 Markdown 斜杠指令，以及忙碌/外部 ACP 后端下的本地读写、持久化与热同步。

use std::collections::BTreeSet;
use std::path::PathBuf;

use crate::acp::AcpCommand;
use crate::clipboard;
use crate::kernel::adapter_knowledge_cmds::{
    render_scoped_memory_list_markdown, render_scoped_memory_search_markdown,
    render_skill_detail_markdown, render_skills_summary_markdown,
};
use crate::kernel::config_store::{
    load_memory_distill_config, read_models_file, save_jev_config, save_memory_distill_config,
    save_skill_policy,
};
use crate::kernel::tools::memory::{delete_scoped_memory, read_scoped_memory, write_scoped_memory};
use crate::kernel::tools::memory_scope::{
    MemoryScope, resolve_project_memory_dir, split_scoped_name,
};
use crate::kernel::tools::skill_policy::{SkillExposure, SkillPolicyConfig};

use super::App;
use super::knowledge_manager::{KnowledgeManagerState, KnowledgeTab};

impl App {
    /// 判断当前前台会话是否连接在进程内内置内核上。
    pub(super) fn active_backend_is_builtin(&self) -> bool {
        if self.active_backend_id == 0 {
            self.primary_host.is_builtin
        } else {
            self.workers
                .clients
                .get(&self.active_backend_id)
                .is_some_and(crate::backend::BackendHandle::is_builtin)
        }
    }

    /// 解析当前应读写的 `models.json` 路径（优先使用测试/宿主覆盖，否则回退标准路径）。
    pub(super) fn effective_models_path(&self) -> Option<PathBuf> {
        self.primary_host
            .builtin_launch
            .models_path
            .clone()
            .or_else(crate::paths::kernel_models_path)
    }

    /// 解析当前应读写的跨会话记忆根目录。
    pub(super) fn effective_memories_dir(&self) -> PathBuf {
        self.primary_host
            .builtin_launch
            .memories_dir
            .clone()
            .unwrap_or_else(crate::paths::kernel_memories_dir)
    }

    /// 打开全屏离屏 Skills / Memory 交互管理视图（可指定初始聚焦条目名）。
    ///
    /// 参数:
    /// - `tab`: 初始打开的标签页（`Skills` 或 `Memory`）
    /// - `focus_name`: 可选初始定位条目名称
    pub fn open_knowledge_manager(&mut self, tab: KnowledgeTab, focus_name: Option<&str>) {
        // 清理可能并存的浮层与文本选择，独占整帧画布
        self.prompt_viewer = None;
        self.picker = None;
        self.model_config_modal = None;
        self.goal_modal = None;
        self.selection = None;
        self.dragging = false;
        self.dragging_scrollbar = false;
        self.hover = crate::ui::HoverTarget::None;

        let mut mgr = KnowledgeManagerState::open(
            tab,
            self.cwd.clone(),
            self.effective_models_path(),
            self.effective_memories_dir(),
        );
        mgr.lang = self.tool_labels;
        if let Some(name) = focus_name {
            mgr.focus_item_by_name(name);
        }
        self.knowledge_manager = Some(mgr);
    }

    /// 通知内置内核热重载 `agent.json` 中的最新技能策略并刷新前端补全缓存。
    pub(super) fn notify_kernel_skills_reloaded(&mut self) {
        self.completion_cache.invalidate();
        if self.active_backend_is_builtin()
            && let (Some(client), Some(sid)) =
                (self.active_client(), self.transcript.session_id.clone())
        {
            client.send(AcpCommand::SetConfigOption {
                session_id: sid,
                config_id: "__reload_skills__".into(),
                value: String::new(),
            });
        }
    }

    /// 通知内置内核热重载 `agent.json` 中的最新 Jev 配置并重建工具路由器。
    pub(super) fn notify_kernel_jev_reloaded(&mut self) {
        if self.active_backend_is_builtin()
            && let (Some(client), Some(sid)) =
                (self.active_client(), self.transcript.session_id.clone())
        {
            client.send(AcpCommand::SetConfigOption {
                session_id: sid,
                config_id: "__reload_jev__".into(),
                value: String::new(),
            });
        }
    }

    /// 通知内置内核热重载 `agent.json -> memory` 中的压缩后记忆提炼开关与模型配置。
    pub(super) fn notify_kernel_memory_reloaded(&mut self) {
        if self.active_backend_is_builtin()
            && let (Some(client), Some(sid)) =
                (self.active_client(), self.transcript.session_id.clone())
        {
            client.send(AcpCommand::SetConfigOption {
                session_id: sid,
                config_id: "__reload_memory__".into(),
                value: String::new(),
            });
        }
    }

    /// 【知识管理】【TUI `/jev` 双模式入口】无参或 `ui` 打开全屏离屏 Jev 配置界面；
    /// 带参时空闲内置内核直通内核执行，其余场景本地修改 `agent.json` 并热同步。
    ///
    /// 参数:
    /// - `arg`: `/jev` 之后的用户输入参数
    ///
    /// 返回:
    /// - `true` 表示已由本地消费，`false` 表示交由内置内核斜杠命令执行
    pub(super) fn handle_jev_command(&mut self, arg: &str) -> bool {
        let trimmed = arg.trim();
        let (sub, _) = split_first_word(trimmed);

        // 1. 无参或 `ui`：打开全屏离屏管理视图并聚焦 Jev 标签页
        if trimmed.is_empty() || sub.eq_ignore_ascii_case("ui") {
            self.open_knowledge_manager(KnowledgeTab::Jev, None);
            return true;
        }

        // 2. 空闲且直连内置内核时，将带参子命令交由内核输出实时会话与连接状态
        if self.active_backend_is_builtin()
            && !self.connecting
            && !self.is_generating()
            && self.transcript.session_id.is_some()
        {
            return false;
        }

        // 3. 本地直执 `/jev status | routing on/off | audit on/off`
        self.execute_jev_subcommand_locally(trimmed);
        true
    }

    fn execute_jev_subcommand_locally(&mut self, arg: &str) {
        let models_path = self.effective_models_path();
        let mut cfg = models_path
            .as_deref()
            .and_then(read_models_file)
            .and_then(|d| d.jev)
            .unwrap_or_default();
        let (target, val) = split_first_word(arg);
        if target.eq_ignore_ascii_case("status") {
            let info = cfg.connection_info();
            let msg = format!(
                "**Jev System One 状态**\n- 端点：`{}` · 模型：`{}` · 密钥：{}\n- 语义路由：`{}`（threshold={:.2}, maxTools={}, maxSkills={}, maxMemories={}）\n- 权限审计：`{}`（minProb={:.2}, minConf={:.2}）",
                info.endpoint,
                info.model,
                if info.has_api_key {
                    "已配置"
                } else {
                    "未配置"
                },
                cfg.routing.enabled,
                cfg.routing.threshold,
                cfg.routing.max_tools,
                cfg.routing.max_skills,
                cfg.routing.max_memories,
                cfg.audit.enabled,
                cfg.audit.minimum_probability,
                cfg.audit.minimum_confidence,
            );
            self.transcript.push_notice(msg, false);
            self.toast("已输出 Jev 配置状态", false);
            return;
        }
        let flag = match val.to_ascii_lowercase().as_str() {
            "on" | "true" | "1" | "enable" => Some(true),
            "off" | "false" | "0" | "disable" => Some(false),
            _ => None,
        };
        let label = match (target.to_ascii_lowercase().as_str(), flag) {
            ("routing", Some(on)) => {
                cfg.routing.enabled = on;
                format!("已将 Jev 语义路由设为 `{on}`")
            }
            ("audit", Some(on)) => {
                cfg.audit.enabled = on;
                format!("已将 Jev 权限自动审计设为 `{on}`")
            }
            _ => {
                self.toast("用法: /jev [ui|status|routing on/off|audit on/off]", true);
                return;
            }
        };
        let Some(p) = models_path else {
            self.toast("无法解析 agent.json 路径", true);
            return;
        };
        match save_jev_config(&p, &cfg) {
            Ok(()) => {
                self.notify_kernel_jev_reloaded();
                self.transcript.push_notice(
                    format!(
                        "{label}（已写入 `{}`）",
                        crate::kernel::config_store::agent_config_path(&p).display()
                    ),
                    false,
                );
                self.toast(label, false);
            }
            Err(err) => self.toast(format!("保存 Jev 配置失败: {err}"), true),
        }
    }

    /// 【知识管理】【TUI `/skills` 双模式入口】无参或 `ui` 打开全屏离屏管理视图；
    /// 带参时空闲内置内核直通内核富 Markdown 执行，其余场景本地即时执行并热同步。
    ///
    /// 参数:
    /// - `arg`: `/skills` 之后的用户输入参数
    ///
    /// 返回:
    /// - `true` 表示已由本地消费，`false` 表示交由内置内核斜杠命令执行
    pub(super) fn handle_skills_command(&mut self, arg: &str) -> bool {
        let trimmed = arg.trim();
        let (sub, rest) = split_first_word(trimmed);

        // 1. 无参或 `ui`/`open`：直接打开全屏离屏交互管理视图
        if trimmed.is_empty() || sub.eq_ignore_ascii_case("ui") {
            self.open_knowledge_manager(KnowledgeTab::Skills, None);
            return true;
        }
        if sub.eq_ignore_ascii_case("open") && !rest.is_empty() {
            self.open_knowledge_manager(KnowledgeTab::Skills, Some(rest));
            return true;
        }

        // 2. 空闲且直连内置内核时，将带参子命令交由内置内核输出富 Markdown 表格并带实时会话加载态
        if self.active_backend_is_builtin()
            && !self.connecting
            && !self.is_generating()
            && self.transcript.session_id.is_some()
        {
            return false;
        }

        // 3. 外部 ACP 后端、生成期或未建连态：本地直执并同步写盘
        self.execute_skills_subcommand_locally(trimmed);
        true
    }

    /// 【知识管理】【TUI `/memory` 双模式入口】无参或 `ui` 打开全屏离屏管理视图；
    /// 带参时空闲内置内核直通内核富 Markdown 执行，其余场景本地即时执行。
    ///
    /// 参数:
    /// - `arg`: `/memory` 之后的用户输入参数
    ///
    /// 返回:
    /// - `true` 表示已由本地消费，`false` 表示交由内置内核斜杠命令执行
    pub(super) fn handle_memory_command(&mut self, arg: &str) -> bool {
        let trimmed = arg.trim();
        let (sub, rest) = split_first_word(trimmed);

        // 1. 无参或 `ui`/`open`：打开全屏离屏交互管理视图
        if trimmed.is_empty() || sub.eq_ignore_ascii_case("ui") {
            self.open_knowledge_manager(KnowledgeTab::Memory, None);
            return true;
        }
        if sub.eq_ignore_ascii_case("open") && !rest.is_empty() {
            self.open_knowledge_manager(KnowledgeTab::Memory, Some(rest));
            return true;
        }

        // 2. 空闲且直连内置内核时，交由内置内核输出富 Markdown 结果与实时注入态
        if self.active_backend_is_builtin()
            && !self.connecting
            && !self.is_generating()
            && self.transcript.session_id.is_some()
        {
            return false;
        }

        // 3. 本地即时执行跨会话记忆子命令
        self.execute_memory_subcommand_locally(trimmed);
        true
    }

    fn execute_skills_subcommand_locally(&mut self, arg: &str) {
        let models_path = self.effective_models_path();
        let (mut policy, jev_enabled) = models_path
            .as_deref()
            .and_then(read_models_file)
            .map(|doc| {
                (
                    doc.skills.unwrap_or_default(),
                    doc.jev.is_some_and(|j| j.routing.enabled),
                )
            })
            .unwrap_or_default();
        let (sub, rest) = split_first_word(arg);
        let empty = BTreeSet::new();

        if sub.eq_ignore_ascii_case("list")
            || sub.eq_ignore_ascii_case("status")
            || sub.eq_ignore_ascii_case("reload")
        {
            if sub.eq_ignore_ascii_case("reload") {
                self.notify_kernel_skills_reloaded();
            }
            let md =
                render_skills_summary_markdown(&self.cwd, &policy, jev_enabled, &empty, &empty);
            self.transcript.push_notice(md, false);
            self.toast("已输出 Skills 暴露策略列表", false);
            return;
        }

        if sub.eq_ignore_ascii_case("show")
            || sub.eq_ignore_ascii_case("read")
            || sub.eq_ignore_ascii_case("cat")
        {
            match render_skill_detail_markdown(&self.cwd, rest, &policy, jev_enabled) {
                Ok(md) => {
                    self.transcript.push_notice(md, false);
                    self.toast(format!("已输出技能 `{}` 正文", rest.trim()), false);
                }
                Err(err) => self.toast(err, true),
            }
            return;
        }

        if sub.eq_ignore_ascii_case("set") {
            let (name, mode_raw) = split_first_word(rest);
            let Some(exp) = SkillExposure::parse(mode_raw) else {
                self.toast(
                    "用法: /skills set <名> <index|name_only|jev_route|hidden>",
                    true,
                );
                return;
            };
            if name.is_empty() {
                self.toast("用法: /skills set <名> <档位>", true);
                return;
            }
            policy.set_skill_override(name, exp);
            self.save_local_skill_policy(
                models_path.as_deref(),
                &policy,
                format!("已将技能 `{name}` 设为 `{}`", exp.as_str()),
            );
            return;
        }

        if sub.eq_ignore_ascii_case("reset") || sub.eq_ignore_ascii_case("clear") {
            let name = rest.trim();
            if name.is_empty() {
                self.toast("用法: /skills reset <名>", true);
                return;
            }
            policy.clear_skill_override(name);
            self.save_local_skill_policy(
                models_path.as_deref(),
                &policy,
                format!("已重置技能 `{name}` 为默认暴露档位"),
            );
            return;
        }

        if sub.eq_ignore_ascii_case("default") {
            let (scope, mode_raw) = split_first_word(rest);
            let builtin = match scope.to_ascii_lowercase().as_str() {
                "builtin" | "sai" | "internal" | "内置" => true,
                "external" | "ext" | "workspace" | "user" | "外部" => false,
                _ => {
                    self.toast(
                        "用法: /skills default <builtin|external> <index|name_only|jev_route|hidden|reset>",
                        true,
                    );
                    return;
                }
            };
            let next_exp = if mode_raw.eq_ignore_ascii_case("reset")
                || mode_raw.eq_ignore_ascii_case("default")
            {
                None
            } else {
                let Some(p) = SkillExposure::parse(mode_raw) else {
                    self.toast(
                        "用法: /skills default <builtin|external> <index|name_only|jev_route|hidden|reset>",
                        true,
                    );
                    return;
                };
                Some(p)
            };
            policy.set_source_default(builtin, next_exp);
            let scope_zh = if builtin {
                "内置技能"
            } else {
                "外部技能"
            };
            let val_s = next_exp.map_or("index(缺省)", SkillExposure::as_str);
            self.save_local_skill_policy(
                models_path.as_deref(),
                &policy,
                format!("已将{scope_zh}默认暴露档位设为 `{val_s}`"),
            );
            return;
        }

        self.toast(
            "用法: /skills [ui|list|show <名>|set <名> <档位>|reset <名>|default <builtin|external> <档位>|reload]",
            true,
        );
    }

    fn save_local_skill_policy(
        &mut self,
        path: Option<&std::path::Path>,
        policy: &SkillPolicyConfig,
        ok_msg: String,
    ) {
        let Some(p) = path else {
            self.toast("无法解析 agent.json 路径", true);
            return;
        };
        match save_skill_policy(p, policy) {
            Ok(()) => {
                self.notify_kernel_skills_reloaded();
                self.transcript.push_notice(
                    format!(
                        "{ok_msg}（已写入 `{}`）",
                        crate::kernel::config_store::agent_config_path(p).display()
                    ),
                    false,
                );
                self.toast(ok_msg, false);
            }
            Err(err) => self.toast(format!("保存技能策略失败: {err}"), true),
        }
    }

    fn execute_memory_subcommand_locally(&mut self, arg: &str) {
        let dir = self.effective_memories_dir();
        let cwd_opt = (!self.cwd.trim().is_empty()).then_some(self.cwd.as_str());
        let models_path = self.effective_models_path();
        let (sub, rest) = split_first_word(arg);
        let empty = BTreeSet::new();

        if sub.eq_ignore_ascii_case("list")
            || sub.eq_ignore_ascii_case("ls")
            || MemoryScope::parse(sub).is_some()
        {
            let filter = MemoryScope::parse(sub).or_else(|| {
                let (tok, _) = split_first_word(rest);
                MemoryScope::parse(tok.trim_start_matches('-'))
            });
            let distill_cfg = load_memory_distill_config(models_path.as_deref());
            let md = render_scoped_memory_list_markdown(
                &dir,
                cwd_opt,
                filter,
                &empty,
                Some(&distill_cfg),
            );
            self.transcript.push_notice(md, false);
            self.toast("已输出跨会话记忆列表", false);
            return;
        }
        if sub.eq_ignore_ascii_case("dir") || sub.eq_ignore_ascii_case("path") {
            let _ = std::fs::create_dir_all(&dir);
            let display = dir.display().to_string();
            clipboard::copy_text(&display);
            let mut notice = format!("- 全局记忆目录：`{display}`");
            if let Some((id, pdir)) = cwd_opt.and_then(|c| resolve_project_memory_dir(&dir, c)) {
                notice.push_str(&format!(
                    "\n- 项目记忆目录（{}）：`{}`",
                    id.label,
                    pdir.display()
                ));
            }
            self.transcript.push_notice(notice, false);
            self.toast(format!("记忆目录（已复制）：{display}"), false);
            return;
        }
        if sub.eq_ignore_ascii_case("distill") {
            let (act, val) = split_first_word(rest);
            let mut cfg = load_memory_distill_config(models_path.as_deref());
            if rest.trim().is_empty() || act.eq_ignore_ascii_case("status") {
                let st = if cfg.auto_distill_on_compaction {
                    "开启"
                } else {
                    "关闭"
                };
                let mdl = cfg
                    .model
                    .as_deref()
                    .unwrap_or("跟随标题模型 / 当前会话模型");
                let msg = format!("压缩后自动记忆提炼：`{st}`（模型：`{mdl}`）");
                self.transcript.push_notice(msg.clone(), false);
                self.toast(msg, false);
                return;
            }
            let summary = if matches!(
                act.to_ascii_lowercase().as_str(),
                "on" | "true" | "1" | "开"
            ) {
                cfg.auto_distill_on_compaction = true;
                "已开启压缩后自动记忆提炼".to_string()
            } else if matches!(
                act.to_ascii_lowercase().as_str(),
                "off" | "false" | "0" | "关"
            ) {
                cfg.auto_distill_on_compaction = false;
                "已关闭压缩后自动记忆提炼".to_string()
            } else if act.eq_ignore_ascii_case("model") && !val.trim().is_empty() {
                let v = val.trim();
                if matches!(
                    v.to_ascii_lowercase().as_str(),
                    "default" | "auto" | "clear" | "none" | "reset"
                ) {
                    cfg.model = None;
                    "已重置记忆提炼模型为跟随标题/当前模型".to_string()
                } else {
                    cfg.model = Some(v.to_string());
                    format!("已将记忆提炼模型设为 `{v}`")
                }
            } else {
                self.toast(
                    "用法: /memory distill [on|off|model <键|default>|status]",
                    true,
                );
                return;
            };
            if let Some(p) = models_path.as_deref() {
                match save_memory_distill_config(p, &cfg) {
                    Ok(_) => {
                        self.notify_kernel_memory_reloaded();
                        self.transcript.push_notice(summary.clone(), false);
                        self.toast(summary, false);
                    }
                    Err(err) => self.toast(format!("保存记忆提炼配置失败: {err}"), true),
                }
            } else {
                self.toast("无法解析 agent.json 路径", true);
            }
            return;
        }
        if sub.eq_ignore_ascii_case("show")
            || sub.eq_ignore_ascii_case("read")
            || sub.eq_ignore_ascii_case("cat")
        {
            let (scope_opt, name_rest) = parse_local_scope_flag(rest);
            match read_scoped_memory(&dir, cwd_opt, name_rest, scope_opt) {
                Ok((scope, key, body)) => {
                    self.transcript.push_notice(
                        format!("### Memory [{}]: `{key}`\n\n{body}", scope.label_zh()),
                        false,
                    );
                    self.toast(format!("已读取{}记忆 `{key}`", scope.label_zh()), false);
                }
                Err(err) => self.toast(err, true),
            }
            return;
        }
        if sub.eq_ignore_ascii_case("search") || sub.eq_ignore_ascii_case("find") {
            let (scope_opt, query_rest) = parse_local_scope_flag(rest);
            if query_rest.trim().is_empty() {
                self.toast("用法: /memory search [project|global] <关键词>", true);
                return;
            }
            let md =
                render_scoped_memory_search_markdown(&dir, cwd_opt, scope_opt, query_rest.trim());
            self.transcript.push_notice(md, false);
            self.toast(format!("已检索记忆：`{}`", query_rest.trim()), false);
            return;
        }
        if sub.eq_ignore_ascii_case("add")
            || sub.eq_ignore_ascii_case("write")
            || sub.eq_ignore_ascii_case("set")
            || sub.eq_ignore_ascii_case("append")
        {
            let append = sub.eq_ignore_ascii_case("append");
            let (flag_scope, after_flag) = parse_local_scope_flag(rest);
            let (raw_name, content) = split_first_word(after_flag);
            if raw_name.is_empty() || content.is_empty() {
                self.toast(
                    "用法: /memory add|append [--project|--global] <名称> <内容>",
                    true,
                );
                return;
            }
            let (prefix_scope, pure_name) = split_scoped_name(raw_name);
            let target_scope = flag_scope.or(prefix_scope).unwrap_or_else(|| {
                if cwd_opt.is_some() {
                    MemoryScope::Project
                } else {
                    MemoryScope::Global
                }
            });
            match write_scoped_memory(&dir, cwd_opt, target_scope, pure_name, content, append) {
                Ok((scope, key, path)) => {
                    let verb = if append { "追加" } else { "保存" };
                    let msg = format!(
                        "已{verb}{}记忆 `{key}`（`{}`）",
                        scope.label_zh(),
                        path.display()
                    );
                    self.transcript.push_notice(msg.clone(), false);
                    self.toast(msg, false);
                }
                Err(err) => self.toast(err, true),
            }
            return;
        }
        if sub.eq_ignore_ascii_case("delete")
            || sub.eq_ignore_ascii_case("del")
            || sub.eq_ignore_ascii_case("rm")
        {
            let (scope_opt, name_rest) = parse_local_scope_flag(rest);
            match delete_scoped_memory(&dir, cwd_opt, scope_opt, name_rest) {
                Ok((scope, key)) => {
                    let msg = format!("已删除{}记忆 `{key}`", scope.label_zh());
                    self.transcript.push_notice(msg.clone(), false);
                    self.toast(msg, false);
                }
                Err(err) => self.toast(err, true),
            }
            return;
        }

        self.toast(
            "用法: /memory [ui|list [project|global]|show [project:|global:]<名>|search <词>|add|append [--project|--global] <名> <正文>|delete <名>|distill [on|off|status]|dir]",
            true,
        );
    }
}

fn parse_local_scope_flag(input: &str) -> (Option<MemoryScope>, &str) {
    let (first, rest) = split_first_word(input);
    if first.is_empty() {
        return (None, input);
    }
    if let Some(stripped) = first.strip_prefix("--").or_else(|| first.strip_prefix('-'))
        && let Some(scope) = MemoryScope::parse(stripped)
    {
        return (Some(scope), rest);
    }
    if !rest.is_empty()
        && let Some(scope) = MemoryScope::parse(first)
    {
        return (Some(scope), rest);
    }
    (None, input)
}

fn split_first_word(input: &str) -> (&str, &str) {
    let trimmed = input.trim();
    match trimmed.find(char::is_whitespace) {
        Some(idx) => (trimmed[..idx].trim(), trimmed[idx..].trim()),
        None => (trimmed, ""),
    }
}
