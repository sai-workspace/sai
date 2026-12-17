//! 【内置内核】【`web_search` 与 `web_fetch` 工具实现】将可扩展的多供应商网络搜索与网页抓取
//! 注册为标准 `KernelTool`，自动支持直调与 Code Mode 嵌套编排（`tools.web_search` / `tools.web.search`、
//! `tools.web_fetch` / `tools.web.fetch`）。

use std::collections::BTreeMap;

use serde_json::{Value, json};

use crate::kernel::tools::exposure::{ToolExposure, ToolSearchMeta};
use crate::kernel::tools::{BoxFuture, KernelTool, ToolContext, ToolOutput, ToolRisk};

use super::config::WebConfig;
use super::provider::{WebFetchRequest, WebSearchRequest};
use super::registry::{WebProviderRegistry, WebRuntime};

/// 网络搜索内置工具名。
pub const WEB_SEARCH_TOOL_NAME: &str = "web_search";

/// 网页抓取内置工具名。
pub const WEB_FETCH_TOOL_NAME: &str = "web_fetch";

/// `web_search` 默认返回条数。
const DEFAULT_SEARCH_COUNT: u32 = 10;

/// `web_search` 单条 `content` 字段允许保留的最大字符数，防止 `need_content: true` 撑爆上下文窗口。
const MAX_SEARCH_ITEM_CONTENT_CHARS: usize = 3_000;

/// `web_search` 整体 JSON 输出最大字符预算。
const MAX_SEARCH_OUTPUT_CHARS: usize = 40_000;

/// `web_fetch` 默认返回正文字符上限。
const DEFAULT_FETCH_MAX_CHARS: usize = 24_000;
const MIN_FETCH_MAX_CHARS: usize = 500;
const MAX_FETCH_MAX_CHARS: usize = 100_000;

/// 内置网络搜索工具（默认对接 DeepSeek `/v1/tools/search`，可通过 `provider` 参数与 `WebRuntime` 扩展至任意搜索供应商）。
pub struct WebSearchTool;

