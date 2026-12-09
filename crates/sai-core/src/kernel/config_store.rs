//! 【供应商接入】【配置持久化读写】负责 `models.json` 的结构化加载、供应商增量更新写回与
//! 已接入供应商摘要列表查询，保留用户手工维护的其他供应商及自定义 Header。

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::acp::AcpConfig;

use super::agent::prompt::normalize_base_prompt_override;
use super::ai::{CacheRetention, ModelCost, ThinkingLevel, WireApi};
use super::context_budget::deserialize_optional_context_tokens;
use super::discovery::DiscoveredModel;
use super::jev::JevConfig;
use super::session::memory_distill_config::MemoryDistillConfig;
use super::session::title_config::SessionTitleConfig;
use super::tools::exposure::ToolPolicyConfig;
use super::tools::skill_policy::SkillPolicyConfig;
use super::tools::web::WebConfig;

/// `models.json` 根配置文档结构（兼容 pi 与 sai-agent 格式）。
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelsFile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_model: Option<String>,
    /// 可选显式指定的单个系统指令文件路径（不配置时默认不自动读取任何 AGENT.md / CLAUDE.md）
    #[serde(default, alias = "instruction_file", skip_serializing_if = "Option::is_none")]
    pub instruction_file: Option<String>,
    /// 可选用户自定义的开头内置系统提示词正文（为空时使用内核默认 `DEFAULT_BASE_SYSTEM_PROMPT`）
    #[serde(default, alias = "base_prompt", skip_serializing_if = "Option::is_none")]
    pub base_prompt: Option<String>,
    /// 按 `provider/model` 键保存的上下文窗口甜点上限覆盖（覆盖内置目录模型或未单独写入 providers 的模型）
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub context_limits: HashMap<String, u64>,
    /// 可选根级默认 Prompt Cache 保留策略（`short` / `long` / `none`）
    #[serde(default, alias = "cache_retention", skip_serializing_if = "Option::is_none")]
    pub cache_retention: Option<CacheRetention>,
    /// 可选 Jev System One 路由与权限审核配置
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jev: Option<JevConfig>,
    /// 可选工具暴露策略与 Code Mode 配置
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools: Option<ToolPolicyConfig>,
    /// 可选技能暴露与 Jev 路由策略配置（控制内置/外部及单技能的 index/name_only/jev_route/hidden）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skills: Option<SkillPolicyConfig>,
    /// 可选共享 ACP 后端配置（入口命令、启动命令、自定义后端与默认启动后端）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acp: Option<AcpConfig>,
    /// 可选会话自动命名与独立标题模型配置（`autoEnabled` / `model`）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<SessionTitleConfig>,
    /// 可选压缩后跨会话记忆提炼配置（`autoDistillOnCompaction` / `model`）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory: Option<MemoryDistillConfig>,
    /// 可选多供应商网络搜索与网页抓取配置（默认对接 DeepSeek Search & Fetch API）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub web: Option<WebConfig>,
    #[serde(default)]
    pub providers: HashMap<String, ProviderFileEntry>,
}

/// 单个供应商在 `models.json` 中的持久化定义。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderFileEntry {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api: Option<WireApi>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub headers: HashMap<String, String>,
    /// 可选供应商级 Prompt Cache 保留策略覆盖
    #[serde(default, alias = "cache_retention", skip_serializing_if = "Option::is_none")]
    pub cache_retention: Option<CacheRetention>,
    #[serde(default)]
    pub models: Vec<ModelFileEntry>,
}

