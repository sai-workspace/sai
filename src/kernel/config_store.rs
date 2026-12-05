//! 【供应商接入】【配置持久化读写】负责 `models.json` 的结构化加载、供应商增量更新写回与
//! 已接入供应商摘要列表查询，保留用户手工维护的其他供应商及自定义 Header。

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use super::ai::{ModelCost, ThinkingLevel, WireApi};
use super::discovery::DiscoveredModel;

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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,
    #[serde(default)]
    pub cost: ModelCost,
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
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str::<ModelsFile>(&text).ok()
}

/// 列出 `models.json` 中已保存的全部自定义供应商摘要（按名称排序）。
pub fn list_configured_providers(path: Option<&Path>) -> Vec<ConfiguredProviderSummary> {
    let resolved = path
        .map(Path::to_path_buf)
        .or_else(crate::paths::kernel_models_path);
    let Some(file_path) = resolved else {
        return Vec::new();
    };
    let Some(doc) = read_models_file(&file_path) else {
        return Vec::new();
    };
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
    let mut doc = read_models_file(path).unwrap_or_default();
    let existing_headers = doc
        .providers
        .get(provider_id)
        .map(|p| p.headers.clone())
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
            ModelFileEntry {
                id: m.id.clone(),
                name: (m.name != m.id).then(|| m.name.clone()),
                api: m.api.filter(|&a| a != api),
                base_url: per_model_base,
                reasoning: m.reasoning,
                thinking_levels: m.thinking_levels.clone(),
                input,
                context_window: Some(m.context_window),
                max_tokens: Some(m.max_tokens),
                cost: m.cost,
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
            models: model_entries,
        },
    );

    if let Some(def_id) = default_model_id.filter(|s| !s.trim().is_empty()) {
        doc.default_provider = Some(provider_id.to_string());
        doc.default_model = Some(def_id.to_string());
    }

    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("无法创建配置目录 {}", parent.display()))?;
    }
    let json_text = serde_json::to_string_pretty(&doc)?;
    std::fs::write(path, json_text)
        .with_context(|| format!("写入配置文件失败 {}", path.display()))?;
    Ok(path.to_path_buf())
}
