//! 【供应商接入】【/connect 三步交互向导状态与事件】定义供应商接入向导的数据模型、
//! 快捷预设构造、命令入口以及后台异步模型探测结果回流处理。

mod actions;
mod input;

use std::time::Instant;

use tokio::sync::mpsc;

use crate::kernel::ai::WireApi;
use crate::kernel::config_store::list_configured_providers;
use crate::kernel::discovery::match_score::derive_provider_id_from_url;
use crate::kernel::discovery::{
    DiscoveredModel, DiscoveredProviderResult, ProtocolChoice, normalize_base_url,
};

use super::App;

/// `/connect` 后台异步探测任务回传给主事件循环的消息。
#[derive(Debug)]
pub enum ConnectEvent {
    /// 供应商模型列表与公开目录元数据拉取完成
    Fetched {
        request_id: u64,
        result: Result<DiscoveredProviderResult, String>,
    },
    /// 手工输入单模型 ID 后的公开目录元信息补全完成
    ManualEnriched {
        request_id: u64,
        provider_id: String,
        base_url: String,
        api: WireApi,
        model: DiscoveredModel,
    },
}

/// `/connect` 第一步的快速预设或已有配置条目。
#[derive(Debug, Clone)]
pub struct ConnectPreset {
    pub label: String,
    pub detail: String,
    pub badge: String,
    pub provider_id: String,
    pub base_url: String,
    pub protocol: ProtocolChoice,
    pub api_key: String,
    pub is_existing: bool,
}

/// `/connect` 向导当前所处阶段。
#[derive(Debug, Clone)]
pub enum ConnectStep {
    /// 第 1 步：选择供应商预设或编辑已有供应商
    ChoosePreset {
        presets: Vec<ConnectPreset>,
        selected: usize,
    },
    /// 第 2 步：填写供应商 ID、协议、Base URL 与 API Key（或出错后手工输入模型 ID）
    EditForm {
        focused: usize,
        provider_id: String,
        protocol: ProtocolChoice,
        base_url: String,
        api_key: String,
        show_key: bool,
        error: Option<String>,
        manual_mode: bool,
        manual_model_id: String,
    },
    /// 第 2.5 步：后台异步拉取模型列表并补全上下文/思考变体/图片/费用元数据
    Fetching {
        request_id: u64,
        provider_id: String,
        protocol: ProtocolChoice,
        base_url: String,
        api_key: String,
        started_at: Instant,
        status_text: String,
    },
    /// 第 3 步：预览自动补全后的模型清单、勾选启用模型并支持快捷微调上下文/思考变体
    SelectModels {
        provider_id: String,
        base_url: String,
        api: WireApi,
        api_key: String,
        models: Vec<DiscoveredModel>,
        selected_row: usize,
        filter: String,
        filtering: bool,
        catalog_enriched_count: usize,
    },
}

/// 挂载在 `App` 上的 `/connect` 模态向导状态。
#[derive(Debug, Clone)]
pub struct ConnectModalState {
    pub step: ConnectStep,
    pub next_request_id: u64,
}

impl ConnectModalState {
    /// 返回过滤后的模型索引列表（仅在 `SelectModels` 阶段有效）。
    ///
    /// 返回:
    /// - 命中当前筛选关键字的模型原始下标数组
    pub fn filtered_model_indices(&self) -> Vec<usize> {
        let ConnectStep::SelectModels { models, filter, .. } = &self.step else {
            return Vec::new();
        };
        let q = filter.trim().to_ascii_lowercase();
        models
            .iter()
            .enumerate()
            .filter(|(_, m)| {
                q.is_empty()
                    || m.id.to_ascii_lowercase().contains(&q)
                    || m.name.to_ascii_lowercase().contains(&q)
            })
            .map(|(idx, _)| idx)
            .collect()
    }
}

