//! 【知识与能力管理】【双作用域记忆操作与筛选模块】将 Memory 标签页的作用域筛选、
//! BM25 双作用域检索、跨作用域增删改/重命名、自动提炼开关写盘以及按键/鼠标动作分发
//! 拆分至独立职责模块，防止主管理状态机文件膨胀。

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::input::InputEditor;
use crate::kernel::config_store::save_memory_distill_config;
use crate::kernel::tools::memory::{
    delete_scoped_memory, read_scoped_memory, search_scoped_memories_bm25, write_scoped_memory,
};
use crate::kernel::tools::memory_scope::{MemoryScope, split_scoped_name};

use super::App;
use super::knowledge_manager::{
    KnowledgeManagerState, KnowledgeTab, MemoryEditorState, MemoryRowItem,
};

/// Memory 标签页顶部的双作用域筛选器（全部 / 项目 / 全局）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum MemoryScopeFilter {
    #[default]
    All,
    Project,
    Global,
}

impl MemoryScopeFilter {
    /// 顶部筛选芯片展示顺序。
    pub const ALL: [Self; 3] = [Self::All, Self::Project, Self::Global];

    /// 按当前界面语言返回紧凑展示标签。
    pub const fn label_styled(self, lang: crate::i18n::UiLang) -> &'static str {
        use crate::i18n::t;
        match self {
            Self::All => t(lang, "全部", "All"),
            Self::Project => t(lang, "项目", "Project"),
            Self::Global => t(lang, "全局", "Global"),
        }
    }

    /// 转换为底层内核存储过滤参数（`All` 返回 `None`）。
    pub const fn as_scope(self) -> Option<MemoryScope> {
        match self {
            Self::All => None,
            Self::Project => Some(MemoryScope::Project),
            Self::Global => Some(MemoryScope::Global),
        }
    }

    /// 判断单条记忆是否匹配当前作用域筛选条件。
    pub fn matches(self, item: &MemoryRowItem) -> bool {
        match self {
            Self::All => true,
            Self::Project => item.summary.scope == MemoryScope::Project,
            Self::Global => item.summary.scope == MemoryScope::Global,
        }
    }
}

impl KnowledgeManagerState {
    /// 统计当前列表中的项目记忆与全局记忆各自条数。
    ///
    /// 返回:
    /// - `(项目记忆条数, 全局记忆条数)`
    pub fn memory_scope_counts(&self) -> (usize, usize) {
        let mut proj = 0usize;
        let mut glob = 0usize;
        for item in &self.memories {
            match item.summary.scope {
                MemoryScope::Project => proj += 1,
                MemoryScope::Global => glob += 1,
            }
        }
        (proj, glob)
    }

    /// 返回当前作用域筛选与搜索词命中后的 Memory 原数组下标列表（非空查询优先 BM25 排序）。
    ///
    /// 返回:
    /// - 命中条目的原数组下标列表
    pub fn filtered_memory_indices(&self) -> Vec<usize> {
        let q = self.search_query.trim();
        if q.is_empty() {
            return self
                .memories
                .iter()
                .enumerate()
                .filter(|(_, item)| self.memory_scope_filter.matches(item))
                .map(|(idx, _)| idx)
                .collect();
        }
        let cwd_opt = (!self.cwd.trim().is_empty()).then_some(self.cwd.as_str());
        let bm25_hits = search_scoped_memories_bm25(
            &self.memories_dir,
            cwd_opt,
            self.memory_scope_filter.as_scope(),
            q,
            self.memories.len().max(1),
        );
        let mut indices = Vec::new();
        for (meta, _, _) in bm25_hits {
            if let Some(pos) = self
                .memories
                .iter()
                .position(|m| m.summary.scope == meta.scope && m.summary.name == meta.name)
                && self.memory_scope_filter.matches(&self.memories[pos])
                && !indices.contains(&pos)
            {
                indices.push(pos);
            }
        }
        // 补充子串兜底匹配，便于输入单个前缀字符时即时命中
        let needle = q.to_ascii_lowercase();
        for (idx, item) in self.memories.iter().enumerate() {
            if !self.memory_scope_filter.matches(item) || indices.contains(&idx) {
                continue;
            }
            if item.summary.name.to_ascii_lowercase().contains(&needle)
                || item.summary.summary.to_ascii_lowercase().contains(&needle)
                || item.summary.scope.as_str().contains(&needle)
                || item.summary.scope.label_zh().contains(q)
            {
                indices.push(idx);
            }
        }
        indices
    }

