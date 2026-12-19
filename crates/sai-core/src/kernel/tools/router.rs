//! 【内置内核】【不可变工具路由器与延迟检索引擎】全面对标 Codex `ToolRouter` + `spec_plan.rs`：
//! 1. 按 `ToolPolicyConfig`、`ToolMode` 与 Jev 路由开关规划每个工具的 6 态 `ToolExposure`；
//! 2. 自动装配前缀安全元网关（`tool_search`、`request_capability`、`invoke_tool`）与 Code Mode
//!    元工具（`exec`、`wait`，前置置顶并内联 TypeScript 声明）；
//! 3. 预构建本地 BM25 索引，提供 O(1) 延迟工具检索、`invoke_tool` 透明解包与 Code Mode 嵌套解析。

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use serde_json::Value;

use crate::kernel::ai::ToolSchema;
use crate::kernel::code_mode::{
    CODE_MODE_LLM_DESCRIPTION, CODE_MODE_LLM_TOOL_NAME, CodeModeCatalogItem,
    CodeModeCatalogSnapshot, CodeModeExecTool, CodeModeWaitTool, WorkerCatalogEntry,
    build_exec_tool_description, code_mode_llm_parameters, normalize_js_identifier,
    render_tool_ts_signature,
};

use super::bm25::{WeightedBm25Doc, score_weighted_bm25_docs};
use super::discovery::{
    INVOKE_TOOL_NAME, InvokeToolGateway, REQUEST_CAPABILITY_NAME, RequestCapabilityTool,
    TOOL_SEARCH_NAME, ToolSearchTool,
};
use super::exposure::{
    DynamicToolGates, GATEWAY_TOOL_NAMES, SessionToolVisibility, ToolExposure, ToolMode,
    ToolPolicyConfig,
};
use super::{KernelTool, ToolRegistry};

/// `tool_search` 单条 BM25 命中结果（供直连与 Code Mode 嵌套搜索共用）。
#[derive(Debug, Clone)]
pub struct DeferredToolHit {
    pub name: String,
    pub js_name: String,
    pub namespace: String,
    pub description: String,
    pub ts_signature: String,
    pub parameters: Value,
    pub score: f64,
}

/// 已完成暴露面评估的单条路由条目。
#[derive(Clone)]
pub struct RoutedTool {
    pub name: String,
    pub exposure: ToolExposure,
    pub namespace: &'static str,
    pub schema: ToolSchema,
    pub ts_signature: String,
    pub tool: Arc<dyn KernelTool>,
}

/// 调用解析结果（区分可执行、未加载延迟工具、被策略/模式拦截与未知工具）。
pub enum ResolvedToolCall {
    Ready {
        wire_name: String,
        exec_name: String,
        args: Value,
        tool: Arc<dyn KernelTool>,
    },
    Rejected {
        #[allow(dead_code)]
        wire_name: String,
        message: String,
    },
}

/// 不可变工具路由快照（单会话配置或模式变化时轻量重建，保证固定前缀序完全确定）。
pub struct ToolRouter {
    mode: ToolMode,
    jev_routing_enabled: bool,
    entries: Vec<RoutedTool>,
    by_name: HashMap<String, usize>,
    direct_schemas: Arc<[ToolSchema]>,
    direct_names: Vec<String>,
    deferred_indices: Vec<usize>,
    deferred_bm25_docs: Vec<WeightedBm25Doc>,
    code_mode_catalog: Vec<WorkerCatalogEntry>,
    code_mode_catalog_snapshot: CodeModeCatalogSnapshot,
    code_mode_by_js_name: BTreeMap<String, String>,
    default_exec_yield_time_ms: u64,
}

impl ToolRouter {
    /// 【内置内核】【构建工具路由规划快照】根据基础注册表、策略与 Jev 路由开关生成确定性 `ToolRouter`（默认未压缩态）。
    ///
    /// 参数:
    /// - `registry`: 已注册全部内置业务工具的基础注册表
    /// - `policy`: 工具暴露策略与 `ToolMode` 配置
    /// - `jev_routing_enabled`: 当前会话是否开启 Jev 路由预选与 `request_capability`
    ///
    /// 返回:
    /// - 构建完成的不可变 `ToolRouter`
    #[allow(dead_code)]
    pub fn build(
        registry: &ToolRegistry,
        policy: &ToolPolicyConfig,
        jev_routing_enabled: bool,
    ) -> Self {
        Self::build_with_compaction(registry, policy, jev_routing_enabled, false)
    }

