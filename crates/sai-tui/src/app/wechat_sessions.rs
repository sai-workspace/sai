//! 【微信接入】【会话与工作区文本交互】负责微信端 `/new`、`/ws`（`/cd`）、`/resume`（`/switch`）
//! 的工作区路径解析、历史会话分页筛选与新建/加载会话异步触发。

use crate::acp::AcpCommand;
use crate::transcript::short_id;
use crate::ui::overlay::same_directory;
use crate::wechat::commands::{
    ResumeEntry, WechatDialog, WorkspaceEntry, WorkspaceResolution, format_resume_menu,
    format_workspace_menu, resolve_workspace_input,
};
use crate::wechat::ipc::project_name_from_cwd;

use super::App;
use super::wechat_commands::{PendingWechatAction, WechatReplyTarget};

impl App {
    /// 收集当前工作区及最近会话去重后的工作区候选列表（当前工作区排在首位）。
    ///
    /// 返回:
    /// - 去重后的 `WorkspaceEntry` 列表
    pub(super) fn collect_known_workspaces(&self) -> Vec<WorkspaceEntry> {
        let mut out = Vec::new();
        if !self.cwd.trim().is_empty() {
            out.push(WorkspaceEntry {
                path: self.cwd.clone(),
                name: project_name_from_cwd(&self.cwd),
                active: true,
            });
        }
        for s in &self.recent_sessions {
            let p = s.cwd.trim();
            if p.is_empty() {
                continue;
            }
            if out.iter().any(|w| same_directory(&w.path, p)) {
                continue;
            }
            out.push(WorkspaceEntry {
                path: p.to_string(),
                name: project_name_from_cwd(p),
                active: false,
            });
        }
        out
    }

    /// 【微信接入】【新建会话指令】支持在当前工作区或指定工作区目录创建全新会话。
    ///
    /// 参数:
    /// - `arg`: 可选工作区路径、名称或 `?`（交互选择工作区）
    /// - `target`: 回复目标用户
    pub(super) fn handle_wechat_new_session_cmd(&mut self, arg: &str, target: WechatReplyTarget) {
        if self.is_generating() {
            self.reply_wechat_target(
                &target,
                "当前正在生成回复，请先发送 /stop 中断或等待完成后再创建新会话。".into(),
            );
            return;
        }
        let trimmed = arg.trim();
        if trimmed.is_empty() {
            let cwd = self.cwd.clone();
            self.trigger_wechat_new_session(cwd, target);
            return;
        }
        if trimmed == "?" || trimmed.eq_ignore_ascii_case("list") {
            self.handle_wechat_workspace_cmd("", target);
            return;
        }
        let known = self.collect_known_workspaces();
        self.apply_workspace_resolution(
            resolve_workspace_input(trimmed, &self.cwd, &known),
            known,
            target,
        );
    }

    /// 【微信接入】【工作区指令】无参时弹出编号工作区菜单，有参时解析路径并创建新会话。
    ///
    /// 参数:
    /// - `arg`: 可选工作区路径或名称
    /// - `target`: 回复目标用户
    pub(super) fn handle_wechat_workspace_cmd(&mut self, arg: &str, target: WechatReplyTarget) {
        if self.is_generating() {
            self.reply_wechat_target(
                &target,
                "当前正在生成回复，请先发送 /stop 中断或等待完成后再切换工作区。".into(),
            );
            return;
        }
        let known = self.collect_known_workspaces();
        let trimmed = arg.trim();
        if trimmed.is_empty() {
            let text = format_workspace_menu(&self.cwd, &known);
            self.open_wechat_dialog(WechatDialog::Workspace { items: known });
            self.reply_wechat_target(&target, text);
            return;
        }
        self.apply_workspace_resolution(
            resolve_workspace_input(trimmed, &self.cwd, &known),
            known,
            target,
        );
    }

    /// 处理工作区选择菜单的文本回复（支持序号、已知工作区名或任意目录路径）。
    ///
    /// 参数:
    /// - `items`: 当前工作区候选项列表
    /// - `reply`: 用户回复文本
    /// - `target`: 回复目标用户
    pub(super) fn consume_workspace_dialog(
        &mut self,
        items: Vec<WorkspaceEntry>,
        reply: &str,
        target: WechatReplyTarget,
    ) {
        let res = resolve_workspace_input(reply, &self.cwd, &items);
        self.apply_workspace_resolution(res, items, target);
    }

