//! 【内置内核】【供应商与模型注册表】融合内置默认模型目录、环境变量自动探测与用户自定义
//! `models.json`，为内核提供模型检索、思考等级简写解析与 TUI `/model` 选择器选项生成。

use std::collections::HashMap;

use crate::acp::{ConfigChoice, ConfigOption};

use super::BuiltinLaunchConfig;
use super::agent::prompt::normalize_base_prompt_override;
use super::ai::{CacheRetention, ModelSpec, ThinkingLevel, WireApi};
use super::config_catalog::{builtin_catalog, default_base_url_for};
use super::config_store::{ProviderFileEntry, read_models_file};
use super::context_budget::{CONTEXT_PRESETS, effective_context_tokens, format_context_tokens};
use super::jev::JevConfig;
use super::session::memory_distill_config::MemoryDistillConfig;
use super::session::title_config::SessionTitleConfig;
use super::tools::exposure::ToolPolicyConfig;
use super::tools::skill_policy::SkillPolicyConfig;
use super::tools::web::WebConfig;

/// 内置内核可用的全部模型目录与默认解析器。
#[derive(Debug, Clone)]
pub struct ModelRegistry {
    models: Vec<ModelSpec>,
    default_model_key: String,
    default_thinking: ThinkingLevel,
    instruction_file: Option<String>,
    base_prompt: Option<String>,
    jev: JevConfig,
    tool_policy: ToolPolicyConfig,
    skill_policy: SkillPolicyConfig,
    session_title: SessionTitleConfig,
    memory_distill: MemoryDistillConfig,
    web_config: WebConfig,
}

impl ModelRegistry {
    /// 【内置内核】【加载模型注册表】组合内置主流模型目录、自定义 `models.json` 与启动覆盖项。
    ///
    /// 参数:
    /// - `launch`: 启动参数覆盖项（含 `--provider`、`--model` 与自定义 `models.json` 路径）
    ///
    /// 返回:
    /// - 初始化完成的 `ModelRegistry`
    pub fn load(launch: &BuiltinLaunchConfig) -> Self {
        let mut models = builtin_catalog();
        let mut file_default_provider: Option<String> = None;
        let mut file_default_model: Option<String> = None;
        let mut file_instruction_file: Option<String> = None;
        let mut file_base_prompt: Option<String> = None;
        let mut file_jev = JevConfig::default();
        let mut file_tool_policy = ToolPolicyConfig::default();
        let mut file_skill_policy = SkillPolicyConfig::default();
        let mut file_session_title = SessionTitleConfig::default();
        let mut file_memory_distill = MemoryDistillConfig::default();
        let mut file_web_config = WebConfig::default();

        // 1. 叠加读取用户 `models.json`，支持新增供应商、覆写默认地址/凭据与可选单文件指令路径
        let config_path = launch
            .models_path
            .clone()
            .or_else(|| {
                let primary = crate::paths::kernel_models_path();
                if primary.as_ref().is_some_and(|p| p.is_file()) {
                    primary
                } else {
                    crate::paths::legacy_kernel_models_paths()
                        .into_iter()
                        .find(|p| p.is_file())
                        .or(primary)
                }
            });
        if let Some(path) = config_path
            && let Some(parsed) = read_models_file(&path)
        {
            file_default_provider = parsed.default_provider;
            file_default_model = parsed.default_model;
            file_instruction_file = parsed
                .instruction_file
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            file_base_prompt = normalize_base_prompt_override(parsed.base_prompt.as_deref());
            if let Some(jev_cfg) = parsed.jev {
                file_jev = jev_cfg;
            }
            if let Some(tools_cfg) = parsed.tools {
                file_tool_policy = tools_cfg;
            }
            if let Some(skills_cfg) = parsed.skills {
                file_skill_policy = skills_cfg;
            }
            if let Some(title_cfg) = parsed.title {
                file_session_title = title_cfg.normalized();
            }
            if let Some(mem_cfg) = parsed.memory {
                file_memory_distill = mem_cfg.normalized();
            }
            if let Some(web_cfg) = parsed.web {
                file_web_config = web_cfg;
            }
            if let Some(root_ret) = parsed.cache_retention {
                for m in &mut models {
                    m.cache_retention = root_ret;
                }
            }
            merge_custom_providers(&mut models, parsed.providers, parsed.cache_retention);
            apply_root_context_limits(&mut models, &parsed.context_limits);
        }

        // 1.5 从 Winc `ai.*` 配置桥接注入 `winc` 供应商，当 `models.json` 尚未设置默认时生效
        if let Some(bridge) = launch.winc_bridge.as_ref()
            && let Some(bridged_key) = merge_winc_bridge(&mut models, bridge)
        {
            let has_explicit_key = models
                .iter()
                .any(|m| m.provider != "winc" && m.resolve_api_key().is_some());
            if file_default_model.is_none()
                && file_default_provider.is_none()
                && !has_explicit_key
                && let Some((prov, model)) = bridged_key.split_once('/')
            {
                file_default_provider = Some(prov.to_string());
                file_default_model = Some(model.to_string());
            }
        }

        // 2. 按优先级选定默认模型（CLI 覆盖 > models.json 默认 > 当前有 API Key 的首个模型 > 目录首项）
        let (cli_provider, cli_model, cli_thinking) =
            parse_model_shorthand(launch.provider.as_deref(), launch.model.as_deref());
        let preferred_provider = cli_provider.or(file_default_provider);
        let preferred_model = cli_model.or(file_default_model);

        let default_key = resolve_initial_model(
            &models,
            preferred_provider.as_deref(),
            preferred_model.as_deref(),
        );

        Self {
            models,
            default_model_key: default_key,
            default_thinking: cli_thinking.unwrap_or(ThinkingLevel::Off),
            instruction_file: file_instruction_file,
            base_prompt: file_base_prompt,
            jev: file_jev,
            tool_policy: file_tool_policy,
            skill_policy: file_skill_policy,
            session_title: file_session_title,
            memory_distill: file_memory_distill,
            web_config: file_web_config,
        }
    }