/// 单个模型在 `models.json` 中的持久化定义（含上下文、输出上限与思考变体）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelFileEntry {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api: Option<WireApi>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    #[serde(default)]
    pub reasoning: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub thinking_levels: Vec<ThinkingLevel>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub input: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
    /// 用户为该模型配置的上下文使用上限（甜点窗口，空表示使用模型最大容量 `contextWindow`）
    #[serde(
        default,
        alias = "context_limit_tokens",
        alias = "contextLimitTokens",
        deserialize_with = "deserialize_optional_context_tokens",
        skip_serializing_if = "Option::is_none"
    )]
    pub context_limit: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,
    #[serde(default)]
    pub cost: ModelCost,
    /// 可选单模型级 Prompt Cache 保留策略覆盖
    #[serde(default, alias = "cache_retention", skip_serializing_if = "Option::is_none")]
    pub cache_retention: Option<CacheRetention>,
}

/// 供 `/connect` 预设列表展示的已配置供应商摘要。
#[derive(Debug, Clone)]
pub struct ConfiguredProviderSummary {
    pub id: String,
    pub base_url: String,
    pub api: Option<WireApi>,
    pub api_key: String,
    pub model_count: usize,
}

/// 读取并解析 `models.json`；文件不存在或损坏时返回 `None`。
pub fn read_models_file(path: &Path) -> Option<ModelsFile> {
    parse_models_file_strict(path).ok()
}

/// 严格读取并校验 `models.json`；当文件读取失败或 JSON 语法/字段不合法时返回明确中文错误信息。
///
/// 参数:
/// - `path`: `models.json` 绝对路径
///
/// 返回:
/// - 校验通过返回 `Ok(ModelsFile)`，否则返回包含文件路径与解析原因的 `Err(String)`
pub fn parse_models_file_strict(path: &Path) -> std::result::Result<ModelsFile, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("读取配置文件 {} 失败: {e}", path.display()))?;
    let parsed = serde_json::from_str::<ModelsFile>(&text)
        .map_err(|e| format!("解析配置文件 {} 失败: {e}", path.display()))?;
    if let Some(web_cfg) = &parsed.web {
        web_cfg.validate()?;
    }
    Ok(parsed)
}

/// 读取 `models.json` 用于增量写回；目标文件尚未创建且为默认主路径时，
/// 先只读回退旧版路径（`agy-tui` / `litemiyu-acp`），避免新建空文件遮蔽既有供应商配置。
pub(crate) fn load_models_file_for_update(path: &Path) -> ModelsFile {
    if let Some(doc) = read_models_file(path) {
        return doc;
    }
    if crate::paths::kernel_models_path().as_deref() == Some(path) {
        for legacy in crate::paths::legacy_kernel_models_paths() {
            if let Some(doc) = read_models_file(&legacy) {
                return doc;
            }
        }
    }
    ModelsFile::default()
}

/// 将 `ModelsFile` 格式化写回磁盘（自动创建父目录）。
pub(crate) fn write_models_file(path: &Path, doc: &ModelsFile) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("无法创建配置目录 {}", parent.display()))?;
    }
    let json_text = serde_json::to_string_pretty(doc)?;
    std::fs::write(path, json_text)
        .with_context(|| format!("写入配置文件失败 {}", path.display()))?;
    Ok(())
}

/// 读取指定已配置供应商下已启用的模型 ID 列表（用于 `/connect` 重新编辑时保留原勾选态）。
///
/// 参数:
/// - `path`: 可选显式 `models.json` 路径；为空时自动定位默认配置路径
/// - `provider_id`: 目标供应商 ID（忽略大小写匹配）
///
/// 返回:
/// - 该供应商已保存的模型 ID 列表
pub fn list_configured_provider_models(path: Option<&Path>, provider_id: &str) -> Vec<String> {
    let resolved = path
        .map(Path::to_path_buf)
        .or_else(crate::paths::kernel_models_path);
    let Some(file_path) = resolved else {
        return Vec::new();
    };
    let doc = load_models_file_for_update(&file_path);
    doc.providers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(provider_id.trim()))
        .map(|(_, entry)| entry.models.iter().map(|m| m.id.clone()).collect())
        .unwrap_or_default()
}

