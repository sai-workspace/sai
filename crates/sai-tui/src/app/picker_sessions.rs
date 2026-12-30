//! 历史会话选择器与 /sessions 会话管理删除交互。

use crate::acp::{AcpCommand, SessionSummary};
use crate::i18n::{is_en, t};
use crate::transcript::short_id;
use crate::ui::overlay::{
    PickerItem, PickerKind, PickerState, ResumeScope, format_relative_time_styled,
    parse_timestamp_secs, same_directory,
};

use super::{App, SessionLiveStatus};

#[cfg(test)]
thread_local! {
    static DELETE_ROOTS: std::cell::RefCell<Option<crate::session_discovery::DiscoveryRoots>> =
        const { std::cell::RefCell::new(None) };
}

/// 【测试辅助】【删除根目录】在当前测试线程覆盖会话删除使用的发现根目录。
///
/// 参数:
/// - `roots`: 测试用发现根目录集合，传入 `None` 表示恢复生产默认根目录
#[cfg(test)]
pub(crate) fn set_test_delete_roots(roots: Option<crate::session_discovery::DiscoveryRoots>) {
    DELETE_ROOTS.with(|cell| *cell.borrow_mut() = roots);
}

impl App {
    pub(super) fn build_resume_items(&self) -> Vec<PickerItem> {
        let lang = self.tool_labels;
        let cur = self.transcript.session_id.as_deref();
        let mut seen = std::collections::HashSet::new();
        let mut out = Vec::new();

        // 【共享服务】【离线草稿】空会话可能没有任何历史记录，断开后仍须允许从当前会话重新接管
        if let Some(id) = cur
            && self.foreground_detached()
        {
            seen.insert(id.to_owned());
            out.push(PickerItem {
                id: id.to_owned(),
                label: self
                    .recent_sessions
                    .iter()
                    .find(|s| s.session_id == id && !s.title.is_empty())
                    .map(|s| s.title.clone())
                    .unwrap_or_else(|| {
                        crate::i18n::ui_copy::untitled_session_with_id(lang, &short_id(id))
                    }),
                detail: self.cwd.clone(),
                meta: t(lang, "已断开", "Disconnected").into(),
                same_cwd: true,
                active: true,
            });
        }
        // 1. 优先置顶展示并行池中活跃的会话（含新建后尚未被 ListSessions 返回的会话）
        for slot in self.parallel_sessions.values() {
            seen.insert(slot.session_id.clone());
            let st = slot.live_status();
            let rel = format_relative_time_styled(&slot.updated_at, lang);
            let badge = st.badge_label_styled(lang);
            let meta = if rel.is_empty() {
                format!("[{badge}]")
            } else {
                format!("[{badge}] {rel}")
            };
            out.push(PickerItem {
                id: slot.session_id.clone(),
                label: slot.display_title(),
                detail: slot.cwd.clone(),
                meta,
                same_cwd: same_directory(&slot.cwd, &self.cwd),
                active: false,
            });
        }

        // 2. 合入历史会话列表，并为每条标注实时状态
        let mut sessions: Vec<&SessionSummary> = self.recent_sessions.iter().collect();
        sessions.sort_by(|a, b| {
            let ta = parse_timestamp_secs(&a.updated_at).unwrap_or(0);
            let tb = parse_timestamp_secs(&b.updated_at).unwrap_or(0);
            tb.cmp(&ta)
        });
        for s in sessions {
            if !seen.insert(s.session_id.clone()) {
                continue;
            }
            let title = if s.title.trim().is_empty() {
                crate::i18n::ui_copy::untitled_session_with_id(lang, &short_id(&s.session_id))
            } else {
                s.title.clone()
            };
            let st = self.session_live_status_for(&s.session_id);
            let rel = format_relative_time_styled(&s.updated_at, lang);
            let badge = st.badge_label_styled(lang);
            let meta = if rel.is_empty() {
                format!("[{badge}]")
            } else {
                format!("[{badge}] {rel}")
            };
            out.push(PickerItem {
                id: s.session_id.clone(),
                label: title,
                detail: s.cwd.clone(),
                meta,
                same_cwd: same_directory(&s.cwd, &self.cwd),
                active: cur == Some(s.session_id.as_str()),
            });
        }
        out
    }

    pub(super) fn refresh_resume_picker_items(&mut self) {
        let is_resume_open = self
            .picker
            .as_ref()
            .is_some_and(|p| p.kind.is_session_picker());
        if !is_resume_open {
            return;
        }
        let items = self.build_resume_items();
        let deletable = self.deletable_session_ids();
        if let Some(picker) = &mut self.picker {
            let prev_empty_cur = picker.current_dir_count() == 0;
            picker.items = items;
            picker.deletable_session_ids = deletable.clone();
            picker
                .selected_session_ids
                .retain(|id| deletable.contains(id));
            picker
                .pending_delete_many
                .retain(|id| deletable.contains(id));
            if picker
                .pending_delete
                .as_deref()
                .is_some_and(|id| !picker.items.iter().any(|item| item.id == id))
            {
                picker.pending_delete = None;
            }
            if prev_empty_cur && picker.current_dir_count() > 0 && picker.query.is_empty() {
                picker.scope = ResumeScope::CurrentDir;
            }
            let len = picker.filtered().len();
            if len == 0 {
                picker.selected = 0;
            } else {
                picker.selected = picker.selected.min(len - 1);
            }
        }
    }

