//! 【内置内核】【前缀安全元发现与调用网关】提供三个零前缀漂移元工具：
//! 1. `tool_search`：对标 Codex，纯 Rust 中英文 BM25 离线检索延迟工具与本地技能，标记工具已加载并返回完整 Schema；
//! 2. `request_capability`：迁移自 `sai` Jev 路由，调用 Jev 语义评估未暴露工具/技能/记忆（不可用时自动降级本地 BM25）；
//! 3. `invoke_tool`：前缀安全统一调用外壳，真实执行由 `ToolRouter::resolve_call` 透明解包至目标工具流水线。

use serde_json::{Value, json};

use crate::completion::discover_kernel_skills;

use super::bm25::{Bm25Doc, score_bm25_docs};
use super::exposure::{ToolExposure, ToolSearchMeta};
use super::{BoxFuture, KernelTool, ToolContext, ToolOutput, ToolRisk};

pub const TOOL_SEARCH_NAME: &str = "tool_search";
pub const REQUEST_CAPABILITY_NAME: &str = "request_capability";
pub const INVOKE_TOOL_NAME: &str = "invoke_tool";

/// 对标 Codex 的离线 BM25 延迟工具与技能检索工具（`tool_search`）。
pub struct ToolSearchTool;

impl KernelTool for ToolSearchTool {
    fn name(&self) -> &'static str {
        TOOL_SEARCH_NAME
    }

    fn description(&self) -> &'static str {
        "Search deferred built-in tools and installed SKILL.md workflows using local BM25 ranking. Matched tools are immediately unlocked and returned with their full JSON schemas (call them via `invoke_tool`, or directly on `tools.*` inside Code Mode `exec`)."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "query": {
                    "type": "string",
                    "description": "Natural language or keyword query describing the tool or skill you need"
                },
                "namespace": {
                    "type": "string",
                    "description": "Optional namespace filter (e.g., `memory`, `skills`, `goal`, `history`, `utility`)"
                },
                "limit": {
                    "type": "integer",
                    "description": "Maximum number of tool matches to return (default 6, max 16)"
                }
            },
            "required": ["query"]
        })
    }

    fn risk(&self) -> ToolRisk {
        ToolRisk::Search
    }

    fn default_exposure(&self) -> ToolExposure {
        ToolExposure::Direct
    }

    fn search_meta(&self) -> ToolSearchMeta {
        ToolSearchMeta {
            namespace: "discovery",
            keywords: &["search", "tools", "discover", "skills", "检索工具"],
        }
    }

    fn title_for_args(&self, args: &Value) -> String {
        let q = args["query"].as_str().unwrap_or("").trim();
        if q.is_empty() {
            "tool_search".into()
        } else {
            let brief: String = q.chars().take(40).collect();
            format!("tool_search: {brief}")
        }
    }

    fn execute<'a>(
        &'a self,
        _call_id: &'a str,
        args: Value,
        ctx: ToolContext,
    ) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            let Some(query) = args["query"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return ToolOutput::err_text("tool_search 参数缺失: query 不能为空");
            };
            let namespace = args["namespace"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let limit = args["limit"].as_u64().unwrap_or(6).clamp(1, 16) as usize;
            let Some(bridge) = &ctx.runtime_bridge else {
                return ToolOutput::err_text("tool_search 未绑定会话工具路由桥接");
            };

            // 1. 检索延迟工具（支持命名空间过滤与字段加权 BM25）并标记为当前会话已加载
            let hits = bridge.search_deferred_tools_filtered(query, namespace, limit);
            let matched_names: Vec<String> = hits.iter().map(|h| h.name.clone()).collect();
            let _ = bridge.mark_tools_loaded(matched_names).await;

            // 2. 同步检索 sai 内置技能与外部 SKILL.md 清单，按策略过滤 Hidden 并分区输出
            let cwd = ctx.cwd.to_string_lossy();
            let (skill_policy, jev_enabled) = bridge.skill_policy_state().await;
            let visible_skills: Vec<_> = discover_kernel_skills(&cwd)
                .into_iter()
                .filter_map(|s| {
                    let exp = skill_policy.resolve_for_entry(&s, jev_enabled);
                    (!exp.is_hidden()).then_some((s, exp))
                })
                .collect();
            let skill_docs: Vec<Bm25Doc> = visible_skills
                .iter()
                .map(|(s, _)| {
                    Bm25Doc::new(format!("{} {} {}", s.name, s.source_tag(), s.description))
                })
                .collect();
            let mut sai_builtin_skill_hits = Vec::new();
            let mut external_skill_hits = Vec::new();
            for (idx, score) in score_bm25_docs(&skill_docs, query, 4) {
                let (s, exp) = &visible_skills[idx];
                let item = json!({
                    "name": s.name,
                    "source": s.source_tag(),
                    "exposure": exp.as_str(),
                    "builtin": s.is_sai_builtin(),
                    "location": s.location_display(),
                    "description": s.description,
                    "score": (score * 100.0).round() / 100.0,
                });
                if s.is_sai_builtin() {
                    sai_builtin_skill_hits.push(item);
                } else {
                    external_skill_hits.push(item);
                }
            }

            let tools_json: Vec<Value> = hits
                .into_iter()
                .map(|h| {
                    json!({
                        "name": h.name,
                        "namespace": h.namespace,
                        "description": h.description,
                        "signature": h.ts_signature,
                        "parameters": h.parameters,
                        "score": (h.score * 100.0).round() / 100.0,
                    })
                })
                .collect();

            let no_matches = tools_json.is_empty()
                && sai_builtin_skill_hits.is_empty()
                && external_skill_hits.is_empty();
            let instruction = if no_matches {
                "No deferred tools or skills matched this query. Try broader keywords or continue with your currently available tools."
            } else {
                "Matched tools are now unlocked. Invoke them via `invoke_tool({ \"tool_name\": \"<name>\", \"arguments\": { ... } })`, or directly via `tools.<name>(args)` inside Code Mode `exec`. For matched skills, read full instructions with `skills_read` (or `read` on `builtin://sai/...` for built-in sai skills)."
            };
            ToolOutput::ok_text(
                serde_json::to_string_pretty(&json!({
                    "ok": true,
                    "router": "bm25",
                    "query": query,
                    "tools": tools_json,
                    "sai_builtin_skills": sai_builtin_skill_hits,
                    "external_skills": external_skill_hits,
                    "instruction": instruction,
                }))
                .unwrap_or_default(),
            )
        })
    }
}