/// 【内置内核】【持久化默认激活模型】仅增量更新 `models.json` 中的 `defaultProvider` 与 `defaultModel`，
/// 完整保留所有既有供应商、模型、上下文上限与其余配置段。
///
/// 参数:
/// - `path`: 目标 `models.json` 路径
/// - `provider_id`: 选中的供应商 ID
/// - `model_id`: 选中的模型 ID
///
/// 返回:
/// - 写盘成功返回 `Ok(())`
pub fn save_default_model(path: &Path, provider_id: &str, model_id: &str) -> Result<()> {
    let provider_id = provider_id.trim();
    let model_id = model_id.trim();
    if provider_id.is_empty() || model_id.is_empty() {
        return Ok(());
    }
    let mut doc = load_models_file_for_update(path);
    if doc.default_provider.as_deref() == Some(provider_id)
        && doc.default_model.as_deref() == Some(model_id)
        && path.is_file()
    {
        return Ok(());
    }
    doc.default_provider = Some(provider_id.to_string());
    doc.default_model = Some(model_id.to_string());
    write_models_file(path, &doc)
}

/// 【供应商接入】【删除已配置供应商】从 `models.json` 移除指定供应商；若默认激活模型属于该供应商则同步清空默认指向。
///
/// 参数:
/// - `path`: 目标 `models.json` 路径
/// - `provider_id`: 待删除的供应商 ID（忽略大小写匹配）
///
/// 返回:
/// - 实际删除了条目返回 `Ok(true)`，未找到对应供应商返回 `Ok(false)`
pub fn delete_provider(path: &Path, provider_id: &str) -> Result<bool> {
    let target = provider_id.trim();
    if target.is_empty() {
        return Ok(false);
    }
    let mut doc = load_models_file_for_update(path);
    let matched_key = doc
        .providers
        .keys()
        .find(|k| k.eq_ignore_ascii_case(target))
        .cloned();
    let Some(key) = matched_key else {
        return Ok(false);
    };
    doc.providers.remove(&key);
    if doc
        .default_provider
        .as_deref()
        .is_some_and(|p| p.eq_ignore_ascii_case(&key))
    {
        doc.default_provider = None;
        doc.default_model = None;
    }
    write_models_file(path, &doc)?;
    Ok(true)
}

/// 列出 `models.json` 中已保存的全部自定义供应商摘要（按名称排序）。
pub fn list_configured_providers(path: Option<&Path>) -> Vec<ConfiguredProviderSummary> {
    let resolved = path
        .map(Path::to_path_buf)
        .or_else(crate::paths::kernel_models_path);
    let Some(file_path) = resolved else {
        return Vec::new();
    };
    let doc = load_models_file_for_update(&file_path);
    let mut rows: Vec<ConfiguredProviderSummary> = doc
        .providers
        .into_iter()
        .map(|(id, p)| ConfiguredProviderSummary {
            id,
            base_url: p.base_url.unwrap_or_default(),
            api: p.api,
            api_key: p.api_key.unwrap_or_default(),
            model_count: p.models.len(),
        })
        .collect();
    rows.sort_by(|a, b| a.id.cmp(&b.id));
    rows
}

