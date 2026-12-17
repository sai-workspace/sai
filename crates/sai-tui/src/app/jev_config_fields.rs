//! 【知识与能力管理】【Jev 配置字段元数据与校验规则】定义 `agent.json -> jev` 全部 15 个可配置字段的
//! 分组、中文名称、JSON 键路径、控件类型、脱敏展示、步进微调、解析校验与默认值重置规则。

use crate::kernel::jev::JevConfig;

/// Jev 配置项的交互类型（决定键盘 `Space`/`←→`/`Enter` 行为与渲染控件）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JevFieldKind {
    Bool,
    Number,
    Text,
    Secret,
    Multiline,
}

/// Jev System One 全部可配置字段清单（按连接 -> 语义路由 -> 权限审计顺序排列）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum JevSettingField {
    Endpoint,
    ApiKey,
    Model,
    RoutingEnabled,
    RoutingThreshold,
    RoutingMaxTools,
    RoutingMaxSkills,
    RoutingMaxMemories,
    RoutingTimeoutSeconds,
    RoutingContextChars,
    AuditEnabled,
    AuditMinProbability,
    AuditMinConfidence,
    AuditTimeoutSeconds,
    AuditPolicy,
}

impl JevSettingField {
    /// 全部 15 个配置项的固定展示顺序。
    pub const ALL: [Self; 15] = [
        Self::Endpoint,
        Self::ApiKey,
        Self::Model,
        Self::RoutingEnabled,
        Self::RoutingThreshold,
        Self::RoutingMaxTools,
        Self::RoutingMaxSkills,
        Self::RoutingMaxMemories,
        Self::RoutingTimeoutSeconds,
        Self::RoutingContextChars,
        Self::AuditEnabled,
        Self::AuditMinProbability,
        Self::AuditMinConfidence,
        Self::AuditTimeoutSeconds,
        Self::AuditPolicy,
    ];

