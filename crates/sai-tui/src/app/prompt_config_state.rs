//! 【TUI 内置提示词配置】【弹窗状态模型】管理外部指令文件路径（`instructionFile`）与
//! 可编辑开头内置提示词（`basePrompt`）的加载、实时磁盘校验、默认还原与 `agent.json` 持久化。

use std::path::{Path, PathBuf};

use crate::input::InputEditor;
use crate::kernel::agent::prompt::{
    DEFAULT_BASE_SYSTEM_PROMPT, InstructionFilePreview, inspect_instruction_file,
    normalize_base_prompt_override,
};
use crate::kernel::config_store::{PromptConfig, load_prompt_config, save_prompt_config};

/// `/prompt-config` 弹窗内可聚焦的输入槽位。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptConfigFocus {
    /// 外部 Markdown 指令文件路径（如 `AGENTS.md`、`CLAUDE.md`、`~/rules.md`）
    InstructionFile,
    /// 可编辑的最开始内置系统提示词正文（多行）
    BasePrompt,
}

impl PromptConfigFocus {
    /// 在两个输入槽位之间切换。
    pub const fn toggle(self) -> Self {
        match self {
            Self::InstructionFile => Self::BasePrompt,
            Self::BasePrompt => Self::InstructionFile,
        }
    }
}

/// 弹窗内快捷动作按钮标识（供鼠标热区与悬停高亮共用）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptConfigAction {
    /// 快捷填入 `AGENTS.md`
    PresetAgentsMd,
    /// 快捷填入 `CLAUDE.md`
    PresetClaudeMd,
    /// 清空指令文件路径
    ClearInstructionFile,
    /// 调用外部 `$EDITOR` 编辑开头提示词
    OpenExternalEditor,
    /// 将开头提示词恢复为内核内置默认文案
    ResetBasePrompt,
}

/// `/prompt-config` 居中模态配置弹窗状态。
pub struct PromptConfigModalState {
    pub models_path: Option<PathBuf>,
    pub cwd: String,
    pub instruction_file: InputEditor,
    pub base_prompt: InputEditor,
    pub focused: PromptConfigFocus,
    /// 多行开头提示词区域的手动滚轮滚动偏移（编辑或移动光标时自动跟随光标）
    pub base_scroll: usize,
    /// 为 `true` 时保留手动滚轮偏移，不再强行吸附光标
    pub manual_scroll: bool,
    /// 最近一帧多行编辑区可见宽度（供上下箭头视觉行移动计算使用）
    pub last_base_width: u16,
    /// 弹窗底部反馈提示 `(文案, 是否错误)`
    pub status_note: Option<(String, bool)>,
}

impl PromptConfigModalState {
    /// 从 `agent.json`（及可选遗留 `prefs.json` 指令路径回退）初始化弹窗表单。
    ///
    /// 参数:
    /// - `models_path`: 目标 `models.json` 路径
    /// - `cwd`: 当前工作目录（用于实时解析相对指令文件路径）
    /// - `fallback_instruction_file`: `prefs.json` 中尚未迁移的旧指令文件路径回退
    ///
    /// 返回:
    /// - 初始化完成的 [`PromptConfigModalState`]
    pub fn load(
        models_path: Option<PathBuf>,
        cwd: String,
        fallback_instruction_file: Option<&str>,
    ) -> Self {
        let cfg = load_prompt_config(models_path.as_deref());
        let effective_file = cfg.instruction_file.as_deref().or_else(|| {
            fallback_instruction_file
                .map(str::trim)
                .filter(|s| !s.is_empty())
        });

        let mut instruction_file = InputEditor::new();
        if let Some(path_str) = effective_file {
            instruction_file.replace_from_external(path_str.to_string(), &[]);
        }

        let mut base_prompt = InputEditor::new();
        let initial_base = cfg
            .base_prompt
            .as_deref()
            .unwrap_or(DEFAULT_BASE_SYSTEM_PROMPT);
        base_prompt.replace_from_external(initial_base.to_string(), &[]);

        Self {
            models_path,
            cwd,
            instruction_file,
            base_prompt,
            focused: PromptConfigFocus::InstructionFile,
            base_scroll: 0,
            manual_scroll: false,
            last_base_width: 64,
            status_note: None,
        }
    }

    /// 返回当前持有焦点的输入编辑器可变引用。
    pub fn focused_editor_mut(&mut self) -> &mut InputEditor {
        match self.focused {
            PromptConfigFocus::InstructionFile => &mut self.instruction_file,
            PromptConfigFocus::BasePrompt => &mut self.base_prompt,
        }
    }

    /// 实时检视当前填写的外部指令文件路径在工作区中的磁盘存在性与字符数。
    pub fn inspect_instruction_file(&self) -> InstructionFilePreview {
        inspect_instruction_file(self.instruction_file.text(), Path::new(&self.cwd))
    }

    /// 判断当前表单中的开头内置提示词是否已相对默认文案发生自定义修改。
    pub fn is_base_customized(&self) -> bool {
        normalize_base_prompt_override(Some(self.base_prompt.text())).is_some()
    }

    /// 快捷写入指定指令文件路径（空字符串表示清空）。
    pub fn set_instruction_path(&mut self, value: &str) {
        self.instruction_file
            .replace_from_external(value.to_string(), &[]);
        self.status_note = None;
    }

    /// 将开头内置提示词草稿恢复为内核默认常量。
    pub fn reset_base_to_default(&mut self) {
        self.base_prompt
            .replace_from_external(DEFAULT_BASE_SYSTEM_PROMPT.to_string(), &[]);
        self.base_scroll = 0;
        self.manual_scroll = false;
        self.status_note = None;
    }

    /// 按当前表单草稿组装规范化后的 [`PromptConfig`]。
    pub fn build_config(&self) -> PromptConfig {
        PromptConfig {
            instruction_file: Some(self.instruction_file.text().to_string()),
            base_prompt: Some(self.base_prompt.text().to_string()),
        }
        .normalized()
    }

    /// 将当前表单持久化写入 `agent.json`。
    ///
    /// 返回:
    /// - 成功返回规范化后的 [`PromptConfig`]，失败返回错误文案
    pub fn save(&mut self) -> Result<PromptConfig, String> {
        let Some(path) = self
            .models_path
            .clone()
            .or_else(crate::paths::kernel_models_path)
        else {
            return Err("无法定位 agent.json 配置路径".to_string());
        };
        let cfg = self.build_config();
        let saved = save_prompt_config(&path, &cfg).map_err(|e| e.to_string())?;
        self.models_path = Some(path);
        Ok(saved)
    }
}
