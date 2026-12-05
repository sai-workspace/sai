//! 【供应商接入】【配置持久化、思考变体收敛与内核热重载集成测试】

use std::collections::HashMap;
use std::time::Duration;

use tokio::sync::mpsc;

use crate::acp::{AcpCommand, AcpEvent};
use crate::kernel::ai::{ModelCost, ModelSpec, ThinkingLevel, WireApi};
use crate::kernel::config_store::{
    list_configured_providers, read_models_file, upsert_provider_models,
};
use crate::kernel::discovery::DiscoveredModel;
use crate::kernel::{BuiltinBackend, BuiltinLaunchConfig};

fn temp_test_dir(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "sai-connect-test-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    let _ = std::fs::create_dir_all(&dir);
    dir
}

#[test]
fn model_spec_effective_thinking_levels_and_nearest_clamp() {
    let mut model = ModelSpec {
        id: "demo-r1".into(),
        name: "Demo R1".into(),
        api: WireApi::OpenAiCompletions,
        provider: "demo".into(),
        base_url: "https://example.com/v1".into(),
        reasoning: true,
        thinking_levels: vec![
            ThinkingLevel::Off,
            ThinkingLevel::Low,
            ThinkingLevel::High,
        ],
        supports_images: false,
        context_window: 128_000,
        context_limit: None,
        max_tokens: 16_384,
        cache_retention: crate::kernel::ai::CacheRetention::Short,
        cost: ModelCost::default(),
        headers: HashMap::new(),
        api_key_env: None,
        api_key_literal: None,
    };

    assert_eq!(
        model.effective_thinking_levels(),
        vec![ThinkingLevel::Off, ThinkingLevel::Low, ThinkingLevel::High]
    );
    assert_eq!(model.clamp_thinking(ThinkingLevel::Max), ThinkingLevel::High);
    assert_eq!(model.clamp_thinking(ThinkingLevel::Minimal), ThinkingLevel::Low);
    assert_eq!(model.clamp_thinking(ThinkingLevel::Off), ThinkingLevel::Off);

    model.reasoning = false;
    model.thinking_levels.clear();
    assert_eq!(model.effective_thinking_levels(), vec![ThinkingLevel::Off]);
    assert_eq!(model.clamp_thinking(ThinkingLevel::High), ThinkingLevel::Off);
}

