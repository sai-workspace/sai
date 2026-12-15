//! 【供应商接入】【/connect 状态模型与模糊匹配】独立定义 `/connect` 向导的事件、
//! 分组行模型、动态槽位表单、探测结果摘要与大小写无关模糊打分逻辑。

use std::time::Instant;

use crate::i18n::{UiLang, t};
use crate::kernel::ai::WireApi;
use crate::kernel::discovery::match_score::derive_provider_id_from_url;
use crate::kernel::discovery::{
    CatalogProviderEntry, DetectedLocalService, DiscoveredModel, DiscoveredProviderResult,
    ProbeFailure, ProtocolChoice, SingleModelProbeResult, normalize_base_url,
    suggest_unique_provider_id,
};

use super::catalog_overlay::CatalogOverlayState;

/// `/connect` 后台异步探测任务回传给主事件循环的消息。
#[derive(Debug)]
pub enum ConnectEvent {
    /// 【模型选择】【刷新结果】仅携带连接摘要和模型，不传递认证信息
    ModelsRefreshed {
        key: String,
        models: Option<Vec<DiscoveredModel>>,
    },
    /// 本机推理服务（Ollama / LM Studio / vLLM / llama.cpp）探测完成
    LocalDetected {
        services: Vec<DetectedLocalService>,
    },
    /// `models.dev` 完整供应商目录拉取完成
    CatalogLoaded {
        entries: Vec<CatalogProviderEntry>,
    },
    /// 供应商 `/models` 拉取与公开目录元数据补全完成
    Fetched {
        request_id: u64,
        result: Result<DiscoveredProviderResult, ProbeFailure>,
    },
    /// 无 `/models` 时按单个模型 ID 发起轻量连通性验证完成
    SingleProbed {
        request_id: u64,
        result: Result<SingleModelProbeResult, ProbeFailure>,
    },
    /// 「仍然保存」或手工单模型 ID 的公开目录元信息补全完成
    ManualEnriched {
        request_id: u64,
        provider_id: String,
        base_url: String,
        api: WireApi,
        model: DiscoveredModel,
        saved_anyway: bool,
    },
}

/// 第 1 步供应商分组标题。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectSection {
    /// 已保存在 `models.json` 中的供应商
    Configured,
    /// 内置精选常用供应商（含国内外分列）
    Featured,
    /// 本机正在运行的推理服务
    Local,
    /// 更多目录与自定义入口
    Other,
}

impl ConnectSection {
    /// 返回按界面语言本地化的分组标题。
    pub const fn label(self, lang: UiLang) -> &'static str {
        match self {
            Self::Configured => t(lang, "已配置", "Configured"),
            Self::Featured => t(lang, "常用供应商", "Featured Providers"),
            Self::Local => t(lang, "本机服务", "Local Services"),
            Self::Other => t(lang, "其他", "Other"),
        }
    }
}

/// 第 1 步中的单家供应商条目（覆盖已配置、精选模板与本机探测服务）。
#[derive(Debug, Clone)]
pub struct ConnectPreset {
    pub label: String,
    pub provider_id: String,
    pub base_url: String,
    pub protocol: ProtocolChoice,
    pub api_key: String,
    pub detected_env: Option<String>,
    pub is_existing: bool,
    pub is_local: bool,
    pub is_active_provider: bool,
}

/// 第 1 步列表中的单个渲染行（含不可停靠的分组标题与快捷入口）。
#[derive(Debug, Clone)]
pub enum ConnectRow {
    Section(ConnectSection),
    Provider(ConnectPreset),
    /// 「更多供应商…」：展开可搜索的完整目录浮层
    MoreCatalog,
    /// 「自定义中转站 / OpenAI 兼容…」：进入完整自定义表单
    Custom,
}

impl ConnectRow {
    /// 【供应商接入】【恢复焦点】比较更新前后的行，返回是否为同一供应商或入口。
    pub(super) fn same_entry(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Provider(a), Self::Provider(b)) => a.provider_id == b.provider_id,
            (Self::Custom, Self::Custom) | (Self::MoreCatalog, Self::MoreCatalog) => true,
            _ => false,
        }
    }

    /// 判断光标是否可停靠在该行（分组标题不可选）。
    pub const fn selectable(&self) -> bool {
        !matches!(self, Self::Section(_))
    }
}

/// 第 2 步表单中可聚焦的逻辑槽位（借鉴 `miyu` `Form::slots()` 动态排布）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormSlot {
    ProviderId,
    Protocol,
    BaseUrl,
    ApiKey,
    ToggleAdvanced,
    ModelId,
    ActionTest,
    ActionSaveAnyway,
}