    /// 返回 `models.json` 中显式配置的单个指令文件路径（未配置时返回 `None`）。
    pub fn instruction_file(&self) -> Option<&str> {
        self.instruction_file.as_deref()
    }

    /// 返回 `models.json` 中显式配置的自定义开头内置系统提示词（未配置或与默认相同时返回 `None`）。
    pub fn base_prompt(&self) -> Option<&str> {
        self.base_prompt.as_deref()
    }

    /// 返回从 `models.json` 读取的 Jev 路由与审核配置。
    pub fn jev_config(&self) -> &JevConfig {
        &self.jev
    }

    /// 返回从 `models.json` 读取的工具暴露策略与 Code Mode 配置。
    pub fn tool_policy(&self) -> &ToolPolicyConfig {
        &self.tool_policy
    }

    /// 返回从 `models.json` 读取的技能暴露与路由策略配置。
    pub fn skill_policy(&self) -> &SkillPolicyConfig {
        &self.skill_policy
    }

    /// 返回从 `models.json` 读取的会话自动命名与标题模型配置。
    pub fn session_title(&self) -> &SessionTitleConfig {
        &self.session_title
    }

    /// 返回从 `models.json` 读取的压缩后跨会话记忆提炼配置。
    pub fn memory_distill(&self) -> &MemoryDistillConfig {
        &self.memory_distill
    }

    /// 返回从 `models.json` 读取的多供应商网络搜索与抓取配置。
    pub fn web_config(&self) -> &WebConfig {
        &self.web_config
    }

    /// 查找指定供应商在 `models.json` 或环境变量中已配置的 API Key（供 DeepSeek Search/Fetch 零重复配置复用）。
    ///
    /// 参数:
    /// - `provider`: 供应商标识（忽略大小写，如 `"deepseek"`）
    ///
    /// 返回:
    /// - 命中可用密钥时返回 `Some(String)`
    pub fn provider_api_key(&self, provider: &str) -> Option<String> {
        self.models
            .iter()
            .filter(|m| m.provider.eq_ignore_ascii_case(provider))
            .find_map(ModelSpec::resolve_api_key)
    }

    /// 列出全部已注册模型（按凭据就绪优先排序，供标题模型选择器与配置项复用）。
    ///
    /// 返回:
    /// - 按可用性排序的模型规格列表
    pub fn sorted_models(&self) -> Vec<&ModelSpec> {
        let mut sorted: Vec<&ModelSpec> = self.models.iter().collect();
        sorted.sort_by_key(|m| {
            let authed = m.resolve_api_key().is_some()
                || m.base_url.contains("127.0.0.1")
                || m.base_url.contains("localhost");
            !authed
        });
        sorted
    }