    /// 【内置内核】【按压缩态构建工具路由规划快照】兼容旧调用，默认 `has_goal = false`。
    ///
    /// 参数:
    /// - `registry`: 已注册全部内置业务工具的基础注册表
    /// - `policy`: 工具暴露策略与 `ToolMode` 配置
    /// - `jev_routing_enabled`: 当前会话是否开启 Jev 路由预选与 `request_capability`
    /// - `has_compacted`: 当前会话激活分支是否已发生过至少一次压缩或微压缩
    ///
    /// 返回:
    /// - 构建完成的不可变 `ToolRouter`
    #[allow(dead_code)]
    pub fn build_with_compaction(
        registry: &ToolRegistry,
        policy: &ToolPolicyConfig,
        jev_routing_enabled: bool,
        has_compacted: bool,
    ) -> Self {
        Self::build_with_gates(
            registry,
            policy,
            jev_routing_enabled,
            DynamicToolGates {
                has_compacted,
                has_goal: false,
                freehand_enabled: false,
            },
        )
    }

    /// 【内置内核】【按动态门控构建工具路由规划快照】统一控制压缩回查工具与 Goal 工具的按需自动注入。
    ///
    /// 参数:
    /// - `registry`: 已注册全部内置业务工具的基础注册表
    /// - `policy`: 工具暴露策略与 `ToolMode` 配置
    /// - `jev_routing_enabled`: 当前会话是否开启 Jev 路由预选与 `request_capability`
    /// - `gates`: 当前会话压缩态与 Goal 激活态门控集合
    ///
    /// 返回:
    /// - 构建完成的不可变 `ToolRouter`
    pub fn build_with_gates(
        registry: &ToolRegistry,
        policy: &ToolPolicyConfig,
        jev_routing_enabled: bool,
        gates: DynamicToolGates,
    ) -> Self {
        let mode = policy.mode;
        let mut entries: Vec<RoutedTool> = Vec::new();
        let mut by_name: HashMap<String, usize> = HashMap::new();

        // 1. 按注册顺序评估所有业务工具的最终 6 态 ToolExposure（含压缩与 Goal 动态门控）
        for tool in registry.iter() {
            let name = tool.name().to_string();
            if GATEWAY_TOOL_NAMES.contains(&name.as_str()) {
                continue;
            }
            let exposure = policy.resolve_exposure_with_gates(
                &name,
                tool.default_exposure(),
                jev_routing_enabled,
                gates,
            );
            if exposure == ToolExposure::Hidden {
                continue;
            }
            let meta = tool.search_meta();
            let schema = ToolSchema {
                name: name.clone(),
                description: tool.resolved_description().into_owned(),
                parameters: tool.parameters(),
            };
            let js_name = normalize_js_identifier(&name);
            let ts_signature = render_tool_ts_signature(&js_name, &schema);
            let idx = entries.len();
            by_name.insert(name.clone(), idx);
            entries.push(RoutedTool {
                name,
                exposure,
                namespace: meta.namespace,
                schema,
                ts_signature,
                tool,
            });
        }

        // 2. 判定是否需要装配发现与延迟调用网关（存在任意延迟工具或开启 Jev 路由时生效）
        let has_deferred = entries.iter().any(|e| e.exposure.is_deferred());
        let include_tool_search = has_deferred
            && policy.resolve_exposure(TOOL_SEARCH_NAME, ToolExposure::Direct, false)
                != ToolExposure::Hidden;
        let include_request_capability = jev_routing_enabled
            && policy.resolve_exposure(REQUEST_CAPABILITY_NAME, ToolExposure::Direct, false)
                != ToolExposure::Hidden;
        let include_invoke_gateway = has_deferred && mode != ToolMode::CodeModeOnly;

        if include_tool_search {
            push_gateway_entry(
                &mut entries,
                &mut by_name,
                Arc::new(ToolSearchTool),
                ToolExposure::Direct,
            );
        }
        if include_request_capability {
            push_gateway_entry(
                &mut entries,
                &mut by_name,
                Arc::new(RequestCapabilityTool),
                ToolExposure::Direct,
            );
        }
        if include_invoke_gateway {
            push_gateway_entry(
                &mut entries,
                &mut by_name,
                Arc::new(InvokeToolGateway),
                ToolExposure::DirectModelOnly,
            );
        }

        // 3. 当启用 Code Mode 时构造嵌套工具目录、静态 `exec` 描述与独立目录快照（不内联到工具描述，保护 KV Cache）
        let mut code_mode_catalog = Vec::new();
        let mut code_mode_by_js_name = BTreeMap::new();
        let mut code_mode_catalog_items = Vec::new();

        if mode.uses_code_mode() {
            for entry in &entries {
                if !entry.exposure.is_available_in_code_mode() {
                    continue;
                }
                let js_name = normalize_js_identifier(&entry.name);
                if code_mode_by_js_name.contains_key(&js_name) {
                    continue;
                }
                code_mode_by_js_name.insert(js_name.clone(), entry.name.clone());
                code_mode_catalog.push(WorkerCatalogEntry {
                    js_name: js_name.clone(),
                    tool_name: entry.name.clone(),
                    namespace: entry.namespace.to_string(),
                    description: entry.schema.description.clone(),
                    signature: entry.ts_signature.clone(),
                    parameters: entry.schema.parameters.clone(),
                });
                code_mode_catalog_items.push(CodeModeCatalogItem {
                    js_name,
                    tool_name: entry.name.clone(),
                    namespace: entry.namespace.to_string(),
                    description: entry.schema.description.clone(),
                    signature: entry.ts_signature.clone(),
                    is_deferred: entry.exposure.is_deferred(),
                    pinned: CodeModeCatalogSnapshot::is_default_pinned(&entry.name),
                });
            }

            // 3.1 注入沙箱专属轻量 LLM 助手 `tools.llm`（不被策略显式禁用且无重名时生效）
            if !policy
                .deny_tools
                .iter()
                .any(|d| d == CODE_MODE_LLM_TOOL_NAME)
                && !code_mode_by_js_name.contains_key(CODE_MODE_LLM_TOOL_NAME)
            {
                let llm_schema = ToolSchema {
                    name: CODE_MODE_LLM_TOOL_NAME.into(),
                    description: CODE_MODE_LLM_DESCRIPTION.into(),
                    parameters: code_mode_llm_parameters(),
                };
                let llm_sig = render_tool_ts_signature(CODE_MODE_LLM_TOOL_NAME, &llm_schema);
                code_mode_by_js_name.insert(
                    CODE_MODE_LLM_TOOL_NAME.into(),
                    CODE_MODE_LLM_TOOL_NAME.into(),
                );
                code_mode_catalog.push(WorkerCatalogEntry {
                    js_name: CODE_MODE_LLM_TOOL_NAME.into(),
                    tool_name: CODE_MODE_LLM_TOOL_NAME.into(),
                    namespace: "code_mode".into(),
                    description: llm_schema.description.clone(),
                    signature: llm_sig.clone(),
                    parameters: llm_schema.parameters.clone(),
                });
                code_mode_catalog_items.push(CodeModeCatalogItem {
                    js_name: CODE_MODE_LLM_TOOL_NAME.into(),
                    tool_name: CODE_MODE_LLM_TOOL_NAME.into(),
                    namespace: "code_mode".into(),
                    description: llm_schema.description,
                    signature: llm_sig,
                    is_deferred: false,
                    pinned: true,
                });
            }

            let exec_desc = build_exec_tool_description(
                policy.effective_exec_yield_time_ms(),
                mode == ToolMode::CodeModeOnly,
                include_tool_search,
                include_request_capability,
            );
            let exec_tool: Arc<dyn KernelTool> = Arc::new(CodeModeExecTool::new(exec_desc));
            let wait_tool: Arc<dyn KernelTool> = Arc::new(CodeModeWaitTool::default());
            prepend_gateway_entry(
                &mut entries,
                &mut by_name,
                wait_tool,
                ToolExposure::DirectModelOnly,
            );
            prepend_gateway_entry(
                &mut entries,
                &mut by_name,
                exec_tool,
                ToolExposure::DirectModelOnly,
            );
        }
        let code_mode_catalog_snapshot =
            CodeModeCatalogSnapshot::from_items(mode.uses_code_mode(), code_mode_catalog_items);

        // 4. 投影固定有序的顶层模型可见 Schema 列表（保证整会话前缀稳定）
        let mut direct_schemas_vec = Vec::new();
        let mut direct_names = Vec::new();
        for entry in &entries {
            let visible_top_level = match mode {
                ToolMode::Direct | ToolMode::CodeMode => entry.exposure.is_direct(),
                ToolMode::CodeModeOnly => entry.exposure == ToolExposure::DirectModelOnly,
            };
            if visible_top_level {
                direct_names.push(entry.name.clone());
                direct_schemas_vec.push(entry.schema.clone());
            }
        }

        // 5. 为全部延迟工具构建字段加权 BM25 索引（名称 > 关键词 > 命名空间 > 描述 > 参数名）
        let mut deferred_indices = Vec::new();
        let mut deferred_bm25_docs = Vec::new();
        for (idx, entry) in entries.iter().enumerate() {
            if !entry.exposure.is_deferred() {
                continue;
            }
            let meta = entry.tool.search_meta();
            let param_keys = extract_param_keys(&entry.schema.parameters);
            deferred_indices.push(idx);
            deferred_bm25_docs.push(WeightedBm25Doc::for_tool(
                &entry.name,
                meta.namespace,
                meta.keywords,
                &entry.schema.description,
                &param_keys,
            ));
        }

        Self {
            mode,
            jev_routing_enabled,
            entries,
            by_name,
            direct_schemas: direct_schemas_vec.into(),
            direct_names,
            deferred_indices,
            deferred_bm25_docs,
            code_mode_catalog,
            code_mode_catalog_snapshot,
            code_mode_by_js_name,
            default_exec_yield_time_ms: policy.effective_exec_yield_time_ms(),
        }
    }

