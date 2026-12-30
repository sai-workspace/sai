//! 【共享配置】【设置读写】供内核、终端与 Winc 共用的配置入口。

mod migration;
mod model_selection;
mod requests;
mod schema;
mod storage;

#[cfg(test)]
mod tests;

pub use model_selection::ModelSelection;
pub use requests::{ProviderRequests, save_request_config};
pub use schema::{ModelFileEntry, ModelsFile, ProviderFileEntry, SubagentConfig};
pub use storage::{
    ConfigUpdate, acp_config_path, agent_config_path, load_config_checked, migrate_config,
    parse_models_file_strict, read_models_file,
};

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::acp::AcpConfig;

use super::agent::prompt::normalize_base_prompt_override;
use super::ai::WireApi;
use super::discovery::DiscoveredModel;
use super::jev::JevConfig;
use super::session::memory_distill_config::MemoryDistillConfig;
use super::tools::exposure::ToolPolicyConfig;
use super::tools::skill_policy::SkillPolicyConfig;
use super::tools::web::WebConfig;

/// 供 `/connect` 预设列表展示的已配置供应商摘要。
#[derive(Debug, Clone)]
pub struct ConfiguredProviderSummary {
    pub id: String,
    pub base_url: String,
    pub api: Option<WireApi>,
    pub api_key: String,
    pub model_count: usize,
    pub requests: ProviderRequests,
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
    let doc = read_models_file(&file_path).unwrap_or_default();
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
    let mut update = ConfigUpdate::open(path)?;
    let doc = &mut update.config;
    doc.default_provider = Some(provider_id.to_string());
    doc.default_model = Some(model_id.to_string());
    update.save()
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
    let mut update = ConfigUpdate::open(path)?;
    let doc = &mut update.config;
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
    update.save()?;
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
    let doc = read_models_file(&file_path).unwrap_or_default();
    let mut rows: Vec<ConfiguredProviderSummary> = doc
        .providers
        .into_iter()
        .map(|(id, p)| ConfiguredProviderSummary {
            requests: ProviderRequests::from_entry(&p),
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

impl DiscoveredModel {
    /// 【供应商接入】【转换模型】根据供应商地址、协议和原上下文上限生成可保存的模型条目。
    pub fn to_file_entry(
        &self,
        base_url: &str,
        api: WireApi,
        preserved_limit: Option<u64>,
    ) -> ModelFileEntry {
        let input = if self.supports_images {
            vec!["text".into(), "image".into()]
        } else {
            vec!["text".into()]
        };
        let norm_provider_base = base_url.trim_end_matches('/');
        let per_model_base = self
            .base_url
            .as_deref()
            .map(|u| u.trim().trim_end_matches('/'))
            .filter(|u| !u.is_empty() && *u != norm_provider_base)
            .map(String::from);
        ModelFileEntry {
            request: Default::default(),
            id: self.id.clone(),
            name: (self.name != self.id).then(|| self.name.clone()),
            api: self.api.filter(|&a| a != api),
            base_url: per_model_base,
            reasoning: self.reasoning,
            thinking_levels: self.thinking_levels.clone(),
            input,
            context_window: Some(self.context_window),
            context_limit: preserved_limit,
            max_tokens: Some(self.max_tokens),
            cost: self.cost,
            cache_retention: None,
        }
    }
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
    upsert_provider_with_requests(
        path,
        provider_id,
        base_url,
        api,
        api_key,
        selected_models,
        default_model_id,
        None,
    )
}

/// 【供应商接入】【保存请求】按 path、provider_id、base_url、api、api_key 更新勾选的 selected_models 和默认模型 default_model_id。
/// requests 为空时沿用磁盘原值，否则保存两级草稿，返回写入路径或错误。
#[allow(clippy::too_many_arguments)]
pub fn upsert_provider_with_requests(
    path: &Path,
    provider_id: &str,
    base_url: &str,
    api: WireApi,
    api_key: Option<String>,
    selected_models: &[DiscoveredModel],
    default_model_id: Option<&str>,
    requests: Option<&ProviderRequests>,
) -> Result<PathBuf> {
    let mut update = ConfigUpdate::open(path)?;
    let doc = &mut update.config;
    let previous = doc.providers.get(provider_id);
    let provider_request = requests
        .map(|r| r.provider.clone())
        .or_else(|| previous.map(|p| p.request.clone()))
        .unwrap_or_default();
    let existing_cache_retention = previous.and_then(|p| p.cache_retention);
    let existing: HashMap<_, _> = previous
        .into_iter()
        .flat_map(|p| p.models.iter())
        .map(|m| (m.id.to_ascii_lowercase(), m))
        .collect();

    let model_entries: Vec<ModelFileEntry> = selected_models
        .iter()
        .map(|m| {
            let full_key = format!("{provider_id}/{}", m.id);
            let old = existing.get(&m.id.to_ascii_lowercase());
            let preserved_limit = old
                .and_then(|prev| prev.context_limit)
                .or_else(|| {
                    doc.context_limits
                        .iter()
                        .find(|(k, _)| k.eq_ignore_ascii_case(&full_key))
                        .map(|(_, &v)| v)
                })
                .filter(|&v| v > 0);
            let mut entry = m.to_file_entry(base_url, api, preserved_limit);
            entry.cache_retention = old.and_then(|prev| prev.cache_retention);
            entry.request = requests
                .map(|r| r.model(&m.id))
                .or_else(|| old.map(|prev| prev.request.clone()))
                .unwrap_or_default();
            entry
        })
        .collect();

    doc.providers.insert(
        provider_id.to_string(),
        ProviderFileEntry {
            base_url: Some(base_url.to_string()),
            api_key: api_key.filter(|k| !k.trim().is_empty()),
            api: Some(api),
            request: provider_request,
            cache_retention: existing_cache_retention,
            models: model_entries,
        },
    );

    if let Some(def_id) = default_model_id.filter(|s| !s.trim().is_empty()) {
        doc.default_provider = Some(provider_id.to_string());
        doc.default_model = Some(def_id.to_string());
    }

    update.save()?;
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
    let mut update = ConfigUpdate::open(path)?;
    let doc = &mut update.config;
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

    update.save()
}

/// 【内置内核】【持久化技能暴露策略】将更新后的 `SkillPolicyConfig` 增量写回 `agent.json`，
/// 保留既有供应商、模型、上下文上限与工具配置；当策略恢复为全默认空值时自动清理 `skills` 键。
///
/// 参数:
/// - `path`: 用于定位同目录配置的 `models.json` 路径
/// - `policy`: 待持久化的 `SkillPolicyConfig`
///
/// 返回:
/// - 写盘成功返回 `Ok(())`
pub fn save_skill_policy(path: &Path, policy: &SkillPolicyConfig) -> Result<()> {
    let mut update = ConfigUpdate::open(path)?;
    let doc = &mut update.config;
    doc.skills = (*policy != SkillPolicyConfig::default()).then(|| policy.clone());
    update.save()
}

/// 【内置内核】【持久化 Jev 配置】先校验数值边界，再将 `JevConfig` 增量写回 `agent.json`，
/// 保留既有供应商、模型、上下文上限、工具与技能配置；全缺省时清理 `jev` 键。
///
/// 参数:
/// - `path`: 用于定位同目录配置的 `models.json` 路径
/// - `jev`: 待持久化的 `JevConfig`
///
/// 返回:
/// - 校验并写盘成功返回 `Ok(())`
pub fn save_jev_config(path: &Path, jev: &JevConfig) -> Result<()> {
    jev.validate()?;
    let mut update = ConfigUpdate::open(path)?;
    let doc = &mut update.config;
    doc.jev = (*jev != JevConfig::default()).then(|| jev.clone());
    update.save()
}

/// 【ACP 配置】【加载共享 ACP 配置】从 `acp.json` 读取配置，兼容旧版内嵌配置。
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

/// 【ACP 配置】【持久化共享 ACP 配置】先校验并规范化配置，再增量写回 `acp.json`，
/// 完整保留既有供应商、模型、上下文上限、工具、技能与 Jev 配置；全缺省时清空后端设置。
///
/// 参数:
/// - `path`: 用于定位同目录配置的 `models.json` 路径
/// - `acp`: 待持久化的 `AcpConfig`
///
/// 返回:
/// - 校验并写盘成功返回 `Ok(())`
pub fn save_acp_config(path: &Path, acp: &AcpConfig) -> Result<()> {
    acp.validate().map_err(|msg| anyhow::anyhow!(msg))?;
    let normalized = acp.normalized();
    let mut update = ConfigUpdate::open(path)?;
    let doc = &mut update.config;
    doc.acp = (!normalized.is_empty()).then_some(normalized);
    update.save()
}

/// 【内置提示词】【共享全局配置结构】封装 `agent.json` 中的外部指令文件路径与自定义开头提示词。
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

/// 【内置提示词】【加载共享提示词配置】从指定或默认 `agent.json` 读取 `instructionFile` 与 `basePrompt`。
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

/// 【内置提示词】【持久化共享提示词配置】将 `instructionFile` 与 `basePrompt` 增量写回 `agent.json`，
/// 完整保留既有供应商、模型、上下文上限、工具、技能、Jev 与 ACP 配置；空值或默认提示词自动清理对应键。
///
/// 参数:
/// - `path`: 用于定位同目录配置的 `models.json` 路径
/// - `cfg`: 待持久化的 [`PromptConfig`]
///
/// 返回:
/// - 写盘成功返回规范化后的 [`PromptConfig`]
pub fn save_prompt_config(path: &Path, cfg: &PromptConfig) -> Result<PromptConfig> {
    let normalized = cfg.normalized();
    let mut update = ConfigUpdate::open(path)?;
    let doc = &mut update.config;
    doc.instruction_file = normalized.instruction_file.clone();
    doc.base_prompt = normalized.base_prompt.clone();
    update.save()?;
    Ok(normalized)
}

/// 【Code Mode】【加载共享工具暴露策略】从指定或默认 `agent.json` 读取 `tools` 配置段。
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

/// 【Code Mode】【持久化工具暴露策略】先校验数值边界，再将 `ToolPolicyConfig` 增量写回 `agent.json`，
/// 完整保留既有供应商、模型、上下文上限、技能、Jev、ACP 与提示词配置；恢复全默认时自动清理 `tools` 键。
///
/// 参数:
/// - `path`: 用于定位同目录配置的 `models.json` 路径
/// - `policy`: 待持久化的 [`ToolPolicyConfig`]
///
/// 返回:
/// - 写盘成功返回规范化后的 [`ToolPolicyConfig`]
pub fn save_tool_policy(path: &Path, policy: &ToolPolicyConfig) -> Result<ToolPolicyConfig> {
    policy.validate().map_err(|msg| anyhow::anyhow!(msg))?;
    let normalized = policy.normalized();
    let mut update = ConfigUpdate::open(path)?;
    let doc = &mut update.config;
    doc.tools = (normalized != ToolPolicyConfig::default()).then(|| normalized.clone());
    update.save()?;
    Ok(normalized)
}

/// 【记忆提炼】【加载压缩后记忆提炼配置】从指定或默认 `agent.json` 读取 `memory` 配置段。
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

/// 【记忆提炼】【持久化压缩后记忆提炼配置】将 `MemoryDistillConfig` 增量写回 `agent.json`，
/// 完整保留既有供应商、模型、标题、工具、技能、Jev 与 ACP 配置；恢复全默认时自动清理 `memory` 键。
///
/// 参数:
/// - `path`: 用于定位同目录配置的 `models.json` 路径
/// - `cfg`: 待持久化的 [`MemoryDistillConfig`]
///
/// 返回:
/// - 写盘成功返回规范化后的 [`MemoryDistillConfig`]
pub fn save_memory_distill_config(
    path: &Path,
    cfg: &MemoryDistillConfig,
) -> Result<MemoryDistillConfig> {
    let normalized = cfg.normalized();
    let mut update = ConfigUpdate::open(path)?;
    let doc = &mut update.config;
    doc.memory = (!normalized.is_default()).then(|| normalized.clone());
    update.save()?;
    Ok(normalized)
}

/// 【网络搜索】【加载共享网络搜索与抓取配置】按 models.json 定位共享配置组并读取 agent.json -> web。
///
/// 参数:
/// - path: 可选显式 models.json 路径；为空时自动定位 sai-agent/models.json
///
/// 返回:
/// - 读取到的 WebConfig；文件缺失或未配置时返回默认值
pub fn load_web_config(path: Option<&Path>) -> WebConfig {
    let resolved = path
        .map(Path::to_path_buf)
        .or_else(crate::paths::kernel_models_path);
    let Some(file_path) = resolved else {
        return WebConfig::default();
    };
    read_models_file(&file_path)
        .and_then(|doc| doc.web)
        .unwrap_or_default()
}

/// 【网络搜索】【持久化网络搜索与抓取配置】校验超时区间后增量写回共享配置组（agent.json -> web），
/// 完整保留既有供应商、模型与其余配置段；恢复全默认时自动清理 web 键。
///
/// 参数:
/// - path: 用于定位同目录配置的 models.json 路径
/// - web: 待持久化的 WebConfig
///
/// 返回:
/// - 写盘成功返回规范化后的 WebConfig
pub fn save_web_config(path: &Path, web: &WebConfig) -> Result<WebConfig> {
    web.validate().map_err(|msg| anyhow::anyhow!(msg))?;
    let mut update = ConfigUpdate::open(path)?;
    let doc = &mut update.config;
    doc.web = (*web != WebConfig::default()).then(|| web.clone());
    update.save()?;
    Ok(web.clone())
}

