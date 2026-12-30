//! 【内置内核】【网络搜索与抓取端到端回归测试】验证：
//! 1. DeepSeek 官方 `/v1/tools/search`（含运算符拼装与 429 自动重试）与 `/v1/tools/fetch` 协议对接；
//! 2. `web_fetch` 在 DeepSeek 未配置或 404 时自动回退 `direct_http`（含 302 重定向与 HTML 转正文），并验证默认 SSRF 拦截；
//! 3. `WebProviderFactory` + `WebSearchProvider` 自定义第三方搜索供应商扩展、回退链与显式 `provider` 切换；
//! 4. `models.json` 复用 `providers.deepseek.apiKey` 零重复配置以及 Code Mode 命名空间集成。

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::watch;

use crate::kernel::BuiltinLaunchConfig;
use crate::kernel::agent::runtime_config::SharedRuntimeConfig;
use crate::kernel::tools::exposure::{ToolMode, ToolPolicyConfig};
use crate::kernel::tools::router::ToolRouter;
use crate::kernel::tools::web::{
    BuiltWebProvider, DEEPSEEK_PROVIDER_ID, DirectHttpFetchProvider, KeenableWebProvider,
    WebConfig, WebFetchRequest, WebFetchTool, WebProviderEntry, WebProviderError,
    WebProviderFactory, WebProviderKind, WebProviderRegistry, WebRuntime, WebSearchItem,
    WebSearchProvider, WebSearchRequest, WebSearchResponse, WebSearchTool,
};
use crate::kernel::tools::{BoxFuture, KernelTool, ToolContext, ToolRegistry};

use super::tests_unit_helpers::make_tool_ctx;

fn make_web_ctx(runtime: Arc<WebRuntime>) -> ToolContext {
    let mut ctx = make_tool_ctx(PathBuf::from("/tmp"));
    ctx.web_runtime = Some(runtime);
    ctx
}

async fn read_http_request(stream: &mut tokio::net::TcpStream) -> (String, String, String) {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let header_end = loop {
        let n = stream.read(&mut chunk).await.unwrap_or(0);
        if n == 0 {
            break buf.len();
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
    };
    let head = String::from_utf8_lossy(&buf[..header_end]).into_owned();
    let content_len = head
        .lines()
        .find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.trim()
                .eq_ignore_ascii_case("content-length")
                .then(|| v.trim().parse::<usize>().ok())
                .flatten()
        })
        .unwrap_or(0);
    while buf.len() < header_end + content_len {
        let n = stream.read(&mut chunk).await.unwrap_or(0);
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    let first_line = head.lines().next().unwrap_or("").to_string();
    let body = String::from_utf8_lossy(&buf[header_end..buf.len().min(header_end + content_len)])
        .into_owned();
    (first_line, head, body)
}