#[test]
fn upsert_provider_models_preserves_other_providers_and_headers() {
    let dir = temp_test_dir("upsert");
    let path = dir.join("models.json");

    // 1. 写入初始配置（含另一个供应商与自定义 Header）
    let seed = serde_json::json!({
        "providers": {
            "other": {
                "baseUrl": "https://other.example.com/v1",
                "api": "openai-completions",
                "models": [{ "id": "other-1" }]
            },
            "relay": {
                "baseUrl": "https://old.relay.dev/v1",
                "api": "openai-completions",
                "headers": { "X-Custom-Tenant": "team-a" },
                "models": []
            }
        }
    });
    std::fs::write(&path, serde_json::to_string_pretty(&seed).unwrap()).unwrap();

    // 2. 通过 upsert_provider_models 更新 relay 并保留 other 与自定义 Header
    let discovered = vec![DiscoveredModel {
        id: "claude-opus-4-5".into(),
        name: "Claude Opus 4.5".into(),
        context_window: 200_000,
        max_tokens: 64_000,
        reasoning: true,
        thinking_levels: vec![
            ThinkingLevel::Off,
            ThinkingLevel::Low,
            ThinkingLevel::Medium,
            ThinkingLevel::High,
            ThinkingLevel::Max,
        ],
        supports_images: true,
        cost: ModelCost {
            input: 5.0,
            output: 25.0,
            cache_read: 0.5,
            cache_write: 6.25,
        },
        is_non_chat: false,
        selected: true,
        ..DiscoveredModel::default()
    }];
    upsert_provider_models(
        &path,
        "relay",
        "https://new.relay.dev/v1",
        WireApi::AnthropicMessages,
        Some("sk-relay-secret".into()),
        &discovered,
        Some("claude-opus-4-5"),
    )
    .expect("应成功写入 models.json");

    let doc = read_models_file(&path).expect("应成功回读 models.json");
    assert_eq!(doc.default_provider.as_deref(), Some("relay"));
    assert_eq!(doc.default_model.as_deref(), Some("claude-opus-4-5"));
    assert!(doc.providers.contains_key("other"), "其他供应商应原样保留");

    let relay = doc.providers.get("relay").expect("relay 供应商应存在");
    assert_eq!(relay.base_url.as_deref(), Some("https://new.relay.dev/v1"));
    assert_eq!(relay.api, Some(WireApi::AnthropicMessages));
    assert_eq!(
        relay.headers.get("X-Custom-Tenant").map(String::as_str),
        Some("team-a")
    );
    assert_eq!(relay.models.len(), 1);
    assert_eq!(relay.models[0].context_window, Some(200_000));
    assert_eq!(relay.models[0].thinking_levels.len(), 5);

    let summaries = list_configured_providers(Some(&path));
    assert_eq!(summaries.len(), 2);

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn builtin_backend_hot_reloads_connected_models_without_losing_session() {
    let dir = temp_test_dir("hot-reload");
    let models_path = dir.join("models.json");
    let sessions_dir = dir.join("sessions");

    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel::<AcpEvent>();
    let backend = BuiltinBackend::spawn(
        dir.to_string_lossy().into_owned(),
        Vec::new(),
        BuiltinLaunchConfig {
            models_path: Some(models_path.clone()),
            sessions_dir: Some(sessions_dir),
            ..BuiltinLaunchConfig::default()
        },
        ev_tx,
    )
    .expect("应启动内置内核");

    // 1. 等待 Initialized 后发送 NewSession，获取初始 SessionReady
    let mut initialized = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Some(AcpEvent::Initialized { .. })) =
            tokio::time::timeout(Duration::from_millis(500), ev_rx.recv()).await
        {
            initialized = true;
            break;
        }
    }
    assert!(initialized, "应收到初始 Initialized");
    backend.send(AcpCommand::NewSession {
        cwd: dir.to_string_lossy().into_owned(),
    });

    let mut session_id = String::new();
    let ready_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < ready_deadline {
        if let Ok(Some(AcpEvent::SessionReady { session_id: sid, .. })) =
            tokio::time::timeout(Duration::from_millis(500), ev_rx.recv()).await
        {
            session_id = sid;
            break;
        }
    }
    assert!(!session_id.is_empty(), "应收到初始 SessionReady");

    // 2. 模拟 /connect 写入全新中转站供应商与受限思考变体模型
    let new_models = vec![DiscoveredModel {
        id: "custom-r1".into(),
        name: "Custom R1".into(),
        context_window: 256_000,
        max_tokens: 32_768,
        reasoning: true,
        thinking_levels: vec![ThinkingLevel::Off, ThinkingLevel::Low, ThinkingLevel::High],
        supports_images: false,
        cost: ModelCost::default(),
        is_non_chat: false,
        selected: true,
        ..DiscoveredModel::default()
    }];
    upsert_provider_models(
        &models_path,
        "myrelay",
        "https://relay.local/v1",
        WireApi::OpenAiCompletions,
        Some("sk-test-token".into()),
        &new_models,
        Some("custom-r1"),
    )
    .expect("应成功写入临时 models.json");

    // 3. 发送热重载指令，验证原地更新模型目录且不丢失会话
    backend.send(AcpCommand::SetConfigOption {
        session_id: session_id.clone(),
        config_id: "__reload_models__".into(),
        value: "myrelay/custom-r1".into(),
    });

    let mut updated_opts = None;
    let reload_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < reload_deadline {
        if let Ok(Some(AcpEvent::ConfigUpdated(opts))) =
            tokio::time::timeout(Duration::from_millis(500), ev_rx.recv()).await
        {
            updated_opts = Some(opts);
            break;
        }
    }
    let opts = updated_opts.expect("热重载后应广播 AcpEvent::ConfigUpdated");
    let model_opt = opts.iter().find(|c| c.id == "model").expect("应包含 model 配置项");
    assert_eq!(model_opt.current_value, "myrelay/custom-r1");

    let effort_opt = opts
        .iter()
        .find(|c| c.id == "thought_level")
        .expect("应包含 thought_level 配置项");
    let effort_values: Vec<&str> = effort_opt.options.iter().map(|o| o.value.as_str()).collect();
    assert_eq!(effort_values, vec!["off", "low", "high"]);

    backend.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn upsert_and_registry_preserve_per_model_api_and_base_url_overrides() {
    use crate::kernel::config::ModelRegistry;

    let dir = temp_test_dir("opencode-go-multi-proto");
    let models_path = dir.join("models.json");
    let models = vec![
        DiscoveredModel {
            id: "deepseek-v4.1-flash".into(),
            name: "DeepSeek V4.1 Flash".into(),
            api: Some(WireApi::OpenAiCompletions),
            base_url: Some("https://opencode.ai/inference/go/openai/v1".into()),
            context_window: 1_000_000,
            max_tokens: 384_000,
            reasoning: true,
            thinking_levels: vec![ThinkingLevel::Low, ThinkingLevel::High, ThinkingLevel::Max],
            supports_images: true,
            cost: ModelCost::default(),
            is_non_chat: false,
            selected: true,
        },
        DiscoveredModel {
            id: "qwen4-max".into(),
            name: "Qwen4 Max".into(),
            api: Some(WireApi::AnthropicMessages),
            base_url: Some("https://opencode.ai/inference/go/anthropic/v1".into()),
            context_window: 1_000_000,
            max_tokens: 262_144,
            reasoning: true,
            thinking_levels: vec![
                ThinkingLevel::Off,
                ThinkingLevel::Low,
                ThinkingLevel::High,
                ThinkingLevel::XHigh,
            ],
            supports_images: true,
            cost: ModelCost::default(),
            is_non_chat: false,
            selected: true,
        },
        DiscoveredModel {
            id: "gemini-4-argon".into(),
            name: "Gemini 4 Argon".into(),
            api: Some(WireApi::GoogleGenerativeAi),
            base_url: Some("https://opencode.ai/inference/go/google/v1beta".into()),
            context_window: 1_048_576,
            max_tokens: 65_536,
            reasoning: true,
            thinking_levels: vec![ThinkingLevel::Low, ThinkingLevel::Medium, ThinkingLevel::High],
            supports_images: true,
            cost: ModelCost::default(),
            is_non_chat: false,
            selected: true,
        },
    ];

    upsert_provider_models(
        &models_path,
        "opencode-go",
        "https://opencode.ai/zen/go/v1",
        WireApi::OpenAiCompletions,
        Some("oc_sk_demo".into()),
        &models,
        Some("deepseek-v4.1-flash"),
    )
    .expect("应成功写入多协议 opencode-go 配置");

    let launch = BuiltinLaunchConfig {
        models_path: Some(models_path),
        ..BuiltinLaunchConfig::default()
    };
    let reg = ModelRegistry::load(&launch);
    let ds = reg.find("opencode-go/deepseek-v4.1-flash").unwrap();
    assert_eq!(ds.api, WireApi::OpenAiCompletions);
    assert_eq!(ds.base_url, "https://opencode.ai/inference/go/openai/v1");

    let qw = reg.find("opencode-go/qwen4-max").unwrap();
    assert_eq!(qw.api, WireApi::AnthropicMessages);
    assert_eq!(qw.base_url, "https://opencode.ai/inference/go/anthropic/v1");

    let gm = reg.find("opencode-go/gemini-4-argon").unwrap();
    assert_eq!(gm.api, WireApi::GoogleGenerativeAi);
    assert_eq!(gm.base_url, "https://opencode.ai/inference/go/google/v1beta");

    let _ = std::fs::remove_dir_all(&dir);
}