/// 迁移自 `sai` 的 Jev 语义能力申请工具（`request_capability`），Jev 不可用时自动降级本地 BM25。
pub struct RequestCapabilityTool;

impl KernelTool for RequestCapabilityTool {
    fn name(&self) -> &'static str {
        REQUEST_CAPABILITY_NAME
    }

    fn description(&self) -> &'static str {
        "Describe a missing capability, specialized workflow, or past memory you need; Jev evaluates all unexposed deferred tools, skills, and cross-session memories and unlocks matching schemas/documents (automatically falling back to local BM25 if Jev is offline)."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "need": {
                    "type": "string",
                    "description": "Concrete description of the capability, tool, skill, or memory needed for the current task"
                }
            },
            "required": ["need"]
        })
    }

    fn risk(&self) -> ToolRisk {
        ToolRisk::Search
    }

    fn default_exposure(&self) -> ToolExposure {
        ToolExposure::Direct
    }

    fn search_meta(&self) -> ToolSearchMeta {
        ToolSearchMeta {
            namespace: "discovery",
            keywords: &["capability", "jev", "discover", "request", "申请能力"],
        }
    }

    fn title_for_args(&self, args: &Value) -> String {
        let need = args["need"].as_str().unwrap_or("").trim();
        if need.is_empty() {
            "request_capability".into()
        } else {
            let brief: String = need.chars().take(40).collect();
            format!("request_capability: {brief}")
        }
    }

    fn execute<'a>(
        &'a self,
        _call_id: &'a str,
        args: Value,
        ctx: ToolContext,
    ) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            let Some(need) = args["need"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return ToolOutput::err_text("request_capability 参数缺失: need 不能为空");
            };
            let Some(bridge) = &ctx.runtime_bridge else {
                return ToolOutput::err_text("request_capability 未绑定会话运行时桥接");
            };
            bridge.request_capability(need).await
        })
    }
}

/// 前缀安全延迟工具调用外壳（`invoke_tool`）：顶层 `tools` 列表永不改动，真实调用由批执行器解包。
pub struct InvokeToolGateway;

impl KernelTool for InvokeToolGateway {
    fn name(&self) -> &'static str {
        INVOKE_TOOL_NAME
    }

    fn description(&self) -> &'static str {
        "Invoke a deferred tool whose full JSON schema was returned by `tool_search`, `request_capability`, or `<jev-preselect>`. Pass the exact tool name in `tool_name` and matching arguments object in `arguments`. The target tool runs through normal permission, file lock, diff, and streaming pipelines."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "tool_name": {
                    "type": "string",
                    "description": "Exact name of a loaded deferred tool"
                },
                "arguments": {
                    "type": "object",
                    "description": "Arguments object matching the tool's JSON schema"
                }
            },
            "required": ["tool_name", "arguments"]
        })
    }

    fn risk(&self) -> ToolRisk {
        ToolRisk::Interactive
    }

    fn default_exposure(&self) -> ToolExposure {
        ToolExposure::DirectModelOnly
    }

    fn search_meta(&self) -> ToolSearchMeta {
        ToolSearchMeta {
            namespace: "discovery",
            keywords: &["invoke", "deferred", "gateway"],
        }
    }

    fn execute<'a>(
        &'a self,
        _call_id: &'a str,
        _args: Value,
        _ctx: ToolContext,
    ) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            ToolOutput::err_text("invoke_tool 必须经由内置内核 ToolRouter 透明解包执行")
        })
    }
}