    fn apply_workspace_resolution(
        &mut self,
        res: WorkspaceResolution,
        fallback_items: Vec<WorkspaceEntry>,
        target: WechatReplyTarget,
    ) {
        match res {
            WorkspaceResolution::Found(path) => {
                self.trigger_wechat_new_session(path, target);
            }
            WorkspaceResolution::Ambiguous(cands) => {
                let text = format!(
                    "匹配到多个工作区，请回复序号或完整目录路径：\n\n{}",
                    format_workspace_menu(&self.cwd, &cands)
                );
                self.open_wechat_dialog(WechatDialog::Workspace { items: cands });
                self.reply_wechat_target(&target, text);
            }
            WorkspaceResolution::NotFound(tried) => {
                self.open_wechat_dialog(WechatDialog::Workspace {
                    items: fallback_items,
                });
                self.reply_wechat_target(
                    &target,
                    format!(
                        "未找到有效目录：{tried}\n请回复菜单序号或输入已存在的目录路径，回复 0 / /cancel 取消。"
                    ),
                );
            }
        }
    }

    fn trigger_wechat_new_session(&mut self, target_cwd: String, target: WechatReplyTarget) {
        self.wechat.dialog = None;
        self.wechat.last_pushed_entry_id = None;
        self.start_new_session_in_cwd(target_cwd.clone());
        if self.client.is_some() {
            self.wechat.pending_action = Some(PendingWechatAction::NewSession { reply_to: target });
        } else {
            self.connecting = false;
            self.reply_wechat_target(
                &target,
                format!("已在工作区创建新会话：\n工作区: {target_cwd}"),
            );
        }
    }

    /// 【微信接入】【切换历史会话指令】拉取最新会话列表并展示分页编号菜单，支持 `all` 与关键词筛选。
    ///
    /// 参数:
    /// - `arg`: 可选 `all` 或搜索关键词
    /// - `target`: 回复目标用户
    pub(super) fn handle_wechat_resume_cmd(&mut self, arg: &str, target: WechatReplyTarget) {
        if self.is_generating() {
            self.reply_wechat_target(
                &target,
                "当前正在生成回复，请先发送 /stop 中断或等待完成后再切换会话。".into(),
            );
            return;
        }
        let trimmed = arg.trim();
        let (show_all, filter) = if trimmed.is_empty() {
            (false, String::new())
        } else if trimmed.eq_ignore_ascii_case("all") || trimmed == "全部" {
            (true, String::new())
        } else {
            (true, trimmed.to_string())
        };

        if let Some(client) = &self.client {
            self.wechat.pending_action = Some(PendingWechatAction::ListSessions {
                reply_to: target,
                filter,
                show_all,
            });
            client.send(AcpCommand::ListSessions { cwd: None });
        } else {
            self.present_wechat_resume_list(target, filter, show_all);
        }
    }

    /// 根据最新 `recent_sessions` 推送历史会话编号菜单（唯一关键词命中时一步直切）。
    ///
    /// 参数:
    /// - `target`: 回复目标用户
    /// - `filter`: 关键词过滤串
    /// - `show_all`: 是否跨全部工作区展示
    pub(super) fn present_wechat_resume_list(
        &mut self,
        target: WechatReplyTarget,
        filter: String,
        mut show_all: bool,
    ) {
        let items = self.build_wechat_resume_entries();
        if !show_all && !items.iter().any(|i| i.same_cwd) {
            show_all = true;
        }
        // 若用户带了精确筛选词且仅命中唯一会话，直接切换省去二次回复
        if !filter.trim().is_empty() {
            let (_, visible, _) = format_resume_menu(&items, &self.cwd, show_all, 0, &filter);
            if visible.len() == 1 {
                self.trigger_wechat_load_session(visible[0].session_id.clone(), target);
                return;
            }
        }
        let (text, _, page) = format_resume_menu(&items, &self.cwd, show_all, 0, &filter);
        self.open_wechat_dialog(WechatDialog::Resume {
            items,
            show_all,
            page,
            filter,
        });
        self.reply_wechat_target(&target, text);
    }