impl KernelTool for WebSearchTool {
    fn name(&self) -> &'static str {
        WEB_SEARCH_TOOL_NAME
    }

    fn description(&self) -> &'static str {
        "Search the live web using the configured search provider (defaults to DeepSeek Search API, extensible to other providers). Returns ranked structured results with title, URL, snippet, summary, publication date, relevance score, and authority tier. Supports site/domain, language, and date filters."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "query": {
                    "type": "string",
                    "description": "Search query (1-128 chars for DeepSeek; supports operators like `site:`, `-site:`, `lang:zh,en`, `after:YYYY-MM-DD`, `before:YYYY-MM-DD`, exact `\"phrase\"`, and `-exclude`)."
                },
                "count": {
                    "type": "integer",
                    "description": "Maximum number of results to return (1-50, default 10)."
                },
                "ori_question": {
                    "type": "string",
                    "description": "Optional original user question (1-128 chars) to improve search intent understanding."
                },
                "need_content": {
                    "type": "boolean",
                    "description": "Whether to request full page content inline in results (default false; prefer `web_fetch` on selected URLs to save tokens)."
                },
                "include_domains": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Optional list of domains to restrict search results to (e.g., [\"docs.rs\", \"github.com\"])."
                },
                "exclude_domains": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Optional list of domains to exclude from results."
                },
                "languages": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Optional language codes (e.g., [\"zh\", \"en\"])."
                },
                "after": {
                    "type": "string",
                    "description": "Optional lower publication date bound (`YYYY` or `YYYY-MM-DD`)."
                },
                "before": {
                    "type": "string",
                    "description": "Optional upper publication date bound (`YYYY` or `YYYY-MM-DD`)."
                },
                "localization": {
                    "type": "string",
                    "description": "Optional IP address for regional search localization."
                },
                "provider": {
                    "type": "string",
                    "description": "Optional explicit search provider ID override (defaults to configured `web.searchProvider`, e.g., `deepseek`)."
                }
            },
            "required": ["query"]
        })
    }

    fn risk(&self) -> ToolRisk {
        ToolRisk::Search
    }

    fn acp_kind(&self) -> &'static str {
        "search"
    }

    fn default_exposure(&self) -> ToolExposure {
        ToolExposure::Direct
    }

    fn search_meta(&self) -> ToolSearchMeta {
        ToolSearchMeta {
            namespace: "web",
            keywords: &[
                "web",
                "search",
                "internet",
                "deepseek",
                "docs",
                "news",
                "联网搜索",
                "网页搜索",
            ],
        }
    }

    fn title_for_args(&self, args: &Value) -> String {
        let q = args["query"].as_str().unwrap_or("").trim();
        if q.is_empty() {
            WEB_SEARCH_TOOL_NAME.into()
        } else {
            let brief: String = q.chars().take(48).collect();
            format!("web_search: {brief}")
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
                return ToolOutput::err_text("web_search 参数缺失: query 不能为空");
            };
            let count = args["count"]
                .as_u64()
                .map(|v| v.clamp(1, 50) as u32)
                .unwrap_or(DEFAULT_SEARCH_COUNT);
            let explicit_provider = args["provider"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty());

            let req = WebSearchRequest {
                query: query.to_string(),
                count,
                ori_question: args["ori_question"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned),
                localization: args["localization"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned),
                need_content: args["need_content"].as_bool().unwrap_or(false),
                include_domains: extract_string_array(&args["include_domains"]),
                exclude_domains: extract_string_array(&args["exclude_domains"]),
                languages: extract_string_array(&args["languages"]),
                after: args["after"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned),
                before: args["before"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned),
                extra: BTreeMap::new(),
            };

            let registry = resolve_web_registry(&ctx);
            match registry.search(&req, explicit_provider, ctx.cancel).await {
                Ok(routed) => {
                    let results_json: Vec<Value> = routed
                        .response
                        .results
                        .into_iter()
                        .map(|item| {
                            let content = item.content.map(|c| {
                                if c.chars().count() > MAX_SEARCH_ITEM_CONTENT_CHARS {
                                    let head: String =
                                        c.chars().take(MAX_SEARCH_ITEM_CONTENT_CHARS).collect();
                                    format!("{head}…(truncated)")
                                } else {
                                    c
                                }
                            });
                            let mut obj = serde_json::Map::new();
                            obj.insert("title".into(), json!(item.title));
                            obj.insert("url".into(), json!(item.url));
                            if !item.snippet.is_empty() {
                                obj.insert("snippet".into(), json!(item.snippet));
                            }
                            if let Some(summary) = item.summary {
                                obj.insert("summary".into(), json!(summary));
                            }
                            if let Some(c) = content {
                                obj.insert("content".into(), json!(c));
                            }
                            if let Some(site) = item.site_name {
                                obj.insert("site_name".into(), json!(site));
                            }
                            if let Some(date) = item.published_at {
                                obj.insert("date".into(), json!(date));
                            }
                            if let Some(score) = item.score {
                                obj.insert(
                                    "rerank_score".into(),
                                    json!((score * 100.0).round() / 100.0),
                                );
                            }
                            if let Some(auth) = item.authority {
                                obj.insert("authority".into(), json!(auth));
                            }
                            Value::Object(obj)
                        })
                        .collect();

                    let payload = json!({
                        "ok": true,
                        "provider": routed.response.provider,
                        "fallback_used": routed.fallback_used,
                        "query": routed.response.query,
                        "count": results_json.len(),
                        "results": results_json,
                        "attempts": routed.attempts,
                    });
                    let formatted = serde_json::to_string_pretty(&payload).unwrap_or_default();
                    ToolOutput::ok_text(clip_output_chars(&formatted, MAX_SEARCH_OUTPUT_CHARS))
                }
                Err(err) => ToolOutput::err_text(err),
            }
        })
    }
}

/// 内置网页抓取工具（默认对接 DeepSeek `/v1/tools/fetch`，支持自动回退零凭据 SSRF 安全 `direct_http` 或扩展其他抓取供应商）。
pub struct WebFetchTool;