    pub(super) fn open_resume_picker(&mut self) {
        self.open_session_picker(PickerKind::Resume);
    }

    /// 【会话管理】【打开面板】打开会话管理选择器，支持切换、筛选与删除历史会话。
    pub(super) fn open_sessions_picker(&mut self) {
        self.open_session_picker(PickerKind::Sessions);
    }

    /// 【会话管理】【打开面板】按选择器类型 kind 构造历史会话候选并展示浮层。
    fn open_session_picker(&mut self, kind: PickerKind) {
        if let Some(client) = &self.client {
            client.send(AcpCommand::ListSessions { cwd: None });
        }
        let items = self.build_resume_items();
        let has_current_dir = items.iter().any(|i| i.same_cwd);
        let scope = if has_current_dir {
            ResumeScope::CurrentDir
        } else {
            ResumeScope::All
        };
        let title = if kind == PickerKind::Sessions {
            t(self.tool_labels, "会话管理", "Session Manager")
        } else {
            t(self.tool_labels, "恢复历史会话", "Resume Session")
        };
        let mut picker = PickerState::new(kind, title, items, 0);
        picker.scope = scope;
        if kind == PickerKind::Sessions {
            picker.deletable_session_ids = self.deletable_session_ids();
        }
        picker.current_cwd = self.cwd.clone();
        if let Some(pos) = picker.filtered().iter().position(|(_, item)| item.active) {
            picker.selected = pos;
        }
        self.picker = Some(picker);
    }

    /// 返回当前可删除的历史会话 ID，排除活跃、当前和非历史会话。
    ///
    /// 参数:
    /// - 无。
    ///
    /// 返回:
    /// - 可删除历史会话 ID 集合。
    fn deletable_session_ids(&self) -> std::collections::HashSet<String> {
        self.recent_sessions
            .iter()
            .filter(|summary| {
                self.transcript.session_id.as_deref() != Some(summary.session_id.as_str())
                    && self.session_live_status_for(&summary.session_id)
                        == SessionLiveStatus::Inactive
            })
            .map(|summary| summary.session_id.clone())
            .collect()
    }

    /// 切换当前会话管理器中选中历史会话的多选状态。
    ///
    /// 参数:
    /// - 无。
    ///
    /// 返回:
    /// - 无返回值。
    pub(super) fn toggle_picker_session_selection(&mut self) {
        let Some(picker) = &mut self.picker else {
            return;
        };
        if picker.kind != PickerKind::Sessions {
            return;
        }
        let Some(id) = picker
            .filtered()
            .get(picker.selected)
            .map(|(_, item)| item.id.clone())
        else {
            return;
        };
        if !picker.deletable_session_ids.contains(&id) {
            return;
        }
        if !picker.selected_session_ids.remove(&id) {
            picker.selected_session_ids.insert(id);
        }
    }

    /// 在当前筛选范围内全选可删除历史会话，再次执行时清除这些勾选。
    ///
    /// 参数:
    /// - 无。
    ///
    /// 返回:
    /// - 无返回值。
    pub(super) fn toggle_all_picker_session_selection(&mut self) {
        let Some(picker) = &mut self.picker else {
            return;
        };
        if picker.kind != PickerKind::Sessions {
            return;
        }
        let visible: Vec<String> = picker
            .filtered()
            .into_iter()
            .filter(|(_, item)| picker.deletable_session_ids.contains(&item.id))
            .map(|(_, item)| item.id.clone())
            .collect();
        let all_selected = !visible.is_empty()
            && visible
                .iter()
                .all(|id| picker.selected_session_ids.contains(id));
        for id in visible {
            if all_selected {
                picker.selected_session_ids.remove(&id);
            } else {
                picker.selected_session_ids.insert(id);
            }
        }
    }

