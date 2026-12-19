//! 【内置内核】【工具暴露面、策略与会话可见性】全面对标 Codex 6 态 `ToolExposure`、
//! 3 态 `ToolMode`（`Direct`/`CodeMode`/`CodeModeOnly`）与 `ToolPolicyConfig`，并维护
//! 前缀安全的 `SessionToolVisibility` 状态机以支持延迟工具、技能与跨会话记忆的持久化还原。

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

/// 顶层工具暴露模式（对标 Codex `ToolMode`）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolMode {
    /// 常规模式：直连工具直接暴露给模型，延迟工具经 `tool_search`/`request_capability` + `invoke_tool` 按需使用
    #[default]
    Direct,
    /// 混合 Code Mode：同时暴露 `exec`/`wait` 持久 JS 沙箱与直连业务工具
    CodeMode,
    /// 纯 Code Mode：顶层仅保留 `exec`/`wait` 与 `DirectModelOnly` 交互/发现工具，其余业务工具统一在 JS 沙箱内编排
    CodeModeOnly,
}

impl ToolMode {
    /// 解析用户输入或配置中的工具模式字符串（支持多种常见别名）。
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "direct" | "off" | "standard" => Some(Self::Direct),
            "code_mode" | "code-mode" | "codemode" | "on" | "mixed" => Some(Self::CodeMode),
            "code_mode_only" | "code-mode-only" | "codemode-only" | "only" => {
                Some(Self::CodeModeOnly)
            }
            _ => None,
        }
    }

    /// 返回标准持久化字符串标识。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Direct => "direct",
            Self::CodeMode => "code_mode",
            Self::CodeModeOnly => "code_mode_only",
        }
    }

    /// 当前是否启用了 Code Mode（`CodeMode` 或 `CodeModeOnly`）。
    pub const fn uses_code_mode(self) -> bool {
        matches!(self, Self::CodeMode | Self::CodeModeOnly)
    }
}

/// 单个工具的 6 态暴露面（全面对标 Codex `ToolExposure`）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolExposure {
    /// 放入初始顶层 `tools` 列表，且可在 Code Mode 沙箱中作为嵌套工具调用
    #[default]
    Direct,
    /// 仅放入初始顶层 `tools` 列表，禁止在 Code Mode 沙箱中嵌套调用（如 `ask_user`、`exec`、`wait`、`invoke_tool`）
    DirectModelOnly,
    /// 不放入初始顶层 `tools` 列表（节省前缀 Token），经 `tool_search`/Jev 发现后通过 `invoke_tool` 或 Code Mode 调用
    Deferred,
    /// 仅能通过 `tool_search`/Jev 发现并以常规方式调用，禁止进入 Code Mode 嵌套调用
    DeferredModelOnly,
    /// 仅暴露给 Code Mode 沙箱内调用，不出现在顶层 `tools` 列表也不进入 `tool_search`
    CodeModeOnly,
    /// 策略禁用或内部保留：不暴露给顶层模型、检索或 Code Mode
    Hidden,
}

impl ToolExposure {
    /// 是否出现在非 `CodeModeOnly` 模式的初始顶层 `tools` 列表中。
    pub const fn is_direct(self) -> bool {
        matches!(self, Self::Direct | Self::DirectModelOnly)
    }

    /// 是否属于可被 `tool_search` / Jev 按需发现的延迟工具。
    pub const fn is_deferred(self) -> bool {
        matches!(self, Self::Deferred | Self::DeferredModelOnly)
    }

    /// 是否允许在 Code Mode 沙箱的全局 `tools` 对象中调用。
    pub const fn is_available_in_code_mode(self) -> bool {
        matches!(self, Self::Direct | Self::Deferred | Self::CodeModeOnly)
    }
}

/// 工具检索元信息（供本地 BM25 `tool_search` 与 Jev 路由评估使用）。
#[derive(Debug, Clone)]
pub struct ToolSearchMeta {
    /// 所属逻辑分组或命名空间（如 `coding`/`memory`/`skills`/`goal`/`history`/`utility`）
    pub namespace: &'static str,
    /// 额外检索关键词（中英文同义词、场景词）
    pub keywords: &'static [&'static str],
}

