//! 【内置内核】【运行期上下文状态与追加式差异引擎】对标 Codex `WorldState` 保前缀机制：
//! 1. 将静态系统提示词在会话首轮冻结（剥离易变的 `date` 与 `ExecutionMode`），整个会话期间零改写；
//! 2. 执行模式切换、跨本地零点日期变化、以及指令文件/`SKILL.md` 磁盘热改动，
//!    全部通过哈希/字段 diff 在对话尾部追加 `<runtime-context>` 增量消息，严禁击穿前置 KV 缓存。

use std::path::Path;

use crate::completion::discover_kernel_skills;
use crate::kernel::ai::{ContentBlock, LlmMessage};
use crate::kernel::code_mode::{CodeModeCatalogSnapshot, diff_catalog_instruction};
use crate::kernel::session::freehand::FREEHAND_CONTEXT_GUIDELINE;
use crate::kernel::session::{SessionEntry, SessionEntryKind};
use crate::kernel::tools::skill_policy::SkillPolicyConfig;

use super::hooks::ExecutionMode;
use super::prompt::{
    GOAL_TOOLS_GUIDELINE, HISTORY_RECALL_GUIDELINE, build_static_system_prompt_with_base,
    format_skills_xml_with_policy, load_configured_instruction_file,
    normalize_base_prompt_override,
};

/// 内部运行期上下文差异消息前缀（在 TUI 回放、标题推导、BM25 检索与原话锚点中统一跳过）。
pub const INTERNAL_RUNTIME_CONTEXT_PREFIX: &str = "<runtime-context ";

/// 判断一条用户文本是否属于内核自动追加的 `<runtime-context>` 内部差异消息
/// （同时兼容带属性 `<runtime-context ...>` 与早期无属性 `<runtime-context>`）。
pub fn is_internal_runtime_context(text: &str) -> bool {
    let trimmed = text.trim_start();
    trimmed.starts_with(INTERNAL_RUNTIME_CONTEXT_PREFIX) || trimmed.starts_with("<runtime-context>")
}

/// 统一判断一条用户文本是否属于内核内部上下文消息
/// （覆盖 `<runtime-context>`、`<goal-context>`、`<jev-preselect>`、`<worker-event>`、`<worker-protocol>` 与独立 `<coordinator-ledger>`）。
pub fn is_internal_context_message(text: &str) -> bool {
    let trimmed = text.trim_start();
    is_internal_runtime_context(trimmed)
        || crate::kernel::goal::steering::is_internal_goal_context(trimmed)
        || super::jev_bridge::is_internal_jev_preselect(trimmed)
        || trimmed.starts_with("<worker-event ")
        || ((trimmed.starts_with("<coordinator-ledger>")
            || trimmed.starts_with("<worker-protocol "))
            && strip_internal_user_prefix(trimmed).trim().is_empty())
}

/// 剥离由常驻协调器 Bot 注入在用户消息头部的 `<coordinator-ledger>...</coordinator-ledger>`
/// 与 `<worker-protocol ...>...</worker-protocol>` 内部前缀，
/// 保证历史时间线回放与标题推导仅展示用户真实输入正文。
///
/// 参数:
/// - `text`: 原始用户消息文本
///
/// 返回:
/// - 去除头部内部注入块后的可见用户正文切片
pub fn strip_internal_user_prefix(text: &str) -> &str {
    let mut cur = text.trim_start();
    loop {
        if let Some(rest) = cur.strip_prefix("<coordinator-ledger>") {
            let Some(end) = rest.find("</coordinator-ledger>") else {
                return "";
            };
            cur = rest[end + "</coordinator-ledger>".len()..].trim_start();
            continue;
        }
        if cur.starts_with("<worker-protocol ") {
            let Some(end) = cur.find("</worker-protocol>") else {
                return "";
            };
            cur = cur[end + "</worker-protocol>".len()..].trim_start();
            continue;
        }
        break;
    }
    cur
}

/// 会话级冻结系统提示词快照（首轮构建并落盘后，整个会话生命周期内保持字节恒定）。
#[derive(Debug, Clone)]
pub struct FrozenSystemPrompt {
    /// 冻结后的纯静态系统提示词正文（不含 `date` 与 `ExecutionMode`）
    pub text: String,
    /// 首轮捕获时的自定义开头提示词正文指纹（使用内核默认时为 `None`）
    pub base_prompt_hash: Option<String>,
    /// 首轮捕获时的显式指令文件正文指纹（无文件时为 `None`）
    pub instruction_hash: Option<String>,
    /// 首轮捕获时的 `<available_skills>` XML 指纹（无 Skills 时为 `None`）
    pub skills_hash: Option<String>,
}

