//! 输入框三触发符补全引擎：
//! - `/`：客户端本地命令 + ACP 后端非 Skill 斜杠命令
//! - `#`：跨 Agent 标准 Skills 目录（`SKILL.md`）与后端映射 Skills 模糊搜索
//! - `@`：当前工作区文件轻量索引与路径模糊搜索

mod builtin_skills;
mod scan;

use std::collections::HashSet;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use crate::acp::SlashCommandInfo;

const FILES_CACHE_TTL: Duration = Duration::from_secs(10);
const SKILLS_CACHE_TTL: Duration = Duration::from_secs(30);
const MAX_RESULTS: usize = 40;

#[allow(unused_imports)]
pub use builtin_skills::{
    SAI_BUILTIN_URI_PREFIX, builtin_skill_entries, is_sai_builtin_uri, read_builtin_skill_by_uri,
};
pub use scan::discover_kernel_skills;
use scan::{discover_skills_with_options, scan_workspace_files, score_file_path, score_skill};

/// 输入补全触发模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompletionKind {
    /// `/` 触发斜杠命令
    Command,
    /// `#` 触发 Skills 搜索
    Skill,
    /// `@` 触发工作区文件搜索
    File,
}

/// 当前光标位置解析出的补全触发上下文。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletionTrigger {
    pub kind: CompletionKind,
    pub query: String,
    /// 替换起始字节偏移（相对输入框全文起点）
    pub replace_start: usize,
}

/// 补全悬浮列表的单条候选项。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletionItem {
    /// 列表左侧主标题（如 `/model`、`#code-review`、`src/main.rs`）
    pub label: String,
    /// 选中后替换进输入框的文本（通常自带尾随空格）
    pub insert_text: String,
    /// 列表右侧辅助描述（命令说明 / Skill 描述 / 相对目录）
    pub description: String,
    /// 可选紧凑来源徽标（如 `[sai内置]`、`[项目]`、`[agy内置]`）
    pub badge: Option<&'static str>,
    /// 是否使用主强调色渲染左侧标签（用于区分本地命令与远端命令、以及 `sai` 内置技能与外部技能）
    pub accent_primary: bool,
    /// 原始命令名（仅 `Command` 模式用于 Enter 直达执行）
    pub command_name: Option<String>,
}

/// 供 UI 渲染与按键交互使用的完整补全菜单快照。
#[derive(Debug, Clone)]
pub struct CompletionMenu {
    pub kind: CompletionKind,
    pub replace_start: usize,
    pub items: Vec<CompletionItem>,
}

/// Skill 来源分类：严格区分 `sai` 内置技能与外部项目/用户/外部后端技能。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkillSource {
    /// 随 `sai` 二进制内嵌发布的内置技能（虚拟路径 `builtin://sai/<name>/SKILL.md`）
    SaiBuiltin,
    /// 当前工作区目录扫描到的外部技能
    Workspace,
    /// 用户全局目录扫描到的外部技能
    User,
    /// 外部 `agy acp` 后端的内置技能目录
    AgyBuiltin,
}

impl SkillSource {
    /// 返回用于 Prompt XML、工具 JSON 与日志的标准来源标识字符串。
    pub const fn tag(self) -> &'static str {
        match self {
            Self::SaiBuiltin => "sai-builtin",
            Self::Workspace => "workspace",
            Self::User => "user",
            Self::AgyBuiltin => "agy-builtin",
        }
    }

    /// 判断是否属于 `sai` 内置技能。
    pub const fn is_sai_builtin(self) -> bool {
        matches!(self, Self::SaiBuiltin)
    }

    /// 返回 `#` 补全菜单中用于区分来源的紧凑徽标文案。
    pub const fn completion_badge(self) -> Option<&'static str> {
        match self {
            Self::SaiBuiltin => Some("[sai内置]"),
            Self::Workspace => Some("[项目]"),
            Self::AgyBuiltin => Some("[agy内置]"),
            Self::User => None,
        }
    }
}

/// 本地或内置发现的单个 Skill 元数据。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillEntry {
    pub name: String,
    pub description: String,
    pub path: PathBuf,
    pub source: SkillSource,
    /// 仅 `SkillSource::SaiBuiltin` 携带编译期内嵌原文，外部磁盘技能固定为 `None`
    pub inline_content: Option<&'static str>,
}

