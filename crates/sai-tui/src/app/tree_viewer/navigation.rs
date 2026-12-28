//! 【会话分支树】【导航与回放】处理分支查看、选择回退、分叉和内核回放回执。

use crate::acp::{AcpCommand, SessionTreeNavigated, SessionTreeNodeKind, SessionTreeSnapshot};
use crate::app::App;
use crate::backend::BackendHandle;
use crate::transcript::short_id;

use super::TreeViewerState;

impl TreeViewerState {
    /// 【会话分支树】【提取草稿】仅当 nav 与此次回退的会话和父节点匹配时，返回快照中的原始正文。
    fn into_draft(self, nav: &SessionTreeNavigated) -> Option<String> {
        let id = self.pending_user_id?;
        if self.snapshot.session_id != nav.session_id {
            return None;
        }
        let node = self.snapshot.nodes.into_iter().find(|node| node.id == id)?;
        let parent = node.parent_id.as_deref().unwrap_or("root");
        if parent != nav.target_leaf_id.as_deref().unwrap_or("root") {
            return None;
        }
        node.user_text
    }
}

impl App {
    /// 【会话分支树】【双模 `/tree` 命令入口】无参或 `/tree ui` 拉取分支树快照打开交互跳转视图，
    /// 带节点前缀或 `root` 时直接执行原地分支跳转并回放新分支时间线。
    ///
    /// 参数:
    /// - `arg`: `/tree` 后的参数文本
    ///
    /// 返回:
    /// - 恒返回 `true`（由前端命令层完成派发）
    pub(in crate::app) fn handle_tree_command(&mut self, arg: &str) -> bool {
        let lang = self.tool_labels;
        let trimmed = arg.trim();
        let Some(sid) = self.transcript.session_id.clone() else {
            self.toast(
                crate::i18n::t(
                    lang,
                    "当前尚未建立会话，无法打开分支树",
                    "No active session; cannot open branch tree",
                ),
                true,
            );
            return true;
        };
        let is_builtin = if self.active_backend_id == 0 {
            self.primary_host.is_builtin
        } else {
            matches!(self.active_client(), Some(BackendHandle::Builtin(_)))
        };
        if !is_builtin {
            self.toast(
                crate::i18n::t(
                    lang,
                    "当前后端不支持会话分支树交互跳转，请切换至内置内核",
                    "Session branch tree is only supported by the builtin kernel",
                ),
                true,
            );
            return true;
        }
        if let Some(client) = self.active_client() {
            if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("ui") {
                client.send(AcpCommand::InspectSessionTree { session_id: sid });
            } else if self.busy {
                self.toast(
                    crate::i18n::t(
                        lang,
                        "当前回合正在执行，请先停止或等待结束后再切换分支",
                        "Turn in progress; stop or wait before switching branches",
                    ),
                    true,
                );
            } else {
                client.send(AcpCommand::NavigateSessionTree {
                    session_id: sid,
                    target_id: trimmed.to_string(),
                });
            }
        } else {
            self.toast(
                crate::i18n::t(
                    lang,
                    "当前未连接内置内核，无法查看会话分支树",
                    "Builtin kernel not connected; cannot inspect tree",
                ),
                true,
            );
        }
        true
    }

    /// 打开或原地刷新 `/tree` 全屏离屏交互分支树视图。
    pub(in crate::app) fn open_session_tree_viewer(&mut self, snapshot: SessionTreeSnapshot) {
        self.selection = None;
        self.dragging = false;
        self.dragging_scrollbar = false;
        self.picker = None;
        self.prompt_viewer = None;
        self.knowledge_manager = None;
        if let Some(existing) = &mut self.tree_viewer {
            existing.refresh_snapshot(snapshot);
            self.toast(
                crate::i18n::t(
                    self.tool_labels,
                    "已刷新会话分支树",
                    "Refreshed session branch tree",
                ),
                false,
            );
        } else {
            self.tree_viewer = Some(TreeViewerState::new(snapshot));
        }
    }

    /// 重新向内核拉取最新分支树快照。
    pub(in crate::app) fn refresh_session_tree_viewer(&mut self) {
        let Some(sid) = self.transcript.session_id.clone() else {
            return;
        };
        if let Some(client) = self.active_client() {
            client.send(AcpCommand::InspectSessionTree { session_id: sid });
        }
    }

