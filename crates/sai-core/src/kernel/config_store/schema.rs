//! 【共享配置】【内存结构】组合模型、Agent 行为和 ACP 后端，供内核及两端设置界面使用。

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::acp::AcpConfig;

use crate::kernel::ai::{CacheRetention, ModelCost, RequestConfig, ThinkingLevel, WireApi};
use crate::kernel::context_budget::deserialize_optional_context_tokens;
use crate::kernel::jev::JevConfig;
use crate::kernel::session::memory_distill_config::MemoryDistillConfig;
use crate::kernel::session::title_config::SessionTitleConfig;
use crate::kernel::tools::exposure::ToolPolicyConfig;
use crate::kernel::tools::shell::ShellConfig;
use crate::kernel::tools::skill_policy::SkillPolicyConfig;
use crate::kernel::tools::web::WebConfig;

/// 【子代理】【派发配置】并行数为零时暂停派发，未设置时使用宿主默认上限。
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubagentConfig {
    #[serde(
        default,
        alias = "max_parallel",
        skip_serializing_if = "Option::is_none"
    )]
    pub max_parallel: Option<usize>,
}

/// 三份配置的内存快照，兼容旧版单文件格式。
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelsFile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_model: Option<String>,
    /// 可选显式指定的单个系统指令文件路径（不配置时默认不自动读取任何 AGENT.md / CLAUDE.md）
    #[serde(
        default,
        alias = "instruction_file",
        skip_serializing_if = "Option::is_none"
    )]
    pub instruction_file: Option<String>,
    /// 可选用户自定义的开头内置系统提示词正文（为空时使用内核默认 `DEFAULT_BASE_SYSTEM_PROMPT`）
    #[serde(
        default,
        alias = "base_prompt",
        skip_serializing_if = "Option::is_none"
    )]
    pub base_prompt: Option<String>,
    /// 按 `provider/model` 键保存的上下文窗口甜点上限覆盖（覆盖内置目录模型或未单独写入 providers 的模型）
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub context_limits: HashMap<String, u64>,
    /// 可选根级默认 Prompt Cache 保留策略（`short` / `long` / `none`）
    #[serde(
        default,
        alias = "cache_retention",
        skip_serializing_if = "Option::is_none"
    )]
    pub cache_retention: Option<CacheRetention>,
    /// 可选 Jev System One 路由与权限审核配置
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jev: Option<JevConfig>,
    /// 可选工具暴露策略与 Code Mode 配置
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools: Option<ToolPolicyConfig>,
    /// 【共享配置】【Shell 选择】独立指定内置命令工具和 Ctrl+/ 终端的可执行程序
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shell: Option<ShellConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagent: Option<SubagentConfig>,
    /// 可选技能暴露与 Jev 路由策略配置（控制内置/外部及单技能的 index/name_only/jev_route/hidden）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skills: Option<SkillPolicyConfig>,
    /// 可选共享 ACP 后端配置（入口命令、启动命令、自定义后端与默认启动后端）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acp: Option<AcpConfig>,
    /// 可选会话自动命名与独立标题模型配置（`autoEnabled` / `model`）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<SessionTitleConfig>,
    /// 【输入预测】【共享设置】默认开启并跟随本轮正文模型
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prediction: Option<crate::kernel::prediction::PredictionConfig>,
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
    #[serde(flatten)]
    pub request: RequestConfig,
    /// 可选供应商级 Prompt Cache 保留策略覆盖
    #[serde(
        default,
        alias = "cache_retention",
        skip_serializing_if = "Option::is_none"
    )]
    pub cache_retention: Option<CacheRetention>,
    #[serde(default)]
    pub models: Vec<ModelFileEntry>,
}

/// 单个模型在 `models.json` 中的持久化定义（含上下文、输出上限与思考变体）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelFileEntry {
    #[serde(flatten)]
    pub request: RequestConfig,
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
    #[serde(
        default,
        alias = "cache_retention",
        skip_serializing_if = "Option::is_none"
    )]
    pub cache_retention: Option<CacheRetention>,
}