    /// 切换 Memory 作用域筛选器并重置列表焦点与预览滚动。
    ///
    /// 参数:
    /// - `filter`: 目标作用域筛选器
    pub fn set_memory_scope_filter(&mut self, filter: MemoryScopeFilter) {
        self.memory_scope_filter = filter;
        self.selected = 0;
        self.list_scroll = 0;
        self.preview_scroll = 0;
        self.clamp_selection();
    }

    /// 按作用域与名称精准定位 Memory 列表选中项（支持 `project:name` / `global:name` 或裸名）。
    ///
    /// 参数:
    /// - `query`: 带或不带作用域前缀的目标记忆键
    ///
    /// 返回:
    /// - 命中并更新选中项返回 `true`
    pub fn focus_memory_by_key(&mut self, query: &str) -> bool {
        let (scope_opt, pure_name) = split_scoped_name(query);
        let found = self.filtered_memory_indices().iter().position(|&idx| {
            let item = &self.memories[idx];
            let name_match = item.summary.name.eq_ignore_ascii_case(pure_name);
            match scope_opt {
                Some(sc) => name_match && item.summary.scope == sc,
                None => name_match,
            }
        });
        if let Some(pos) = found {
            self.selected = pos;
            self.ensure_selected_visible();
            self.preview_scroll = 0;
            true
        } else {
            self.clamp_selection();
            false
        }
    }

    /// 在 Memory 标签页打开空白新建表单（默认作用域跟随当前筛选器或当前有效工作区）。
    pub fn open_new_memory_editor(&mut self) {
        self.tab = KnowledgeTab::Memory;
        self.search_mode = false;
        self.confirm_delete = None;
        let default_scope = match self.memory_scope_filter {
            MemoryScopeFilter::Global => MemoryScope::Global,
            MemoryScopeFilter::Project => {
                if !self.cwd.trim().is_empty() {
                    MemoryScope::Project
                } else {
                    MemoryScope::Global
                }
            }
            MemoryScopeFilter::All => {
                if !self.cwd.trim().is_empty() {
                    MemoryScope::Project
                } else {
                    MemoryScope::Global
                }
            }
        };
        self.editor = Some(MemoryEditorState {
            creating: true,
            scope: default_scope,
            original_scope: None,
            original_name: None,
            focus_body: false,
            name: InputEditor::new(),
            body: InputEditor::new(),
        });
    }

    /// 在 Memory 标签页打开当前选中记忆的内联编辑表单。
    pub fn open_edit_memory_editor(&mut self) -> Result<(), String> {
        let Some(item) = self.selected_memory().cloned() else {
            return Err("当前没有可编辑的记忆条目".into());
        };
        let cwd_opt = (!self.cwd.trim().is_empty()).then_some(self.cwd.as_str());
        let (_, _, raw_body) = read_scoped_memory(
            &self.memories_dir,
            cwd_opt,
            &item.summary.name,
            Some(item.summary.scope),
        )?;
        let mut name_ed = InputEditor::new();
        name_ed.insert_str(&item.summary.name);
        let mut body_ed = InputEditor::new();
        body_ed.insert_str(&raw_body);
        self.search_mode = false;
        self.confirm_delete = None;
        self.editor = Some(MemoryEditorState {
            creating: false,
            scope: item.summary.scope,
            original_scope: Some(item.summary.scope),
            original_name: Some(item.summary.name),
            focus_body: true,
            name: name_ed,
            body: body_ed,
        });
        Ok(())
    }

