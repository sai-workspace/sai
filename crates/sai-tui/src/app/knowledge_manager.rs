//! 【知识与能力管理】【`/skills` 与 `/memory` 离屏管理状态与命令直执】提供：
//! 1. 无参 `/skills`、`/memory` 触发的全屏离屏交互视图状态机（列表筛选、Markdown 预览缓存、
//!    技能 4 态暴露实时切换与 `models.json` 持久化、跨会话记忆新建/编辑/删除与模糊检索）；
//! 2. 带参 `/skills <subcmd>`、`/memory <subcmd>` 直接命令执行（空闲内置内核直通内核富 Markdown 渲染，
//!    忙碌/外部 ACP 后端原地读写并热同步）。

use std::path::PathBuf;

use crate::completion::{SkillEntry, discover_kernel_skills};
use crate::input::InputEditor;
use crate::kernel::config_store::{read_models_file, save_skill_policy};
use crate::kernel::session::memory_distill_config::MemoryDistillConfig;
use crate::kernel::tools::memory::{
    MemoryEntrySummary, list_scoped_memory_summaries, read_scoped_memory,
};
use crate::kernel::tools::memory_scope::MemoryScope;
use crate::kernel::tools::skill_policy::{SkillExposure, SkillExposureCounts, SkillPolicyConfig};
use crate::ui::prompt_viewer::{RenderedPromptDoc, render_markdown_document};

use super::codemode_config_ui::{CodeModeConfigPanelState, CodeModeSettingField};
use super::jev_config_ui::{JevConfigPanelState, JevSettingField};
pub use super::memory_manager_ops::MemoryScopeFilter;
use super::web_config_ui::{WebConfigPanelState, WebSettingField};

/// 全屏离屏知识与能力管理视图顶部标签页。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum KnowledgeTab {
    /// Skills 列表、暴露档位配置与 `SKILL.md` 全文预览
    Skills,
    /// 跨会话持久记忆列表、模糊检索、Markdown 预览与内联编辑
    Memory,
    /// Jev System One 连接、语义路由与权限自动审计配置
    Jev,
    /// Code Mode 持久 QuickJS 沙箱暴露模式与默认等待配置
    CodeMode,
    /// Web 网络搜索与网页抓取多供应商、密钥与扩展配置
    Web,
}

impl KnowledgeTab {
    /// 返回全部标签页顺序（用于顶栏渲染与快捷键切换）。
    pub const ALL: [Self; 5] = [
        Self::Skills,
        Self::Memory,
        Self::Jev,
        Self::CodeMode,
        Self::Web,
    ];

    /// 返回标签页标题。
    pub const fn label(self) -> &'static str {
        match self {
            Self::Skills => "Skills",
            Self::Memory => "Memory",
            Self::Jev => "Jev",
            Self::CodeMode => "CodeMode",
            Self::Web => "Web",
        }
    }

    /// 循环切换至下一个标签页。
    pub const fn next(self) -> Self {
        match self {
            Self::Skills => Self::Memory,
            Self::Memory => Self::Jev,
            Self::Jev => Self::CodeMode,
            Self::CodeMode => Self::Web,
            Self::Web => Self::Skills,
        }
    }

    /// 循环切换至上一个标签页。
    pub const fn prev(self) -> Self {
        match self {
            Self::Skills => Self::CodeMode,
            Self::Memory => Self::Skills,
            Self::Jev => Self::Memory,
            Self::CodeMode => Self::Jev,
            Self::Web => Self::CodeMode,
        }
    }
}

/// Skills 标签页的快速分类筛选器。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum SkillFilter {
    #[default]
    All,
    Builtin,
    External,
    Index,
    NameOnly,
    JevRoute,
    Hidden,
}

impl SkillFilter {
    /// 顶部筛选条展示顺序。
    pub const ALL: [Self; 7] = [
        Self::All,
        Self::Builtin,
        Self::External,
        Self::Index,
        Self::NameOnly,
        Self::JevRoute,
        Self::Hidden,
    ];