    /// 【会话分支树】【跳转选中节点】可编辑消息回退到发送前，其他节点原地跳转，无参数和返回值。
    pub(in crate::app) fn jump_to_selected_tree_node(&mut self) {
        if self.busy {
            self.toast(
                crate::i18n::t(
                    self.tool_labels,
                    "当前回合正在执行，请先停止或等待结束后再切换分支",
                    "Turn in progress; stop or wait before switching branches",
                ),
                true,
            );
            return;
        }
        // 1. 【会话分支树】【回退编辑】按快照中的父节点回放，不能用过滤后的上一行代替父节点
        let Some(view) = self.tree_viewer.as_ref() else {
            return;
        };
        let Some(node) = view.selected_node() else {
            return;
        };
        let edit = node.kind == SessionTreeNodeKind::User
            && node
                .user_text
                .as_deref()
                .is_some_and(|text| !text.trim().is_empty());
        if node.is_active_leaf && !edit {
            self.tree_viewer = None;
            self.toast(
                crate::i18n::t(
                    self.tool_labels,
                    "已处于该分支节点",
                    "Already on this branch node",
                ),
                false,
            );
            return;
        }
        // 2. 【会话分支树】【提交跳转】即使用户消息是当前叶节点，也必须先让内核回到发送前
        if self.transcript.session_id.as_ref() != Some(&view.snapshot.session_id) {
            return;
        }
        let Some(client) = self.active_client() else {
            self.toast("当前未连接内置内核，无法切换分支", true);
            return;
        };
        let pending_user_id = edit.then(|| node.id.clone());
        client.send(AcpCommand::NavigateSessionTree {
            session_id: view.snapshot.session_id.clone(),
            target_id: if edit {
                node.parent_id.as_deref().unwrap_or("root").to_owned()
            } else {
                node.id.clone()
            },
        });
        if let Some(view) = &mut self.tree_viewer {
            view.pending_user_id = pending_user_id;
        }
    }

    /// 从当前高亮选中的树节点分叉生成独立新会话。
    pub(in crate::app) fn fork_from_selected_tree_node(&mut self) {
        let Some(target_id) = self
            .tree_viewer
            .as_ref()
            .and_then(|v| v.selected_node())
            .map(|n| n.id.clone())
        else {
            return;
        };
        let Some(sid) = self.transcript.session_id.clone() else {
            return;
        };
        if let Some(client) = self.active_client() {
            client.send(AcpCommand::ForkSessionFromNode {
                session_id: sid,
                target_id: (target_id != "root").then_some(target_id),
            });
            self.toast("正在从选中节点分叉新会话…", false);
        }
    }

    /// 【会话分支树】【应用分支跳转回放】关闭离屏树视图，清空旧分支前端记录并完整回放目标分支时间线。
    ///
    /// 参数:
    /// - `nav`: 内核返回的分支切换与时间线回放载荷
    pub(in crate::app) fn apply_session_tree_navigated(&mut self, nav: SessionTreeNavigated) {
        // 1. 关闭离屏树视图并重置前端时间线状态（保留当前 session_id）
        let draft = self
            .tree_viewer
            .take()
            .and_then(|view| view.into_draft(&nav));
        self.selection = None;
        self.dragging = false;
        self.dragging_scrollbar = false;
        self.background.clear();
        self.todo_call_ids.clear();
        self.current_goal = None;
        self.transcript.clear();
        self.transcript.session_id = Some(nav.session_id.clone());

        // 2. 逐条回放目标分支历史记录并同步上下文占用、模型与配置选项
        let was_connecting = self.connecting;
        self.connecting = true;
        for update in nav.updates {
            self.handle_session_update(update);
        }
        self.connecting = was_connecting;
        self.transcript.collapse_completed_turns();

        self.transcript.context_used = nav.used_tokens;
        self.transcript.context_window = nav.context_window;
        if !nav.config_options.is_empty() {
            self.config_options = nav.config_options;
        }
        self.current_mode = nav.current_mode;
        if let Some(name) = nav.model_name {
            self.fallback_model_name = name;
        }
        self.auto_follow = true;
        self.scroll = 0;

        // 3. 【会话分支树】【回填草稿】回放完成后只写入编辑器，不向时间线追加消息
        if let Some(text) = draft {
            self.editor.set_text(text);
            self.dismiss_completion();
        }

        let msg = match nav.target_leaf_id.as_deref() {
            Some(id) => format!("已切换分支至节点 #{}", short_id(id)),
            None => "已切换至会话起点（空根）".into(),
        };
        self.toast(msg, false);
    }
}