/// 【供应商接入】【保存接入结果】将用户勾选的模型及自动补全元数据增量写入 `models.json`。
///
/// 参数:
/// - `path`: 目标 `models.json` 路径
/// - `provider_id`: 供应商 ID
/// - `base_url`: 规范化后的基础地址
/// - `api`: 线协议类型
/// - `api_key`: 原始 API Key（或 `$ENV_VAR` 占位）
/// - `selected_models`: 已勾选待写入的模型列表
/// - `default_model_id`: 保存后设为默认激活的模型 ID
///
/// 返回:
/// - 写盘成功后的配置文件路径
pub fn upsert_provider_models(
    path: &Path,
    provider_id: &str,
    base_url: &str,
    api: WireApi,
    api_key: Option<String>,
    selected_models: &[DiscoveredModel],
    default_model_id: Option<&str>,
) -> Result<PathBuf> {
    let mut doc = load_models_file_for_update(path);
    let existing_headers = doc
        .providers
        .get(provider_id)
        .map(|p| p.headers.clone())
        .unwrap_or_default();
    let existing_cache_retention = doc
        .providers
        .get(provider_id)
        .and_then(|p| p.cache_retention);
    let existing_limits: HashMap<String, u64> = doc
        .providers
        .get(provider_id)
        .map(|p| {
            p.models
                .iter()
                .filter_map(|m| {
                    m.context_limit
                        .filter(|&v| v > 0)
                        .map(|v| (m.id.to_ascii_lowercase(), v))
                })
                .collect()
        })
        .unwrap_or_default();

    let model_entries: Vec<ModelFileEntry> = selected_models
        .iter()
        .map(|m| {
            let input = if m.supports_images {
                vec!["text".into(), "image".into()]
            } else {
                vec!["text".into()]
            };
            let norm_provider_base = base_url.trim_end_matches('/');
            let per_model_base = m
                .base_url
                .as_deref()
                .map(|u| u.trim().trim_end_matches('/'))
                .filter(|u| !u.is_empty() && *u != norm_provider_base)
                .map(String::from);
            let full_key = format!("{provider_id}/{}", m.id);
            let preserved_limit = existing_limits
                .get(&m.id.to_ascii_lowercase())
                .copied()
                .or_else(|| {
                    doc.context_limits
                        .iter()
                        .find(|(k, _)| k.eq_ignore_ascii_case(&full_key))
                        .map(|(_, &v)| v)
                })
                .filter(|&v| v > 0);
            ModelFileEntry {
                id: m.id.clone(),
                name: (m.name != m.id).then(|| m.name.clone()),
                api: m.api.filter(|&a| a != api),
                base_url: per_model_base,
                reasoning: m.reasoning,
                thinking_levels: m.thinking_levels.clone(),
                input,
                context_window: Some(m.context_window),
                context_limit: preserved_limit,
                max_tokens: Some(m.max_tokens),
                cost: m.cost,
                cache_retention: None,
            }
        })
        .collect();

    doc.providers.insert(
        provider_id.to_string(),
        ProviderFileEntry {
            base_url: Some(base_url.to_string()),
            api_key: api_key.filter(|k| !k.trim().is_empty()),
            api: Some(api),
            headers: existing_headers,
            cache_retention: existing_cache_retention,
            models: model_entries,
        },
    );

    if let Some(def_id) = default_model_id.filter(|s| !s.trim().is_empty()) {
        doc.default_provider = Some(provider_id.to_string());
        doc.default_model = Some(def_id.to_string());
    }

    write_models_file(path, &doc)?;
    Ok(path.to_path_buf())
}

/// 【内置内核】【持久化模型上下文上限】更新单个模型的上下文窗口甜点上限，不覆盖原始容量与其余配置。
///
/// 参数:
/// - `path`: `models.json` 目标路径
/// - `provider_id`: 供应商 ID
/// - `model_id`: 模型 ID
/// - `limit`: 正数 Token 上限；`None` 或 `Some(0)` 表示清除覆盖、恢复使用模型最大容量
///
/// 返回:
/// - 写盘成功返回 `Ok(())`
pub fn save_model_context_limit(
    path: &Path,
    provider_id: &str,
    model_id: &str,
    limit: Option<u64>,
) -> Result<()> {
    let provider_id = provider_id.trim();
    let model_id = model_id.trim();
    if provider_id.is_empty() || model_id.is_empty() {
        return Ok(());
    }
    let normalized = limit.filter(|&v| v > 0);
    let mut doc = load_models_file_for_update(path);
    let full_key = format!("{provider_id}/{model_id}");

    // 1. 优先写回对应 provider.models 条目中的 contextLimit，避免重复存储
    let mut stored_in_provider = false;
    if let Some(prov) = doc
        .providers
        .iter_mut()
        .find(|(k, _)| k.eq_ignore_ascii_case(provider_id))
        .map(|(_, v)| v)
        && let Some(model_entry) = prov
            .models
            .iter_mut()
            .find(|m| m.id.eq_ignore_ascii_case(model_id))
    {
        model_entry.context_limit = normalized;
        stored_in_provider = true;
    }

    // 2. 清理大小写不一致的历史键；若模型来自内置目录（不在 providers.models 中），写入根级 contextLimits
    doc.context_limits
        .retain(|k, _| !k.eq_ignore_ascii_case(&full_key));
    if !stored_in_provider && let Some(val) = normalized {
        doc.context_limits.insert(full_key, val);
    }

    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("无法创建配置目录 {}", parent.display()))?;
    }
    let json_text = serde_json::to_string_pretty(&doc)?;
    std::fs::write(path, json_text)
        .with_context(|| format!("写入配置文件失败 {}", path.display()))?;
    Ok(())
}