    /// 按当前界面语言返回所属分组标签（连接 / 路由 / 审计）。
    pub fn group_label_styled(self, lang: crate::i18n::UiLang) -> &'static str {
        use crate::i18n::t;
        match self {
            Self::Endpoint | Self::ApiKey | Self::Model => t(lang, "连接", "Conn"),
            Self::RoutingEnabled
            | Self::RoutingThreshold
            | Self::RoutingMaxTools
            | Self::RoutingMaxSkills
            | Self::RoutingMaxMemories
            | Self::RoutingTimeoutSeconds
            | Self::RoutingContextChars => t(lang, "路由", "Route"),
            Self::AuditEnabled
            | Self::AuditMinProbability
            | Self::AuditMinConfidence
            | Self::AuditTimeoutSeconds
            | Self::AuditPolicy => t(lang, "审计", "Audit"),
        }
    }

    /// 返回所属分组标签（连接 / 路由 / 审计）。
    pub const fn group_label(self) -> &'static str {
        match self {
            Self::Endpoint | Self::ApiKey | Self::Model => "连接",
            Self::RoutingEnabled
            | Self::RoutingThreshold
            | Self::RoutingMaxTools
            | Self::RoutingMaxSkills
            | Self::RoutingMaxMemories
            | Self::RoutingTimeoutSeconds
            | Self::RoutingContextChars => "路由",
            Self::AuditEnabled
            | Self::AuditMinProbability
            | Self::AuditMinConfidence
            | Self::AuditTimeoutSeconds
            | Self::AuditPolicy => "审计",
        }
    }

    /// 按当前界面语言返回字段展示名。
    pub fn label_styled(self, lang: crate::i18n::UiLang) -> &'static str {
        use crate::i18n::t;
        match self {
            Self::Endpoint => t(lang, "端点地址", "Endpoint URL"),
            Self::ApiKey => t(lang, "API 密钥", "API Key"),
            Self::Model => t(lang, "Jev 模型", "Jev Model"),
            Self::RoutingEnabled => t(lang, "语义路由开关", "Semantic Routing"),
            Self::RoutingThreshold => t(lang, "路由命中阈值", "Routing Threshold"),
            Self::RoutingMaxTools => t(lang, "单次最大工具数", "Max Tools / Turn"),
            Self::RoutingMaxSkills => t(lang, "单次最大技能数", "Max Skills / Turn"),
            Self::RoutingMaxMemories => t(lang, "单次最大记忆数", "Max Memories / Turn"),
            Self::RoutingTimeoutSeconds => t(lang, "路由超时(秒)", "Routing Timeout (s)"),
            Self::RoutingContextChars => t(lang, "参考对话字符数", "Context Chars"),
            Self::AuditEnabled => t(lang, "权限审计开关", "Permission Audit"),
            Self::AuditMinProbability => t(lang, "审计最低概率", "Audit Min Prob"),
            Self::AuditMinConfidence => t(lang, "审计最低置信度", "Audit Min Conf"),
            Self::AuditTimeoutSeconds => t(lang, "审计超时(秒)", "Audit Timeout (s)"),
            Self::AuditPolicy => t(lang, "自定义审核策略", "Custom Audit Policy"),
        }
    }

    /// 返回字段展示名。
    pub const fn label(self) -> &'static str {
        match self {
            Self::Endpoint => "端点地址",
            Self::ApiKey => "API 密钥",
            Self::Model => "Jev 模型",
            Self::RoutingEnabled => "语义路由开关",
            Self::RoutingThreshold => "路由命中阈值",
            Self::RoutingMaxTools => "单次最大工具数",
            Self::RoutingMaxSkills => "单次最大技能数",
            Self::RoutingMaxMemories => "单次最大记忆数",
            Self::RoutingTimeoutSeconds => "路由超时(秒)",
            Self::RoutingContextChars => "参考对话字符数",
            Self::AuditEnabled => "权限审计开关",
            Self::AuditMinProbability => "审计最低概率",
            Self::AuditMinConfidence => "审计最低置信度",
            Self::AuditTimeoutSeconds => "审计超时(秒)",
            Self::AuditPolicy => "自定义审核策略",
        }
    }

    /// 返回对应的 `agent.json` 键路径。
    pub const fn json_path(self) -> &'static str {
        match self {
            Self::Endpoint => "jev.endpoint",
            Self::ApiKey => "jev.apiKey",
            Self::Model => "jev.model",
            Self::RoutingEnabled => "jev.routing.enabled",
            Self::RoutingThreshold => "jev.routing.threshold",
            Self::RoutingMaxTools => "jev.routing.maxTools",
            Self::RoutingMaxSkills => "jev.routing.maxSkills",
            Self::RoutingMaxMemories => "jev.routing.maxMemories",
            Self::RoutingTimeoutSeconds => "jev.routing.timeoutSeconds",
            Self::RoutingContextChars => "jev.routing.contextChars",
            Self::AuditEnabled => "jev.audit.enabled",
            Self::AuditMinProbability => "jev.audit.minimumProbability",
            Self::AuditMinConfidence => "jev.audit.minimumConfidence",
            Self::AuditTimeoutSeconds => "jev.audit.timeoutSeconds",
            Self::AuditPolicy => "jev.audit.policy",
        }
    }

    /// 返回交互控件类别。
    pub const fn kind(self) -> JevFieldKind {
        match self {
            Self::RoutingEnabled | Self::AuditEnabled => JevFieldKind::Bool,
            Self::RoutingThreshold
            | Self::RoutingMaxTools
            | Self::RoutingMaxSkills
            | Self::RoutingMaxMemories
            | Self::RoutingTimeoutSeconds
            | Self::RoutingContextChars
            | Self::AuditMinProbability
            | Self::AuditMinConfidence
            | Self::AuditTimeoutSeconds => JevFieldKind::Number,
            Self::ApiKey => JevFieldKind::Secret,
            Self::AuditPolicy => JevFieldKind::Multiline,
            Self::Endpoint | Self::Model => JevFieldKind::Text,
        }
    }

    /// 按当前界面语言返回字段说明与合法取值范围提示。
    pub fn description_styled(self, lang: crate::i18n::UiLang) -> &'static str {
        if !crate::i18n::is_en(lang) {
            return self.description();
        }
        match self {
            Self::Endpoint => {
                "TypeSafe System One API endpoint (leave empty for official default; trailing /v1 auto-appends /systemone)"
            }
            Self::ApiKey => {
                "Plain API key or $TYPESAFE_API_KEY env reference (empty falls back to TYPESAFE_API_KEY / TYPESAFE_KEY)"
            }
            Self::Model => {
                "System One model name for semantic routing & permission audit (empty defaults to jev-latest)"
            }
            Self::RoutingEnabled => {
                "Run Jev pre-selection before each user turn (tail <jev-preselect> keeps KV prefix intact) and lazily expose tools/memories"
            }
            Self::RoutingThreshold => {
                "Minimum Noul probability to select a candidate tool/skill/memory, range [0.00, 1.00] (default 0.50)"
            }
            Self::RoutingMaxTools => {
                "Max deferred tools unlocked per turn, range [0, 32] (default 6)"
            }
            Self::RoutingMaxSkills => "Max skills suggested per turn, range [0, 16] (default 3)",
            Self::RoutingMaxMemories => {
                "Max cross-session memories injected per turn, range [0, 16] (default 3)"
            }
            Self::RoutingTimeoutSeconds => {
                "Hard timeout in seconds per routing check, range [1, 60] (silently degrades on timeout, default 15)"
            }
            Self::RoutingContextChars => {
                "Max recent conversation chars sent to Jev, range [200, 16000] (default 2000)"
            }
            Self::AuditEnabled => {
                "Run 3-state Choice audit on sensitive tool calls outside YOLO mode (uncertain/timeout fails closed to human)"
            }
            Self::AuditMinProbability => {
                "Minimum choice probability for auto-allow/block, range [0.50, 1.00] (default 0.90)"
            }
            Self::AuditMinConfidence => {
                "Minimum confidence for auto-allow/block, range [0.50, 1.00] (default 0.80)"
            }
            Self::AuditTimeoutSeconds => {
                "Hard timeout in seconds per audit call, range [1, 30] (escalates to human on timeout, default 10)"
            }
            Self::AuditPolicy => {
                "Custom host permission audit policy body (empty uses built-in safe default policy)"
            }
        }
    }

    /// 返回字段说明与合法取值范围提示。
    pub const fn description(self) -> &'static str {
        match self {
            Self::Endpoint => {
                "TypeSafe System One 接口地址（留空使用官方默认端点；以 /v1 结尾自动补全 /systemone）"
            }
            Self::ApiKey => {
                "填写密钥明文或 $TYPESAFE_API_KEY 环境变量引用；留空时自动读取 TYPESAFE_API_KEY / TYPESAFE_KEY"
            }
            Self::Model => "用于语义路由与权限审核的 System One 模型名（留空默认 jev-latest）",
            Self::RoutingEnabled => {
                "开启后在每轮真人对话前执行 Jev 预选（尾部 <jev-preselect> 注入，不破坏前缀缓存），并按需延迟暴露 Goal/工具/记忆"
            }
            Self::RoutingThreshold => {
                "候选工具/技能/记忆被选中的最低 Noul 概率，范围 [0.00, 1.00]（默认 0.50）"
            }
            Self::RoutingMaxTools => "单次 Jev 预选最多解锁的延迟工具数量，范围 [0, 32]（默认 6）",
            Self::RoutingMaxSkills => "单次 Jev 预选最多预告的技能数量，范围 [0, 16]（默认 3）",
            Self::RoutingMaxMemories => {
                "单次 Jev 预选最多注入的跨会话记忆条数，范围 [0, 16]（默认 3）"
            }
            Self::RoutingTimeoutSeconds => {
                "单次路由评估硬超时秒数，范围 [1, 60]（超时自动静默降级，默认 15）"
            }
            Self::RoutingContextChars => {
                "提交给 Jev 参考的近期对话截断字符上限，范围 [200, 16000]（默认 2000）"
            }
            Self::AuditEnabled => {
                "开启后对非 YOLO 模式下的敏感工具调用执行 3 态 Choice 自动审核（不确定/超时一律 fail-closed 转人工）"
            }
            Self::AuditMinProbability => {
                "自动放行或拦截所需的最低选项概率，范围 [0.50, 1.00]（默认 0.90）"
            }
            Self::AuditMinConfidence => {
                "自动放行或拦截所需的最低置信度，范围 [0.50, 1.00]（默认 0.80）"
            }
            Self::AuditTimeoutSeconds => {
                "权限自动审核硬超时秒数，范围 [1, 30]（超时立即转人工确认，默认 10）"
            }
            Self::AuditPolicy => {
                "自定义宿主权限审核策略正文；留空时使用内置安全默认策略（允许明确请求内的常规开发，拦截高危越界操作）"
            }
        }
    }

    /// 按当前界面语言返回左侧列表右侧展示的紧凑脱敏值徽标。
    pub fn short_value_styled(self, cfg: &JevConfig, lang: crate::i18n::UiLang) -> String {
        let en = crate::i18n::is_en(lang);
        match self {
            Self::Endpoint => cfg
                .endpoint
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|_| if en { "Custom" } else { "自定义" }.to_string())
                .unwrap_or_else(|| if en { "Default" } else { "官方默认" }.to_string()),
            Self::ApiKey => format_api_key_badge_styled(cfg, en),
            Self::Model => cfg.resolved_model(),
            Self::RoutingEnabled => on_off_styled(cfg.routing.enabled, en).to_string(),
            Self::RoutingThreshold => format!("{:.2}", cfg.routing.threshold),
            Self::RoutingMaxTools => cfg.routing.max_tools.to_string(),
            Self::RoutingMaxSkills => cfg.routing.max_skills.to_string(),
            Self::RoutingMaxMemories => cfg.routing.max_memories.to_string(),
            Self::RoutingTimeoutSeconds => format!("{}s", cfg.routing.timeout_seconds),
            Self::RoutingContextChars => cfg.routing.context_chars.to_string(),
            Self::AuditEnabled => on_off_styled(cfg.audit.enabled, en).to_string(),
            Self::AuditMinProbability => format!("{:.2}", cfg.audit.minimum_probability),
            Self::AuditMinConfidence => format!("{:.2}", cfg.audit.minimum_confidence),
            Self::AuditTimeoutSeconds => format!("{}s", cfg.audit.timeout_seconds),
            Self::AuditPolicy => cfg
                .audit
                .policy
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|_| if en { "Custom" } else { "已自定义" }.to_string())
                .unwrap_or_else(|| if en { "Default" } else { "内置默认" }.to_string()),
        }
    }

    /// 返回左侧列表右侧展示的紧凑脱敏值徽标。
    pub fn short_value(self, cfg: &JevConfig) -> String {
        self.short_value_styled(cfg, crate::i18n::UiLang::Zh)
    }

    /// 返回进入内联编辑框时的初始编辑文本。
    pub fn raw_edit_text(self, cfg: &JevConfig) -> String {
        match self {
            Self::Endpoint => cfg.endpoint.clone().unwrap_or_default(),
            Self::ApiKey => cfg.api_key.clone().unwrap_or_default(),
            Self::Model => cfg.model.clone().unwrap_or_default(),
            Self::RoutingEnabled => cfg.routing.enabled.to_string(),
            Self::RoutingThreshold => format!("{:.2}", cfg.routing.threshold),
            Self::RoutingMaxTools => cfg.routing.max_tools.to_string(),
            Self::RoutingMaxSkills => cfg.routing.max_skills.to_string(),
            Self::RoutingMaxMemories => cfg.routing.max_memories.to_string(),
            Self::RoutingTimeoutSeconds => cfg.routing.timeout_seconds.to_string(),
            Self::RoutingContextChars => cfg.routing.context_chars.to_string(),
            Self::AuditEnabled => cfg.audit.enabled.to_string(),
            Self::AuditMinProbability => format!("{:.2}", cfg.audit.minimum_probability),
            Self::AuditMinConfidence => format!("{:.2}", cfg.audit.minimum_confidence),
            Self::AuditTimeoutSeconds => cfg.audit.timeout_seconds.to_string(),
            Self::AuditPolicy => cfg.audit.policy.clone().unwrap_or_default(),
        }
    }

    /// 判断当前值是否偏离系统默认值（用于标注 `*` 覆盖标记）。
    pub fn is_customized(self, cfg: &JevConfig) -> bool {
        let def = JevConfig::default();
        match self {
            Self::Endpoint => cfg.endpoint != def.endpoint,
            Self::ApiKey => cfg.api_key != def.api_key,
            Self::Model => cfg.model != def.model,
            Self::RoutingEnabled => cfg.routing.enabled != def.routing.enabled,
            Self::RoutingThreshold => (cfg.routing.threshold - def.routing.threshold).abs() > 1e-6,
            Self::RoutingMaxTools => cfg.routing.max_tools != def.routing.max_tools,
            Self::RoutingMaxSkills => cfg.routing.max_skills != def.routing.max_skills,
            Self::RoutingMaxMemories => cfg.routing.max_memories != def.routing.max_memories,
            Self::RoutingTimeoutSeconds => {
                cfg.routing.timeout_seconds != def.routing.timeout_seconds
            }
            Self::RoutingContextChars => cfg.routing.context_chars != def.routing.context_chars,
            Self::AuditEnabled => cfg.audit.enabled != def.audit.enabled,
            Self::AuditMinProbability => {
                (cfg.audit.minimum_probability - def.audit.minimum_probability).abs() > 1e-6
            }
            Self::AuditMinConfidence => {
                (cfg.audit.minimum_confidence - def.audit.minimum_confidence).abs() > 1e-6
            }
            Self::AuditTimeoutSeconds => cfg.audit.timeout_seconds != def.audit.timeout_seconds,
            Self::AuditPolicy => cfg.audit.policy != def.audit.policy,
        }
    }

    /// 按步长微调布尔或数值字段（`delta > 0` 增大，`delta < 0` 减小）。
    pub fn step_adjust(self, cfg: &mut JevConfig, delta: i32) -> Result<(), String> {
        match self {
            Self::RoutingEnabled => cfg.routing.enabled = !cfg.routing.enabled,
            Self::AuditEnabled => cfg.audit.enabled = !cfg.audit.enabled,
            Self::RoutingThreshold => {
                cfg.routing.threshold =
                    round2((cfg.routing.threshold + f64::from(delta) * 0.05).clamp(0.0, 1.0));
            }
            Self::RoutingMaxTools => {
                cfg.routing.max_tools = adjust_usize(cfg.routing.max_tools, delta, 0, 32);
            }
            Self::RoutingMaxSkills => {
                cfg.routing.max_skills = adjust_usize(cfg.routing.max_skills, delta, 0, 16);
            }
            Self::RoutingMaxMemories => {
                cfg.routing.max_memories = adjust_usize(cfg.routing.max_memories, delta, 0, 16);
            }
            Self::RoutingTimeoutSeconds => {
                cfg.routing.timeout_seconds = adjust_u64(cfg.routing.timeout_seconds, delta, 1, 60);
            }
            Self::RoutingContextChars => {
                cfg.routing.context_chars =
                    adjust_usize(cfg.routing.context_chars, delta * 250, 200, 16_000);
            }
            Self::AuditMinProbability => {
                cfg.audit.minimum_probability = round2(
                    (cfg.audit.minimum_probability + f64::from(delta) * 0.05).clamp(0.5, 1.0),
                );
            }
            Self::AuditMinConfidence => {
                cfg.audit.minimum_confidence = round2(
                    (cfg.audit.minimum_confidence + f64::from(delta) * 0.05).clamp(0.5, 1.0),
                );
            }
            Self::AuditTimeoutSeconds => {
                cfg.audit.timeout_seconds = adjust_u64(cfg.audit.timeout_seconds, delta, 1, 30);
            }
            Self::Endpoint | Self::ApiKey | Self::Model | Self::AuditPolicy => {
                return Err("该字段为文本项，请按 Enter / e 编辑".into());
            }
        }
        Ok(())
    }

    /// 解析内联编辑框文本并应用到目标 `JevConfig`（同步执行完整数值边界校验）。
    pub fn apply_text(self, cfg: &mut JevConfig, raw: &str) -> Result<(), String> {
        let trimmed = raw.trim();
        let opt_non_empty = || (!trimmed.is_empty()).then(|| trimmed.to_string());
        match self {
            Self::Endpoint => cfg.endpoint = opt_non_empty(),
            Self::ApiKey => cfg.api_key = opt_non_empty(),
            Self::Model => cfg.model = opt_non_empty(),
            Self::AuditPolicy => cfg.audit.policy = opt_non_empty(),
            Self::RoutingEnabled => cfg.routing.enabled = parse_bool_text(trimmed)?,
            Self::AuditEnabled => cfg.audit.enabled = parse_bool_text(trimmed)?,
            Self::RoutingThreshold => {
                let v: f64 = trimmed
                    .parse()
                    .map_err(|_| "路由命中阈值必须为小数（0.00 ~ 1.00）".to_string())?;
                cfg.routing.threshold = round2(v);
            }
            Self::RoutingMaxTools => {
                let v: usize = trimmed
                    .parse()
                    .map_err(|_| "单次最大工具数必须为非负整数（0 ~ 32）".to_string())?;
                if v > 32 {
                    return Err("单次最大工具数不得超过 32".into());
                }
                cfg.routing.max_tools = v;
            }
            Self::RoutingMaxSkills => {
                let v: usize = trimmed
                    .parse()
                    .map_err(|_| "单次最大技能数必须为非负整数（0 ~ 16）".to_string())?;
                if v > 16 {
                    return Err("单次最大技能数不得超过 16".into());
                }
                cfg.routing.max_skills = v;
            }
            Self::RoutingMaxMemories => {
                let v: usize = trimmed
                    .parse()
                    .map_err(|_| "单次最大记忆数必须为非负整数（0 ~ 16）".to_string())?;
                if v > 16 {
                    return Err("单次最大记忆数不得超过 16".into());
                }
                cfg.routing.max_memories = v;
            }
            Self::RoutingTimeoutSeconds => {
                cfg.routing.timeout_seconds = trimmed
                    .parse()
                    .map_err(|_| "路由超时必须为整数秒（1 ~ 60）".to_string())?;
            }
            Self::RoutingContextChars => {
                let v: usize = trimmed
                    .parse()
                    .map_err(|_| "参考对话字符数必须为整数（200 ~ 16000）".to_string())?;
                if !(200..=16_000).contains(&v) {
                    return Err("参考对话字符数必须在 [200, 16000] 范围内".into());
                }
                cfg.routing.context_chars = v;
            }
            Self::AuditMinProbability => {
                let v: f64 = trimmed
                    .parse()
                    .map_err(|_| "审计最低概率必须为小数（0.50 ~ 1.00）".to_string())?;
                cfg.audit.minimum_probability = round2(v);
            }
            Self::AuditMinConfidence => {
                let v: f64 = trimmed
                    .parse()
                    .map_err(|_| "审计最低置信度必须为小数（0.50 ~ 1.00）".to_string())?;
                cfg.audit.minimum_confidence = round2(v);
            }
            Self::AuditTimeoutSeconds => {
                cfg.audit.timeout_seconds = trimmed
                    .parse()
                    .map_err(|_| "审计超时必须为整数秒（1 ~ 30）".to_string())?;
            }
        }
        cfg.validate().map_err(|e| e.to_string())
    }

    /// 将单个配置项重置为系统默认值。
    pub fn reset_to_default(self, cfg: &mut JevConfig) {
        let def = JevConfig::default();
        match self {
            Self::Endpoint => cfg.endpoint = def.endpoint,
            Self::ApiKey => cfg.api_key = def.api_key,
            Self::Model => cfg.model = def.model,
            Self::RoutingEnabled => cfg.routing.enabled = def.routing.enabled,
            Self::RoutingThreshold => cfg.routing.threshold = def.routing.threshold,
            Self::RoutingMaxTools => cfg.routing.max_tools = def.routing.max_tools,
            Self::RoutingMaxSkills => cfg.routing.max_skills = def.routing.max_skills,
            Self::RoutingMaxMemories => cfg.routing.max_memories = def.routing.max_memories,
            Self::RoutingTimeoutSeconds => {
                cfg.routing.timeout_seconds = def.routing.timeout_seconds
            }
            Self::RoutingContextChars => cfg.routing.context_chars = def.routing.context_chars,
            Self::AuditEnabled => cfg.audit.enabled = def.audit.enabled,
            Self::AuditMinProbability => {
                cfg.audit.minimum_probability = def.audit.minimum_probability
            }
            Self::AuditMinConfidence => cfg.audit.minimum_confidence = def.audit.minimum_confidence,
            Self::AuditTimeoutSeconds => cfg.audit.timeout_seconds = def.audit.timeout_seconds,
            Self::AuditPolicy => cfg.audit.policy = def.audit.policy,
        }
    }
}