    /// 返回当前已注册的可用模型总数（含内置目录与 `models.json` 自定义模型）。
    pub fn model_count(&self) -> usize {
        self.models.len()
    }

    /// 返回当前默认模型规格。
    pub fn default_model(&self) -> ModelSpec {
        self.find(&self.default_model_key)
            .cloned()
            .unwrap_or_else(|| self.models[0].clone())
    }

    /// 返回从启动模型简写中解析出的默认思考等级。
    pub const fn default_thinking(&self) -> ThinkingLevel {
        self.default_thinking
    }

    /// 运行期更新内存目录中的默认模型键，使后续 `/new` 新会话沿用最近一次切换的模型。
    ///
    /// 参数:
    /// - `model`: 目标模型规格
    pub fn set_default_model(&mut self, model: &ModelSpec) {
        let full_key = model.full_key();
        if self.find(&full_key).is_none() {
            self.models.push(model.clone());
        }
        self.default_model_key = full_key;
    }

    /// 运行期更新指定模型在内存目录中的上下文窗口甜点上限（切换模型来回切时保持一致）。
    ///
    /// 参数:
    /// - `full_key`: 形如 `provider/model` 的唯一模型键
    /// - `limit`: 正数 Token 上限，或 `None` 表示恢复模型最大容量
    pub fn set_context_limit(&mut self, full_key: &str, limit: Option<u64>) {
        let normalized = limit.filter(|&v| v > 0);
        if let Some(slot) = self
            .models
            .iter_mut()
            .find(|m| m.full_key().eq_ignore_ascii_case(full_key))
        {
            slot.context_limit = normalized;
        }
    }

    /// 按 `provider/id`、裸 `id` 或忽略大小写的名称检索模型规格。
    ///
    /// 参数:
    /// - `query`: 模型查询键
    ///
    /// 返回:
    /// - 命中时返回 `Some(&ModelSpec)`
    pub fn find(&self, query: &str) -> Option<&ModelSpec> {
        let q = query.trim();
        if q.is_empty() {
            return None;
        }
        if let Some(m) = self.models.iter().find(|m| m.full_key().eq_ignore_ascii_case(q)) {
            return Some(m);
        }
        if let Some(m) = self.models.iter().find(|m| m.id.eq_ignore_ascii_case(q)) {
            return Some(m);
        }
        self.models
            .iter()
            .find(|m| m.name.eq_ignore_ascii_case(q))
    }

    /// 按供应商与模型名组合查找，不存在时若显式给出了 `provider/id` 则允许动态派生模型规格。
    pub fn find_or_derive(&self, query: &str) -> Option<ModelSpec> {
        if let Some(found) = self.find(query) {
            return Some(found.clone());
        }
        let (prov, id) = query.split_once('/')?;
        let template = self
            .models
            .iter()
            .find(|m| m.provider.eq_ignore_ascii_case(prov.trim()))?;
        let mut derived = template.clone();
        derived.id = id.trim().to_string();
        derived.name = format!("{} ({})", derived.id, derived.provider);
        Some(derived)
    }