impl SkillEntry {
    /// 判断该技能是否属于 `sai` 内置技能。
    pub const fn is_sai_builtin(&self) -> bool {
        self.source.is_sai_builtin()
    }

    /// 返回标准来源标签（`sai-builtin` / `workspace` / `user` / `agy-builtin`）。
    pub const fn source_tag(&self) -> &'static str {
        self.source.tag()
    }

    /// 返回用于展示或索引的定位路径（内置技能返回 `builtin://sai/<name>/SKILL.md`）。
    pub fn location_display(&self) -> String {
        self.path.to_string_lossy().into_owned()
    }

    /// 读取该技能的完整 Markdown 原文（内置技能直接返回内嵌字符串，外部技能从磁盘读取）。
    ///
    /// 返回:
    /// - 读取成功返回完整文档文本，磁盘异常返回 `io::Error`
    pub fn read_content(&self) -> std::io::Result<String> {
        if let Some(raw) = self.inline_content {
            return Ok(raw.to_string());
        }
        std::fs::read_to_string(&self.path)
    }
}

/// 工作区文件与 Skills 索引缓存，避免按键输入时反复触盘。
#[derive(Debug, Default)]
pub struct CompletionCache {
    cwd: String,
    files: Vec<String>,
    files_at: Option<Instant>,
    skills: Vec<SkillEntry>,
    skills_at: Option<Instant>,
    /// 仅在使用外部 `agy acp` 后端时包含 `~/.gemini/antigravity-cli/builtin/skills`
    include_agy_builtin_skills: bool,
}

impl CompletionCache {
    /// 切换是否扫描 Antigravity CLI 内置 Skills 目录（仅接入 `agy acp` 时启用）。
    pub fn set_include_agy_builtin_skills(&mut self, include: bool) {
        if self.include_agy_builtin_skills != include {
            self.include_agy_builtin_skills = include;
            self.skills.clear();
            self.skills_at = None;
        }
    }

    /// 切换工作区或重置会话时清空缓存，确保下次触发读取最新目录内容。
    pub fn invalidate(&mut self) {
        self.files.clear();
        self.files_at = None;
        self.skills.clear();
        self.skills_at = None;
    }

    /// 返回当前工作区对应的 Skill 列表（带 30 秒 TTL 缓存）。
    ///
    /// 参数:
    /// - `cwd`: 当前工作区根目录路径
    ///
    /// 返回:
    /// - 缓存的 `SkillEntry` 切片
    pub fn skills_for(&mut self, cwd: &str) -> &[SkillEntry] {
        if self.cwd != cwd {
            self.cwd = cwd.to_string();
            self.invalidate();
        }
        let stale = self
            .skills_at
            .is_none_or(|at| at.elapsed() >= SKILLS_CACHE_TTL);
        if stale {
            self.skills = discover_skills_with_options(cwd, self.include_agy_builtin_skills);
            self.skills_at = Some(Instant::now());
        }
        &self.skills
    }

    /// 返回当前工作区文件相对路径列表（带 10 秒 TTL 缓存）。
    ///
    /// 参数:
    /// - `cwd`: 当前工作区根目录路径
    ///
    /// 返回:
    /// - 缓存的相对路径切片
    pub fn files_for(&mut self, cwd: &str) -> &[String] {
        if self.cwd != cwd {
            self.cwd = cwd.to_string();
            self.invalidate();
        }
        let stale = self
            .files_at
            .is_none_or(|at| at.elapsed() >= FILES_CACHE_TTL);
        if stale {
            self.files = scan_workspace_files(cwd);
            self.files_at = Some(Instant::now());
        }
        &self.files
    }