#[tokio::test]
async fn deepseek_search_and_fetch_protocol_operators_and_429_retry() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let search_hits = Arc::new(AtomicUsize::new(0));
    let search_hits_srv = Arc::clone(&search_hits);

    let server = tokio::spawn(async move {
        for _ in 0..3 {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let (first, head, body) = read_http_request(&mut stream).await;
            let has_bearer = head.lines().any(|l| {
                l.to_ascii_lowercase()
                    .starts_with("authorization: bearer sk-ds-test")
            });
            if !has_bearer {
                let resp = "HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\nContent-Length: 42\r\nConnection: close\r\n\r\n{\"error\":{\"message\":\"invalid bearer key\"}}";
                let _ = stream.write_all(resp.as_bytes()).await;
                continue;
            }

            if first.starts_with("POST /v1/tools/search ") {
                let n = search_hits_srv.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    let err_body = r#"{"error":{"message":"rate limit exceeded","type":"rate_limit_error","param":null,"code":"rate_limit_error"}}"#;
                    let resp = format!(
                        "HTTP/1.1 429 Too Many Requests\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{err_body}",
                        err_body.len()
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                    continue;
                }
                let parsed: Value = serde_json::from_str(&body).unwrap();
                assert_eq!(parsed["count"], 3);
                assert_eq!(parsed["ori_question"], "DeepSeek search guide");
                assert_eq!(parsed["need_content"], false);
                let q = parsed["query"].as_str().unwrap();
                assert!(q.contains("site:docs.rs OR site:github.com"), "query={q}");
                assert!(q.contains("-site:spam.io"), "query={q}");
                assert!(q.contains("lang:zh,en"), "query={q}");
                assert!(q.contains("after:2025-01-01"), "query={q}");

                let ok_body = serde_json::to_string(&json!({
                    "results": [
                        {
                            "rerank_score": 2.65,
                            "title": "DeepSeek Search & Fetch",
                            "url": "https://api-docs.deepseek.com/guides/search/",
                            "snippet": "Official search endpoint guide.",
                            "summary": "DeepSeek provides POST /v1/tools/search and /v1/tools/fetch.",
                            "content": "",
                            "site_name": "DeepSeek API Docs",
                            "site_icon": null,
                            "date": "2026-11-18T00:00:00+00:00",
                            "authority": 4
                        }
                    ]
                }))
                .unwrap();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{ok_body}",
                    ok_body.len()
                );
                let _ = stream.write_all(resp.as_bytes()).await;
            } else if first.starts_with("POST /v1/tools/fetch ") {
                let parsed: Value = serde_json::from_str(&body).unwrap();
                assert_eq!(
                    parsed["url"],
                    "https://api-docs.deepseek.com/guides/search/"
                );
                let ok_body = serde_json::to_string(&json!({
                    "title": "Search & Fetch | DeepSeek API Docs",
                    "content": "# Search & Fetch\n\nBoth Search and Fetch APIs use Bearer auth."
                }))
                .unwrap();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{ok_body}",
                    ok_body.len()
                );
                let _ = stream.write_all(resp.as_bytes()).await;
            }
        }
    });

    let mut cfg = WebConfig::default();
    cfg.providers.insert(
        DEEPSEEK_PROVIDER_ID.into(),
        WebProviderEntry {
            kind: Some(WebProviderKind::Deepseek),
            enabled: true,
            base_url: Some(format!("http://{addr}")),
            api_key: Some("sk-ds-test".into()),
            ..WebProviderEntry::default()
        },
    );
    let runtime = Arc::new(WebRuntime::from_registry(WebProviderRegistry::from_config(
        cfg,
        None,
        BTreeMap::new(),
    )));

    // 1. 验证 `web_search` 命中 429 后自动重试并解析 DeepSeek 返回字段
    let search_out = WebSearchTool
        .execute(
            "ws-1",
            json!({
                "query": "DeepSeek V4",
                "count": 3,
                "ori_question": "DeepSeek search guide",
                "include_domains": ["docs.rs", "github.com"],
                "exclude_domains": ["spam.io"],
                "languages": ["zh", "en"],
                "after": "2025-01-01"
            }),
            make_web_ctx(Arc::clone(&runtime)),
        )
        .await;
    assert!(
        !search_out.is_error,
        "search failed: {}",
        search_out.display_output
    );
    assert_eq!(
        search_hits.load(Ordering::SeqCst),
        2,
        "429 后必须自动重试 1 次"
    );
    let parsed_search: Value = serde_json::from_str(&search_out.display_output).unwrap();
    assert_eq!(parsed_search["provider"], "deepseek");
    assert_eq!(parsed_search["results"][0]["authority"], 4);
    assert_eq!(
        parsed_search["results"][0]["url"],
        "https://api-docs.deepseek.com/guides/search/"
    );

    // 2. 验证 `web_fetch` 对接 `/v1/tools/fetch` 并返回标题与 Markdown 正文
    let fetch_out = WebFetchTool
        .execute(
            "wf-1",
            json!({ "url": "https://api-docs.deepseek.com/guides/search/" }),
            make_web_ctx(runtime),
        )
        .await;
    assert!(
        !fetch_out.is_error,
        "fetch failed: {}",
        fetch_out.display_output
    );
    assert!(
        fetch_out
            .display_output
            .contains("Title: Search & Fetch | DeepSeek API Docs")
    );
    assert!(fetch_out.display_output.contains("Provider: deepseek"));
    assert!(fetch_out.display_output.contains("# Search & Fetch"));

    let _ = server.await;
}