impl Default for ToolSearchMeta {
    fn default() -> Self {
        Self {
            namespace: "core",
            keywords: &[],
        }
    }
}

/// 核心常驻工具白名单（即便开启 `defer_non_core` 或 Jev 路由也保持 `Direct` 零延迟直调）。
pub const CORE_DIRECT_TOOLS: &[&str] = &[
    "read",
    "write",
    "edit",
    "apply_patch",
    "bash",
    "manage_task",
    "grep",
    "find",
    "ls",
    "ask_user",
    "update_plan",
];

/// 上下文压缩回查类工具：会话尚未发生任何压缩/微压缩前不暴露（零前缀 Token 占用），
/// 首轮压缩完成后自动注入为直连工具以便模型无损检索归档历史。
pub const COMPACTION_RECALL_TOOLS: &[&str] = &["history_search", "history_read"];

/// 长程线程目标类工具：默认隐藏（零前缀 Token 占用）；用户使用 Goal 后自动注入为直连工具，
/// 开启 Jev 语义路由时按延迟工具交给 Jev 预选与 `request_capability` 按需暴露。
pub const GOAL_TOOLS: &[&str] = &["get_goal", "create_goal", "update_goal", "schedule_wake"];

/// 会话级动态工具门控状态（驱动上下文回查工具、Goal 工具与实验性 FreeHand 工具的条件自动注入）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DynamicToolGates {
    /// 当前会话激活分支是否已发生至少一次压缩或微压缩
    pub has_compacted: bool,
    /// 当前会话激活分支是否存在用户或工具启用的长程 Goal
    pub has_goal: bool,
    /// 当前会话是否开启实验性 FreeHand 上下文自管理模式
    pub freehand_enabled: bool,
}

/// 本身已是 Code Mode 封装形态的外部 MCP 工具默认直调前缀（保持 `DirectModelOnly`，避免 Code Mode 套娃转义）。
pub const DEFAULT_DIRECT_ONLY_MCP_PREFIXES: &[&str] = &[
    "mcp__posthog__",
    "mcp__executor__",
    "mcp__codemode__",
    "mcp__code_mode__",
];

/// 判断工具名是否命中内置反套娃 MCP 直调前缀（不区分大小写）。
///
/// 参数:
/// - `name`: 完整工具名称
///
/// 返回:
/// - 命中已知自封装 Code Mode MCP 前缀时返回 `true`
pub fn is_default_direct_only_mcp_tool(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    DEFAULT_DIRECT_ONLY_MCP_PREFIXES
        .iter()
        .any(|prefix| lower.starts_with(prefix))
}

/// 元调度与发现网关工具名集合（由 `ToolRouter` 按策略自动装配，不可作为业务工具嵌套递归）。
pub const GATEWAY_TOOL_NAMES: &[&str] = &[
    "tool_search",
    "request_capability",
    "invoke_tool",
    "exec",
    "wait",
];

/// 工具暴露与策略配置（持久化于 `models.json` 的可选 `tools` 字段中）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ToolPolicyConfig {
    /// 顶层工具模式（`direct` / `code_mode` / `code_mode_only`）
    #[serde(alias = "tool_mode")]
    pub mode: ToolMode,
    /// 是否将非核心工具（如 `goal`/`history` 及扩展工具）统一延迟暴露（开启 Jev 路由时自动生效）
    #[serde(alias = "defer_non_core")]
    pub defer_non_core: bool,
    /// 允许启用的工具白名单（为空表示允许全部内置工具）
    #[serde(default, alias = "allow_tools", skip_serializing_if = "Vec::is_empty")]
    pub allow_tools: Vec<String>,
    /// 强制禁用的工具黑名单（优先级高于白名单，命中后暴露面置为 `Hidden`）
    #[serde(default, alias = "deny_tools", skip_serializing_if = "Vec::is_empty")]
    pub deny_tools: Vec<String>,
    /// 强制改为 `Direct` 暴露的工具名列表
    #[serde(default, alias = "force_direct", skip_serializing_if = "Vec::is_empty")]
    pub force_direct: Vec<String>,
    /// 强制改为 `DirectModelOnly` 的工具名列表（保持顶层直调且禁止套进 Code Mode `tools.*`，如外部 Code Mode MCP）
    #[serde(
        default,
        alias = "direct_only_tools",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub direct_only_tools: Vec<String>,
    /// 强制改为 `Deferred` 暴露的工具名列表
    #[serde(
        default,
        alias = "force_deferred",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub force_deferred: Vec<String>,
    /// Code Mode 默认单次 `exec` yield 等待时长（毫秒，默认 30000）
    #[serde(
        default = "default_exec_yield_time_ms",
        alias = "default_exec_yield_time_ms"
    )]
    pub default_exec_yield_time_ms: u64,
}

