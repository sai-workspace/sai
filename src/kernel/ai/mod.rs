//! 【内置内核】【AI 模型层核心定义】统一多协议线格式、思考等级、消息内容块、流式增量与客户端抽象。

pub mod anthropic;
pub mod gemini;
pub mod openai_chat;
pub mod openai_resp;
pub mod retry;
pub mod sse;
pub mod transform;

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::{mpsc, watch};

use crate::acp::TurnUsage;

/// 支持的底层模型线协议类型（少量标准协议驱动大量供应商）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum WireApi {
    /// OpenAI Chat Completions 兼容协议（覆盖 OpenAI / DeepSeek / OpenRouter / 本地推理服务等）
    #[serde(rename = "openai-completions")]
    OpenAiCompletions,
    /// OpenAI Responses 协议（支持推理摘要与原生函数项）
    #[serde(rename = "openai-responses")]
    OpenAiResponses,
    /// Anthropic Messages 协议（支持 extended thinking 与 prompt cache_control）
    #[serde(rename = "anthropic-messages")]
    AnthropicMessages,
    /// Google Gemini streamGenerateContent 协议
    #[serde(rename = "google-generative-ai")]
    GoogleGenerativeAi,
}

impl WireApi {
    /// 返回协议标识文本（用于日志与序列化展示）。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OpenAiCompletions => "openai-completions",
            Self::OpenAiResponses => "openai-responses",
            Self::AnthropicMessages => "anthropic-messages",
            Self::GoogleGenerativeAi => "google-generative-ai",
        }
    }
}

/// 统一的模型思考深度等级（跨供应商自动映射为预算或 effort 参数）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThinkingLevel {
    #[default]
    Off,
    Minimal,
    Low,
    Medium,
    High,
    XHigh,
    Max,
}

impl ThinkingLevel {
    /// 解析字符串形式思考等级（大小写不敏感）。
    ///
    /// 参数:
    /// - `raw`: 原始配置字符串
    ///
    /// 返回:
    /// - 匹配成功返回 `Some(ThinkingLevel)`
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "off" | "none" | "disabled" => Some(Self::Off),
            "minimal" | "min" => Some(Self::Minimal),
            "low" => Some(Self::Low),
            "medium" | "med" => Some(Self::Medium),
            "high" => Some(Self::High),
            "xhigh" | "extra-high" | "extra_high" => Some(Self::XHigh),
            "max" => Some(Self::Max),
            _ => None,
        }
    }

    /// 返回标准小写枚举标识。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Minimal => "minimal",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::XHigh => "xhigh",
            Self::Max => "max",
        }
    }

    /// 返回面向 TUI 选择器的简洁名称。
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::Minimal => "Minimal",
            Self::Low => "Low",
            Self::Medium => "Medium",
            Self::High => "High",
            Self::XHigh => "XHigh",
            Self::Max => "Max",
        }
    }

    /// 映射为 Anthropic/Gemini 等按 Token 预算控制协议的 `budget_tokens`。
    pub const fn budget_tokens(self) -> Option<u32> {
        match self {
            Self::Off => None,
            Self::Minimal => Some(1024),
            Self::Low => Some(2048),
            Self::Medium => Some(8192),
            Self::High => Some(16384),
            Self::XHigh => Some(24576),
            Self::Max => Some(32768),
        }
    }

    /// 返回思考强度的单调递增序号（用于跨模型就近档位收敛）。
    pub const fn rank(self) -> usize {
        match self {
            Self::Off => 0,
            Self::Minimal => 1,
            Self::Low => 2,
            Self::Medium => 3,
            Self::High => 4,
            Self::XHigh => 5,
            Self::Max => 6,
        }
    }

    /// 映射为 OpenAI 协议的通用 `reasoning_effort` 字符串值（精确模型适配请使用 `ModelSpec::resolve_openai_effort`）。
    pub const fn openai_effort(self) -> Option<&'static str> {
        match self {
            Self::Off => None,
            Self::Minimal => Some("minimal"),
            Self::Low => Some("low"),
            Self::Medium => Some("medium"),
            Self::High => Some("high"),
            Self::XHigh => Some("xhigh"),
            Self::Max => Some("max"),
        }
    }

    /// 返回全部可选思考等级顺序列表。
    pub const fn all() -> &'static [Self] {
        &[
            Self::Off,
            Self::Minimal,
            Self::Low,
            Self::Medium,
            Self::High,
            Self::XHigh,
            Self::Max,
        ]
    }
}