    /// 生成供 TUI `/model` 与 `/effort` 选择器使用的标准 `ConfigOption` 列表。
    ///
    /// 参数:
    /// - `current_model`: 当前激活模型
    /// - `current_thinking`: 当前思考等级
    /// - `current_mode`: 当前执行模式 ID
    ///
    /// 返回:
    /// - 包含模型、思考等级、执行模式三项配置的标准列表
    pub fn build_config_options(
        &self,
        current_model: &ModelSpec,
        current_thinking: ThinkingLevel,
        current_mode: &str,
    ) -> Vec<ConfigOption> {
        // 1. 将已配置凭据的模型排在前列，方便通过 /connect 新接入的模型置顶可见
        let mut sorted_models: Vec<&ModelSpec> = self.models.iter().collect();
        sorted_models.sort_by_key(|m| {
            let authed = m.resolve_api_key().is_some()
                || m.base_url.contains("127.0.0.1")
                || m.base_url.contains("localhost");
            !authed
        });

        let model_choices: Vec<ConfigChoice> = sorted_models
            .into_iter()
            .map(|m| {
                let auth_tag = if m.resolve_api_key().is_some()
                    || m.base_url.contains("127.0.0.1")
                    || m.base_url.contains("localhost")
                {
                    "可用"
                } else {
                    "未配置凭据"
                };
                let think_tag = if m.reasoning { " · 思考" } else { "" };
                let ctx_tag = match m.context_limit.filter(|&v| v > 0) {
                    Some(lim) if lim < m.context_window => format!(
                        "{}/{} ctx",
                        format_context_tokens(lim),
                        format_context_tokens(m.context_window)
                    ),
                    _ => format!("{} ctx", format_context_tokens(m.context_window)),
                };
                ConfigChoice {
                    value: m.full_key(),
                    name: m.name.clone(),
                    description: format!(
                        "{} [{}] · {ctx_tag}{think_tag} · {}",
                        m.provider,
                        m.api.as_str(),
                        auth_tag
                    ),
                }
            })
            .collect();

        // 2. 思考等级列表按当前模型实际支持的思考变体裁剪
        let allowed_thinking = current_model.effective_thinking_levels();
        let effective_thinking = current_model.clamp_thinking(current_thinking);
        let thought_choices: Vec<ConfigChoice> = allowed_thinking
            .into_iter()
            .map(|lvl| ConfigChoice {
                value: lvl.as_str().into(),
                name: lvl.display_name().into(),
                description: match lvl.budget_tokens() {
                    Some(b) => format!("推理深度 {} (budget ~{b})", lvl.as_str()),
                    None => "关闭显式推理思考".into(),
                },
            })
            .collect();

        let mode_choices = vec![
            ConfigChoice {
                value: "default".into(),
                name: "Default".into(),
                description: "只读自动放行，编辑与命令执行前请求审批".into(),
            },
            ConfigChoice {
                value: "accept-edits".into(),
                name: "Accept Edits".into(),
                description: "自动放行文件读写与编辑，命令执行前请求审批".into(),
            },
            ConfigChoice {
                value: "yolo".into(),
                name: "YOLO".into(),
                description: "全自动免审批模式，直接放行所有文件修改与命令执行".into(),
            },
            ConfigChoice {
                value: "plan".into(),
                name: "Plan".into(),
                description: "只读分析模式，禁止修改文件或执行写入命令".into(),
            },
        ];

        let current_ctx_limit = current_model.context_limit.filter(|&v| v > 0);
        let cap = current_model.context_window;
        let cap_label = format_context_tokens(cap);
        let mut context_choices: Vec<ConfigChoice> = CONTEXT_PRESETS
            .iter()
            .map(|&preset| {
                let eff = effective_context_tokens(Some(preset), cap);
                let sweet_tag = if matches!(preset, 300_000 | 400_000) && cap > preset {
                    " · 甜点推荐"
                } else {
                    ""
                };
                let desc = if cap > 0 && preset > cap {
                    format!("模型最大 {cap_label}，实际按 {cap_label} 生效")
                } else {
                    format!(
                        "生效上下文 {} · 模型容量 {cap_label}{sweet_tag}",
                        format_context_tokens(eff)
                    )
                };
                ConfigChoice {
                    value: preset.to_string(),
                    name: format_context_tokens(preset),
                    description: desc,
                }
            })
            .collect();
        if let Some(custom) = current_ctx_limit
            && !CONTEXT_PRESETS.contains(&custom)
        {
            let eff = effective_context_tokens(Some(custom), cap);
            context_choices.push(ConfigChoice {
                value: custom.to_string(),
                name: format!("{} (自定义)", format_context_tokens(custom)),
                description: format!(
                    "生效上下文 {} · 模型容量 {cap_label}",
                    format_context_tokens(eff)
                ),
            });
        }
        context_choices.push(ConfigChoice {
            value: "max".into(),
            name: format!("最大 ({cap_label})"),
            description: format!("使用模型原始最大容量 {cap_label}，不设覆盖上限"),
        });

        vec![
            ConfigOption {
                id: "model".into(),
                name: "Model".into(),
                category: "model".into(),
                current_value: current_model.full_key(),
                options: model_choices,
            },
            ConfigOption {
                id: "thought_level".into(),
                name: "Thinking".into(),
                category: "thought_level".into(),
                current_value: effective_thinking.as_str().into(),
                options: thought_choices,
            },
            ConfigOption {
                id: "context_limit".into(),
                name: "Context".into(),
                category: "context_limit".into(),
                current_value: current_ctx_limit
                    .map(|v| v.to_string())
                    .unwrap_or_else(|| "max".into()),
                options: context_choices,
            },
            ConfigOption {
                id: "mode".into(),
                name: "Mode".into(),
                category: "mode".into(),
                current_value: current_mode.to_string(),
                options: mode_choices,
            },
        ]
    }
}