    /// 根据当前输入框内容与光标位置构建补全菜单（若未触发或无匹配则返回 `None`）。
    ///
    /// 参数:
    /// - `cwd`: 当前工作区目录
    /// - `full_text`: 输入框完整文本
    /// - `text_before_cursor`: 光标前的输入切片
    /// - `local_cmds`: 客户端内置本地命令表
    /// - `remote_cmds`: ACP 后端通过 `available_commands_update` 广播的命令列表
    ///
    /// 返回:
    /// - 匹配到的 `CompletionMenu`，未触发或无候选项时返回 `None`
    pub fn build_menu(
        &mut self,
        cwd: &str,
        full_text: &str,
        text_before_cursor: &str,
        local_cmds: &[(&str, &str)],
        remote_cmds: &[SlashCommandInfo],
    ) -> Option<CompletionMenu> {
        let trigger = detect_trigger(full_text, text_before_cursor)?;
        let items = match trigger.kind {
            CompletionKind::Command => {
                let skills = self.skills_for(cwd);
                build_command_items(&trigger.query, local_cmds, remote_cmds, skills)
            }
            CompletionKind::Skill => {
                let skills = self.skills_for(cwd);
                build_skill_items(&trigger.query, skills, remote_cmds)
            }
            CompletionKind::File => {
                let files = self.files_for(cwd);
                build_file_items(&trigger.query, files)
            }
        };
        if items.is_empty() {
            return None;
        }
        Some(CompletionMenu {
            kind: trigger.kind,
            replace_start: trigger.replace_start,
            items,
        })
    }
}

/// 解析当前光标处是否处于 `/`（命令）、`#`（Skill）或 `@`（文件）补全触发态。
///
/// 参数:
/// - `full_text`: 输入框完整文本
/// - `text_before_cursor`: 光标前的文本切片
///
/// 返回:
/// - 命中任一触发符时返回 `Some(CompletionTrigger)`，否则返回 `None`
pub fn detect_trigger(full_text: &str, text_before_cursor: &str) -> Option<CompletionTrigger> {
    // 1. 检查光标所在当前词是否以 `#` 或 `@` 开头（前导必须是行首或空白，避开 URL 锚点与邮箱）
    let token_start = text_before_cursor
        .rfind(char::is_whitespace)
        .map_or(0, |idx| idx + text_before_cursor[idx..].chars().next().map_or(1, char::len_utf8));
    let token = &text_before_cursor[token_start..];
    if let Some(query) = token.strip_prefix('#') {
        return Some(CompletionTrigger {
            kind: CompletionKind::Skill,
            query: query.to_string(),
            replace_start: token_start,
        });
    }
    if let Some(query) = token.strip_prefix('@') {
        return Some(CompletionTrigger {
            kind: CompletionKind::File,
            query: query.to_string(),
            replace_start: token_start,
        });
    }

    // 2. 行首 `/` 触发命令补全（保持无换行且无空格时自动弹出）
    if full_text.starts_with('/') && !full_text.contains('\n') && !full_text.contains(' ') {
        return Some(CompletionTrigger {
            kind: CompletionKind::Command,
            query: full_text[1..].to_string(),
            replace_start: 0,
        });
    }
    None
}

/// 在发送给 ACP 后端前将 `#skill` 引用转译为后端原生可识别形式（默认按内置内核语义处理）。
///
/// 参数:
/// - `text`: 用户输入的展开后文本
/// - `skills`: 当前工作区发现的技能列表（含 `sai` 内置与外部技能）
/// - `remote_cmds`: ACP 后端广播的 `availableCommands` 列表
///
/// 返回:
/// - 供 `session/prompt` 发送的文本字符串
#[cfg_attr(not(test), allow(dead_code))]
pub fn rewrite_skill_mentions(
    text: &str,
    skills: &[SkillEntry],
    remote_cmds: &[SlashCommandInfo],
) -> String {
    rewrite_skill_mentions_for_backend(text, skills, remote_cmds, true)
}