/// 供应商 Prompt Cache 保留策略（摘要压缩等一次性调用使用 `None` 避免污染主缓存）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CacheRetention {
    None,
    #[default]
    Short,
    Long,
}

/// 单百万 Token 定价（单位：美元）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct ModelCost {
    #[serde(default)]
    pub input: f64,
    #[serde(default)]
    pub output: f64,
    #[serde(default, rename = "cacheRead")]
    pub cache_read: f64,
    #[serde(default, rename = "cacheWrite")]
    pub cache_write: f64,
}

/// 单个可调用模型的完整规格描述。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelSpec {
    pub id: String,
    pub name: String,
    pub provider: String,
    pub api: WireApi,
    pub base_url: String,
    pub api_key_env: Option<String>,
    pub api_key_literal: Option<String>,
    #[serde(default)]
    pub headers: HashMap<String, String>,
    #[serde(default)]
    pub reasoning: bool,
    /// 该模型显式支持的思考变体集合（空表示按 `reasoning` 开关走全量或关闭）
    #[serde(default, rename = "thinkingLevels")]
    pub thinking_levels: Vec<ThinkingLevel>,
    #[serde(default = "default_true")]
    pub supports_images: bool,
    #[serde(default = "default_context_window")]
    pub context_window: u64,
    /// 用户配置的生效上下文甜点上限（`None` 表示使用模型原始最大容量 `context_window`）
    #[serde(default, rename = "contextLimit", skip_serializing_if = "Option::is_none")]
    pub context_limit: Option<u64>,
    #[serde(default = "default_max_tokens")]
    pub max_tokens: u32,
    #[serde(default)]
    pub cost: ModelCost,
}

fn default_true() -> bool {
    true
}

fn default_context_window() -> u64 {
    128_000
}

fn default_max_tokens() -> u32 {
    8_192
}

impl ModelSpec {
    /// 返回形如 `provider/id` 的唯一复合键。
    pub fn full_key(&self) -> String {
        format!("{}/{}", self.provider, self.id)
    }

    /// 返回当前生效的上下文窗口上限（用户甜点上限夹紧至模型最大容量；未设时返回模型最大容量）。
    pub fn effective_context_window(&self) -> u64 {
        crate::kernel::context_budget::effective_context_tokens(
            self.context_limit,
            self.context_window,
        )
    }