impl Default for ToolPolicyConfig {
    fn default() -> Self {
        Self {
            mode: ToolMode::Direct,
            defer_non_core: false,
            allow_tools: Vec::new(),
            deny_tools: Vec::new(),
            force_direct: Vec::new(),
            direct_only_tools: Vec::new(),
            force_deferred: Vec::new(),
            default_exec_yield_time_ms: default_exec_yield_time_ms(),
        }
    }
}

/// Code Mode `exec` 默认单次 yield 等待时长（毫秒，30s 减少常规测试/构建脚本的无谓 `wait` 往返）。
pub const DEFAULT_CODE_MODE_YIELD_MS: u64 = 30_000;
/// Code Mode `exec` yield 时长最小合法值（毫秒）。
pub const MIN_CODE_MODE_YIELD_MS: u64 = 500;
/// Code Mode `exec` yield 时长最大合法值（毫秒）。
pub const MAX_CODE_MODE_YIELD_MS: u64 = 300_000;

fn default_exec_yield_time_ms() -> u64 {
    DEFAULT_CODE_MODE_YIELD_MS
}

impl ToolPolicyConfig {
    /// 返回生效的单次 `exec` yield 等待时长（0 回退默认 10000ms，并夹紧至安全上下限）。
    pub const fn effective_exec_yield_time_ms(&self) -> u64 {
        if self.default_exec_yield_time_ms == 0 {
            DEFAULT_CODE_MODE_YIELD_MS
        } else if self.default_exec_yield_time_ms < MIN_CODE_MODE_YIELD_MS {
            MIN_CODE_MODE_YIELD_MS
        } else if self.default_exec_yield_time_ms > MAX_CODE_MODE_YIELD_MS {
            MAX_CODE_MODE_YIELD_MS
        } else {
            self.default_exec_yield_time_ms
        }
    }

    /// 规范化字段值（修正为 0 的默认等待时长）。
    pub fn normalized(&self) -> Self {
        let mut out = self.clone();
        if out.default_exec_yield_time_ms == 0 {
            out.default_exec_yield_time_ms = DEFAULT_CODE_MODE_YIELD_MS;
        }
        out
    }

    /// 校验持久化前的配置合法性（确保 yield 等待时长落在 `[500, 300000]` 毫秒区间内）。
    pub fn validate(&self) -> Result<(), String> {
        let ms = self.default_exec_yield_time_ms;
        if ms != 0 && !(MIN_CODE_MODE_YIELD_MS..=MAX_CODE_MODE_YIELD_MS).contains(&ms) {
            return Err(format!(
                "defaultExecYieldTimeMs 需在 {MIN_CODE_MODE_YIELD_MS}..={MAX_CODE_MODE_YIELD_MS} ms 范围内，当前为 {ms}"
            ));
        }
        Ok(())
    }
    /// 计算指定工具在当前策略与 Jev 路由开关下的最终 `ToolExposure`（默认未压缩且未启用 Goal）。
    ///
    /// 参数:
    /// - `name`: 工具名
    /// - `default_exposure`: 工具自身声明的默认暴露面
    /// - `jev_routing_enabled`: 当前会话是否开启了 Jev 路由预选
    ///
    /// 返回:
    /// - 生效后的 `ToolExposure`
    pub fn resolve_exposure(
        &self,
        name: &str,
        default_exposure: ToolExposure,
        jev_routing_enabled: bool,
    ) -> ToolExposure {
        self.resolve_exposure_with_gates(
            name,
            default_exposure,
            jev_routing_enabled,
            DynamicToolGates::default(),
        )
    }