/// 当前上下文窗口已下发给模型的运行期状态基线（用于每步 O(1) 差异比对）。
#[derive(Debug, Clone, Default)]
pub struct RuntimeContextBaseline {
    /// 当前活跃窗口是否已下发过初始运行期环境基线
    pub initialized: bool,
    /// 模型当前已知的执行模式
    pub mode: ExecutionMode,
    /// 模型当前已知的本地日期（`YYYY-MM-DD`）
    pub date: String,
    /// 模型当前已知的自定义开头提示词指纹
    pub base_prompt_hash: Option<String>,
    /// 模型当前已知的显式指令文件指纹
    pub instruction_hash: Option<String>,
    /// 模型当前已知的 Skills 清单指纹
    pub skills_hash: Option<String>,
    /// 当前窗口是否已告知模型上下文压缩回查工具（`history_search`/`history_read`）的使用说明
    pub history_recall_announced: bool,
    /// 当前窗口是否已告知模型长程 Goal 工具（`get_goal`/`create_goal`/`update_goal`）的使用说明
    pub goal_tools_announced: bool,
    /// 当前窗口是否已告知模型 FreeHand 上下文自管理工具（`context_freehand`）的使用说明
    pub freehand_announced: bool,
    /// 当前窗口已下发给模型的 Code Mode 目录快照（用于计算增量 Delta，未变化时零额外 Token）
    pub code_mode_catalog: Option<CodeModeCatalogSnapshot>,
}

/// 运行期动态工具使用指引的当前曝光态（用于在不破坏冻结前缀的前提下按需通过 `<runtime-context>` 补充说明）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RuntimeToolGuides {
    /// 当前会话是否已向模型暴露上下文压缩回查工具（`history_search`/`history_read`）
    pub history_recall_exposed: bool,
    /// 当前会话是否已向模型暴露 Goal 工具（`get_goal`/`create_goal`/`update_goal`）
    pub goal_tools_exposed: bool,
    /// 当前会话是否已向模型暴露实验性 FreeHand 上下文自管理工具（`context_freehand`）
    pub freehand_exposed: bool,
    /// 当前路由器的 Code Mode 工具目录快照（非 Code Mode 时 `active = false`）
    pub code_mode_catalog: CodeModeCatalogSnapshot,
}

/// 【内置内核】【构建冻结系统提示词】读取初始显式指令文件与按 `SkillPolicyConfig` 解析后的静态 Skills XML 并固化为不可变快照。
///
/// 参数:
/// - `cwd`: 当前会话工作目录
/// - `tool_names`: 静态顶层工具名称列表
/// - `instruction_file`: 可选显式配置的单个指令文件路径
/// - `skill_policy`: 生效的技能 4 态暴露策略配置
/// - `jev_routing_enabled`: 当前会话是否启用 Jev 语义路由
///
/// 返回:
/// - 包含冻结正文及初始磁盘内容指纹的 `FrozenSystemPrompt`
pub fn capture_frozen_system_prompt_with_options(
    cwd: &str,
    tool_names: &[&str],
    base_prompt_override: Option<&str>,
    instruction_file: Option<&Path>,
    skill_policy: &SkillPolicyConfig,
    jev_routing_enabled: bool,
) -> FrozenSystemPrompt {
    // 1. 规范化自定义开头提示词并计算稳定内容指纹
    let normalized_base = normalize_base_prompt_override(base_prompt_override);
    let base_prompt_hash = normalized_base.as_deref().map(stable_fingerprint);

    // 2. 按需加载显式配置的单个指令文件并计算稳定内容指纹
    let loaded_instr =
        instruction_file.and_then(|cfg| load_configured_instruction_file(cfg, Path::new(cwd)));
    let instruction_hash = loaded_instr
        .as_ref()
        .map(|(p, c)| stable_fingerprint(&format!("{}\n{c}", p.display())));

    // 3. 按 SkillPolicyConfig 渲染所有处于 Index / NameOnly 状态的静态技能区块并计算指纹
    let skills = discover_kernel_skills(cwd);
    let skills_xml = format_skills_xml_with_policy(&skills, skill_policy, jev_routing_enabled);
    let skills_hash = (!skills_xml.is_empty()).then(|| stable_fingerprint(&skills_xml));

    // 4. 组装不含 date 与 ExecutionMode 的纯静态系统提示词
    let text = build_static_system_prompt_with_base(
        cwd,
        tool_names,
        normalized_base.as_deref(),
        loaded_instr
            .as_ref()
            .map(|(p, c)| (p.as_path(), c.as_str())),
        &skills_xml,
    );

    FrozenSystemPrompt {
        text,
        base_prompt_hash,
        instruction_hash,
        skills_hash,
    }
}