    /// 按优先级动态解析本模型本次请求使用的 API Key（支持 `$ENV_VAR` 与 `$env:ENV_VAR` 写法）。
    pub fn resolve_api_key(&self) -> Option<String> {
        if let Some(raw) = self
            .api_key_literal
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if let Some(env_name) = raw.strip_prefix('$') {
                let clean = env_name.strip_prefix("env:").unwrap_or(env_name);
                return std::env::var(clean)
                    .ok()
                    .map(|v| v.trim().to_string())
                    .filter(|v| !v.is_empty());
            }
            return Some(raw.to_string());
        }
        if let Some(env_name) = &self.api_key_env {
            return std::env::var(env_name)
                .ok()
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty());
        }
        None
    }

    /// 返回当前模型实际可选的思考变体列表（非思考模型返回 `[Off]`，未枚举变体则开放全档）。
    pub fn effective_thinking_levels(&self) -> Vec<ThinkingLevel> {
        if !self.reasoning && self.thinking_levels.is_empty() {
            return vec![ThinkingLevel::Off];
        }
        if !self.thinking_levels.is_empty() {
            return self.thinking_levels.clone();
        }
        ThinkingLevel::all().to_vec()
    }

    /// 将请求的思考等级收敛至该模型支持的最近有效变体，避免切换模型时发送不被接受的档位。
    pub fn clamp_thinking(&self, requested: ThinkingLevel) -> ThinkingLevel {
        let allowed = self.effective_thinking_levels();
        if allowed.contains(&requested) {
            return requested;
        }
        let req_rank = requested.rank();
        allowed
            .iter()
            .copied()
            .min_by_key(|cand| {
                // 当用户显式要求开启思考且目标模型存在非 Off 档位时，优先收敛到最近非 Off 档位
                let penalize_off = requested != ThinkingLevel::Off && *cand == ThinkingLevel::Off;
                (penalize_off, cand.rank().abs_diff(req_rank))
            })
            .unwrap_or(ThinkingLevel::Off)
    }

    /// 计算 OpenAI Chat Completions / Responses 协议下实际应下发的 `reasoning_effort` 值。
    ///
    /// 参数:
    /// - `requested`: 当前会话请求的思考等级
    ///
    /// 返回:
    /// - 需要写入请求体的 `effort` 字符串，不需要附加时返回 `None`
    pub fn resolve_openai_effort(&self, requested: ThinkingLevel) -> Option<&'static str> {
        if !self.reasoning {
            return None;
        }
        let level = self.clamp_thinking(requested);
        let bare_id = self
            .id
            .rsplit_once('/')
            .map(|(_, b)| b)
            .unwrap_or(&self.id)
            .to_ascii_lowercase();
        let is_legacy_o =
            bare_id.starts_with("o1") || bare_id.starts_with("o3") || bare_id.starts_with("o4");
        let base_lower = self.base_url.to_ascii_lowercase();
        let is_official_openai = base_lower.contains("api.openai.com");
        let is_official_deepseek = base_lower.contains("api.deepseek.com");

        match level {
            ThinkingLevel::Off => {
                // 模型显式声明支持关闭思考时发送 `"none"`，避免服务端回落默认自适应思考
                if !is_legacy_o
                    && !(is_official_deepseek && bare_id.contains("reasoner"))
                    && self.thinking_levels.contains(&ThinkingLevel::Off)
                {
                    Some("none")
                } else {
                    None
                }
            }
            ThinkingLevel::Minimal if is_legacy_o => Some("low"),
            ThinkingLevel::XHigh if is_legacy_o => Some("high"),
            ThinkingLevel::Max if is_legacy_o => Some("high"),
            ThinkingLevel::Max if is_official_openai => Some("xhigh"),
            other => other.openai_effort(),
        }
    }

    /// 返回当前模型与思考等级在对应线协议下实际写入请求体的字段预览（供 `/session` 核验）。
    pub fn thinking_wire_preview(&self, requested: ThinkingLevel) -> String {
        if !self.reasoning {
            return "未附加（模型 reasoning=false）".to_string();
        }
        let level = self.clamp_thinking(requested);
        match self.api {
            WireApi::OpenAiCompletions => match self.resolve_openai_effort(level) {
                Some(effort) => format!("`reasoning_effort=\"{effort}\"`"),
                None => "未附加".to_string(),
            },
            WireApi::OpenAiResponses => match self.resolve_openai_effort(level) {
                Some("none") => "`reasoning={\"effort\":\"none\"}`".to_string(),
                Some(effort) => {
                    format!("`reasoning={{\"effort\":\"{effort}\",\"summary\":\"auto\"}}`")
                }
                None => "未附加".to_string(),
            },
            WireApi::AnthropicMessages => match level.budget_tokens() {
                Some(budget) => {
                    format!("`thinking={{\"type\":\"enabled\",\"budget_tokens\":{budget}}}`")
                }
                None => "未附加".to_string(),
            },
            WireApi::GoogleGenerativeAi => match level.budget_tokens() {
                Some(budget) => format!(
                    "`thinkingConfig={{\"includeThoughts\":true,\"thinkingBudget\":{budget}}}`"
                ),
                None => "未附加".to_string(),
            },
        }
    }
}

/// 统一的多模态与工具调用内容块。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum ContentBlock {
    Text {
        text: String,
    },
    Image {
        #[serde(rename = "mimeType")]
        mime_type: String,
        data: String,
    },
    Thinking {
        thinking: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        signature: Option<String>,
    },
    ToolCall {
        id: String,
        name: String,
        arguments: Value,
    },
}