/// 解析 `provider/model:thinking` 形式简写参数。
///
/// 参数:
/// - `provider_arg`: 显式 `--provider` 参数
/// - `model_arg`: 显式 `--model` 参数
///
/// 返回:
/// - `(供应商, 模型名, 思考等级)` 三元组
pub fn parse_model_shorthand(
    provider_arg: Option<&str>,
    model_arg: Option<&str>,
) -> (Option<String>, Option<String>, Option<ThinkingLevel>) {
    let mut provider = provider_arg
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from);
    let Some(raw_model) = model_arg.map(str::trim).filter(|s| !s.is_empty()) else {
        return (provider, None, None);
    };

    // 1. 若末尾携带 `:thinking` 后缀且为合法思考等级，拆离出来
    let (without_think, thinking) = match raw_model.rsplit_once(':') {
        Some((left, right)) if ThinkingLevel::parse(right).is_some() => {
            (left, ThinkingLevel::parse(right))
        }
        _ => (raw_model, None),
    };

    // 2. 若包含 `provider/model` 前缀，拆离供应商名
    let model_id = match without_think.split_once('/') {
        Some((p, m)) if !p.is_empty() && !m.is_empty() => {
            if provider.is_none() {
                provider = Some(p.to_string());
            }
            m.to_string()
        }
        _ => without_think.to_string(),
    };
    (provider, Some(model_id), thinking)
}

fn merge_custom_providers(
    catalog: &mut Vec<ModelSpec>,
    providers: HashMap<String, ProviderFileEntry>,
    root_cache_retention: Option<CacheRetention>,
) {
    let mut names: Vec<String> = providers.keys().cloned().collect();
    names.sort();
    for prov_name in names {
        let Some(entry) = providers.get(&prov_name) else {
            continue;
        };
        let default_api = entry.api.unwrap_or(WireApi::OpenAiCompletions);
        let default_base = entry
            .base_url
            .clone()
            .unwrap_or_else(|| default_base_url_for(&prov_name, default_api));
        let resolved_headers: HashMap<String, String> = entry
            .headers
            .iter()
            .map(|(k, v)| (k.clone(), expand_env_scalar(v)))
            .collect();

        // 若自定义配置未列出新模型但覆写了内置供应商地址或凭据，则同步更新已有条目
        if entry.models.is_empty() {
            for existing in catalog.iter_mut() {
                if existing.provider.eq_ignore_ascii_case(&prov_name) {
                    if let Some(url) = &entry.base_url {
                        existing.base_url = url.clone();
                    }
                    if let Some(key) = &entry.api_key {
                        existing.api_key_literal = Some(key.clone());
                    }
                    for (hk, hv) in &resolved_headers {
                        existing.headers.insert(hk.clone(), hv.clone());
                    }
                    if let Some(ret) = entry.cache_retention {
                        existing.cache_retention = ret;
                    }
                }
            }
            continue;
        }

        for m in &entry.models {
            let supports_images = m.input.is_empty()
                || m.input.iter().any(|k| k.eq_ignore_ascii_case("image"));
            let spec = ModelSpec {
                id: m.id.clone(),
                name: m.name.clone().unwrap_or_else(|| m.id.clone()),
                provider: prov_name.clone(),
                api: m.api.unwrap_or(default_api),
                base_url: m
                    .base_url
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from)
                    .unwrap_or_else(|| default_base.clone()),
                api_key_env: default_env_for_provider(&prov_name),
                api_key_literal: entry.api_key.clone(),
                headers: resolved_headers.clone(),
                reasoning: m.reasoning || !m.thinking_levels.is_empty(),
                thinking_levels: m.thinking_levels.clone(),
                supports_images,
                context_window: m.context_window.unwrap_or(128_000),
                context_limit: m.context_limit.filter(|&v| v > 0),
                max_tokens: m.max_tokens.unwrap_or(8_192),
                cost: m.cost,
                cache_retention: m
                    .cache_retention
                    .or(entry.cache_retention)
                    .or(root_cache_retention)
                    .unwrap_or(CacheRetention::Short),
            };
            if let Some(slot) = catalog.iter_mut().find(|c| {
                c.provider.eq_ignore_ascii_case(&spec.provider)
                    && c.id.eq_ignore_ascii_case(&spec.id)
            }) {
                *slot = spec;
            } else {
                catalog.push(spec);
            }
        }
    }
}