    /// 翻转当前内联编辑表单的目标作用域（`Project` <-> `Global`）。
    pub fn toggle_memory_editor_scope(&mut self) -> Result<String, String> {
        let has_cwd = !self.cwd.trim().is_empty();
        let Some(ed) = self.editor.as_mut() else {
            return Err("当前未处于记忆编辑模式".into());
        };
        let next = ed.scope.toggled();
        if next == MemoryScope::Project && !has_cwd {
            return Err("当前会话无有效工作区目录，无法切换为项目记忆".into());
        }
        ed.scope = next;
        Ok(format!("目标作用域已切换为「{}」", next.label_zh()))
    }

    /// 保存当前 Memory 内联编辑表单（支持新建、覆写、重命名及跨作用域迁移）。
    pub fn save_memory_editor(&mut self) -> Result<String, String> {
        let Some(ed) = self.editor.as_ref() else {
            return Err("当前未处于编辑模式".into());
        };
        let raw_name = ed.name.text().trim().to_string();
        let body = ed.body.text().to_string();
        if raw_name.is_empty() {
            return Err("记忆名称不能为空".into());
        }
        let target_scope = ed.scope;
        let original_scope = ed.original_scope;
        let original_name = ed.original_name.clone();
        let creating = ed.creating;
        let cwd_opt = (!self.cwd.trim().is_empty()).then_some(self.cwd.as_str());

        let (saved_scope, key, _) = write_scoped_memory(
            &self.memories_dir,
            cwd_opt,
            target_scope,
            &raw_name,
            &body,
            false,
        )?;
        // 若名称或作用域发生变化，安全清理旧文件避免残留副本
        if let Some(old_name) = original_name {
            let old_scope = original_scope.unwrap_or(saved_scope);
            if old_name != key || old_scope != saved_scope {
                let _ =
                    delete_scoped_memory(&self.memories_dir, cwd_opt, Some(old_scope), &old_name);
            }
        }
        self.editor = None;
        if let Some(flt_scope) = self.memory_scope_filter.as_scope()
            && flt_scope != saved_scope
        {
            self.memory_scope_filter = MemoryScopeFilter::All;
        }
        self.refresh();
        self.focus_memory_by_key(&saved_scope.scoped_key(&key));
        Ok(format!(
            "已{}{}记忆 `{key}`",
            if creating { "创建" } else { "更新" },
            saved_scope.label_zh()
        ))
    }

    /// 请求删除当前选中记忆（呼出内联二次确认条，不直接删盘）。
    pub fn request_delete_selected_memory(&mut self) -> Result<(), String> {
        let Some(item) = self.selected_memory() else {
            return Err("当前没有可删除的记忆条目".into());
        };
        self.confirm_delete = Some((item.summary.scope, item.summary.name.clone()));
        Ok(())
    }

    /// 确认删除待删记忆并刷新双作用域列表。
    pub fn confirm_delete_memory(&mut self) -> Result<String, String> {
        let Some((scope, name)) = self.confirm_delete.take() else {
            return Err("没有待确认删除的记忆".into());
        };
        let cwd_opt = (!self.cwd.trim().is_empty()).then_some(self.cwd.as_str());
        let (del_scope, key) =
            delete_scoped_memory(&self.memories_dir, cwd_opt, Some(scope), &name)?;
        self.refresh();
        Ok(format!("已删除{}记忆 `{key}`", del_scope.label_zh()))
    }