/// 模型单次响应的停止原因。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopReason {
    #[default]
    Stop,
    Length,
    ToolUse,
    Error,
    Aborted,
}

impl StopReason {
    /// 转换为 ACP 协议使用的 `stopReason` 字符串。
    pub const fn as_acp_str(self) -> &'static str {
        match self {
            Self::Stop | Self::ToolUse => "end_turn",
            Self::Length => "max_tokens",
            Self::Error => "error",
            Self::Aborted => "cancelled",
        }
    }
}

/// 单轮或累计 Token 用量与费用估算。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct LlmUsage {
    #[serde(default)]
    pub input: u64,
    #[serde(default)]
    pub output: u64,
    #[serde(default)]
    pub cache_read: u64,
    #[serde(default)]
    pub cache_write: u64,
    #[serde(default)]
    pub thought: u64,
    #[serde(default)]
    pub total_tokens: u64,
    #[serde(default)]
    pub cost_usd: f64,
}

impl LlmUsage {
    /// 结合模型定价重算本条用量对应的美元费用与总 Token 数。
    ///
    /// 参数:
    /// - `cost`: 模型单价定义
    pub fn finalize_with_cost(&mut self, cost: &ModelCost) {
        if self.total_tokens == 0 {
            self.total_tokens = self
                .input
                .saturating_add(self.output)
                .saturating_add(self.cache_read)
                .saturating_add(self.cache_write);
        }
        let per_m = 1_000_000.0;
        self.cost_usd = (self.input as f64 / per_m) * cost.input
            + (self.output as f64 / per_m) * cost.output
            + (self.cache_read as f64 / per_m) * cost.cache_read
            + (self.cache_write as f64 / per_m) * cost.cache_write;
    }

    /// 累加另一条用量（用于多工具回合汇总整轮统计）。
    pub fn accumulate(&mut self, other: &Self) {
        self.input = self.input.saturating_add(other.input);
        self.output = self.output.saturating_add(other.output);
        self.cache_read = self.cache_read.saturating_add(other.cache_read);
        self.cache_write = self.cache_write.saturating_add(other.cache_write);
        self.thought = self.thought.saturating_add(other.thought);
        self.total_tokens = self.total_tokens.saturating_add(other.total_tokens);
        self.cost_usd += other.cost_usd;
    }

    /// 转换为前端 TUI 展示使用的 `TurnUsage`。
    pub fn to_turn_usage(&self) -> TurnUsage {
        TurnUsage {
            input_tokens: self.input,
            output_tokens: self.output,
            cached_read_tokens: self.cache_read,
            thought_tokens: self.thought,
            total_tokens: self.total_tokens,
        }
    }

    /// 计算用于上下文占比展示的当前上下文 Token 占用。
    pub fn context_tokens(&self) -> u64 {
        self.input
            .saturating_add(self.cache_read)
            .saturating_add(self.cache_write)
            .saturating_add(self.output)
    }
}

/// 助手完整回复消息（含元数据、用量与停止原因）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AssistantMessage {
    pub content: Vec<ContentBlock>,
    pub api: WireApi,
    pub provider: String,
    pub model: String,
    #[serde(default)]
    pub usage: LlmUsage,
    #[serde(default)]
    pub stop_reason: StopReason,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
    pub timestamp: i64,
}

impl AssistantMessage {
    /// 构造统一的失败或中断助手消息。
    pub fn failure(model: &ModelSpec, message: String, aborted: bool) -> Self {
        Self {
            content: Vec::new(),
            api: model.api,
            provider: model.provider.clone(),
            model: model.id.clone(),
            usage: LlmUsage::default(),
            stop_reason: if aborted {
                StopReason::Aborted
            } else {
                StopReason::Error
            },
            error_message: Some(message),
            timestamp: chrono::Utc::now().timestamp_millis(),
        }
    }