/// 【内置内核】【持久化技能暴露策略】将更新后的 `SkillPolicyConfig` 增量写回 `models.json`，
/// 保留既有供应商、模型、上下文上限与工具配置；当策略恢复为全默认空值时自动清理 `skills` 键。
///
/// 参数:
/// - `path`: `models.json` 目标路径
/// - `policy`: 待持久化的 `SkillPolicyConfig`
///
/// 返回:
/// - 写盘成功返回 `Ok(())`
pub fn save_skill_policy(path: &Path, policy: &SkillPolicyConfig) -> Result<()> {
    let mut doc = read_models_file(path).unwrap_or_default();
    doc.skills = (*policy != SkillPolicyConfig::default()).then(|| policy.clone());
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("无法创建配置目录 {}", parent.display()))?;
    }
    let json_text = serde_json::to_string_pretty(&doc)?;
    std::fs::write(path, json_text)
        .with_context(|| format!("写入配置文件失败 {}", path.display()))?;
    Ok(())
}

/// 【内置内核】【持久化 Jev 配置】先校验数值边界，再将 `JevConfig` 增量写回 `models.json`，
/// 保留既有供应商、模型、上下文上限、工具与技能配置；全缺省时清理 `jev` 键。
///
/// 参数:
/// - `path`: `models.json` 目标路径
/// - `jev`: 待持久化的 `JevConfig`
///
/// 返回:
/// - 校验并写盘成功返回 `Ok(())`
pub fn save_jev_config(path: &Path, jev: &JevConfig) -> Result<()> {
    jev.validate()?;
    let mut doc = read_models_file(path).unwrap_or_default();
    doc.jev = (*jev != JevConfig::default()).then(|| jev.clone());
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("无法创建配置目录 {}", parent.display()))?;
    }
    let json_text = serde_json::to_string_pretty(&doc)?;
    std::fs::write(path, json_text)
        .with_context(|| format!("写入配置文件失败 {}", path.display()))?;
    Ok(())
}

/// 【ACP 配置】【加载共享 ACP 配置】从指定或默认 `models.json` 读取 `acp` 配置段。
///
/// 参数:
/// - `path`: 可选显式 `models.json` 路径；为空时自动定位 `sai-agent/models.json`
///
/// 返回:
/// - 读取到的 `AcpConfig`；文件缺失或未配置时返回默认空配置
pub fn load_acp_config(path: Option<&Path>) -> AcpConfig {
    let resolved = path
        .map(Path::to_path_buf)
        .or_else(crate::paths::kernel_models_path);
    let Some(file_path) = resolved else {
        return AcpConfig::default();
    };
    read_models_file(&file_path)
        .and_then(|doc| doc.acp)
        .unwrap_or_default()
}