/// 从会话历史路径中恢复已持久化的冻结系统提示词快照（支持 `/resume` 跨进程保前缀）。
///
/// 参数:
/// - `path`: 从根到当前激活叶节点的会话路径
///
/// 返回:
/// - 找到持久化快照时返回 `Some(FrozenSystemPrompt)`
pub fn restore_frozen_system_prompt(path: &[&SessionEntry]) -> Option<FrozenSystemPrompt> {
    path.iter().rev().find_map(|entry| match &entry.kind {
        SessionEntryKind::SystemPromptSnapshot {
            text,
            base_prompt_hash,
            instruction_hash,
            skills_hash,
        } => Some(FrozenSystemPrompt {
            text: text.clone(),
            base_prompt_hash: base_prompt_hash.clone(),
            instruction_hash: instruction_hash.clone(),
            skills_hash: skills_hash.clone(),
        }),
        _ => None,
    })
}

/// 计算本地日期字符串（`YYYY-MM-DD`）。
pub fn current_local_date() -> String {
    chrono::Local::now().format("%Y-%m-%d").to_string()
}

/// 【内置内核】【计算运行期上下文增量消息】与当前窗口基线比对，仅在首次初始化或状态变化时生成尾部追加消息，
/// 并按 `SkillPolicyConfig` 与 Jev 开关计算静态可见技能（`Index`/`NameOnly`）的增量 diff。
///
/// 参数:
/// - `baseline`: 当前窗口已下发状态基线（有变化时原地推进）
/// - `frozen`: 本会话冻结的系统提示词快照
/// - `cwd`: 当前工作目录
/// - `mode`: 当前执行模式
/// - `instruction_file`: 可选显式指令文件路径
/// - `check_disk_changes`: 是否扫描磁盘指令文件与 Skills 变更
/// - `skill_policy`: 当前会话生效的技能暴露策略
/// - `jev_routing_enabled`: 当前会话是否开启 Jev 语义路由
/// - `tool_guides`: 动态工具（压缩回查工具 / Goal 工具）的当前曝光状态
///
/// 返回:
/// - 状态未变化返回 `None`；有增量时返回待追加到消息尾部的 `LlmMessage::User`
#[allow(clippy::too_many_arguments)]
pub fn diff_runtime_context_message_with_options(
    baseline: &mut RuntimeContextBaseline,
    frozen: &FrozenSystemPrompt,
    cwd: &str,
    mode: ExecutionMode,
    base_prompt_override: Option<&str>,
    instruction_file: Option<&Path>,
    check_disk_changes: bool,
    skill_policy: &SkillPolicyConfig,
    jev_routing_enabled: bool,
    tool_guides: RuntimeToolGuides,
) -> Option<LlmMessage> {
    let today = current_local_date();

    // 1. 当前窗口首次下发：绑定冻结基线并一次性输出日期与非默认模式说明（恢复会话时顺带检测离线磁盘改动）
    if !baseline.initialized {
        baseline.initialized = true;
        baseline.mode = mode;
        baseline.date = today.clone();
        baseline.base_prompt_hash = frozen.base_prompt_hash.clone();
        baseline.instruction_hash = frozen.instruction_hash.clone();
        baseline.skills_hash = frozen.skills_hash.clone();
        baseline.history_recall_announced =
            frozen.text.contains("history_search") || frozen.text.contains("history_read");
        baseline.goal_tools_announced = frozen.text.contains(GOAL_TOOLS_GUIDELINE);
        baseline.freehand_announced = frozen.text.contains(FREEHAND_CONTEXT_GUIDELINE);

        let mut parts = vec![format!("Local date: {today}")];
        if let Some(mode_note) = format_mode_instruction(mode, false) {
            parts.push(mode_note.to_string());
        }
        if tool_guides.history_recall_exposed && !baseline.history_recall_announced {
            baseline.history_recall_announced = true;
            parts.push(HISTORY_RECALL_GUIDELINE.to_string());
        }
        if tool_guides.goal_tools_exposed && !baseline.goal_tools_announced {
            baseline.goal_tools_announced = true;
            parts.push(GOAL_TOOLS_GUIDELINE.to_string());
        }
        if tool_guides.freehand_exposed && !baseline.freehand_announced {
            baseline.freehand_announced = true;
            parts.push(FREEHAND_CONTEXT_GUIDELINE.to_string());
        }
        if let Some(catalog_block) = diff_catalog_instruction(None, &tool_guides.code_mode_catalog)
        {
            parts.push(catalog_block);
        }
        if tool_guides.code_mode_catalog.active {
            baseline.code_mode_catalog = Some(tool_guides.code_mode_catalog);
        }
        if check_disk_changes {
            append_disk_context_deltas(
                baseline,
                cwd,
                base_prompt_override,
                instruction_file,
                skill_policy,
                jev_routing_enabled,
                &mut parts,
            );
        }
        let body = format!(
            "<runtime-context kind=\"session_env\">\n{}\n</runtime-context>",
            parts.join("\n")
        );
        return Some(wrap_runtime_context_user_message(body));
    }

    // 2. 增量模式：仅在执行模式、本地日期、动态工具首次注入或磁盘指令/Skills/开头提示词确实变化时生成尾部更新片段
    let mut updates: Vec<String> = Vec::new();
    if mode != baseline.mode {
        baseline.mode = mode;
        if let Some(mode_note) = format_mode_instruction(mode, true) {
            updates.push(mode_note.to_string());
        }
    }
    if today != baseline.date {
        baseline.date = today.clone();
        updates.push(format!("Current local date is now {today}."));
    }
    if tool_guides.history_recall_exposed && !baseline.history_recall_announced {
        baseline.history_recall_announced = true;
        updates.push(HISTORY_RECALL_GUIDELINE.to_string());
    }
    if tool_guides.goal_tools_exposed && !baseline.goal_tools_announced {
        baseline.goal_tools_announced = true;
        updates.push(GOAL_TOOLS_GUIDELINE.to_string());
    }
    if tool_guides.freehand_exposed && !baseline.freehand_announced {
        baseline.freehand_announced = true;
        updates.push(FREEHAND_CONTEXT_GUIDELINE.to_string());
    } else if !tool_guides.freehand_exposed && baseline.freehand_announced {
        baseline.freehand_announced = false;
        updates.push(
            "Self-managed context (`context_freehand`) has been disabled; standard kernel compaction now applies."
                .to_string(),
        );
    }
    if let Some(catalog_delta) = diff_catalog_instruction(
        baseline.code_mode_catalog.as_ref(),
        &tool_guides.code_mode_catalog,
    ) {
        updates.push(catalog_delta);
        baseline.code_mode_catalog = if tool_guides.code_mode_catalog.active {
            Some(tool_guides.code_mode_catalog)
        } else {
            None
        };
    }
    if check_disk_changes {
        append_disk_context_deltas(
            baseline,
            cwd,
            base_prompt_override,
            instruction_file,
            skill_policy,
            jev_routing_enabled,
            &mut updates,
        );
    }

    if updates.is_empty() {
        return None;
    }

    let body = format!(
        "<runtime-context kind=\"delta\">\n{}\n</runtime-context>",
        updates.join("\n\n")
    );
    Some(wrap_runtime_context_user_message(body))
}