/// 第 2 步连接参数表单完整状态。
#[derive(Debug, Clone)]
pub struct EditFormState {
    pub provider_name: String,
    pub is_existing: bool,
    pub is_preset: bool,
    pub concise: bool,
    pub is_local: bool,
    pub detected_env: Option<String>,
    pub existing_ids: Vec<String>,
    pub provider_id: String,
    pub protocol: ProtocolChoice,
    pub base_url: String,
    pub api_key: String,
    pub show_key: bool,
    pub needs_model: bool,
    pub model_id: String,
    pub probe_failed: bool,
    pub warning: Option<String>,
    pub error: Option<String>,
    pub focus: FormSlot,
}

impl EditFormState {
    /// 按当前简洁/完整模式与失败恢复态动态生成表单可见槽位列表。
    pub fn slots(&self) -> Vec<FormSlot> {
        let mut out = Vec::with_capacity(8);
        if self.concise {
            if !self.is_local {
                out.push(FormSlot::ApiKey);
            }
            out.push(FormSlot::ToggleAdvanced);
        } else {
            out.push(FormSlot::ProviderId);
            out.push(FormSlot::Protocol);
            out.push(FormSlot::BaseUrl);
            out.push(FormSlot::ApiKey);
            if self.is_preset || self.is_existing {
                out.push(FormSlot::ToggleAdvanced);
            }
        }
        if self.needs_model {
            out.push(FormSlot::ModelId);
        }
        out.push(FormSlot::ActionTest);
        if self.probe_failed {
            out.push(FormSlot::ActionSaveAnyway);
        }
        out
    }

    /// 保证当前焦点始终落在合法可见槽位内。
    pub fn clamp_focus(&mut self) {
        let slots = self.slots();
        if !slots.contains(&self.focus) {
            self.focus = slots.first().copied().unwrap_or(FormSlot::ActionTest);
        }
    }

    /// 当自定义新增供应商未手填 ID 时，按 Base URL 实时推导且避开重名的建议 ID。
    pub fn auto_id(&self) -> Option<String> {
        let norm = normalize_base_url(&self.base_url);
        if !norm.starts_with("http://") && !norm.starts_with("https://") {
            return None;
        }
        if self.is_existing {
            return Some(derive_provider_id_from_url(&norm));
        }
        Some(suggest_unique_provider_id(&norm, &self.existing_ids))
    }

    /// 构造新建自定义供应商的默认完整表单（焦点直达 Base URL）。
    pub fn new_custom(existing_ids: Vec<String>, lang: UiLang) -> Self {
        Self {
            provider_name: t(lang, "自定义供应商", "Custom Provider").into(),
            is_existing: false,
            is_preset: false,
            concise: false,
            is_local: false,
            detected_env: None,
            existing_ids,
            provider_id: String::new(),
            protocol: ProtocolChoice::Auto,
            base_url: String::new(),
            api_key: String::new(),
            show_key: false,
            needs_model: false,
            model_id: String::new(),
            probe_failed: false,
            warning: None,
            error: None,
            focus: FormSlot::BaseUrl,
        }
    }

    /// 由第 1 步选中的供应商条目构造预填充表单。
    pub fn from_preset(preset: ConnectPreset, existing_ids: Vec<String>) -> Self {
        let prefill_key = if !preset.api_key.is_empty() {
            preset.api_key.clone()
        } else if let Some(env) = &preset.detected_env {
            format!("${env}")
        } else {
            String::new()
        };
        let initial_focus = if preset.is_local || preset.detected_env.is_some() {
            FormSlot::ActionTest
        } else {
            FormSlot::ApiKey
        };
        Self {
            provider_name: preset.label,
            is_existing: preset.is_existing,
            is_preset: !preset.is_existing,
            concise: true,
            is_local: preset.is_local,
            detected_env: preset.detected_env,
            existing_ids,
            provider_id: preset.provider_id,
            protocol: preset.protocol,
            base_url: preset.base_url,
            api_key: prefill_key,
            show_key: false,
            needs_model: false,
            model_id: String::new(),
            probe_failed: false,
            warning: None,
            error: None,
            focus: initial_focus,
        }
    }
}

/// 模型确认页的连接校验来源，用于区分已验证与跳过探测的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProbeSuccessKind {
    /// 以缓存打开的列表，记录本次请求及用户调整的参数，失败后继续使用缓存
    Cached {
        request_id: Option<u64>,
        context_edits: std::collections::HashSet<String>,
        thinking_edits: std::collections::HashSet<String>,
    },
    /// 通过 `/models` 成功拉取模型列表
    Listed { total: usize },
    /// 通过单模型探测请求连通成功（附往返耗时）
    SingleRequest { latency_ms: u64 },
    /// 跳过在线探测直接「仍然保存」进入确认
    SavedAnyway,
}