/// 【ACP 配置】【持久化共享 ACP 配置】先校验并规范化配置，再增量写回 `models.json`，
/// 完整保留既有供应商、模型、上下文上限、工具、技能与 Jev 配置；全缺省时自动清理 `acp` 键。
///
/// 参数:
/// - `path`: `models.json` 目标路径
/// - `acp`: 待持久化的 `AcpConfig`
///
/// 返回:
/// - 校验并写盘成功返回 `Ok(())`
pub fn save_acp_config(path: &Path, acp: &AcpConfig) -> Result<()> {
    acp.validate().map_err(|msg| anyhow::anyhow!(msg))?;
    let normalized = acp.normalized();
    let mut doc = read_models_file(path).unwrap_or_default();
    doc.acp = (!normalized.is_empty()).then_some(normalized);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("无法创建配置目录 {}", parent.display()))?;
    }
    let json_text = serde_json::to_string_pretty(&doc)?;
    std::fs::write(path, json_text)
        .with_context(|| format!("写入配置文件失败 {}", path.display()))?;
    Ok(())
}

/// 【内置提示词】【共享全局配置结构】封装 `models.json` 中的外部指令文件路径与自定义开头提示词。
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptConfig {
    /// 可选外部 Markdown 指令文件路径（如 `AGENTS.md`、`CLAUDE.md`、`~/rules.md`）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instruction_file: Option<String>,
    /// 可选自定义开头内置系统提示词正文（`None` 表示使用内核默认内置提示词）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_prompt: Option<String>,
}

impl PromptConfig {
    /// 规范化两个配置字段（裁剪空白、去除与默认提示词一致的冗余覆盖）。
    ///
    /// 返回:
    /// - 规范化后的 [`PromptConfig`]
    pub fn normalized(&self) -> Self {
        let instruction_file = self
            .instruction_file
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        let base_prompt = normalize_base_prompt_override(self.base_prompt.as_deref());
        Self {
            instruction_file,
            base_prompt,
        }
    }
}

/// 【内置提示词】【加载共享提示词配置】从指定或默认 `models.json` 读取 `instructionFile` 与 `basePrompt`。
///
/// 参数:
/// - `path`: 可选显式 `models.json` 路径；为空时自动定位 `sai-agent/models.json`
///
/// 返回:
/// - 规范化后的 [`PromptConfig`]；文件缺失时返回默认空配置
pub fn load_prompt_config(path: Option<&Path>) -> PromptConfig {
    let resolved = path
        .map(Path::to_path_buf)
        .or_else(crate::paths::kernel_models_path);
    let Some(file_path) = resolved else {
        return PromptConfig::default();
    };
    let Some(doc) = read_models_file(&file_path) else {
        return PromptConfig::default();
    };
    PromptConfig {
        instruction_file: doc.instruction_file,
        base_prompt: doc.base_prompt,
    }
    .normalized()
}

/// 【内置提示词】【持久化共享提示词配置】将 `instructionFile` 与 `basePrompt` 增量写回 `models.json`，
/// 完整保留既有供应商、模型、上下文上限、工具、技能、Jev 与 ACP 配置；空值或默认提示词自动清理对应键。
///
/// 参数:
/// - `path`: `models.json` 目标路径
/// - `cfg`: 待持久化的 [`PromptConfig`]
///
/// 返回:
/// - 写盘成功返回规范化后的 [`PromptConfig`]
pub fn save_prompt_config(path: &Path, cfg: &PromptConfig) -> Result<PromptConfig> {
    let normalized = cfg.normalized();
    let mut doc = read_models_file(path).unwrap_or_default();
    doc.instruction_file = normalized.instruction_file.clone();
    doc.base_prompt = normalized.base_prompt.clone();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("无法创建配置目录 {}", parent.display()))?;
    }
    let json_text = serde_json::to_string_pretty(&doc)?;
    std::fs::write(path, json_text)
        .with_context(|| format!("写入配置文件失败 {}", path.display()))?;
    Ok(normalized)
}