/// 探测自定义开头提示词、磁盘显式指令文件与静态可见 Skills 清单变更，仅在指纹变化时追加增量文本并推进基线。
fn append_disk_context_deltas(
    baseline: &mut RuntimeContextBaseline,
    cwd: &str,
    base_prompt_override: Option<&str>,
    instruction_file: Option<&Path>,
    skill_policy: &SkillPolicyConfig,
    jev_routing_enabled: bool,
    updates: &mut Vec<String>,
) {
    // 0. 探测自定义开头系统提示词热更新（通过尾部增量下发，严禁击穿前置 KV 缓存）
    let current_base = normalize_base_prompt_override(base_prompt_override);
    let new_base_hash = current_base.as_deref().map(stable_fingerprint);
    if new_base_hash != baseline.base_prompt_hash {
        baseline.base_prompt_hash = new_base_hash;
        match current_base {
            Some(custom) => {
                updates.push(format!(
                    "The opening built-in system prompt was updated in configuration and supersedes earlier opening instructions:\n\
                     <base-prompt-override>\n{custom}\n</base-prompt-override>"
                ));
            }
            None => {
                updates.push(
                    "The custom opening built-in system prompt was cleared; default built-in kernel guidelines now apply."
                        .to_string(),
                );
            }
        }
    }

    // 1. 探测指令文件磁盘热更新，不改动冻结系统提示词
    let current_instr =
        instruction_file.and_then(|cfg| load_configured_instruction_file(cfg, Path::new(cwd)));
    let new_instr_hash = current_instr
        .as_ref()
        .map(|(p, c)| stable_fingerprint(&format!("{}\n{c}", p.display())));
    if new_instr_hash != baseline.instruction_hash {
        baseline.instruction_hash = new_instr_hash;
        match current_instr {
            Some((resolved, content)) => {
                updates.push(format!(
                    "The configured instruction file was updated on disk and supersedes earlier instructions:\n\
                     <instruction-file path=\"{}\">\n{content}\n</instruction-file>",
                    resolved.display()
                ));
            }
            None => {
                updates.push(
                    "The previously loaded instruction file was removed or emptied on disk and no longer applies."
                        .to_string(),
                );
            }
        }
    }

    // 2. 按当前 SkillPolicyConfig 探测静态可见 Skills 清单或策略热变更
    let skills = discover_kernel_skills(cwd);
    let skills_xml = format_skills_xml_with_policy(&skills, skill_policy, jev_routing_enabled);
    let new_skills_hash = (!skills_xml.is_empty()).then(|| stable_fingerprint(&skills_xml));
    if new_skills_hash != baseline.skills_hash {
        baseline.skills_hash = new_skills_hash;
        if skills_xml.is_empty() {
            updates.push(
                "Previously listed static skills are no longer statically exposed (removed or delegated to on-demand routing).".to_string(),
            );
        } else {
            updates.push(format!(
                "Available skills updated (superseding earlier list):\n{skills_xml}"
            ));
        }
    }
}