fn apply_root_context_limits(catalog: &mut [ModelSpec], limits: &HashMap<String, u64>) {
    for (key, &limit) in limits {
        if limit == 0 {
            continue;
        }
        if let Some(model) = catalog
            .iter_mut()
            .find(|m| m.full_key().eq_ignore_ascii_case(key))
            && model.context_limit.is_none()
        {
            model.context_limit = Some(limit);
        }
    }
}

fn resolve_initial_model(
    models: &[ModelSpec],
    provider: Option<&str>,
    model: Option<&str>,
) -> String {
    if let (Some(p), Some(m)) = (provider, model)
        && let Some(found) = models
            .iter()
            .find(|x| x.provider.eq_ignore_ascii_case(p) && x.id.eq_ignore_ascii_case(m))
    {
        return found.full_key();
    }
    if let Some(m) = model
        && let Some(found) = models
            .iter()
            .find(|x| x.full_key().eq_ignore_ascii_case(m) || x.id.eq_ignore_ascii_case(m))
    {
        return found.full_key();
    }
    if let Some(p) = provider
        && let Some(found) = models.iter().find(|x| x.provider.eq_ignore_ascii_case(p))
    {
        return found.full_key();
    }
    // 优先选中本机已配置 API Key 的首个模型，实现开箱即用
    if let Some(authed) = models.iter().find(|x| x.resolve_api_key().is_some()) {
        return authed.full_key();
    }
    models
        .first()
        .map(ModelSpec::full_key)
        .unwrap_or_else(|| "anthropic/claude-sonnet-4-6".into())
}

fn merge_winc_bridge(
    catalog: &mut Vec<ModelSpec>,
    bridge: &super::WincAiBridge,
) -> Option<String> {
    let api_key = bridge
        .api_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_string();
    let model_id = bridge
        .model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("gpt-4o")
        .to_string();
    let api = match bridge.protocol.as_deref().map(str::trim) {
        Some("responses" | "openai-responses") => WireApi::OpenAiResponses,
        Some("messages" | "anthropic" | "anthropic-messages") => WireApi::AnthropicMessages,
        Some("interactions" | "gemini" | "google-generative-ai") => WireApi::GoogleGenerativeAi,
        _ => WireApi::OpenAiCompletions,
    };
    let base_url = bridge
        .base_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .unwrap_or_else(|| default_base_url_for("winc", api));
    let spec = ModelSpec {
        id: model_id.clone(),
        name: format!("{model_id} (Winc Settings)"),
        provider: "winc".into(),
        api,
        base_url,
        api_key_env: None,
        api_key_literal: Some(api_key),
        headers: bridge.headers.clone(),
        reasoning: true,
        thinking_levels: vec![
            ThinkingLevel::Off,
            ThinkingLevel::Low,
            ThinkingLevel::Medium,
            ThinkingLevel::High,
        ],
        supports_images: true,
        context_window: 200_000,
        context_limit: None,
        max_tokens: 16_384,
        cost: super::ai::ModelCost::default(),
        cache_retention: CacheRetention::Short,
    };
    let full = spec.full_key();
    if let Some(slot) = catalog
        .iter_mut()
        .find(|c| c.provider == "winc" && c.id.eq_ignore_ascii_case(&spec.id))
    {
        *slot = spec;
    } else {
        catalog.push(spec);
    }
    Some(full)
}

fn expand_env_scalar(raw: &str) -> String {
    if let Some(var) = raw.trim().strip_prefix('$')
        && let Ok(val) = std::env::var(var)
    {
        return val;
    }
    raw.to_string()
}

fn default_env_for_provider(provider: &str) -> Option<String> {
    match provider.to_ascii_lowercase().as_str() {
        "anthropic" => Some("ANTHROPIC_API_KEY".into()),
        "openai" => Some("OPENAI_API_KEY".into()),
        "google" | "gemini" => Some("GEMINI_API_KEY".into()),
        "deepseek" => Some("DEEPSEEK_API_KEY".into()),
        "openrouter" => Some("OPENROUTER_API_KEY".into()),
        _ => None,
    }
}