/// 按当前后端类型将 `#skill` 引用转译为可识别形式：
/// - `sai` 内置技能：内置内核附带 `builtin://sai/<name>/SKILL.md` 指引；外部 ACP 后端直接内联正文确保可读；
/// - 外部技能：后端已广播为斜杠命令的转为 `/<name>`，否则附带磁盘 `SKILL.md` 路径指引。
///
/// 参数:
/// - `text`: 用户输入的展开后文本
/// - `skills`: 当前工作区发现的技能列表
/// - `remote_cmds`: ACP 后端广播的 `availableCommands` 列表
/// - `is_builtin_backend`: 当前会话是否运行在 `sai` 内置内核上
///
/// 返回:
/// - 供 `session/prompt` 发送的文本字符串
pub fn rewrite_skill_mentions_for_backend(
    text: &str,
    skills: &[SkillEntry],
    remote_cmds: &[SlashCommandInfo],
    is_builtin_backend: bool,
) -> String {
    if !text.contains('#') {
        return text.to_string();
    }
    let remote_set: HashSet<String> = remote_cmds
        .iter()
        .map(|c| c.name.to_ascii_lowercase())
        .collect();
    let skill_map: std::collections::HashMap<String, &SkillEntry> = skills
        .iter()
        .map(|s| (s.name.to_ascii_lowercase(), s))
        .collect();

    let mut out = String::with_capacity(text.len());
    let mut local_only_refs: Vec<&SkillEntry> = Vec::new();
    let mut seen_local = HashSet::new();

    // 1. 逐词扫描独立 `#<name>`：外部后端斜杠技能转 `/<name>`，`sai` 内置与仅本地技能附带结构化引用
    let bytes = text.as_bytes();
    let mut i = 0usize;
    let mut prev_is_space_or_start = true;
    while i < bytes.len() {
        let ch = text[i..].chars().next().unwrap_or('\0');
        let ch_len = ch.len_utf8();
        if ch == '#' && prev_is_space_or_start {
            let name_start = i + 1;
            let mut name_end = name_start;
            while name_end < bytes.len() {
                let c = text[name_end..].chars().next().unwrap_or('\0');
                if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                    name_end += c.len_utf8();
                } else {
                    break;
                }
            }
            let raw_name = &text[name_start..name_end];
            let lower = raw_name.to_ascii_lowercase();
            let followed_by_boundary = name_end == bytes.len()
                || text[name_end..]
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_whitespace() || matches!(c, ',' | '，' | '。' | ':' | '：'));
            if !raw_name.is_empty() && followed_by_boundary
                && let Some(entry) = skill_map.get(&lower)
            {
                if !entry.is_sai_builtin() && remote_set.contains(&lower) {
                    out.push('/');
                    out.push_str(raw_name);
                    i = name_end;
                    prev_is_space_or_start = false;
                    continue;
                }
                out.push('#');
                out.push_str(raw_name);
                if seen_local.insert(lower) {
                    local_only_refs.push(*entry);
                }
                i = name_end;
                prev_is_space_or_start = false;
                continue;
            }
        }
        out.push(ch);
        prev_is_space_or_start = ch.is_whitespace();
        i += ch_len;
    }

    // 2. 追加引用说明：sai 内置技能与外部技能分别使用独立标记，外部后端场景自动内联内置技能全文
    if !local_only_refs.is_empty() {
        out.push_str("\n\n");
        for entry in local_only_refs {
            if entry.is_sai_builtin() {
                if is_builtin_backend {
                    out.push_str(&format!(
                        "[Sai Builtin Skill {}: {} (read via `skills_read` or `read`)]\n",
                        entry.name,
                        entry.location_display()
                    ));
                } else if let Some(body) = entry.inline_content {
                    out.push_str(&format!(
                        "<sai-builtin-skill name=\"{}\">\n{}\n</sai-builtin-skill>\n",
                        entry.name,
                        body.trim()
                    ));
                }
            } else {
                out.push_str(&format!(
                    "[Skill {}: {}]\n",
                    entry.name,
                    entry.path.display()
                ));
            }
        }
        while out.ends_with('\n') {
            out.pop();
        }
    }
    out
}

/// 构造 `/` 命令菜单候选项（排除已归类到 `#` 的本地已知 Skills）。
///
/// 当输入非空查询词时，按匹配紧密度稳定排序：
/// 精确命令名 > 命令名前缀 > 命令名子串 > 仅描述命中，防止输入 `/resume` 等精确命令时
/// 被描述中含同名关键词的其他命令（如 `/goal ... resume`）抢占第 0 项。
fn build_command_items(
    query: &str,
    local_cmds: &[(&str, &str)],
    remote_cmds: &[SlashCommandInfo],
    skills: &[SkillEntry],
) -> Vec<CompletionItem> {
    let q = query.trim().to_ascii_lowercase();
    let skill_names: HashSet<String> = skills
        .iter()
        .map(|s| s.name.to_ascii_lowercase())
        .collect();
    let match_rank = |name: &str, desc: &str| -> Option<u8> {
        if q.is_empty() {
            return Some(0);
        }
        let n = name.to_ascii_lowercase();
        if n == q {
            Some(0)
        } else if n.starts_with(&q) {
            Some(1)
        } else if n.contains(&q) {
            Some(2)
        } else if desc.to_ascii_lowercase().contains(&q) {
            Some(3)
        } else {
            None
        }
    };
    let mut scored: Vec<(u8, CompletionItem)> = Vec::new();
    for &(name, desc) in local_cmds {
        if let Some(rank) = match_rank(name, desc) {
            scored.push((
                rank,
                CompletionItem {
                    label: format!("/{name}"),
                    insert_text: format!("/{name} "),
                    description: desc.to_string(),
                    badge: None,
                    accent_primary: true,
                    command_name: Some(name.to_string()),
                },
            ));
        }
    }
    for cmd in remote_cmds {
        if local_cmds.iter().any(|(n, _)| *n == cmd.name) {
            continue;
        }
        if skill_names.contains(&cmd.name.to_ascii_lowercase()) {
            continue;
        }
        if let Some(rank) = match_rank(&cmd.name, &cmd.description) {
            scored.push((
                rank,
                CompletionItem {
                    label: format!("/{}", cmd.name),
                    insert_text: format!("/{} ", cmd.name),
                    description: cmd.description.clone(),
                    badge: None,
                    accent_primary: false,
                    command_name: Some(cmd.name.clone()),
                },
            ));
        }
    }
    if !q.is_empty() {
        scored.sort_by_key(|(rank, _)| *rank);
    }
    scored.into_iter().map(|(_, item)| item).collect()
}