    /// 提取消息内所有工具调用块。
    pub fn tool_calls(&self) -> Vec<(String, String, Value)> {
        self.content
            .iter()
            .filter_map(|b| match b {
                ContentBlock::ToolCall {
                    id,
                    name,
                    arguments,
                } => Some((id.clone(), name.clone(), arguments.clone())),
                _ => None,
            })
            .collect()
    }

    /// 合并消息内全部纯文本内容块。
    pub fn joined_text(&self) -> String {
        self.content
            .iter()
            .filter_map(|b| match b {
                ContentBlock::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("")
    }
}

/// 统一会话消息模型（覆盖用户消息、助手回复与工具回传结果）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "role", rename_all = "camelCase")]
pub enum LlmMessage {
    User {
        content: Vec<ContentBlock>,
        timestamp: i64,
    },
    Assistant(AssistantMessage),
    ToolResult {
        #[serde(rename = "toolCallId")]
        tool_call_id: String,
        #[serde(rename = "toolName")]
        tool_name: String,
        content: Vec<ContentBlock>,
        #[serde(rename = "isError")]
        is_error: bool,
        timestamp: i64,
    },
}

/// 暴露给 LLM 的单个工具 JSON Schema 定义。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolSchema {
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

/// 单次 LLM 调用的完整输入上下文。
#[derive(Debug, Clone)]
pub struct LlmContext {
    pub system_prompt: String,
    pub messages: Vec<LlmMessage>,
    pub tools: Vec<ToolSchema>,
}

/// 单次流式调用的运行时选项。
#[derive(Debug, Clone, Default)]
pub struct StreamOptions {
    pub thinking_level: ThinkingLevel,
    pub max_tokens: Option<u32>,
    pub temperature: Option<f32>,
    pub session_id: Option<String>,
    pub cache_retention: CacheRetention,
    pub api_key: Option<String>,
}

/// 流式生成期间向上游推送的实时增量片段。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamDelta {
    /// 正文文本增量
    Text(String),
    /// 思考推理增量
    Thinking(String),
    /// 工具调用刚开始流式产出（供 UI 尽早反馈正在准备调用）
    ToolCallStart { id: String, name: String },
}

/// 异步流式返回 Future 别名（免去引入 `async-trait` 依赖）。
pub type StreamFuture<'a> = Pin<Box<dyn Future<Output = AssistantMessage> + Send + 'a>>;

/// 统一 LLM 流式调用客户端抽象（生产使用 HTTP 实现，单测可无网注入桩实现）。
pub trait LlmClient: Send + Sync {
    /// 发起一次流式补全调用，实时发送增量片段并在结束时返回完整 `AssistantMessage`。
    fn stream<'a>(
        &'a self,
        model: &'a ModelSpec,
        context: &'a LlmContext,
        options: &'a StreamOptions,
        delta_tx: Option<mpsc::UnboundedSender<StreamDelta>>,
        cancel: watch::Receiver<bool>,
    ) -> StreamFuture<'a>;
}

/// 生产环境基于 `reqwest` 连接池的多协议 HTTP 流式客户端。
#[derive(Clone)]
pub struct HttpLlmClient {
    http: reqwest::Client,
    retry: retry::RetryPolicy,
}

impl Default for HttpLlmClient {
    fn default() -> Self {
        Self::new()
    }
}

impl HttpLlmClient {
    /// 创建共享底层 TLS 与连接池的多协议 HTTP 客户端。
    pub fn new() -> Self {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(20))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            http,
            retry: retry::RetryPolicy::default(),
        }
    }
}