/// 【Code Mode】【加载共享工具暴露策略】从指定或默认 `models.json` 读取 `tools` 配置段。
///
/// 参数:
/// - `path`: 可选显式 `models.json` 路径；为空时自动定位 `sai-agent/models.json`
///
/// 返回:
/// - 规范化后的 [`ToolPolicyConfig`]；文件缺失或未配置时返回默认值
pub fn load_tool_policy(path: Option<&Path>) -> ToolPolicyConfig {
    let resolved = path
        .map(Path::to_path_buf)
        .or_else(crate::paths::kernel_models_path);
    let Some(file_path) = resolved else {
        return ToolPolicyConfig::default();
    };
    read_models_file(&file_path)
        .and_then(|doc| doc.tools)
        .unwrap_or_default()
        .normalized()
}

/// 【Code Mode】【持久化工具暴露策略】先校验数值边界，再将 `ToolPolicyConfig` 增量写回 `models.json`，
/// 完整保留既有供应商、模型、上下文上限、技能、Jev、ACP 与提示词配置；恢复全默认时自动清理 `tools` 键。
///
/// 参数:
/// - `path`: `models.json` 目标路径
/// - `policy`: 待持久化的 [`ToolPolicyConfig`]
///
/// 返回:
/// - 写盘成功返回规范化后的 [`ToolPolicyConfig`]
pub fn save_tool_policy(path: &Path, policy: &ToolPolicyConfig) -> Result<ToolPolicyConfig> {
    policy.validate().map_err(|msg| anyhow::anyhow!(msg))?;
    let normalized = policy.normalized();
    let mut doc = read_models_file(path).unwrap_or_default();
    doc.tools = (normalized != ToolPolicyConfig::default()).then(|| normalized.clone());
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("无法创建配置目录 {}", parent.display()))?;
    }
    let json_text = serde_json::to_string_pretty(&doc)?;
    std::fs::write(path, json_text)
        .with_context(|| format!("写入配置文件失败 {}", path.display()))?;
    Ok(normalized)
}

/// 【记忆提炼】【加载压缩后记忆提炼配置】从指定或默认 `models.json` 读取 `memory` 配置段。
///
/// 参数:
/// - `path`: 可选显式 `models.json` 路径；为空时自动定位 `sai-agent/models.json`
///
/// 返回:
/// - 规范化后的 [`MemoryDistillConfig`]；文件缺失或未配置时返回默认值（自动提炼默认开启）
pub fn load_memory_distill_config(path: Option<&Path>) -> MemoryDistillConfig {
    let resolved = path
        .map(Path::to_path_buf)
        .or_else(crate::paths::kernel_models_path);
    let Some(file_path) = resolved else {
        return MemoryDistillConfig::default();
    };
    read_models_file(&file_path)
        .and_then(|doc| doc.memory)
        .unwrap_or_default()
        .normalized()
}

/// 【记忆提炼】【持久化压缩后记忆提炼配置】将 `MemoryDistillConfig` 增量写回 `models.json`，
/// 完整保留既有供应商、模型、标题、工具、技能、Jev 与 ACP 配置；恢复全默认时自动清理 `memory` 键。
///
/// 参数:
/// - `path`: `models.json` 目标路径
/// - `cfg`: 待持久化的 [`MemoryDistillConfig`]
///
/// 返回:
/// - 写盘成功返回规范化后的 [`MemoryDistillConfig`]
pub fn save_memory_distill_config(
    path: &Path,
    cfg: &MemoryDistillConfig,
) -> Result<MemoryDistillConfig> {
    let normalized = cfg.normalized();
    let mut doc = load_models_file_for_update(path);
    doc.memory = (!normalized.is_default()).then(|| normalized.clone());
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("无法创建配置目录 {}", parent.display()))?;
    }
    let json_text = serde_json::to_string_pretty(&doc)?;
    std::fs::write(path, json_text)
        .with_context(|| format!("写入配置文件失败 {}", path.display()))?;
    Ok(normalized)
}