/// 生成供右侧 JSON 配置预览使用的脱敏密钥文案（绝不输出明文）。
pub(super) fn mask_api_key_for_preview_styled(raw: Option<&str>, en: bool) -> String {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        Some(s) if s.starts_with('$') => s.to_string(),
        Some(s) => mask_secret(s),
        None if en => "(from TYPESAFE_API_KEY / TYPESAFE_KEY)".to_string(),
        None => "(读取 TYPESAFE_API_KEY / TYPESAFE_KEY)".to_string(),
    }
}

fn on_off_styled(v: bool, en: bool) -> &'static str {
    match (v, en) {
        (true, true) => "On",
        (false, true) => "Off",
        (true, false) => "开启",
        (false, false) => "关闭",
    }
}

fn format_api_key_badge_styled(cfg: &JevConfig, en: bool) -> String {
    if let Some(raw) = cfg
        .api_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if raw.starts_with('$') {
            return raw.to_string();
        }
        return mask_secret(raw);
    }
    if cfg.connection_info().has_api_key {
        if en { "Env✓" } else { "环境变量✓" }.to_string()
    } else if en {
        "Unset".to_string()
    } else {
        "未配置".to_string()
    }
}

fn mask_secret(raw: &str) -> String {
    let chars: Vec<char> = raw.chars().collect();
    if chars.len() <= 6 {
        return "******".to_string();
    }
    let head: String = chars[..3].iter().collect();
    let tail: String = chars[chars.len() - 3..].iter().collect();
    format!("{head}***{tail}")
}

fn parse_bool_text(s: &str) -> Result<bool, String> {
    match s.to_ascii_lowercase().as_str() {
        "on" | "true" | "1" | "yes" | "enable" | "开启" => Ok(true),
        "off" | "false" | "0" | "no" | "disable" | "关闭" => Ok(false),
        _ => Err("请输入 true/false 或 on/off".into()),
    }
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

fn adjust_usize(cur: usize, delta: i32, min: usize, max: usize) -> usize {
    if delta >= 0 {
        cur.saturating_add(delta as usize).clamp(min, max)
    } else {
        cur.saturating_sub(delta.unsigned_abs() as usize)
            .clamp(min, max)
    }
}

fn adjust_u64(cur: u64, delta: i32, min: u64, max: u64) -> u64 {
    if delta >= 0 {
        cur.saturating_add(delta as u64).clamp(min, max)
    } else {
        cur.saturating_sub(delta.unsigned_abs() as u64)
            .clamp(min, max)
    }
}