    /// 计算指定工具在当前策略、Jev 路由开关与压缩状态下的最终 `ToolExposure`（兼容既有调用，`has_goal = false`）。
    ///
    /// 参数:
    /// - `name`: 工具名
    /// - `default_exposure`: 工具自身声明的默认暴露面
    /// - `jev_routing_enabled`: 当前会话是否开启了 Jev 路由预选
    /// - `has_compacted`: 当前会话激活路径是否已发生至少一次压缩或微压缩
    ///
    /// 返回:
    /// - 生效后的 `ToolExposure`
    #[allow(dead_code)]
    pub fn resolve_exposure_with_compaction(
        &self,
        name: &str,
        default_exposure: ToolExposure,
        jev_routing_enabled: bool,
        has_compacted: bool,
    ) -> ToolExposure {
        self.resolve_exposure_with_gates(
            name,
            default_exposure,
            jev_routing_enabled,
            DynamicToolGates {
                has_compacted,
                has_goal: false,
                freehand_enabled: false,
            },
        )
    }

    /// 【内置内核】【解析工具最终暴露面】综合黑/白名单、显式覆盖、动态门控（压缩回查 / Goal 激活）与 Jev 路由开关。
    ///
    /// 动态门控规则：
    /// 1. `COMPACTION_RECALL_TOOLS`：未压缩前返回 `Hidden`，首轮压缩后自动注入为 `Direct`（受 `deny_tools`/`allow_tools`/`force_deferred` 约束）；
    /// 2. `GOAL_TOOLS`：用户使用 Goal（`has_goal == true`）时自动注入为 `Direct`（受 `force_deferred` 约束）；
    ///    未使用 Goal 时仅在开启 Jev 路由（`jev_routing_enabled == true`）下暴露为 `Deferred`，否则返回 `Hidden`。
    ///
    /// 参数:
    /// - `name`: 工具名
    /// - `default_exposure`: 工具自身声明的默认暴露面
    /// - `jev_routing_enabled`: 当前会话是否开启了 Jev 路由预选
    /// - `gates`: 当前会话压缩态与 Goal 激活态门控集合
    ///
    /// 返回:
    /// - 生效后的 `ToolExposure`
    pub fn resolve_exposure_with_gates(
        &self,
        name: &str,
        default_exposure: ToolExposure,
        jev_routing_enabled: bool,
        gates: DynamicToolGates,
    ) -> ToolExposure {
        // 1. 最高优先级：用户显式黑名单、白名单、反套娃直调名单与强制直连配置
        if self.deny_tools.iter().any(|d| d == name) {
            return ToolExposure::Hidden;
        }
        if !self.allow_tools.is_empty()
            && !GATEWAY_TOOL_NAMES.contains(&name)
            && !self.allow_tools.iter().any(|a| a == name)
        {
            return ToolExposure::Hidden;
        }
        if self.direct_only_tools.iter().any(|d| d == name) {
            return ToolExposure::DirectModelOnly;
        }
        if self.force_direct.iter().any(|f| f == name) {
            return if default_exposure == ToolExposure::DirectModelOnly {
                ToolExposure::DirectModelOnly
            } else {
                ToolExposure::Direct
            };
        }
        if is_default_direct_only_mcp_tool(name) {
            return ToolExposure::DirectModelOnly;
        }

        // 2. 动态门控工具：实验性 FreeHand 工具、压缩回查工具与 Goal 工具按会话态条件暴露
        if name == crate::kernel::session::freehand::FREEHAND_TOOL_NAME {
            return if gates.freehand_enabled {
                ToolExposure::DirectModelOnly
            } else {
                ToolExposure::Hidden
            };
        }
        if COMPACTION_RECALL_TOOLS.contains(&name) {
            if gates.freehand_enabled || !gates.has_compacted {
                return ToolExposure::Hidden;
            }
            if self.force_deferred.iter().any(|f| f == name) {
                return ToolExposure::Deferred;
            }
            return ToolExposure::Direct;
        }
        if GOAL_TOOLS.contains(&name) {
            if gates.has_goal {
                if self.force_deferred.iter().any(|f| f == name) {
                    return ToolExposure::Deferred;
                }
                return ToolExposure::Direct;
            }
            if jev_routing_enabled {
                return ToolExposure::Deferred;
            }
            return ToolExposure::Hidden;
        }

        // 3. 常规工具强制延迟、非核心统一延迟与默认暴露面回退
        if self.force_deferred.iter().any(|f| f == name) {
            return if default_exposure == ToolExposure::DirectModelOnly {
                ToolExposure::DeferredModelOnly
            } else {
                ToolExposure::Deferred
            };
        }
        if (self.defer_non_core || jev_routing_enabled)
            && default_exposure.is_direct()
            && !CORE_DIRECT_TOOLS.contains(&name)
            && !GATEWAY_TOOL_NAMES.contains(&name)
        {
            return if default_exposure == ToolExposure::DirectModelOnly {
                ToolExposure::DeferredModelOnly
            } else {
                ToolExposure::Deferred
            };
        }
        default_exposure
    }
}