#[tokio::test]
async fn fetch_falls_back_to_direct_http_on_unconfigured_deepseek_and_guards_ssrf() {
    // 1. 默认 `DirectHttpFetchProvider` 必须拦截回环与云元数据 SSRF 地址
    let strict_reg = WebProviderRegistry::from_config(WebConfig::default(), None, BTreeMap::new());
    let strict_rt = Arc::new(WebRuntime::from_registry(strict_reg));
    let ssrf_out = WebFetchTool
        .execute(
            "wf-ssrf",
            json!({ "url": "http://127.0.0.1:9999/secret", "provider": "direct_http" }),
            make_web_ctx(strict_rt),
        )
        .await;
    assert!(ssrf_out.is_error);
    assert!(
        ssrf_out.display_output.contains("SSRF"),
        "expected SSRF error: {}",
        ssrf_out.display_output
    );

    // 2. 启动本地测试 HTTP 服务（首跳 302 重定向到 HTML 页），验证 DeepSeek 缺密钥时自动回退至 direct_http
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        for _ in 0..2 {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let (first, _, _) = read_http_request(&mut stream).await;
            if first.starts_with("GET /redirect ") {
                let resp = "HTTP/1.1 302 Found\r\nLocation: /article\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                let _ = stream.write_all(resp.as_bytes()).await;
            } else {
                let html = "<!doctype html><html><head><title>Fallback Page</title></head><body><script>bad()</script><h1>Hello Direct</h1><p>Works without key.</p></body></html>";
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{html}",
                    html.len()
                );
                let _ = stream.write_all(resp.as_bytes()).await;
            }
        }
    });

    // 构造 DeepSeek 未配置密钥（显式禁用回落 env：指向无效端口以模拟不可用）+ direct_http 回退
    let mut cfg = WebConfig::default();
    cfg.providers.insert(
        DEEPSEEK_PROVIDER_ID.into(),
        WebProviderEntry {
            kind: Some(WebProviderKind::Deepseek),
            enabled: true,
            base_url: Some("http://127.0.0.1:1".into()),
            api_key: Some("".into()),
            ..WebProviderEntry::default()
        },
    );
    let mut reg = WebProviderRegistry::from_config(cfg, None, BTreeMap::new());
    reg.register_fetch_provider(Arc::new(
        DirectHttpFetchProvider::new_allow_loopback_for_test("direct_http", Duration::from_secs(5)),
    ));
    let rt = Arc::new(WebRuntime::from_registry(reg));

    let out = WebFetchTool
        .execute(
            "wf-fb",
            json!({ "url": format!("http://{addr}/redirect") }),
            make_web_ctx(rt),
        )
        .await;
    assert!(
        !out.is_error,
        "fallback fetch failed: {}",
        out.display_output
    );
    assert!(
        out.display_output
            .contains("Provider: direct_http (fallback)")
    );
    assert!(out.display_output.contains("Title: Fallback Page"));
    assert!(out.display_output.contains("# Hello Direct"));
    assert!(!out.display_output.contains("bad()"));

    let _ = srv.await;
}

struct MockCustomSearchProvider {
    id: String,
    depth: String,
}

impl WebSearchProvider for MockCustomSearchProvider {
    fn id(&self) -> &str {
        &self.id
    }

    fn display_name(&self) -> &str {
        "Mock Tavily Provider"
    }