/// `/connect` 向导当前所处阶段。
#[derive(Debug, Clone)]
pub enum ConnectStep {
    /// 第 1 步：分组浏览已配置、常用模板、本机服务，支持 `/` 筛选、`r` 快测、`d` 删除确认
    ChoosePreset {
        rows: Vec<ConnectRow>,
        selected: usize,
        filter: String,
        filtering: bool,
        local_probing: bool,
        confirm_delete: Option<String>,
    },
    /// 第 1.5 步：「更多供应商…」全目录模糊搜索浮层
    CatalogOverlay(CatalogOverlayState),
    /// 第 2 步：仅新增自定义供应商默认展开高级字段，失败后显示恢复操作
    EditForm(Box<EditFormState>),
    /// 第 2.5 步：后台异步探测或目录补全进度态（完整保留表单，取消或失败零丢失）
    Fetching {
        request_id: u64,
        form: Box<EditFormState>,
        started_at: Instant,
        status_text: String,
    },
    /// 第 3 步：模型多选预览表（支持模糊搜索、上下文/思考微调与默认模型固定）
    SelectModels {
        origin_form: Option<Box<EditFormState>>,
        provider_id: String,
        base_url: String,
        api: WireApi,
        api_key: String,
        models: Vec<DiscoveredModel>,
        default_model_id: Option<String>,
        selected_row: usize,
        filter: String,
        filtering: bool,
        probe_kind: ProbeSuccessKind,
    },
}

/// 挂载在 `App` 上的 `/connect` 模态向导状态。
#[derive(Debug, Clone)]
pub struct ConnectModalState {
    pub step: ConnectStep,
    pub next_request_id: u64,
    pub local_services: Vec<DetectedLocalService>,
    pub catalog_cache: Option<Vec<CatalogProviderEntry>>,
}

impl ConnectModalState {
    /// 返回第 1 步过滤后的可见行下标列表（空筛选返回全部行，非空筛选跳过无命中分组）。
    pub fn filtered_preset_row_indices(&self) -> Vec<usize> {
        let ConnectStep::ChoosePreset { rows, filter, .. } = &self.step else {
            return Vec::new();
        };
        let q = filter.trim();
        if q.is_empty() {
            return (0..rows.len()).collect();
        }
        let mut out = Vec::new();
        for (idx, row) in rows.iter().enumerate() {
            let matched = match row {
                ConnectRow::Section(_) => false,
                ConnectRow::Provider(p) => {
                    fuzzy_match_score(q, &p.label).is_some()
                        || fuzzy_match_score(q, &p.provider_id).is_some()
                        || fuzzy_match_score(q, &p.base_url).is_some()
                }
                ConnectRow::MoreCatalog => {
                    fuzzy_match_score(q, "more").is_some() || fuzzy_match_score(q, "更多").is_some()
                }
                ConnectRow::Custom => {
                    fuzzy_match_score(q, "custom").is_some()
                        || fuzzy_match_score(q, "自定义").is_some()
                }
            };
            if matched {
                out.push(idx);
            }
        }
        out
    }

    /// 返回第 3 步按模糊相关性排序后的模型原始下标列表。
    pub fn filtered_model_indices(&self) -> Vec<usize> {
        let ConnectStep::SelectModels { models, filter, .. } = &self.step else {
            return Vec::new();
        };
        let q = filter.trim();
        if q.is_empty() {
            return (0..models.len()).collect();
        }
        let mut scored: Vec<(usize, usize)> = models
            .iter()
            .enumerate()
            .filter_map(|(idx, m)| {
                let best = fuzzy_match_score(q, &m.id)
                    .into_iter()
                    .chain(fuzzy_match_score(q, &m.name))
                    .max()?;
                Some((best, idx))
            })
            .collect();
        scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        scored.into_iter().map(|(_, idx)| idx).collect()
    }
}

/// 轻量大小写无关模糊打分（精确 > 前缀 > 子串 > 有序子序列），用于供应商与模型实时检索。
pub fn fuzzy_match_score(query: &str, candidate: &str) -> Option<usize> {
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() {
        return Some(1);
    }
    let c = candidate.to_ascii_lowercase();
    if c == q {
        return Some(400);
    }
    if c.starts_with(&q) {
        return Some(300);
    }
    if let Some(pos) = c.find(&q) {
        return Some(220usize.saturating_sub(pos.min(60)));
    }
    let mut qi = q.chars().peekable();
    let mut span_start = None;
    for (idx, ch) in c.chars().enumerate() {
        if qi.peek() == Some(&ch) {
            if span_start.is_none() {
                span_start = Some(idx);
            }
            qi.next();
            if qi.peek().is_none() {
                let span = idx.saturating_sub(span_start.unwrap_or(0)) + 1;
                let tightness = 80usize.saturating_sub(span.saturating_sub(q.len()).min(80));
                return Some(100 + tightness);
            }
        }
    }
    None
}