    /// 翻转压缩后自动提炼开关并持久化至 `models.json`。
    pub fn toggle_memory_auto_distill(&mut self) -> Result<String, String> {
        let mut next = self.memory_distill.clone();
        next.auto_distill_on_compaction = !next.auto_distill_on_compaction;
        if let Some(path) = &self.models_path {
            save_memory_distill_config(path, &next)
                .map_err(|e| format!("保存记忆提炼配置失败: {e}"))?;
        }
        self.memory_distill = next.normalized();
        let state_zh = if self.memory_distill.auto_distill_on_compaction {
            "开启"
        } else {
            "关闭"
        };
        Ok(format!("压缩后自动记忆提炼已{state_zh}"))
    }
}

impl App {
    /// 执行自动记忆提炼开关切换并热通知内置内核。
    pub(super) fn toggle_knowledge_memory_auto_distill(&mut self) {
        let outcome = self
            .knowledge_manager
            .as_mut()
            .map(KnowledgeManagerState::toggle_memory_auto_distill);
        if let Some(res) = outcome {
            match res {
                Ok(msg) => {
                    self.notify_kernel_memory_reloaded();
                    self.toast(msg, false);
                }
                Err(err) => self.toast(err, true),
            }
        }
    }

    /// 处理 Memory 标签页内联新建/编辑表单键盘输入（支持 `Ctrl+T` 切换项目/全局、`Ctrl+S` 保存与 `Tab` 切栏）。
    pub(super) fn handle_memory_editor_key(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);

        // 1. Ctrl+S 保存落盘，Ctrl+T 切换项目/全局作用域，Esc 取消编辑
        if ctrl && matches!(key.code, KeyCode::Char('s' | 'S')) {
            if let Some(mgr) = &mut self.knowledge_manager {
                match mgr.save_memory_editor() {
                    Ok(msg) => self.toast(msg, false),
                    Err(err) => self.toast(err, true),
                }
            }
            return;
        }
        if ctrl && matches!(key.code, KeyCode::Char('t' | 'T')) {
            if let Some(mgr) = &mut self.knowledge_manager {
                match mgr.toggle_memory_editor_scope() {
                    Ok(msg) => self.toast(msg, false),
                    Err(err) => self.toast(err, true),
                }
            }
            return;
        }
        if key.code == KeyCode::Esc {
            if let Some(mgr) = &mut self.knowledge_manager {
                mgr.editor = None;
            }
            return;
        }

        let Some(mgr) = &mut self.knowledge_manager else {
            return;
        };
        let Some(ed) = &mut mgr.editor else {
            return;
        };

        // 2. Tab / BackTab 在名称与正文之间切换焦点
        if matches!(key.code, KeyCode::Tab | KeyCode::BackTab) {
            ed.focus_body = !ed.focus_body;
            return;
        }

        // 3. 名称栏按 Enter 直接跳入正文编辑；正文栏支持换行与常规光标编辑
        if !ed.focus_body && key.code == KeyCode::Enter {
            ed.focus_body = true;
            return;
        }

        let target = if ed.focus_body {
            &mut ed.body
        } else {
            &mut ed.name
        };
        match key.code {
            KeyCode::Enter if ed.focus_body => target.insert_char('\n'),
            KeyCode::Backspace => {
                let _ = target.backspace();
            }
            KeyCode::Delete => {
                let _ = target.delete();
            }
            KeyCode::Left => target.move_left(),
            KeyCode::Right => target.move_right(),
            KeyCode::Home => target.move_to_start(),
            KeyCode::End => target.move_to_end(),
            KeyCode::Up if ed.focus_body => {
                let _ = target.move_up(60);
            }
            KeyCode::Down if ed.focus_body => {
                let _ = target.move_down(60);
            }
            KeyCode::Char('a') if ctrl => target.move_to_start(),
            KeyCode::Char('e') if ctrl => target.move_to_end(),
            KeyCode::Char('u') if ctrl => target.clear(),
            KeyCode::Char(c) if !ctrl && !alt && (!shift || !c.is_control()) => {
                target.insert_char(c);
            }
            _ => {}
        }
    }
}