    fn search<'a>(
        &'a self,
        req: &'a WebSearchRequest,
        _cancel: watch::Receiver<bool>,
    ) -> BoxFuture<'a, Result<WebSearchResponse, WebProviderError>> {
        Box::pin(async move {
            Ok(WebSearchResponse {
                provider: self.id.clone(),
                query: req.query.clone(),
                results: vec![WebSearchItem {
                    title: format!("Custom hit ({})", self.depth),
                    url: "https://example.org/custom".into(),
                    snippet: format!("Matched {}", req.query),
                    summary: None,
                    content: None,
                    site_name: Some("Example".into()),
                    published_at: None,
                    score: Some(1.9),
                    authority: Some(3),
                }],
            })
        })
    }
}

struct MockCustomFactory;

impl WebProviderFactory for MockCustomFactory {
    fn build(
        &self,
        id: &str,
        entry: &WebProviderEntry,
        _default_timeout_secs: u64,
    ) -> Result<BuiltWebProvider, String> {
        let depth = entry
            .extra
            .get("search_depth")
            .and_then(Value::as_str)
            .unwrap_or("basic")
            .to_string();
        Ok(BuiltWebProvider {
            search: Some(Arc::new(MockCustomSearchProvider {
                id: id.to_string(),
                depth,
            })),
            fetch: None,
        })
    }
}

#[tokio::test]
async fn extensible_custom_provider_factory_and_fallback_chain_work_seamlessly() {
    let mut cfg = WebConfig {
        search_provider: DEEPSEEK_PROVIDER_ID.into(),
        fallback_search_providers: vec!["my_tavily".into()],
        ..WebConfig::default()
    };
    // 令默认 deepseek 指向不可达本地端口，验证自动降级到自定义工厂注册的第三方供应商
    cfg.providers.insert(
        DEEPSEEK_PROVIDER_ID.into(),
        WebProviderEntry {
            kind: Some(WebProviderKind::Deepseek),
            enabled: true,
            base_url: Some("http://127.0.0.1:1".into()),
            api_key: Some("sk-dummy".into()),
            timeout_secs: Some(3),
            ..WebProviderEntry::default()
        },
    );
    let mut extra = BTreeMap::new();
    extra.insert("search_depth".into(), json!("advanced"));
    cfg.providers.insert(
        "my_tavily".into(),
        WebProviderEntry {
            kind: Some(WebProviderKind::Custom("tavily_mock".into())),
            enabled: true,
            extra,
            ..WebProviderEntry::default()
        },
    );

    let shared = SharedRuntimeConfig::new(BuiltinLaunchConfig {
        ephemeral: true,
        web: Some(cfg),
        ..BuiltinLaunchConfig::default()
    });
    let web_rt = Arc::new(WebRuntime::from_shared_config(shared));
    web_rt.register_factory("tavily_mock", Arc::new(MockCustomFactory));

    // 1. 不指定 provider：deepseek 连接失败后自动回退到 my_tavily
    let fb_out = WebSearchTool
        .execute(
            "ws-fb",
            json!({ "query": "rust async traits" }),
            make_web_ctx(Arc::clone(&web_rt)),
        )
        .await;
    assert!(
        !fb_out.is_error,
        "fallback search failed: {}",
        fb_out.display_output
    );
    let fb_val: Value = serde_json::from_str(&fb_out.display_output).unwrap();
    assert_eq!(fb_val["provider"], "my_tavily");
    assert_eq!(fb_val["fallback_used"], true);
    assert_eq!(fb_val["results"][0]["title"], "Custom hit (advanced)");
    assert_eq!(fb_val["attempts"].as_array().unwrap().len(), 2);

    // 2. 显式指定 provider: "my_tavily" 直接命中，无回退开销
    let direct_out = WebSearchTool
        .execute(
            "ws-direct",
            json!({ "query": "tokio select", "provider": "my_tavily" }),
            make_web_ctx(web_rt),
        )
        .await;
    assert!(!direct_out.is_error);
    let direct_val: Value = serde_json::from_str(&direct_out.display_output).unwrap();
    assert_eq!(direct_val["provider"], "my_tavily");
    assert_eq!(direct_val["fallback_used"], false);
}