    /// 【会话管理】【发起删除】为当前选中的冷会话设置删除确认态；活跃会话直接拒绝并提示。
    ///
    /// 参数:
    /// - 无。
    ///
    /// 返回:
    /// - 无返回值。
    pub(super) fn request_picker_session_delete(&mut self) {
        let Some(picker) = &self.picker else {
            return;
        };
        if !picker.kind.is_session_picker() {
            return;
        }
        if picker.kind == PickerKind::Sessions && !picker.selected_session_ids.is_empty() {
            let ids: Vec<String> = picker
                .selected_session_ids
                .iter()
                .filter(|id| picker.deletable_session_ids.contains(*id))
                .cloned()
                .collect();
            if ids.is_empty() {
                return;
            }
            if let Some(picker) = &mut self.picker {
                if ids.len() == 1 {
                    picker.pending_delete = ids.into_iter().next();
                    picker.pending_delete_many.clear();
                } else {
                    picker.pending_delete = None;
                    picker.pending_delete_many = ids;
                }
            }
            return;
        }
        let Some(item) = picker.selected_item() else {
            return;
        };
        let sid = item.id.clone();
        let is_active = self.transcript.session_id.as_deref() == Some(sid.as_str())
            || self.session_live_status_for(&sid) != SessionLiveStatus::Inactive
            || !self.recent_sessions.iter().any(|s| s.session_id == sid);
        if is_active {
            self.toast(
                t(
                    self.tool_labels,
                    "无法删除活跃会话，请先切换到其他会话",
                    "Cannot delete an active session; switch to another session first",
                ),
                true,
            );
            return;
        }
        if let Some(picker) = &mut self.picker {
            picker.pending_delete = Some(sid);
            picker.pending_delete_many.clear();
        }
    }

    /// 【会话管理】【取消删除】退出当前选择器的删除确认态，不关闭浮层。
    ///
    /// 参数:
    /// - 无。
    ///
    /// 返回:
    /// - 无返回值。
    pub(super) fn cancel_picker_pending_delete(&mut self) {
        if let Some(picker) = &mut self.picker {
            picker.pending_delete = None;
            picker.pending_delete_many.clear();
        }
    }

    /// 【会话管理】【确认删除】删除已确认的历史会话文件并刷新历史列表与选择器。
    ///
    /// 参数:
    /// - 无。
    ///
    /// 返回:
    /// - 无返回值。
    pub(super) fn confirm_picker_session_delete(&mut self) {
        let (single, many) = self
            .picker
            .as_mut()
            .map(|picker| {
                (
                    picker.pending_delete.take(),
                    std::mem::take(&mut picker.pending_delete_many),
                )
            })
            .unwrap_or_default();
        let ids = if many.is_empty() {
            single.into_iter().collect()
        } else {
            many
        };
        if ids.is_empty() {
            return;
        }
        let mut deleted = 0usize;
        let mut failures = 0usize;
        let mut deleted_title = String::new();
        for sid in ids {
            let Some(summary) = self
                .recent_sessions
                .iter()
                .find(|item| item.session_id == sid)
                .cloned()
            else {
                failures += 1;
                continue;
            };
            if self.transcript.session_id.as_deref() == Some(sid.as_str())
                || self.session_live_status_for(&sid) != SessionLiveStatus::Inactive
            {
                failures += 1;
                continue;
            }
            // 1. 外部后端省略 backend 字段时回退当前主后端
            let backend = if summary.backend.trim().is_empty() {
                if self.primary_host.is_builtin {
                    "builtin".to_owned()
                } else {
                    crate::session_discovery::canonical_backend_id(&self.primary_host.current_spec)
                }
            } else {
                summary.backend.clone()
            };
            let title = if summary.title.trim().is_empty() {
                format!("#{}", short_id(&sid))
            } else {
                summary.title.clone()
            };
            // 2. 删除本地会话记录，保留其他条目的处理结果
            let result = {
                #[cfg(test)]
                {
                    let roots = DELETE_ROOTS.with(|cell| cell.borrow().clone());
                    match roots {
                        Some(roots) => {
                            crate::session_discovery::delete_session(&backend, &sid, &roots)
                        }
                        None => crate::session_discovery::delete_session_with_default_roots(
                            &backend, &sid,
                        ),
                    }
                }
                #[cfg(not(test))]
                {
                    crate::session_discovery::delete_session_with_default_roots(&backend, &sid)
                }
            };
            match result {
                Ok(_) => {
                    deleted += 1;
                    deleted_title = title;
                    self.recent_sessions.retain(|item| item.session_id != sid);
                }
                Err(_) => failures += 1,
            }
        }
        if deleted > 0 {
            self.refresh_resume_picker_items();
        }
        let lang = self.tool_labels;
        match (deleted, failures) {
            (1, 0) => self.toast(
                if is_en(lang) {
                    format!("Deleted session: {deleted_title}")
                } else {
                    format!("已删除会话：{deleted_title}")
                },
                false,
            ),
            (count, 0) => self.toast(
                if is_en(lang) {
                    format!("Deleted {count} sessions")
                } else {
                    format!("已删除 {count} 个会话")
                },
                false,
            ),
            (0, count) => self.toast(
                if is_en(lang) {
                    format!("Could not delete {count} session(s)")
                } else {
                    format!("有 {count} 个会话未能删除")
                },
                true,
            ),
            (count, failed) => self.toast(
                if is_en(lang) {
                    format!("Deleted {count}; could not delete {failed}")
                } else {
                    format!("已删除 {count} 个会话，另有 {failed} 个未能删除")
                },
                true,
            ),
        }
    }
}