    /// 返回紧凑中文标签。
    #[allow(dead_code)]
    pub const fn label(self) -> &'static str {
        self.label_styled(crate::i18n::UiLang::Zh)
    }

    /// 按当前界面语言返回技能过滤标签。
    pub const fn label_styled(self, lang: crate::i18n::UiLang) -> &'static str {
        use crate::i18n::t;
        match self {
            Self::All => t(lang, "全部", "All"),
            Self::Builtin => t(lang, "内置", "Built-in"),
            Self::External => t(lang, "外部", "External"),
            Self::Index => t(lang, "索引", "Index"),
            Self::NameOnly => t(lang, "仅名", "Name"),
            Self::JevRoute => "Jev",
            Self::Hidden => t(lang, "隐藏", "Hidden"),
        }
    }

    /// 判断单条技能是否满足当前筛选条件。
    pub fn matches(self, item: &SkillRowItem) -> bool {
        match self {
            Self::All => true,
            Self::Builtin => item.entry.is_sai_builtin(),
            Self::External => !item.entry.is_sai_builtin(),
            Self::Index => item.exposure == SkillExposure::Index,
            Self::NameOnly => item.exposure == SkillExposure::NameOnly,
            Self::JevRoute => item.exposure == SkillExposure::JevRoute,
            Self::Hidden => item.exposure == SkillExposure::Hidden,
        }
    }
}

/// Skills 列表中的单行快照条目。
#[derive(Debug, Clone)]
pub struct SkillRowItem {
    pub entry: SkillEntry,
    pub exposure: SkillExposure,
    pub has_override: bool,
}

/// Memory 列表中的单行快照条目。
#[derive(Debug, Clone)]
pub struct MemoryRowItem {
    pub summary: MemoryEntrySummary,
    pub size_bytes: usize,
    pub(super) search_body: std::cell::OnceCell<String>,
}

/// Memory 标签页内联新建/编辑表单状态（替代原生弹窗，纯 TUI 键盘与鼠标可操作）。
pub struct MemoryEditorState {
    /// `true` 表示新建记忆，`false` 表示编辑已有记忆
    pub creating: bool,
    /// 当前目标作用域（`Project` 项目级 / `Global` 全局级）
    pub scope: MemoryScope,
    /// 编辑已有记忆时记录原始作用域（变更作用域保存后自动清理旧文件）
    pub original_scope: Option<MemoryScope>,
    /// 编辑已有记忆时记录原始名称（改名保存后自动移除旧文件）
    pub original_name: Option<String>,
    /// `false` 聚焦名称栏，`true` 聚焦 Markdown 正文栏
    pub focus_body: bool,
    pub name: InputEditor,
    pub body: InputEditor,
}

/// `/skills` 与 `/memory` 全屏离屏交互管理视图状态机。
pub struct KnowledgeManagerState {
    pub tab: KnowledgeTab,
    pub cwd: String,
    pub models_path: Option<PathBuf>,
    pub memories_dir: PathBuf,
    pub skill_policy: SkillPolicyConfig,
    pub jev_routing_enabled: bool,
    pub skills: Vec<SkillRowItem>,
    pub memories: Vec<MemoryRowItem>,
    pub skill_filter: SkillFilter,
    /// Memory 标签页双作用域筛选器（全部 / 项目 / 全局）
    pub memory_scope_filter: MemoryScopeFilter,
    /// 压缩后跨会话自动记忆提炼配置快照（持久化于 `models.json -> memory`）
    pub memory_distill: MemoryDistillConfig,
    pub search_mode: bool,
    pub search_query: String,
    /// 当前筛选结果列表中的选中行下标
    pub selected: usize,
    pub list_scroll: usize,
    pub list_visible_rows: usize,
    pub list_max_scroll: usize,
    pub preview_scroll: usize,
    pub preview_visible_rows: usize,
    pub preview_max_scroll: usize,
    pub dragging_scrollbar: bool,
    pub dragging_list_scrollbar: bool,
    /// 窄屏（`< 88` 列）下是否进入全宽预览态（`Enter` 切换，`Esc`/`Left` 返回列表）
    pub narrow_preview_open: bool,
    /// Memory 内联新建/编辑表单（存在时接管右侧区域）
    pub editor: Option<MemoryEditorState>,
    /// Jev System One 配置面板状态与字段内联编辑表单
    pub jev: JevConfigPanelState,
    /// Code Mode 持久 JS 沙箱配置面板状态与字段内联编辑表单
    pub codemode: CodeModeConfigPanelState,
    /// Web 网络搜索配置面板状态与字段内联编辑表单
    pub web: WebConfigPanelState,
    /// 待二次确认删除的记忆（作用域 + 名称，内联横条，禁止原生对话框）
    pub confirm_delete: Option<(MemoryScope, String)>,
    /// 右侧预览区渲染缓存（仅在选中项、列宽、主题、图形协议、语言或内容修订号变化时重算）
    pub cached_doc: RenderedPromptDoc,
    pub lang: crate::i18n::UiLang,
    cached_key: Option<(
        KnowledgeTab,
        String,
        u16,
        u64,
        u64,
        bool,
        crate::i18n::UiLang,
    )>,
    doc_revision: u64,
}