impl LlmClient for HttpLlmClient {
    fn stream<'a>(
        &'a self,
        model: &'a ModelSpec,
        context: &'a LlmContext,
        options: &'a StreamOptions,
        delta_tx: Option<mpsc::UnboundedSender<StreamDelta>>,
        cancel: watch::Receiver<bool>,
    ) -> StreamFuture<'a> {
        Box::pin(async move {
            // 1. 解析 API Key，缺失时直接返回清晰可操作错误而不发起无效网络调用
            let api_key = options
                .api_key
                .clone()
                .or_else(|| model.resolve_api_key())
                .unwrap_or_default();
            if api_key.is_empty() && !is_local_base_url(&model.base_url) {
                let hint = model
                    .api_key_env
                    .as_deref()
                    .map(|k| format!("请设置环境变量 {k} 或在 models.json 中配置 apiKey"))
                    .unwrap_or_else(|| "请在 models.json 中为该供应商配置 apiKey".into());
                return AssistantMessage::failure(
                    model,
                    format!("未找到模型 {} 的 API Key：{hint}", model.full_key()),
                    false,
                );
            }

            // 2. 在进入具体线协议前统一做跨供应商消息清洗与孤立工具结果修复
            let sanitized_messages =
                transform::transform_messages(&context.messages, &model.provider, model.api);
            let sanitized_ctx = LlmContext {
                system_prompt: context.system_prompt.clone(),
                messages: sanitized_messages,
                tools: context.tools.clone(),
            };

            // 3. 按模型声明的线协议分发至具体 SSE 实现
            match model.api {
                WireApi::OpenAiCompletions => {
                    openai_chat::stream_openai_chat(
                        &self.http,
                        self.retry,
                        model,
                        &sanitized_ctx,
                        options,
                        &api_key,
                        delta_tx,
                        cancel,
                    )
                    .await
                }
                WireApi::OpenAiResponses => {
                    openai_resp::stream_openai_responses(
                        &self.http,
                        self.retry,
                        model,
                        &sanitized_ctx,
                        options,
                        &api_key,
                        delta_tx,
                        cancel,
                    )
                    .await
                }
                WireApi::AnthropicMessages => {
                    anthropic::stream_anthropic_messages(
                        &self.http,
                        self.retry,
                        model,
                        &sanitized_ctx,
                        options,
                        &api_key,
                        delta_tx,
                        cancel,
                    )
                    .await
                }
                WireApi::GoogleGenerativeAi => {
                    gemini::stream_gemini(
                        &self.http,
                        self.retry,
                        model,
                        &sanitized_ctx,
                        options,
                        &api_key,
                        delta_tx,
                        cancel,
                    )
                    .await
                }
            }
        })
    }
}

/// 判断目标基础地址是否为 OpenCode 托管推理端点（需附带每会话稳定的 `x-opencode-session`）。
pub(crate) fn is_opencode_endpoint(base_url: &str) -> bool {
    let lower = base_url.to_ascii_lowercase();
    lower.contains("://opencode.ai/")
        || lower.ends_with("://opencode.ai")
        || lower.contains(".opencode.ai/")
        || lower.ends_with(".opencode.ai")
}

/// 为底层模型 HTTP 请求统一附加 `User-Agent`、OpenCode 会话亲和头与自定义 Header。
///
/// 参数:
/// - `req`: 已填入鉴权与基础 Content-Type 的请求构造器
/// - `model`: 目标模型规格（含 `base_url` 与自定义 `headers`）
/// - `options`: 本次调用流式选项（含会话级 `session_id`）
///
/// 返回:
/// - 附加通用与自定义请求头后的 `RequestBuilder`
pub(crate) fn apply_common_headers(
    mut req: reqwest::RequestBuilder,
    model: &ModelSpec,
    options: &StreamOptions,
) -> reqwest::RequestBuilder {
    let has_custom_ua = model
        .headers
        .keys()
        .any(|k| k.eq_ignore_ascii_case("user-agent"));
    if !has_custom_ua {
        req = req.header("user-agent", concat!("sai/", env!("CARGO_PKG_VERSION")));
    }
    let has_custom_oc_session = model
        .headers
        .keys()
        .any(|k| k.eq_ignore_ascii_case("x-opencode-session"));
    if is_opencode_endpoint(&model.base_url) && !has_custom_oc_session {
        let sid = options
            .session_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("sai-ephemeral");
        req = req.header("x-opencode-session", sid);
    }
    for (k, v) in &model.headers {
        req = req.header(k.as_str(), v.as_str());
    }
    req
}

/// 判断是否为本机回环推理地址（如 Ollama / vLLM / llama.cpp，允许无 API Key 访问）。
fn is_local_base_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    lower.contains("127.0.0.1") || lower.contains("localhost") || lower.contains("[::1]")
}
