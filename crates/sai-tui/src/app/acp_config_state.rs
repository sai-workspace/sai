//! 【TUI ACP 配置】【模态表单状态机】维护 `/acp config` 弹窗的后端列表、草稿编辑框、
//! 入口/启动命令实时预览、校验与共享 `acp.json` 落盘逻辑。

use std::path::PathBuf;

use crate::acp::{
    AcpConfig, EffectiveAcpBackend, combine_entry_and_launch, format_acp_env_inline,
    is_builtin_preset_id, normalize_backend_key, parse_acp_env_text, program_exists,
};
use crate::i18n::{UiLang, is_en, t};
use crate::input::InputEditor;
use crate::kernel::config_store::{load_acp_config, save_acp_config};

/// `/acp` 后端选择器中跳转至 ACP 配置弹窗的保留项 ID。
pub const ACP_PICKER_OPEN_CONFIG_ID: &str = "__acp_config__";

/// ACP 配置弹窗当前键盘聚焦区域。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcpConfigFocus {
    /// 左侧后端列表
    BackendList,
    /// 右侧表单：后端 ID（仅新增自定义项时可编辑）
    IdField,
    /// 右侧表单：显示名称
    LabelField,
    /// 右侧表单：ACP 入口命令
    EntryField,
    /// 右侧表单：ACP 启动命令
    LaunchField,
    /// 右侧表单：环境变量（`KEY=VALUE; KEY2=VALUE2`）
    EnvField,
}

/// 弹窗内后端列表中供选择的一行条目。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AcpListItem {
    /// 内置进程内内核（只读，可设为默认启动后端）
    Builtin,
    /// 外部 ACP 后端（含内置预设与用户自定义）
    External(EffectiveAcpBackend),
    /// 末尾「新增自定义 ACP」动作行
    AddCustom,
}

/// TUI `/acp config` 交互配置模态状态。
pub struct AcpConfigModalState {
    /// 目标 `models.json` 持久化路径
    pub models_path: Option<PathBuf>,
    /// 当前内存中的共享 ACP 配置副本
    pub config: AcpConfig,
    /// 供左侧列表展示的条目集合
    pub items: Vec<AcpListItem>,
    /// 当前选中的列表行下标
    pub selected_idx: usize,
    /// 当前是否处于「新增自定义 ACP」草稿模式
    pub adding_custom: bool,
    /// 当前键盘焦点位置
    pub focused: AcpConfigFocus,
    /// 后端 ID 输入框
    pub id_input: InputEditor,
    /// 显示名称输入框
    pub label_input: InputEditor,
    /// 入口命令输入框
    pub entry_input: InputEditor,
    /// 启动命令输入框
    pub launch_input: InputEditor,
    /// 环境变量输入框（`KEY=VALUE; KEY2=VALUE2`）
    pub env_input: InputEditor,
    /// 内联状态提示 `(消息, 是否错误)`
    pub status_note: Option<(String, bool)>,
}

impl AcpConfigModalState {
    /// 从指定 `models.json` 路径加载共享 ACP 配置并构造初始弹窗状态。
    ///
    /// 参数:
    /// - `models_path`: 配置文件路径
    /// - `initial_backend_id`: 可选初始聚焦的后端 ID
    ///
    /// 返回:
    /// - 初始化完成的 `AcpConfigModalState`
    pub fn load(models_path: Option<PathBuf>, initial_backend_id: Option<&str>) -> Self {
        let config = load_acp_config(models_path.as_deref());
        let mut st = Self {
            models_path,
            config,
            items: Vec::new(),
            selected_idx: 0,
            adding_custom: false,
            focused: AcpConfigFocus::BackendList,
            id_input: InputEditor::new(),
            label_input: InputEditor::new(),
            entry_input: InputEditor::new(),
            launch_input: InputEditor::new(),
            env_input: InputEditor::new(),
            status_note: None,
        };
        st.rebuild_items(initial_backend_id);
        st
    }

    /// 按最新 `self.config` 重建左侧列表，并尽量保持选中目标 ID。
    ///
    /// 参数:
    /// - `prefer_id`: 优先定位的后端 ID
    pub fn rebuild_items(&mut self, prefer_id: Option<&str>) {
        let mut items = Vec::new();
        items.push(AcpListItem::Builtin);
        for row in self.config.effective_backends() {
            items.push(AcpListItem::External(row));
        }
        items.push(AcpListItem::AddCustom);
        self.items = items;

        let target_idx = prefer_id.and_then(|want| {
            let key = normalize_backend_key(want);
            self.items.iter().position(|it| match it {
                AcpListItem::Builtin => key == "builtin",
                AcpListItem::External(row) => row.id == key,
                AcpListItem::AddCustom => false,
            })
        });
        self.selected_idx = target_idx.unwrap_or(if self.items.len() > 1 { 1 } else { 0 });
        self.adding_custom = false;
        self.sync_editors_from_selection();
    }