impl KnowledgeManagerState {
    /// 【知识管理】【初始化离屏管理状态】加载磁盘 `models.json` 策略、工作区/内置技能清单与跨会话记忆列表。
    ///
    /// 参数:
    /// - `tab`: 初始打开的标签页（`Skills` 或 `Memory`）
    /// - `cwd`: 当前工作区目录
    /// - `models_path`: 可选 `models.json` 路径（缺省读取用户配置目录）
    /// - `memories_dir`: 跨会话记忆根目录
    ///
    /// 返回:
    /// - 完成首次数据扫描的 `KnowledgeManagerState`
    pub fn open(
        tab: KnowledgeTab,
        cwd: String,
        models_path: Option<PathBuf>,
        memories_dir: PathBuf,
    ) -> Self {
        let mut state = Self {
            tab,
            cwd,
            models_path,
            memories_dir,
            skill_policy: SkillPolicyConfig::default(),
            jev_routing_enabled: false,
            skills: Vec::new(),
            memories: Vec::new(),
            skill_filter: SkillFilter::All,
            memory_scope_filter: MemoryScopeFilter::All,
            memory_distill: MemoryDistillConfig::default(),
            search_mode: false,
            search_query: String::new(),
            selected: 0,
            list_scroll: 0,
            list_visible_rows: 16,
            list_max_scroll: 0,
            preview_scroll: 0,
            preview_visible_rows: 16,
            preview_max_scroll: 0,
            dragging_scrollbar: false,
            dragging_list_scrollbar: false,
            narrow_preview_open: false,
            editor: None,
            jev: JevConfigPanelState::default(),
            codemode: CodeModeConfigPanelState::default(),
            web: WebConfigPanelState::default(),
            confirm_delete: None,
            cached_doc: RenderedPromptDoc::default(),
            lang: crate::i18n::UiLang::Zh,
            cached_key: None,
            doc_revision: 0,
        };
        state.refresh();
        state
    }

    /// 重新扫描 `models.json`、Skills 目录与 `memories/*.md`，尽量保持当前选中项焦点不漂移。
    pub fn refresh(&mut self) {
        let prev_name = self.selected_item_name();

        // 1. 读取 models.json 中的最新 skills 策略、jev 路由开关与压缩记忆提炼配置
        let (policy, jev_enabled, distill_cfg) = self
            .models_path
            .as_deref()
            .and_then(read_models_file)
            .map(|doc| {
                (
                    doc.skills.unwrap_or_default(),
                    doc.jev.is_some_and(|j| j.routing.enabled),
                    doc.memory.unwrap_or_default().normalized(),
                )
            })
            .unwrap_or_else(|| {
                (
                    SkillPolicyConfig::default(),
                    false,
                    MemoryDistillConfig::default(),
                )
            });
        self.skill_policy = policy;
        self.jev_routing_enabled = jev_enabled;
        self.memory_distill = distill_cfg;

        // 2. 扫描内置与外部技能并计算生效暴露档位
        self.skills = discover_kernel_skills(&self.cwd)
            .into_iter()
            .map(|entry| {
                let exposure = self
                    .skill_policy
                    .resolve_for_entry(&entry, self.jev_routing_enabled);
                let has_override = self.skill_policy.has_explicit_override(&entry.name);
                SkillRowItem {
                    entry,
                    exposure,
                    has_override,
                }
            })
            .collect();

        // 3. 扫描当前项目与全局跨会话持久记忆并统计文件字节大小
        let cwd_opt = (!self.cwd.trim().is_empty()).then_some(self.cwd.as_str());
        self.memories = list_scoped_memory_summaries(&self.memories_dir, cwd_opt, None)
            .into_iter()
            .map(|summary| {
                let size_bytes = std::fs::metadata(&summary.path)
                    .map(|m| m.len() as usize)
                    .unwrap_or(0);
                MemoryRowItem {
                    summary,
                    size_bytes,
                    search_body: Default::default(),
                }
            })
            .collect();

        // 3.5 重新加载 Jev System One 与 Code Mode 工具暴露配置
        self.jev.reload_from(self.models_path.as_ref());
        self.codemode.reload_from(self.models_path.as_ref());
        self.web.reload_from(self.models_path.as_ref());

        // 4. 恢复同名选中项或安全钳制下标，并失效预览缓存
        self.doc_revision = self.doc_revision.wrapping_add(1);
        self.cached_key = None;
        if let Some(name) = prev_name {
            self.focus_item_by_name(&name);
        } else {
            self.clamp_selection();
        }
    }