#[test]
fn models_json_reuses_deepseek_key_and_exposes_web_namespace_in_code_mode() {
    let dir = std::env::temp_dir().join(format!(
        "sai-web-config-test-{}-{}",
        std::process::id(),
        rand::random::<u32>()
    ));
    let _ = std::fs::create_dir_all(&dir);
    let models_path = dir.join("models.json");
    std::fs::write(
        &models_path,
        r#"{
            "providers": {
                "deepseek": {
                    "baseUrl": "https://api.deepseek.com",
                    "apiKey": "sk-inherited-from-models-json",
                    "models": [{ "id": "deepseek-chat" }]
                }
            }
        }"#,
    )
    .unwrap();

    let shared = SharedRuntimeConfig::new(BuiltinLaunchConfig {
        ephemeral: true,
        models_path: Some(models_path),
        ..BuiltinLaunchConfig::default()
    });
    assert_eq!(
        shared
            .with_registry(|r| r.provider_api_key("deepseek"))
            .as_deref(),
        Some("sk-inherited-from-models-json")
    );

    // 验证 web_search 与 web_fetch 注册在 ToolRegistry，且在 Code Mode 中归属 `web` 命名空间
    let reg = ToolRegistry::default_coding_tools();
    let router = ToolRouter::build(
        &reg,
        &ToolPolicyConfig {
            mode: ToolMode::CodeMode,
            ..ToolPolicyConfig::default()
        },
        false,
    );
    let catalog = router.code_mode_catalog();
    assert!(
        catalog
            .iter()
            .any(|e| e.tool_name == "web_search" && e.namespace == "web")
    );
    assert!(
        catalog
            .iter()
            .any(|e| e.tool_name == "web_fetch" && e.namespace == "web")
    );
    assert!(!WebSearchTool.is_read_only_prefetch_safe());
    assert!(!WebFetchTool.is_read_only_prefetch_safe());

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn keenable_search_fetch_protocol_keyless_public_and_config_roundtrip() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        for _ in 0..3 {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let (first, head, body) = read_http_request(&mut stream).await;
            let lower_head = head.to_ascii_lowercase();
            let parsed: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
            let ok_body = if first.starts_with("POST /v1/search ") {
                assert!(
                    lower_head.contains("x-api-key: keen-test-key"),
                    "missing X-API-Key header: {head}"
                );
                assert_eq!(parsed["max_results"], 2);
                assert_eq!(parsed["site"], "docs.rs");
                assert_eq!(parsed["exclude_domains"][0], "spam.example");
                assert_eq!(parsed["published_after"], "2026-01-01");
                assert_eq!(parsed["mode"], "realtime");
                assert_eq!(parsed["snippet_max_length"], 300);
                assert_eq!(parsed["disable_cards"], true);
                assert_eq!(parsed["moderation"], "moderate");
                assert_eq!(parsed["objective"], "Keanble docs lookup");
                serde_json::to_string(&json!({
                    "query": "rust async",
                    "mode": "realtime",
                    "results": [
                        {
                            "title": "Rust Async",
                            "url": "https://docs.rs/tokio/latest/tokio/",
                            "snippet": "Async runtime docs",
                            "published_at": "2026-05-01T00:00:00Z"
                        }
                    ]
                }))
                .unwrap()
            } else if first.starts_with("POST /v1/fetch ") {
                assert!(lower_head.contains("x-api-key: keen-test-key"));
                assert_eq!(parsed["urls"][0], "https://docs.rs/tokio/latest/tokio/");
                assert_eq!(parsed["content"]["max_chars"], 1200);
                serde_json::to_string(&json!({
                    "results": [
                        {
                            "url": "https://docs.rs/tokio/latest/tokio/",
                            "title": "Tokio Docs",
                            "content": "# Tokio\nAsync runtime",
                            "truncated": false
                        }
                    ]
                }))
                .unwrap()
            } else if first.starts_with("POST /v1/search/public ") {
                assert!(
                    lower_head.contains("x-keenable-title: sai"),
                    "missing keyless title header: {head}"
                );
                assert!(!lower_head.contains("x-api-key:"));
                serde_json::to_string(&json!({
                    "query": "keyless search",
                    "mode": "pro",
                    "results": [
                        { "title": "Keyless", "url": "https://example.com/", "snippet": "ok" }
                    ]
                }))
                .unwrap()
            } else {
                panic!("unexpected request: {first}");
            };
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{ok_body}",
                ok_body.len()
            );
            let _ = stream.write_all(resp.as_bytes()).await;
        }
    });

    let mut extra = BTreeMap::new();
    extra.insert("mode".into(), json!("realtime"));
    extra.insert("snippetMaxLength".into(), json!(300));
    extra.insert("disableCards".into(), json!(true));
    extra.insert("moderation".into(), json!("moderate"));
    let mut cfg = WebConfig {
        search_provider: "keenable".into(),
        fetch_provider: "keenable".into(),
        ..WebConfig::default()
    };
    cfg.providers.insert(
        "keenable".into(),
        WebProviderEntry {
            base_url: Some(format!("http://{addr}")),
            api_key: Some("keen-test-key".into()),
            extra,
            ..WebProviderEntry::default()
        },
    );
    let registry = WebProviderRegistry::from_config(cfg.clone(), None, BTreeMap::new());
    let req = WebSearchRequest {
        query: "rust async".into(),
        count: 2,
        ori_question: Some("Keanble docs lookup".into()),
        localization: None,
        need_content: false,
        include_domains: vec!["https://docs.rs/".into()],
        exclude_domains: vec!["spam.example".into()],
        languages: vec![],
        after: Some("2026-01-01".into()),
        before: None,
        extra: BTreeMap::new(),
    };
    let (tx, rx) = watch::channel(false);
    let _keep_tx = tx;
    let routed = registry.search(&req, Some("keenable"), rx).await.unwrap();
    assert_eq!(routed.response.provider, "keenable");
    assert_eq!(routed.response.results[0].title, "Rust Async");
    assert_eq!(
        routed.response.results[0].site_name.as_deref(),
        Some("docs.rs")
    );
    assert_eq!(
        routed.response.results[0].published_at.as_deref(),
        Some("2026-05-01T00:00:00Z")
    );

    let fetch_req = WebFetchRequest {
        url: "https://docs.rs/tokio/latest/tokio/".into(),
        max_chars: 1200,
    };
    let (_tx2, rx2) = watch::channel(false);
    let fetched = registry
        .fetch(&fetch_req, Some("keenable"), rx2)
        .await
        .unwrap();
    assert_eq!(fetched.response.title, "Tokio Docs");
    assert!(fetched.response.content.contains("Async runtime"));
    assert!(!fetched.response.truncated);

    // 无密钥直连构造器自动走 /v1/search/public 并携带 X-Keenable-Title
    let keyless = KeenableWebProvider::new(
        "keenable_pub",
        Some(&format!("http://{addr}")),
        None,
        Duration::from_secs(10),
    );
    let (_tx3, rx3) = watch::channel(false);
    let keyless_resp = keyless.search(&req, rx3).await.unwrap();
    assert_eq!(keyless_resp.provider, "keenable_pub");
    assert_eq!(keyless_resp.results[0].title, "Keyless");
    server.await.unwrap();

    // 配置加载与持久化往返保留 Keenable 密钥和扩展参数
    let dir = std::env::temp_dir().join(format!(
        "sai-web-config-roundtrip-{}-{}",
        std::process::id(),
        rand::random::<u32>()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("models.json");
    let saved = crate::kernel::config_store::save_web_config(&path, &cfg).unwrap();
    assert_eq!(saved.search_provider, "keenable");
    let loaded = crate::kernel::config_store::load_web_config(Some(&path));
    assert_eq!(
        loaded.providers["keenable"].api_key.as_deref(),
        Some("keen-test-key")
    );
    assert_eq!(
        loaded.providers["keenable"].extra["mode"],
        json!("realtime")
    );
    let _ = std::fs::remove_dir_all(&dir);
}