    /// 返回当前激活的顶层工具模式。
    pub const fn mode(&self) -> ToolMode {
        self.mode
    }

    /// 返回当前路由是否开启了 Jev 路由预选。
    pub const fn jev_routing_enabled(&self) -> bool {
        self.jev_routing_enabled
    }

    /// 返回默认 `exec` yield 等待时长（毫秒）。
    pub const fn default_exec_yield_time_ms(&self) -> u64 {
        self.default_exec_yield_time_ms
    }

    /// 返回发送给 LLM 的固定有序顶层 `ToolSchema` 切片（零拷贝复用，保护前缀缓存）。
    pub fn direct_schemas(&self) -> Vec<ToolSchema> {
        self.direct_schemas.to_vec()
    }

    /// 返回顶层直连工具名称列表（用于冻结系统提示词 `Available tools`）。
    pub fn direct_names(&self) -> Vec<&str> {
        self.direct_names.iter().map(String::as_str).collect()
    }

    /// 返回全部延迟工具条目切片引用（供 Jev 候选收集与 `/tools` 展示）。
    pub fn deferred_entries(&self) -> Vec<&RoutedTool> {
        self.deferred_indices
            .iter()
            .map(|&idx| &self.entries[idx])
            .collect()
    }

    /// 查询已路由工具的命名空间标识（用于 `/system-prompt` 离屏阅读器展示）。
    ///
    /// 参数:
    /// - `name`: 工具名称
    ///
    /// 返回:
    /// - 对应的静态命名空间名称
    pub fn tool_namespace(&self, name: &str) -> &'static str {
        if let Some(&idx) = self.by_name.get(name) {
            return self.entries[idx].namespace;
        }
        if matches!(name, "exec" | "wait") {
            return "code_mode";
        }
        if matches!(name, "tool_search" | "request_capability" | "invoke_tool") {
            return "gateway";
        }
        "builtin"
    }

    /// 按工具名查找路由条目。
    pub fn get(&self, name: &str) -> Option<&RoutedTool> {
        self.by_name.get(name).map(|&idx| &self.entries[idx])
    }

    /// 返回注入给 QuickJS Code Mode Cell 的嵌套工具目录。
    pub fn code_mode_catalog(&self) -> Vec<WorkerCatalogEntry> {
        self.code_mode_catalog.clone()
    }

    /// 返回当前路由器的 Code Mode 预算化目录快照（用于 `<runtime-context>` 增量注入与保前缀缓存）。
    pub fn code_mode_catalog_snapshot(&self) -> &CodeModeCatalogSnapshot {
        &self.code_mode_catalog_snapshot
    }

    /// 判断沙箱内是否允许调用内置轻量 LLM 助手 `tools.llm`。
    pub fn allows_code_mode_llm(&self) -> bool {
        self.code_mode_by_js_name
            .get(CODE_MODE_LLM_TOOL_NAME)
            .is_some_and(|name| name == CODE_MODE_LLM_TOOL_NAME)
    }

    /// 在全部延迟工具上执行字段加权 BM25 相关性检索（兼容无命名空间过滤调用）。
    pub fn search_deferred_tools(&self, query: &str, limit: usize) -> Vec<DeferredToolHit> {
        self.search_deferred_tools_filtered(query, None, limit)
    }

    /// 【内置内核】【按命名空间与加权 BM25 检索延迟工具】按字段权重、词干展开与前缀匹配排序返回延迟工具清单。
    ///
    /// 参数:
    /// - `query`: 自然语言或关键词查询
    /// - `namespace`: 可选命名空间前缀过滤
    /// - `limit`: 返回条数上限
    ///
    /// 返回:
    /// - 按加权 BM25 得分降序排列的 `DeferredToolHit` 列表
    pub fn search_deferred_tools_filtered(
        &self,
        query: &str,
        namespace: Option<&str>,
        limit: usize,
    ) -> Vec<DeferredToolHit> {
        score_weighted_bm25_docs(&self.deferred_bm25_docs, query, namespace, limit)
            .into_iter()
            .map(|(doc_idx, score)| {
                let entry = &self.entries[self.deferred_indices[doc_idx]];
                DeferredToolHit {
                    name: entry.name.clone(),
                    js_name: normalize_js_identifier(&entry.name),
                    namespace: entry.namespace.to_string(),
                    description: entry.schema.description.clone(),
                    ts_signature: entry.ts_signature.clone(),
                    parameters: entry.schema.parameters.clone(),
                    score,
                }
            })
            .collect()
    }

    /// 【内置内核】【解析模型工具调用】支持直连工具、`invoke_tool` 透明解包与已加载延迟工具兜底直调。
    ///
    /// 参数:
    /// - `wire_name`: 模型输出的工具名（需保留在 `ToolResult.tool_name` 中以满足 Gemini 等协议要求）
    /// - `raw_args`: 模型传入的 JSON 参数
    /// - `visibility`: 当前会话已加载延迟工具状态
    ///
    /// 返回:
    /// - `ResolvedToolCall`
    pub fn resolve_call(
        &self,
        wire_name: &str,
        raw_args: &Value,
        visibility: &SessionToolVisibility,
    ) -> ResolvedToolCall {
        // 1. 若调用 `invoke_tool`，校验目标名与已加载态并透明解包为真实工具
        if wire_name == INVOKE_TOOL_NAME {
            if self.mode == ToolMode::CodeModeOnly {
                return ResolvedToolCall::Rejected {
                    wire_name: wire_name.to_string(),
                    message: "当前处于 CodeModeOnly 模式，`invoke_tool` 已关闭，请在 `exec` 脚本内通过 `await tools.<name>(args)` 调用工具。".into(),
                };
            }
            let Some(target_name) = raw_args["tool_name"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return ResolvedToolCall::Rejected {
                    wire_name: wire_name.to_string(),
                    message: "invoke_tool 参数缺失: tool_name 不能为空".into(),
                };
            };
            if GATEWAY_TOOL_NAMES.contains(&target_name) {
                return ResolvedToolCall::Rejected {
                    wire_name: wire_name.to_string(),
                    message: format!("禁止通过 invoke_tool 递归调用元网关工具 `{target_name}`"),
                };
            }
            let inner_args = match raw_args.get("arguments") {
                Some(v) if v.is_object() => v.clone(),
                None | Some(Value::Null) => Value::Object(serde_json::Map::new()),
                Some(_) => {
                    return ResolvedToolCall::Rejected {
                        wire_name: wire_name.to_string(),
                        message: "invoke_tool 参数错误: arguments 必须是 JSON 对象".into(),
                    };
                }
            };
            let Some(entry) = self.get(target_name) else {
                return ResolvedToolCall::Rejected {
                    wire_name: wire_name.to_string(),
                    message: format!("未知或已被策略禁用的工具: `{target_name}`"),
                };
            };
            if entry.exposure.is_deferred() && !visibility.is_tool_loaded(target_name) {
                let discover_hint = if self.jev_routing_enabled {
                    "`tool_search` 或 `request_capability`"
                } else {
                    "`tool_search`"
                };
                return ResolvedToolCall::Rejected {
                    wire_name: wire_name.to_string(),
                    message: format!(
                        "工具 `{target_name}` 属于延迟工具且尚未加载 Schema，请先调用 {discover_hint} 检索加载后再执行。"
                    ),
                };
            }
            return ResolvedToolCall::Ready {
                wire_name: wire_name.to_string(),
                exec_name: entry.name.clone(),
                args: inner_args,
                tool: Arc::clone(&entry.tool),
            };
        }

        // 2. 常规顶层工具调用解析
        let Some(entry) = self.get(wire_name) else {
            return ResolvedToolCall::Rejected {
                wire_name: wire_name.to_string(),
                message: format!("未知工具: {wire_name}"),
            };
        };

        // 2.1 CodeModeOnly 模式下仅放行 DirectModelOnly（exec / wait / ask_user），其余引导走 exec
        if self.mode == ToolMode::CodeModeOnly && entry.exposure != ToolExposure::DirectModelOnly {
            return ResolvedToolCall::Rejected {
                wire_name: wire_name.to_string(),
                message: format!(
                    "当前处于 CodeModeOnly 模式，禁止直接调用 `{wire_name}`；请在 `exec` 中使用 `await tools.{}(args)` 执行。",
                    normalize_js_identifier(&entry.name)
                ),
            };
        }

        // 2.2 延迟工具若已被 tool_search / Jev 解锁，则容错允许直接调用；未解锁则给出清晰指引
        if entry.exposure.is_deferred() && !visibility.is_tool_loaded(wire_name) {
            let discover_hint = if self.jev_routing_enabled {
                "`tool_search` 或 `request_capability`"
            } else {
                "`tool_search`"
            };
            return ResolvedToolCall::Rejected {
                wire_name: wire_name.to_string(),
                message: format!(
                    "工具 `{wire_name}` 属于延迟工具，尚未加载 Schema。请先调用 {discover_hint} 获取其 Schema，再通过 `invoke_tool` 执行。"
                ),
            };
        }

        ResolvedToolCall::Ready {
            wire_name: wire_name.to_string(),
            exec_name: entry.name.clone(),
            args: raw_args.clone(),
            tool: Arc::clone(&entry.tool),
        }
    }

    /// 解析来自 Code Mode JS 沙箱内部的嵌套工具调用（支持归一化 JS 标识与原名）。
    pub fn resolve_code_mode_nested(&self, name: &str) -> Result<&RoutedTool, String> {
        let canonical = self
            .code_mode_by_js_name
            .get(name)
            .map(String::as_str)
            .unwrap_or(name);
        let Some(entry) = self.get(canonical) else {
            return Err(format!("Code Mode 未知嵌套工具: `{name}`"));
        };
        if !entry.exposure.is_available_in_code_mode() {
            return Err(format!(
                "工具 `{canonical}` 不允许在 Code Mode 沙箱内嵌套调用"
            ));
        }
        Ok(entry)
    }
}