    /// 统计当前全部技能的 4 态分布数量。
    pub fn skill_counts(&self) -> SkillExposureCounts {
        let mut counts = SkillExposureCounts::default();
        for item in &self.skills {
            match item.exposure {
                SkillExposure::Index => counts.index += 1,
                SkillExposure::NameOnly => counts.name_only += 1,
                SkillExposure::JevRoute => counts.jev_route += 1,
                SkillExposure::Hidden => counts.hidden += 1,
            }
        }
        counts
    }

    /// 返回当前筛选条件与搜索词命中后的 Skills 原数组下标列表。
    pub fn filtered_skill_indices(&self) -> Vec<usize> {
        let candidates =
            (0..self.skills.len()).filter(|&i| self.skill_filter.matches(&self.skills[i]));
        crate::fuzzy::ranked(&self.search_query, candidates, |&i| {
            let item = &self.skills[i];
            [
                &item.entry.name,
                &item.entry.description,
                item.entry.source_tag(),
                item.exposure.as_str(),
            ]
        })
    }

    /// 【终端搜索】【知识列表】搜索词变化后回到最佳命中，并将预览复位，无参数及返回值。
    pub(super) fn reset_search_focus(&mut self) {
        self.selected = 0;
        self.list_scroll = 0;
        self.preview_scroll = 0;
    }

    /// 返回当前标签页下筛选后的可见条目总数。
    pub fn visible_count(&self) -> usize {
        match self.tab {
            KnowledgeTab::Skills => self.filtered_skill_indices().len(),
            KnowledgeTab::Memory => self.filtered_memory_indices().len(),
            KnowledgeTab::Jev => self.jev.filtered_fields(&self.search_query).len(),
            KnowledgeTab::CodeMode => self
                .codemode
                .filtered_fields(&self.search_query, self.lang)
                .len(),
            KnowledgeTab::Web => self
                .web
                .filtered_fields(&self.search_query, self.lang)
                .len(),
        }
    }

    /// 返回当前选中的 Jev 配置字段。
    pub fn selected_jev_field(&self) -> Option<JevSettingField> {
        let fields = self.jev.filtered_fields(&self.search_query);
        fields.get(self.selected).copied()
    }

    /// 返回当前选中的 Code Mode 配置字段。
    pub fn selected_codemode_field(
        &self,
        lang: crate::i18n::UiLang,
    ) -> Option<CodeModeSettingField> {
        let fields = self.codemode.filtered_fields(&self.search_query, lang);
        fields.get(self.selected).copied()
    }

    /// 返回当前选中的 Web 配置字段。
    pub fn selected_web_field(&self, lang: crate::i18n::UiLang) -> Option<WebSettingField> {
        let fields = self.web.filtered_fields(&self.search_query, lang);
        fields.get(self.selected).copied()
    }

    /// 使预览缓存失效（修改 Jev 字段后即时刷新右侧 JSON 预览）。
    pub fn invalidate_preview(&mut self) {
        self.doc_revision = self.doc_revision.wrapping_add(1);
        self.cached_key = None;
    }

    /// 返回当前选中的 Skill 条目。
    pub fn selected_skill(&self) -> Option<&SkillRowItem> {
        let indices = self.filtered_skill_indices();
        let &raw_idx = indices.get(self.selected)?;
        self.skills.get(raw_idx)
    }

    /// 返回当前选中的 Memory 条目。
    pub fn selected_memory(&self) -> Option<&MemoryRowItem> {
        let indices = self.filtered_memory_indices();
        let &raw_idx = indices.get(self.selected)?;
        self.memories.get(raw_idx)
    }

    /// 返回当前选中条目的唯一键名（Memory 返回带作用域前缀的键，杜绝项目与全局同名冲突）。
    pub fn selected_item_name(&self) -> Option<String> {
        match self.tab {
            KnowledgeTab::Skills => self.selected_skill().map(|s| s.entry.name.clone()),
            KnowledgeTab::Memory => self
                .selected_memory()
                .map(|m| m.summary.scope.scoped_key(&m.summary.name)),
            KnowledgeTab::Jev => self.selected_jev_field().map(|f| f.json_path().to_string()),
            KnowledgeTab::CodeMode => self
                .selected_codemode_field(self.lang)
                .map(|f| f.json_path().to_string()),
            KnowledgeTab::Web => self
                .selected_web_field(self.lang)
                .map(|f| f.json_path().to_string()),
        }
    }