/// 构造指定执行模式对应的指令正文（初始注入仅针对 `Plan`/`Yolo`，中途切换涵盖全部 4 态以明确撤销旧约束）。
fn format_mode_instruction(mode: ExecutionMode, is_transition: bool) -> Option<&'static str> {
    match mode {
        ExecutionMode::Plan => Some(
            "Execution Mode: PLAN (read-only). Do NOT invoke `edit`, `write`, or mutating `bash` commands. \
             Analyze the codebase, formulate a concrete implementation plan, and present it clearly to the user.",
        ),
        ExecutionMode::Yolo => Some(
            "Execution Mode: YOLO (auto-approve). File edits, writes, and shell commands execute immediately \
             without confirmation prompts. Exercise extra care before destructive commands or broad rewrites.",
        ),
        ExecutionMode::Default if is_transition => Some(
            "Execution Mode: DEFAULT (standard approval). Read-only tools run directly; file edits, writes, \
             and shell commands are now permitted with normal approval prompts (superseding any earlier PLAN/YOLO mode).",
        ),
        ExecutionMode::AcceptEdits if is_transition => Some(
            "Execution Mode: ACCEPT-EDITS. File edits and writes are auto-approved; shell commands require approval \
             (superseding any earlier PLAN/YOLO mode).",
        ),
        ExecutionMode::Default | ExecutionMode::AcceptEdits => None,
    }
}

fn wrap_runtime_context_user_message(text: String) -> LlmMessage {
    LlmMessage::User {
        content: vec![ContentBlock::Text { text }],
        timestamp: chrono::Utc::now().timestamp_millis(),
    }
}

/// 计算确定性十六进制 MD5 指纹，用于比较磁盘指令文件与 Skills 清单是否发生实质改动。
pub(crate) fn stable_fingerprint(raw: &str) -> String {
    format!("{:x}", md5::compute(raw.as_bytes()))
}