    /// 处理历史会话菜单的文本回复（支持序号切换、翻页 `n/p`、范围切换 `all/cur` 与关键词筛选）。
    ///
    /// 参数:
    /// - `items`: 历史会话完整列表
    /// - `show_all`: 当前是否跨工作区
    /// - `page`: 当前页码
    /// - `filter`: 当前筛选关键词
    /// - `reply`: 用户回复文本
    /// - `target`: 回复目标用户
    pub(super) fn consume_resume_dialog(
        &mut self,
        items: Vec<ResumeEntry>,
        mut show_all: bool,
        mut page: usize,
        mut filter: String,
        reply: &str,
        target: WechatReplyTarget,
    ) {
        let trimmed = reply.trim();
        let lower = trimmed.to_ascii_lowercase();

        // 1. 翻页与范围切换指令
        if matches!(lower.as_str(), "n" | "next" | "下一页") {
            page = page.saturating_add(1);
            let (text, _, safe_page) =
                format_resume_menu(&items, &self.cwd, show_all, page, &filter);
            self.open_wechat_dialog(WechatDialog::Resume {
                items,
                show_all,
                page: safe_page,
                filter,
            });
            self.reply_wechat_target(&target, text);
            return;
        }
        if matches!(lower.as_str(), "p" | "prev" | "上一页") {
            page = page.saturating_sub(1);
            let (text, _, safe_page) =
                format_resume_menu(&items, &self.cwd, show_all, page, &filter);
            self.open_wechat_dialog(WechatDialog::Resume {
                items,
                show_all,
                page: safe_page,
                filter,
            });
            self.reply_wechat_target(&target, text);
            return;
        }
        if matches!(lower.as_str(), "all" | "全部") {
            show_all = true;
            page = 0;
            filter.clear();
            let (text, _, safe_page) =
                format_resume_menu(&items, &self.cwd, show_all, page, &filter);
            self.open_wechat_dialog(WechatDialog::Resume {
                items,
                show_all,
                page: safe_page,
                filter,
            });
            self.reply_wechat_target(&target, text);
            return;
        }
        if matches!(lower.as_str(), "cur" | "current" | "当前" | "当前目录") {
            show_all = false;
            page = 0;
            filter.clear();
            let (text, _, safe_page) =
                format_resume_menu(&items, &self.cwd, show_all, page, &filter);
            self.open_wechat_dialog(WechatDialog::Resume {
                items,
                show_all,
                page: safe_page,
                filter,
            });
            self.reply_wechat_target(&target, text);
            return;
        }

        // 2. 按当前页 1-based 序号直接切换目标会话
        let (_, visible, safe_page) =
            format_resume_menu(&items, &self.cwd, show_all, page, &filter);
        if let Ok(num) = trimmed.parse::<usize>() {
            if num >= 1 && num <= visible.len() {
                let sid = visible[num - 1].session_id.clone();
                self.trigger_wechat_load_session(sid, target);
                return;
            }
            self.open_wechat_dialog(WechatDialog::Resume {
                items,
                show_all,
                page: safe_page,
                filter,
            });
            self.reply_wechat_target(
                &target,
                format!(
                    "序号超出本页范围（1~{}），请重新回复序号或回复 0 取消。",
                    visible.len().max(1)
                ),
            );
            return;
        }

        // 3. 其余文本视为关键词或会话 ID 筛选：唯一命中直接切换，多命中收窄列表
        let (text, matched, _) = format_resume_menu(&items, &self.cwd, true, 0, trimmed);
        if matched.len() == 1 {
            self.trigger_wechat_load_session(matched[0].session_id.clone(), target);
            return;
        }
        self.open_wechat_dialog(WechatDialog::Resume {
            items,
            show_all: true,
            page: 0,
            filter: trimmed.to_string(),
        });
        self.reply_wechat_target(&target, text);
    }

    fn trigger_wechat_load_session(&mut self, session_id: String, target: WechatReplyTarget) {
        self.wechat.dialog = None;
        self.wechat.last_pushed_entry_id = None;
        self.load_session(session_id.clone());
        if self.client.is_some() && self.connecting {
            self.wechat.pending_action =
                Some(PendingWechatAction::LoadSession { reply_to: target });
        } else {
            self.connecting = false;
            if self.transcript.session_id.is_none() {
                self.transcript.session_id = Some(session_id.clone());
            }
            self.wechat.pending_action =
                Some(PendingWechatAction::LoadSession { reply_to: target });
            self.on_wechat_session_ready(&session_id, true);
        }
    }

    fn build_wechat_resume_entries(&self) -> Vec<ResumeEntry> {
        let cur = self.transcript.session_id.as_deref();
        self.recent_sessions
            .iter()
            .map(|s| {
                let title = if s.title.trim().is_empty() {
                    format!("未命名会话 #{}", short_id(&s.session_id))
                } else {
                    s.title.clone()
                };
                ResumeEntry {
                    session_id: s.session_id.clone(),
                    title,
                    cwd: s.cwd.clone(),
                    updated_at: s.updated_at.clone(),
                    same_cwd: same_directory(&s.cwd, &self.cwd),
                    active: cur == Some(s.session_id.as_str()),
                }
            })
            .collect()
    }
}