/// 构造内置快捷预设与 `models.json` 已保存供应商合并列表。
///
/// 参数:
/// - `lang`: 当前界面语言
///
/// 返回:
/// - 用于第 1 步列表展示的预设与已有配置集合
pub fn build_connect_presets(lang: crate::i18n::UiLang) -> Vec<ConnectPreset> {
    let en = crate::i18n::is_en(lang);
    let mut list = vec![
        ConnectPreset {
            label: if en {
                "Custom OpenAI-Compatible / Proxy".into()
            } else {
                "自定义 OpenAI 兼容 / 中转站".into()
            },
            detail: if en {
                "Enter any Base URL & API Key to auto-fetch and enrich model metadata".into()
            } else {
                "填入任意 Base URL 与 API Key，自动拉取并补全模型元信息".into()
            },
            badge: if en { "Recommended".into() } else { "推荐".into() },
            provider_id: String::new(),
            base_url: String::new(),
            protocol: ProtocolChoice::Auto,
            api_key: String::new(),
            is_existing: false,
        },
        ConnectPreset {
            label: if en { "OpenAI Official".into() } else { "OpenAI 官方".into() },
            detail: if en {
                "https://api.openai.com/v1 · Responses API".into()
            } else {
                "https://api.openai.com/v1 · Responses 协议".into()
            },
            badge: if en { "Official".into() } else { "官方".into() },
            provider_id: "openai".into(),
            base_url: "https://api.openai.com/v1".into(),
            protocol: ProtocolChoice::OpenAiResponses,
            api_key: String::new(),
            is_existing: false,
        },
        ConnectPreset {
            label: "Anthropic Claude".into(),
            detail: if en {
                "https://api.anthropic.com · Messages API (thinking & caching)".into()
            } else {
                "https://api.anthropic.com · Messages 协议（含思考与缓存）".into()
            },
            badge: if en { "Official".into() } else { "官方".into() },
            provider_id: "anthropic".into(),
            base_url: "https://api.anthropic.com".into(),
            protocol: ProtocolChoice::AnthropicMessages,
            api_key: String::new(),
            is_existing: false,
        },
        ConnectPreset {
            label: "Google Gemini".into(),
            detail: if en {
                "https://generativelanguage.googleapis.com · Gemini Native API".into()
            } else {
                "https://generativelanguage.googleapis.com · Gemini 原生协议".into()
            },
            badge: if en { "Official".into() } else { "官方".into() },
            provider_id: "google".into(),
            base_url: "https://generativelanguage.googleapis.com".into(),
            protocol: ProtocolChoice::GoogleGenerativeAi,
            api_key: String::new(),
            is_existing: false,
        },
        ConnectPreset {
            label: "DeepSeek".into(),
            detail: "https://api.deepseek.com/v1 · Chat Completions".into(),
            badge: if en { "Official".into() } else { "官方".into() },
            provider_id: "deepseek".into(),
            base_url: "https://api.deepseek.com/v1".into(),
            protocol: ProtocolChoice::OpenAiCompletions,
            api_key: String::new(),
            is_existing: false,
        },
        ConnectPreset {
            label: "OpenRouter".into(),
            detail: if en {
                "https://openrouter.ai/api/v1 · Multi-model router & reasoning tiers".into()
            } else {
                "https://openrouter.ai/api/v1 · 聚合多模型与思考档位".into()
            },
            badge: if en { "Router".into() } else { "聚合".into() },
            provider_id: "openrouter".into(),
            base_url: "https://openrouter.ai/api/v1".into(),
            protocol: ProtocolChoice::OpenAiCompletions,
            api_key: String::new(),
            is_existing: false,
        },
        ConnectPreset {
            label: "OpenCode Go".into(),
            detail: if en {
                "https://opencode.ai/zen/go/v1 · Multi-protocol auto routing".into()
            } else {
                "https://opencode.ai/zen/go/v1 · 多协议自动路由（每会话自动带 x-opencode-session）".into()
            },
            badge: if en { "Plan".into() } else { "订阅".into() },
            provider_id: "opencode-go".into(),
            base_url: "https://opencode.ai/zen/go/v1".into(),
            protocol: ProtocolChoice::Auto,
            api_key: String::new(),
            is_existing: false,
        },
        ConnectPreset {
            label: if en {
                "Local Inference (Ollama / vLLM / llama.cpp)".into()
            } else {
                "本地推理 (Ollama / vLLM / llama.cpp)".into()
            },
            detail: if en {
                "http://127.0.0.1:11434/v1 · No API Key required".into()
            } else {
                "http://127.0.0.1:11434/v1 · 无需 API Key".into()
            },
            badge: if en { "Local".into() } else { "本地".into() },
            provider_id: "local".into(),
            base_url: "http://127.0.0.1:11434/v1".into(),
            protocol: ProtocolChoice::OpenAiCompletions,
            api_key: String::new(),
            is_existing: false,
        },
    ];

    for saved in list_configured_providers(None) {
        let proto = saved
            .api
            .map(ProtocolChoice::from_wire_api)
            .unwrap_or(ProtocolChoice::Auto);
        list.push(ConnectPreset {
            label: if en {
                format!("Edit configured: {}", saved.id)
            } else {
                format!("编辑已接入：{}", saved.id)
            },
            detail: if en {
                format!("{} · {} models", saved.base_url, saved.model_count)
            } else {
                format!("{} · {} 个模型", saved.base_url, saved.model_count)
            },
            badge: if en { "Saved".into() } else { "已配置".into() },
            provider_id: saved.id,
            base_url: saved.base_url,
            protocol: proto,
            api_key: saved.api_key,
            is_existing: true,
        });
    }
    list
}