/// 会话级已暴露工具/技能/记忆可见性状态（支持 JSONL 快照持久化与全量压缩后重置）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct SessionToolVisibility {
    /// 已通过 `tool_search` / `request_capability` / `jev_preselect` 向模型交付完整 Schema 的延迟工具集合
    pub loaded_tools: BTreeSet<String>,
    /// 已通过 `skills_read` / `request_capability` 读取过全文的技能名称集合
    pub loaded_skills: BTreeSet<String>,
    /// 已被 `jev_preselect` 预告过名称与简介的技能名称集合（避免重复预选）
    pub announced_skills: BTreeSet<String>,
    /// 已被 `jev_preselect` 注入过内容的跨会话记忆名称集合
    pub announced_memories: BTreeSet<String>,
}

impl SessionToolVisibility {
    /// 判断延迟工具是否已被加载暴露给当前会话上下文。
    pub fn is_tool_loaded(&self, name: &str) -> bool {
        self.loaded_tools.contains(name)
    }

    /// 标记单个延迟工具为已加载（返回是否为新增标记）。
    pub fn mark_tool_loaded(&mut self, name: impl Into<String>) -> bool {
        self.loaded_tools.insert(name.into())
    }

    /// 标记单个技能为已全文读取（同时归入已预告集避免重复预选）。
    pub fn mark_skill_loaded(&mut self, name: impl Into<String>) -> bool {
        let key = name.into();
        self.announced_skills.insert(key.clone());
        self.loaded_skills.insert(key)
    }

    /// 标记单个技能已由 Jev 预选预告过简介。
    pub fn mark_skill_announced(&mut self, name: impl Into<String>) -> bool {
        self.announced_skills.insert(name.into())
    }

    /// 标记单条跨会话记忆已由 Jev 预选注入过。
    pub fn mark_memory_announced(&mut self, name: impl Into<String>) -> bool {
        self.announced_memories.insert(name.into())
    }

    /// 非增量全量压缩后清空已预告/已加载状态，允许新窗口重新按需预选或加载 Schema。
    pub fn reset_after_full_compaction(&mut self) {
        self.loaded_tools.clear();
        self.loaded_skills.clear();
        self.announced_skills.clear();
        self.announced_memories.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn policy_defers_non_core_when_jev_routing_enabled_and_honors_deny() {
        let mut policy = ToolPolicyConfig::default();
        policy.deny_tools.push("clock_now".into());
        assert_eq!(
            policy.resolve_exposure("clock_now", ToolExposure::Deferred, true),
            ToolExposure::Hidden
        );
        assert_eq!(
            policy.resolve_exposure("read", ToolExposure::Direct, true),
            ToolExposure::Direct
        );
        assert_eq!(
            policy.resolve_exposure("create_goal", ToolExposure::Direct, true),
            ToolExposure::Deferred
        );
        assert_eq!(
            policy.resolve_exposure("create_goal", ToolExposure::Direct, false),
            ToolExposure::Hidden
        );
        assert_eq!(
            policy.resolve_exposure_with_gates(
                "create_goal",
                ToolExposure::Direct,
                false,
                DynamicToolGates {
                    has_compacted: false,
                    has_goal: true,
                    freehand_enabled: false,
                },
            ),
            ToolExposure::Direct
        );
    }
}