    /// 定位选中到指定名称或带作用域键名的条目（大小写不敏感）。
    pub fn focus_item_by_name(&mut self, name: &str) -> bool {
        if self.tab == KnowledgeTab::Memory {
            return self.focus_memory_by_key(name);
        }
        let found = match self.tab {
            KnowledgeTab::Skills => self
                .filtered_skill_indices()
                .iter()
                .position(|&idx| self.skills[idx].entry.name.eq_ignore_ascii_case(name)),
            KnowledgeTab::Memory => None,
            KnowledgeTab::Jev => self
                .jev
                .filtered_fields(&self.search_query)
                .iter()
                .position(|f| f.json_path().eq_ignore_ascii_case(name)),
            KnowledgeTab::CodeMode => self
                .codemode
                .filtered_fields(&self.search_query, self.lang)
                .iter()
                .position(|f| f.json_path().eq_ignore_ascii_case(name)),
            KnowledgeTab::Web => self
                .web
                .filtered_fields(&self.search_query, self.lang)
                .iter()
                .position(|f| f.json_path().eq_ignore_ascii_case(name)),
        };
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

    /// 切换标签页并重置临时编辑/确认态与滚动偏移。
    pub fn switch_tab(&mut self, tab: KnowledgeTab) {
        if self.tab == tab || self.config_draft().is_some() {
            return;
        }
        self.tab = tab;
        self.search_mode = false;
        self.search_query.clear();
        self.selected = 0;
        self.list_scroll = 0;
        self.preview_scroll = 0;
        self.narrow_preview_open = false;
        self.editor = None;
        self.jev.editor = None;
        self.web.editor = None;
        self.codemode.editor = None;
        self.confirm_delete = None;
        self.cached_key = None;
        self.clamp_selection();
    }

    /// 将选中下标钳制在当前可见范围内并保持在左侧可视窗口内。
    pub fn clamp_selection(&mut self) {
        let count = self.visible_count();
        if count == 0 {
            self.selected = 0;
            self.list_scroll = 0;
        } else {
            self.selected = self.selected.min(count - 1);
            self.ensure_selected_visible();
        }
    }

    /// 调整 `list_scroll` 确保 `selected` 始终位于左侧列表视口内。
    pub fn ensure_selected_visible(&mut self) {
        let vis = self.list_visible_rows.max(1);
        if self.selected < self.list_scroll {
            self.list_scroll = self.selected;
        } else if self.selected >= self.list_scroll.saturating_add(vis) {
            self.list_scroll = self.selected.saturating_add(1).saturating_sub(vis);
        }
    }

    /// 同步界面语言并预热当前选中项的 Markdown 语法着色预览文档。
    pub fn ensure_preview_rendered_styled(&mut self, text_width: u16, lang: crate::i18n::UiLang) {
        self.lang = lang;
        self.ensure_preview_rendered(text_width);
    }

    /// 预热并缓存当前选中项的 Markdown 语法着色预览文档，避免绘制阶段重复分词。
    ///
    /// 参数:
    /// - `text_width`: 右侧预览区纯文本列宽
    pub fn ensure_preview_rendered(&mut self, text_width: u16) {
        let width = text_width.max(16);
        let item_key = self.selected_item_name().unwrap_or_default();
        let theme_rev = crate::theme::revision();
        let native_gfx = crate::term_image::detect_protocol().uses_native_graphics();
        let key = (
            self.tab,
            item_key,
            width,
            self.doc_revision,
            theme_rev,
            native_gfx,
            self.lang,
        );
        if self.cached_key.as_ref() == Some(&key) {
            return;
        }
        let md = self.build_selected_preview_markdown();
        self.cached_doc = render_markdown_document(&md, true, width);
        self.cached_key = Some(key);
    }

    fn build_selected_preview_markdown(&self) -> String {
        let en = crate::i18n::is_en(self.lang);
        match self.tab {
            KnowledgeTab::Skills => match self.selected_skill() {
                Some(item) => match item.entry.read_content() {
                    Ok(content) => content,
                    Err(err) if en => format!("Failed to read skill content: {err}"),
                    Err(err) => format!("读取技能正文失败：{err}"),
                },
                None if en => "No matching skills under the current filter.".into(),
                None => "当前筛选条件下暂无匹配的 Skill。".into(),
            },
            KnowledgeTab::Memory => match self.selected_memory() {
                Some(item) => {
                    let cwd_opt = (!self.cwd.trim().is_empty()).then_some(self.cwd.as_str());
                    match read_scoped_memory(
                        &self.memories_dir,
                        cwd_opt,
                        &item.summary.name,
                        Some(item.summary.scope),
                    ) {
                        Ok((_, _, body)) if !body.trim().is_empty() => body,
                        Ok(_) if en => "(This memory file is empty; press `e` to edit)".into(),
                        Ok(_) => "（该记忆文件正文为空，按 `e` 编辑内容）".into(),
                        Err(err) if en => format!("Failed to read memory: {err}"),
                        Err(err) => format!("读取记忆失败：{err}"),
                    }
                }
                None if en => "No cross-session memories match the current scope.\n\nPress `n` to create a project or global memory (conventions, build steps, preferences).".into(),
                None => "当前作用域下暂无跨会话记忆条目。\n\n按 `n` 新建项目或全局持久记忆（如仓库约定、构建命令、跨项目偏好）。".into(),
            },
            KnowledgeTab::Jev => self
                .jev
                .build_preview_markdown_styled(self.selected_jev_field(), self.lang),
            KnowledgeTab::CodeMode => self
                .codemode
                .build_preview_markdown_styled(self.selected_codemode_field(self.lang), self.lang),
            KnowledgeTab::Web => self
                .web
                .build_preview_markdown_styled(self.selected_web_field(self.lang), self.lang),
        }
    }

    /// 修改当前选中技能的暴露档位并写盘持久化。
    pub fn set_selected_skill_exposure(
        &mut self,
        exposure: SkillExposure,
    ) -> Result<String, String> {
        let Some(item) = self.selected_skill().cloned() else {
            return Err("当前未选中任何技能".into());
        };
        let mut next = self.skill_policy.clone();
        next.set_skill_override(&item.entry.name, exposure);
        self.persist_skill_policy(next)?;
        Ok(format!(
            "已将 `{}` 设为 `{}` ({})",
            item.entry.name,
            exposure.as_str(),
            exposure.label_zh()
        ))
    }

    /// 按 4 态顺序循环切换当前选中技能的暴露档位。
    pub fn cycle_selected_skill_exposure(&mut self) -> Result<String, String> {
        let Some(item) = self.selected_skill() else {
            return Err("当前未选中任何技能".into());
        };
        self.set_selected_skill_exposure(item.exposure.cycle_next())
    }

    /// 重置当前选中技能的显式覆盖配置。
    pub fn reset_selected_skill_exposure(&mut self) -> Result<String, String> {
        let Some(item) = self.selected_skill().cloned() else {
            return Err("当前未选中任何技能".into());
        };
        let mut next = self.skill_policy.clone();
        let removed = next.clear_skill_override(&item.entry.name);
        if !removed {
            return Ok(format!("`{}` 当前已采用来源默认暴露档位", item.entry.name));
        }
        self.persist_skill_policy(next)?;
        Ok(format!("已重置 `{}` 为来源默认暴露档位", item.entry.name))
    }

    /// 循环切换内置或外部技能的默认暴露档位（`index -> name_only -> jev_route -> hidden -> index`）。
    pub fn cycle_source_default(&mut self, builtin: bool) -> Result<String, String> {
        let cur = if builtin {
            self.skill_policy
                .builtin_default
                .unwrap_or(SkillExposure::Index)
        } else {
            self.skill_policy
                .external_default
                .unwrap_or(SkillExposure::Index)
        };
        let next_exp = cur.cycle_next();
        let mut next = self.skill_policy.clone();
        // 回到缺省 index 时清为 None，保持 models.json 简洁
        next.set_source_default(
            builtin,
            (next_exp != SkillExposure::Index).then_some(next_exp),
        );
        self.persist_skill_policy(next)?;
        let scope = if builtin {
            "内置技能"
        } else {
            "外部技能"
        };
        Ok(format!(
            "已将{scope}默认暴露档位设为 `{}` ({})",
            next_exp.as_str(),
            next_exp.label_zh()
        ))
    }

    fn persist_skill_policy(&mut self, next: SkillPolicyConfig) -> Result<(), String> {
        if let Some(path) = &self.models_path {
            save_skill_policy(path, &next).map_err(|e| format!("保存技能策略失败: {e}"))?;
        }
        self.skill_policy = next;
        self.refresh();
        Ok(())
    }
}