impl App {
    /// 绑定 `/connect` 异步探测事件通道（由 `main.rs` 注入）。
    ///
    /// 参数:
    /// - `tx`: 异步模型发现任务回传主循环的事件发送端
    pub fn configure_connect_channel(&mut self, tx: mpsc::UnboundedSender<ConnectEvent>) {
        self.connect_tx = Some(tx);
    }

    /// 判断 `/connect` 弹窗是否正在后台拉取模型（用于主循环保持动画帧刷新）。
    ///
    /// 返回:
    /// - 处于 `ConnectStep::Fetching` 时返回 `true`
    pub fn is_connect_fetching(&self) -> bool {
        matches!(
            self.connect_modal.as_ref().map(|m| &m.step),
            Some(ConnectStep::Fetching { .. })
        )
    }

    /// 【供应商接入】【打开 /connect 向导】无参展示预设列表；传入 URL [Key] 时直接进入表单或拉取。
    ///
    /// 参数:
    /// - `arg`: `/connect` 后可选参数（如 `https://api.example.com/v1 sk-xxx`）
    pub fn open_connect_modal(&mut self, arg: &str) {
        self.picker = None;
        self.selection = None;
        self.dragging = false;

        let trimmed = arg.trim();
        if !trimmed.is_empty() {
            let mut parts = trimmed.split_whitespace();
            let raw_url = parts.next().unwrap_or("");
            let raw_key = parts.next().unwrap_or("");
            let url = normalize_base_url(raw_url);
            let prov = derive_provider_id_from_url(&url);
            self.connect_modal = Some(ConnectModalState {
                step: ConnectStep::EditForm {
                    focused: 3,
                    provider_id: prov,
                    protocol: ProtocolChoice::Auto,
                    base_url: url.clone(),
                    api_key: raw_key.to_string(),
                    show_key: false,
                    error: None,
                    manual_mode: false,
                    manual_model_id: String::new(),
                },
                next_request_id: 1,
            });
            if !raw_key.is_empty()
                && (url.starts_with("http://") || url.starts_with("https://"))
            {
                self.trigger_connect_fetch();
            }
            return;
        }

        let presets = build_connect_presets(self.tool_labels);
        self.connect_modal = Some(ConnectModalState {
            step: ConnectStep::ChoosePreset {
                presets,
                selected: 0,
            },
            next_request_id: 1,
        });
    }

    /// 处理后台模型拉取任务返回的 `ConnectEvent`。
    ///
    /// 参数:
    /// - `ev`: 后台拉取或单模型目录补全事件
    pub fn handle_connect_event(&mut self, ev: ConnectEvent) {
        let Some(modal) = &mut self.connect_modal else {
            return;
        };
        match ev {
            ConnectEvent::Fetched { request_id, result } => {
                let ConnectStep::Fetching {
                    request_id: cur_id,
                    provider_id,
                    protocol,
                    base_url,
                    api_key,
                    ..
                } = modal.step.clone()
                else {
                    return;
                };
                if cur_id != request_id {
                    return;
                }
                match result {
                    Ok(found) => {
                        modal.step = ConnectStep::SelectModels {
                            provider_id: found.provider_id,
                            base_url: found.base_url,
                            api: found.api,
                            api_key,
                            models: found.models,
                            selected_row: 0,
                            filter: String::new(),
                            filtering: false,
                            catalog_enriched_count: found.catalog_enriched_count,
                        };
                    }
                    Err(err) => {
                        let suffix = crate::i18n::t(
                            self.tool_labels,
                            "（可修改后重试，或按 Ctrl+M 手工指定模型 ID）",
                            " (edit & retry, or press Ctrl+M to enter a model ID manually)",
                        );
                        modal.step = ConnectStep::EditForm {
                            focused: 2,
                            provider_id,
                            protocol,
                            base_url,
                            api_key,
                            show_key: false,
                            error: Some(format!("{err}{suffix}")),
                            manual_mode: false,
                            manual_model_id: String::new(),
                        };
                    }
                }
            }
            ConnectEvent::ManualEnriched {
                request_id,
                provider_id,
                base_url,
                api,
                model,
            } => {
                let ConnectStep::Fetching {
                    request_id: cur_id,
                    api_key,
                    ..
                } = modal.step.clone()
                else {
                    return;
                };
                if cur_id != request_id {
                    return;
                }
                modal.step = ConnectStep::SelectModels {
                    provider_id,
                    base_url,
                    api,
                    api_key,
                    models: vec![model],
                    selected_row: 0,
                    filter: String::new(),
                    filtering: false,
                    catalog_enriched_count: 1,
                };
            }
        }
    }
}