impl KernelTool for WebFetchTool {
    fn name(&self) -> &'static str {
        WEB_FETCH_TOOL_NAME
    }

    fn description(&self) -> &'static str {
        "Fetch a single HTTP/HTTPS web page and return its title and readable Markdown content. Uses the configured fetch provider (defaults to DeepSeek Fetch API with automatic fallback to SSRF-guarded direct HTTP fetch)."
    }

    fn parameters(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "url": {
                    "type": "string",
                    "description": "Target HTTP or HTTPS URL (up to 8192 chars, without embedded username/password)."
                },
                "max_chars": {
                    "type": "integer",
                    "description": "Maximum characters of page content to return (500-100000, default 24000)."
                },
                "provider": {
                    "type": "string",
                    "description": "Optional explicit fetch provider ID override (e.g., `deepseek` or `direct_http`)."
                }
            },
            "required": ["url"]
        })
    }

    fn risk(&self) -> ToolRisk {
        ToolRisk::Read
    }

    fn acp_kind(&self) -> &'static str {
        "fetch"
    }

    fn default_exposure(&self) -> ToolExposure {
        ToolExposure::Direct
    }

    fn search_meta(&self) -> ToolSearchMeta {
        ToolSearchMeta {
            namespace: "web",
            keywords: &[
                "web",
                "fetch",
                "url",
                "webpage",
                "markdown",
                "http",
                "抓取网页",
                "读取网页",
            ],
        }
    }

    fn title_for_args(&self, args: &Value) -> String {
        let u = args["url"].as_str().unwrap_or("").trim();
        if u.is_empty() {
            WEB_FETCH_TOOL_NAME.into()
        } else {
            let brief: String = u.chars().take(52).collect();
            format!("web_fetch: {brief}")
        }
    }

    fn execute<'a>(
        &'a self,
        _call_id: &'a str,
        args: Value,
        ctx: ToolContext,
    ) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            let Some(url) = args["url"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return ToolOutput::err_text("web_fetch 参数缺失: url 不能为空");
            };
            let max_chars = args["max_chars"]
                .as_u64()
                .map(|v| (v as usize).clamp(MIN_FETCH_MAX_CHARS, MAX_FETCH_MAX_CHARS))
                .unwrap_or(DEFAULT_FETCH_MAX_CHARS);
            let explicit_provider = args["provider"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty());

            let req = WebFetchRequest {
                url: url.to_string(),
                max_chars,
            };
            let registry = resolve_web_registry(&ctx);
            match registry.fetch(&req, explicit_provider, ctx.cancel).await {
                Ok(routed) => {
                    let res = routed.response;
                    let mut out = String::new();
                    if !res.title.trim().is_empty() {
                        out.push_str(&format!("Title: {}\n", res.title.trim()));
                    }
                    out.push_str(&format!("URL: {}\n", res.url));
                    if routed.fallback_used {
                        out.push_str(&format!("Provider: {} (fallback)\n", res.provider));
                    } else {
                        out.push_str(&format!("Provider: {}\n", res.provider));
                    }
                    out.push('\n');
                    out.push_str(&res.content);
                    if res.truncated {
                        out.push_str(&format!("\n\n...(content truncated at {max_chars} chars)"));
                    }
                    ToolOutput::ok_text(out)
                }
                Err(err) => ToolOutput::err_text(err),
            }
        })
    }
}

fn resolve_web_registry(ctx: &ToolContext) -> WebProviderRegistry {
    if let Some(rt) = &ctx.web_runtime {
        return rt.resolve_registry();
    }
    WebRuntime::from_registry(WebProviderRegistry::from_config(
        WebConfig::default(),
        None,
        BTreeMap::new(),
    ))
    .resolve_registry()
}

fn extract_string_array(val: &Value) -> Vec<String> {
    val.as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn clip_output_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let head: String = text.chars().take(max_chars).collect();
    format!("{head}\n...(search output truncated at {max_chars} chars)")
}