    /// 将当前选中的列表项数据填充到右侧各输入框。
    pub fn sync_editors_from_selection(&mut self) {
        self.id_input.clear();
        self.label_input.clear();
        self.entry_input.clear();
        self.launch_input.clear();
        self.env_input.clear();

        if self.adding_custom {
            return;
        }
        match self.items.get(self.selected_idx) {
            Some(AcpListItem::Builtin) => {
                self.id_input.insert_str("builtin");
                self.label_input.insert_str("sai-kernel");
            }
            Some(AcpListItem::External(row)) => {
                self.id_input.insert_str(&row.id);
                self.label_input.insert_str(&row.label);
                self.entry_input.insert_str(&row.entry_command);
                self.launch_input.insert_str(&row.launch_command);
                self.env_input.insert_str(&format_acp_env_inline(&row.env));
            }
            Some(AcpListItem::AddCustom) | None => {}
        }
    }

    /// 切换选中列表行并同步右侧表单。
    ///
    /// 参数:
    /// - `idx`: 目标列表下标
    pub fn select_index(&mut self, idx: usize) {
        if self.items.is_empty() {
            return;
        }
        let clamped = idx.min(self.items.len() - 1);
        self.selected_idx = clamped;
        self.status_note = None;
        if matches!(self.items.get(clamped), Some(AcpListItem::AddCustom)) {
            self.begin_add_custom();
        } else {
            self.adding_custom = false;
            self.sync_editors_from_selection();
        }
    }

    /// 进入「新增自定义 ACP 后端」草稿模式并聚焦 ID 输入框。
    pub fn begin_add_custom(&mut self) {
        if let Some(add_idx) = self
            .items
            .iter()
            .position(|it| matches!(it, AcpListItem::AddCustom))
        {
            self.selected_idx = add_idx;
        }
        self.adding_custom = true;
        self.id_input.clear();
        self.label_input.clear();
        self.entry_input.clear();
        self.launch_input.clear();
        self.env_input.clear();
        self.focused = AcpConfigFocus::IdField;
        self.status_note = None;
    }

    /// 判断当前右侧是否允许编辑外部 ACP 表单字段。
    pub fn can_edit_form(&self) -> bool {
        self.adding_custom
            || matches!(
                self.items.get(self.selected_idx),
                Some(AcpListItem::External(_))
            )
    }

    /// 返回当前编辑表单可参与 Tab 轮转的焦点序列。
    pub fn focus_cycle(&self) -> Vec<AcpConfigFocus> {
        if self.adding_custom {
            vec![
                AcpConfigFocus::BackendList,
                AcpConfigFocus::IdField,
                AcpConfigFocus::LabelField,
                AcpConfigFocus::EntryField,
                AcpConfigFocus::LaunchField,
                AcpConfigFocus::EnvField,
            ]
        } else if self.can_edit_form() {
            vec![
                AcpConfigFocus::BackendList,
                AcpConfigFocus::LabelField,
                AcpConfigFocus::EntryField,
                AcpConfigFocus::LaunchField,
                AcpConfigFocus::EnvField,
            ]
        } else {
            vec![AcpConfigFocus::BackendList]
        }
    }

    /// 返回当前焦点的文本输入框可变引用（位于列表焦点时返回 `None`）。
    pub fn focused_editor_mut(&mut self) -> Option<&mut InputEditor> {
        match self.focused {
            AcpConfigFocus::IdField if self.adding_custom => Some(&mut self.id_input),
            AcpConfigFocus::LabelField if self.can_edit_form() => Some(&mut self.label_input),
            AcpConfigFocus::EntryField if self.can_edit_form() => Some(&mut self.entry_input),
            AcpConfigFocus::LaunchField if self.can_edit_form() => Some(&mut self.launch_input),
            AcpConfigFocus::EnvField if self.can_edit_form() => Some(&mut self.env_input),
            _ => None,
        }
    }

    /// 返回当前表单中实时合并后的 `(实际命令串, 入口程序是否存在)` 预览。
    pub fn live_command_preview(&self) -> (String, bool) {
        if !self.can_edit_form() {
            return ("builtin (in-process sai-kernel)".into(), true);
        }
        match combine_entry_and_launch(
            Some(self.entry_input.text()),
            Some(self.launch_input.text()),
        ) {
            Some((prog, _, raw)) => (raw, program_exists(&prog)),
            None => (String::new(), false),
        }
    }

    /// 返回当前选中项对应的规范后端 ID。
    pub fn current_backend_id(&self) -> String {
        if self.adding_custom {
            normalize_backend_key(self.id_input.text())
        } else {
            match self.items.get(self.selected_idx) {
                Some(AcpListItem::Builtin) => "builtin".into(),
                Some(AcpListItem::External(row)) => row.id.clone(),
                Some(AcpListItem::AddCustom) | None => String::new(),
            }
        }
    }