/// 构造 `#` Skills 搜索候选项：将 `sai` 内置技能与外部技能按独立徽标、主强调色与分组权重清晰区分。
fn build_skill_items(
    query: &str,
    skills: &[SkillEntry],
    remote_cmds: &[SlashCommandInfo],
) -> Vec<CompletionItem> {
    let remote_desc: std::collections::HashMap<String, &str> = remote_cmds
        .iter()
        .map(|c| (c.name.to_ascii_lowercase(), c.description.as_str()))
        .collect();
    let empty_query = query.trim().is_empty();
    let mut scored: Vec<(i32, bool, CompletionItem)> = Vec::new();
    for skill in skills {
        let lower_name = skill.name.to_ascii_lowercase();
        let in_remote = remote_desc.contains_key(&lower_name);
        let desc = if !skill.description.is_empty() {
            skill.description.clone()
        } else {
            remote_desc
                .get(&lower_name)
                .copied()
                .unwrap_or("")
                .to_string()
        };
        let score = score_skill(&skill.name, &desc, query);
        if let Some(sc) = score {
            let is_builtin = skill.is_sai_builtin();
            let boost = if is_builtin && empty_query {
                500
            } else if !is_builtin && in_remote {
                5
            } else {
                0
            };
            scored.push((
                sc + boost,
                is_builtin,
                CompletionItem {
                    label: format!("#{}", skill.name),
                    insert_text: format!("#{} ", skill.name),
                    description: desc,
                    badge: skill.source.completion_badge(),
                    accent_primary: is_builtin,
                    command_name: None,
                },
            ));
        }
    }
    scored.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| b.1.cmp(&a.1))
            .then_with(|| a.2.label.cmp(&b.2.label))
    });
    scored
        .into_iter()
        .take(MAX_RESULTS)
        .map(|(_, _, item)| item)
        .collect()
}

/// 构造 `@` 工作区文件搜索候选项，按文件名与路径模糊匹配打分排序。
fn build_file_items(query: &str, files: &[String]) -> Vec<CompletionItem> {
    let mut scored: Vec<(i32, &str)> = files
        .iter()
        .filter_map(|path| score_file_path(path, query).map(|s| (s, path.as_str())))
        .collect();
    scored.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| a.1.len().cmp(&b.1.len()))
            .then_with(|| a.1.cmp(b.1))
    });
    scored
        .into_iter()
        .take(MAX_RESULTS)
        .map(|(_, path)| {
            let (file_name, parent_dir) = split_file_label(path);
            let insert_text = if path.contains(char::is_whitespace) {
                format!("@\"{path}\" ")
            } else {
                format!("@{path} ")
            };
            CompletionItem {
                label: format!("@{file_name}"),
                insert_text,
                description: parent_dir,
                badge: None,
                accent_primary: true,
                command_name: None,
            }
        })
        .collect()
}

fn split_file_label(rel_path: &str) -> (&str, String) {
    match rel_path.rsplit_once('/') {
        Some((dir, file)) => (file, dir.to_string()),
        None => (rel_path, ".".to_string()),
    }
}

#[cfg(test)]
mod tests;