fn push_gateway_entry(
    entries: &mut Vec<RoutedTool>,
    by_name: &mut HashMap<String, usize>,
    tool: Arc<dyn KernelTool>,
    exposure: ToolExposure,
) {
    let name = tool.name().to_string();
    if by_name.contains_key(&name) {
        return;
    }
    let meta = tool.search_meta();
    let schema = ToolSchema {
        name: name.clone(),
        description: tool.resolved_description().into_owned(),
        parameters: tool.parameters(),
    };
    let js_name = normalize_js_identifier(&name);
    let ts_signature = render_tool_ts_signature(&js_name, &schema);
    let idx = entries.len();
    by_name.insert(name.clone(), idx);
    entries.push(RoutedTool {
        name,
        exposure,
        namespace: meta.namespace,
        schema,
        ts_signature,
        tool,
    });
}

fn prepend_gateway_entry(
    entries: &mut Vec<RoutedTool>,
    by_name: &mut HashMap<String, usize>,
    tool: Arc<dyn KernelTool>,
    exposure: ToolExposure,
) {
    let name = tool.name().to_string();
    if by_name.contains_key(&name) {
        return;
    }
    let meta = tool.search_meta();
    let schema = ToolSchema {
        name: name.clone(),
        description: tool.resolved_description().into_owned(),
        parameters: tool.parameters(),
    };
    let js_name = normalize_js_identifier(&name);
    let ts_signature = render_tool_ts_signature(&js_name, &schema);
    entries.insert(
        0,
        RoutedTool {
            name,
            exposure,
            namespace: meta.namespace,
            schema,
            ts_signature,
            tool,
        },
    );
    by_name.clear();
    for (idx, e) in entries.iter().enumerate() {
        by_name.insert(e.name.clone(), idx);
    }
}

fn extract_param_keys(parameters: &Value) -> String {
    parameters
        .get("properties")
        .and_then(Value::as_object)
        .map(|props| props.keys().cloned().collect::<Vec<_>>().join(" "))
        .unwrap_or_default()
}