    /// 将当前表单变更应用到 `self.config` 并持久化写入 `acp.json`。
    ///
    /// 参数:
    /// - `lang`: 当前界面语言
    ///
    /// 返回:
    /// - 成功返回 `(保存后的后端 ID, 提示文案)`
    pub fn save_current(&mut self, lang: UiLang) -> Result<(String, String), String> {
        let mut next = self.config.clone();
        let saved_id = if self.can_edit_form() {
            let raw_id = self.id_input.text().trim();
            if raw_id.is_empty() {
                return Err(t(lang, "后端 ID 不能为空", "Backend ID cannot be empty").into());
            }
            let norm_id = normalize_backend_key(raw_id);
            let label = Some(self.label_input.text().trim().to_string());
            let entry = Some(self.entry_input.text().trim().to_string());
            let launch = Some(self.launch_input.text().trim().to_string());
            let env = parse_acp_env_text(self.env_input.text())?;
            next.upsert_backend(&norm_id, label, entry, launch, env);
            norm_id
        } else {
            "builtin".into()
        };

        next.validate()?;
        self.persist(next)?;
        self.rebuild_items(Some(&saved_id));
        let msg = if is_en(lang) {
            format!("Saved ACP config for `{saved_id}`")
        } else {
            format!("已保存 `{saved_id}` 的 ACP 配置")
        };
        self.status_note = Some((msg.clone(), false));
        Ok((saved_id, msg))
    }

    /// 将当前选中的后端设为共享默认启动后端并落盘。
    ///
    /// 参数:
    /// - `lang`: 当前界面语言
    ///
    /// 返回:
    /// - 成功返回提示文案
    pub fn set_current_as_default(&mut self, lang: UiLang) -> Result<String, String> {
        // 1. 若正在编辑外部项，先一并校验保存该后端的入口/启动命令
        let target_id = if self.can_edit_form() {
            let (id, _) = self.save_current(lang)?;
            id
        } else {
            "builtin".into()
        };
        let mut next = self.config.clone();
        next.default_backend = (target_id != "builtin").then(|| target_id.clone());
        self.persist(next)?;
        self.rebuild_items(Some(&target_id));
        let msg = if is_en(lang) {
            format!("Default startup backend set to `{target_id}`")
        } else {
            format!("已将默认启动后端设为 `{target_id}`")
        };
        self.status_note = Some((msg.clone(), false));
        Ok(msg)
    }

    /// 重置当前预设覆盖项（或删除当前自定义后端）并落盘。
    ///
    /// 参数:
    /// - `lang`: 当前界面语言
    ///
    /// 返回:
    /// - 成功返回提示文案
    pub fn reset_or_delete_current(&mut self, lang: UiLang) -> Result<String, String> {
        if self.adding_custom {
            self.adding_custom = false;
            self.rebuild_items(None);
            self.focused = AcpConfigFocus::BackendList;
            return Ok(t(lang, "已取消新增自定义 ACP", "Cancelled new custom ACP").into());
        }
        let target_id = self.current_backend_id();
        if target_id.is_empty() || target_id == "builtin" {
            let mut next = self.config.clone();
            next.default_backend = None;
            self.persist(next)?;
            self.rebuild_items(Some("builtin"));
            let msg = t(
                lang,
                "已恢复默认启动后端为内置内核 (builtin)",
                "Reset default startup backend to built-in kernel (builtin)",
            )
            .to_string();
            self.status_note = Some((msg.clone(), false));
            return Ok(msg);
        }

        let is_preset = is_builtin_preset_id(&target_id);
        let mut next = self.config.clone();
        let removed = next.remove_or_reset_backend(&target_id);
        self.persist(next)?;
        let prefer = if is_preset {
            Some(target_id.as_str())
        } else {
            None
        };
        self.rebuild_items(prefer);
        self.focused = AcpConfigFocus::BackendList;
        let msg = if is_preset {
            if is_en(lang) {
                if removed {
                    format!("Reset `{target_id}` to built-in default command")
                } else {
                    format!("`{target_id}` is already using default command")
                }
            } else if removed {
                format!("已将 `{target_id}` 恢复为默认入口与启动命令")
            } else {
                format!("`{target_id}` 当前已为默认命令")
            }
        } else if is_en(lang) {
            format!("Deleted custom ACP backend `{target_id}`")
        } else {
            format!("已删除自定义 ACP 后端 `{target_id}`")
        };
        self.status_note = Some((msg.clone(), false));
        Ok(msg)
    }

    fn persist(&mut self, next: AcpConfig) -> Result<(), String> {
        if let Some(path) = self.models_path.as_deref() {
            save_acp_config(path, &next).map_err(|e| format!("{e}"))?;
        }
        self.config = next.normalized();
        Ok(())
    }
}
