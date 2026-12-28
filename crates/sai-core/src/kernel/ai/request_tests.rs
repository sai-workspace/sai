//! 【模型请求】【回归验证】检查两级配置、协议发包、模型隔离与重试取消。

use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

use super::{
    HttpLlmClient, LlmClient, LlmContext, RequestConfig, StopReason, StreamOptions, WireApi,
};
use crate::kernel::BuiltinLaunchConfig;
use crate::kernel::config::ModelRegistry;
use crate::kernel::config_store::{
    ModelsFile, ProviderRequests, read_models_file, save_request_config, upsert_provider_models,
};
use crate::kernel::discovery::{
    DiscoveredModel, ProtocolChoice, probe_single_model_with_request, refresh_provider_models,
    targets::provider_targets,
};
use crate::kernel::tests_unit_helpers::sample_model;

/// 【模型请求】【测试输入】无参数，返回含同名头、嵌套参数和独立重试次数的配置。
fn fixture() -> Value {
    json!({"providers":{"relay":{
        "baseUrl":"http://127.0.0.1/v1", "headers":{"X-Shared":"shared", "X-Choice":"base"},
        "extraBody":{"temperature":0.2,"nested":{"base":true,"choice":1}, "arr":[1]},
        "timeoutSeconds":12,"maxRetries":2,
        "models":[{"id":"first","headers":{"x-choice":"local", "X-Only":"first"},
            "extraBody":{"nested":{"choice":0},"arr":[2,3]},"maxRetries":0}, {"id":"second"}]
    }}})
}

#[test]
fn independent_requests_keep_headers_and_nested_fields_isolated() {
    let file: ModelsFile = serde_json::from_value(fixture()).unwrap();
    let target = provider_targets(&file).remove("relay").unwrap();
    assert_eq!(target.request.headers.len(), 2);
    let registry = ModelRegistry::from_config(&BuiltinLaunchConfig::default(), Some(file));
    let first = registry.find("relay/first").unwrap();
    assert_eq!(first.request.headers.len(), 3);
    assert_eq!(first.request.headers["x-choice"], "local");
    assert_eq!(first.request.timeout_seconds, Some(12));
    assert_eq!(first.request.max_retries, Some(0));
    assert_eq!(
        first.request.extra_body["nested"],
        json!({"base": true, "choice":0})
    );
    assert_eq!(first.request.extra_body["arr"], json!([2, 3]));
    for id in ["relay/second", "relay/derived"] {
        assert_eq!(registry.find_or_derive(id).unwrap().request, target.request);
    }
}

#[test]
fn request_edits_round_trip_without_flattening_inherited_fields() {
    let dir = std::env::temp_dir().join(format!("sai-request-{}", rand::random::<u64>()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("models.json");
    std::fs::write(&path, fixture().to_string()).unwrap();
    let provider =
        RequestConfig::from_fields([r#"{"X-Env":"$HOME"}"#, r#"{"temperature":0.6}"#, "35", "1"])
            .unwrap();
    save_request_config(&path, "relay", None, provider.clone()).unwrap();
    let models = ["first", "second"].map(|id| DiscoveredModel {
        id: id.into(),
        name: id.into(),
        ..Default::default()
    });
    upsert_provider_models(
        &path,
        "relay",
        "http://localhost",
        WireApi::OpenAiCompletions,
        None,
        &models,
        None,
    )
    .unwrap();
    let file = read_models_file(&path).unwrap();
    let requests = ProviderRequests::from_entry(&file.providers["relay"]);
    assert_eq!(requests.provider, provider);
    assert_eq!(requests.model("FIRST").timeout_seconds, None);
    assert_eq!(requests.effective("first").max_retries, Some(0));
    assert_eq!(requests.effective("second").max_retries, Some(1));
    if let Ok(home) = std::env::var("HOME") {
        assert_eq!(requests.effective("first").headers["X-Env"], home);
    }
    save_request_config(&path, "relay", Some("first"), RequestConfig::default()).unwrap();
    let saved: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    let entry = &saved["providers"]["relay"];
    assert_eq!(entry["headers"]["X-Env"], "$HOME");
    assert!(entry["models"][0].get("maxRetries").is_none());
    assert!(entry["models"][0].get("extraBody").is_none());
    assert!(entry["models"][0].get("headers").is_none());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn invalid_or_ambiguous_request_values_are_rejected_without_echoing_secrets() {
    for fields in [
        [r#"{"invalid name":"secret"}"#, "", "", ""],
        [r#"{"X-A":"secret","x-a":"other"}"#, "", "", ""],
        [r#"{"X-A":"secret\nvalue"}"#, "", "", ""],
        [r#"{"X-A":1}"#, "", "", ""],
        ["", r#"{"stream":false}"#, "", ""],
        ["", "[]", "", ""],
        ["", "", "0", ""],
        ["", "", "", "-1"],
    ] {
        assert!(
            !format!("{:?}", RequestConfig::from_fields(fields).unwrap_err()).contains("secret")
        );
    }
    let config =
        RequestConfig::from_fields([r#"{"X-A":"secret"}"#, r#"{"a":"secret"}"#, "", "0"]).unwrap();
    assert!(!format!("{config:?}").contains("secret"));
    assert_eq!(
        RequestConfig::from_fields(config.fields().each_ref().map(String::as_str)).unwrap(),
        config
    );
}

/// 【模型请求】【本地服务】从 stream 完整读取一次请求，返回小写请求头与未修改的 JSON 正文。
async fn capture(stream: &mut TcpStream) -> (String, Value) {
    let mut reader = BufReader::new(stream);
    let mut headers = String::new();
    let mut length = 0;
    loop {
        let mut line = String::new();
        assert_ne!(reader.read_line(&mut line).await.unwrap(), 0);
        if line == "\r\n" {
            break;
        }
        let line = line.to_ascii_lowercase();
        if let Some(n) = line.strip_prefix("content-length:") {
            length = n.trim().parse().unwrap();
        }
        headers.push_str(&line);
    }
    let mut bytes = vec![0; length];
    reader.read_exact(&mut bytes).await.unwrap();
    (
        headers,
        if length == 0 {
            Value::Null
        } else {
            serde_json::from_slice(&bytes).unwrap()
        },
    )
}

/// 【模型请求】【模拟响应】向 stream 返回指定状态码 code 和 body，跳过实际退避等待，无返回值。
async fn respond(stream: &mut TcpStream, code: u16, body: &str) {
    let response = format!(
        "HTTP/1.1 {code} Test\r\nRetry-After: 0\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(response.as_bytes()).await.unwrap();
}

/// 【模型请求】【协议输入】无参数，返回相同的最小会话上下文。
fn context() -> LlmContext {
    LlmContext {
        system_prompt: "test".into(),
        messages: Vec::new(),
        tools: Vec::new(),
    }
}

#[tokio::test]
async fn all_protocols_apply_headers_and_body_before_retry() {
    for api in [
        WireApi::OpenAiCompletions,
        WireApi::OpenAiResponses,
        WireApi::AnthropicMessages,
        WireApi::GoogleGenerativeAi,
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut model = sample_model("relay", "demo", api);
        model.base_url = format!("http://{}/v1", listener.local_addr().unwrap());
        model.request = RequestConfig::from_fields([
            r#"{"Authorization":"Custom","X-Api-Key":"Custom","X-Goog-Api-Key":"Custom","User-Agent":"Example"}"#,
            if api == WireApi::GoogleGenerativeAi { r#"{"generationConfig":{"topP":0.4}}"# } else { r#"{"temperature":0.3,"top_p":0.4}"# }, "3", "1"]).unwrap();
        let service = async {
            for code in [429, 200] {
                let (mut stream, _) = listener.accept().await.unwrap();
                let (headers, body) = capture(&mut stream).await;
                for key in ["authorization", "x-api-key", "x-goog-api-key", "user-agent"] {
                    assert_eq!(
                        headers.matches(&format!("\r\n{key}: ")).count(),
                        1,
                        "{api:?}"
                    );
                }
                assert!(!headers.contains("test-key"));
                assert!(headers.contains("user-agent: example"));
                if api == WireApi::GoogleGenerativeAi {
                    assert_eq!(body["generationConfig"]["topP"], 0.4);
                    assert_eq!(body["generationConfig"]["maxOutputTokens"], 8192);
                } else {
                    assert_eq!(body["model"], "demo");
                    assert_eq!(body["stream"], true);
                    assert_eq!(body["temperature"], 0.3);
                    assert_eq!(body["top_p"], 0.4);
                }
                respond(&mut stream, code, "data: [DONE]\n\n").await;
            }
        };
        let client = HttpLlmClient::new();
        let (_tx, rx) = watch::channel(false);
        let ctx = context();
        let options = StreamOptions {
            temperature: Some(0.8),
            ..Default::default()
        };
        let call = client.stream(&model, &ctx, &options, None, rx);
        tokio::time::timeout(Duration::from_secs(6), async {
            tokio::join!(service, call)
        })
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn model_list_never_receives_private_model_settings() {
    let file: ModelsFile = serde_json::from_value(fixture()).unwrap();
    let requests = ProviderRequests::from_entry(&file.providers["relay"]);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let service = async {
        let (mut stream, _) = listener.accept().await.unwrap();
        let (headers, body) = capture(&mut stream).await;
        assert!(headers.contains("x-choice: base") && !headers.contains("x-only"));
        assert!(body.is_null());
        respond(&mut stream, 200, r#"{"data":[{"id":"first"}]}"#).await;
        let (mut stream, _) = listener.accept().await.unwrap();
        let (headers, body) = capture(&mut stream).await;
        assert!(headers.contains("x-only: first") && headers.contains("x-choice: local"));
        assert_eq!(body["nested"], json!({"base":true,"choice":0}));
        assert_eq!(body["stream"], false);
        respond(&mut stream, 503, "busy").await;
    };
    let calls = async {
        let models = refresh_provider_models(
            "relay",
            &url,
            "",
            WireApi::OpenAiCompletions,
            &requests.provider,
        )
        .await
        .unwrap();
        assert_eq!(models.models[0].id, "first");
        let err = probe_single_model_with_request(
            "relay",
            &url,
            "",
            ProtocolChoice::OpenAiCompletions,
            "first",
            &requests.effective("first"),
        )
        .await
        .unwrap_err();
        assert!(err.message.contains("503"));
    };
    tokio::time::timeout(Duration::from_secs(4), async {
        tokio::join!(service, calls)
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn timeout_zero_retries_and_cancellation_bound_real_attempts() {
    for cancel in [false, true] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut model = sample_model("relay", "demo", WireApi::OpenAiCompletions);
        model.base_url = format!("http://{}/v1", listener.local_addr().unwrap());
        model.request.timeout_seconds = Some(1);
        model.request.max_retries = Some(if cancel { 3 } else { 0 });
        let client = HttpLlmClient::new();
        let (tx, rx) = watch::channel(false);
        let ctx = context();
        let options = StreamOptions::default();
        let call = client.stream(&model, &ctx, &options, None, rx);
        tokio::pin!(call);
        let _stream = tokio::select! {
            stream = async {
                let (mut stream,_) = listener.accept().await.unwrap();
                capture(&mut stream).await;
                stream
            } => stream,
            _ = &mut call => panic!("未收到完整请求"),
        };
        if cancel {
            tx.send(true).unwrap();
        }
        let reply = tokio::time::timeout(Duration::from_secs(2), call)
            .await
            .unwrap();
        assert_eq!(
            reply.stop_reason,
            if cancel {
                StopReason::Aborted
            } else {
                StopReason::Error
            }
        );
        assert!(
            tokio::time::timeout(Duration::from_millis(40), listener.accept())
                .await
                .is_err()
        );
    }
}

/// 【模型请求】【重定向回归】同源跳转保留配置，端口变化时终止，避免私有请求头随请求转发。
#[tokio::test]
async fn request_parameters_follow_only_same_origin_redirects() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let other = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut model = sample_model("relay", "demo", WireApi::OpenAiCompletions);
    model.base_url = format!("http://{}/v1", listener.local_addr().unwrap());
    model.request =
        RequestConfig::from_fields([r#"{"X-Private":"only-here"}"#, "", "2", "0"]).unwrap();
    let service = async {
        for endpoint in [
            "/same-origin".to_owned(),
            format!("http://{}/other", other.local_addr().unwrap()),
        ] {
            let (mut stream, _) = listener.accept().await.unwrap();
            let (headers, _) = capture(&mut stream).await;
            assert!(headers.contains("x-private: only-here"));
            let reply = format!(
                "HTTP/1.1 307 Temporary Redirect\r\nLocation: {endpoint}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            stream.write_all(reply.as_bytes()).await.unwrap();
        }
    };
    let client = HttpLlmClient::new();
    let (_tx, rx) = watch::channel(false);
    let ctx = context();
    let options = StreamOptions::default();
    let call = client.stream(&model, &ctx, &options, None, rx);
    let (_, reply) = tokio::time::timeout(Duration::from_secs(4), async {
        tokio::join!(service, call)
    })
    .await
    .unwrap();
    assert!(reply.error_message.unwrap().contains("307"));
    assert!(
        tokio::time::timeout(Duration::from_millis(50), other.accept())
            .await
            .is_err()
    );
}

/// 【模型请求】【分次超时】第一次连接无响应，第二次尝试仍能在独立时限内获得完整回复。
#[tokio::test]
async fn retry_after_timeout_starts_a_fresh_deadline() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut model = sample_model("relay", "demo", WireApi::OpenAiCompletions);
    model.base_url = format!("http://{}/v1", listener.local_addr().unwrap());
    model.request = RequestConfig::from_fields(["", "", "1", "1"]).unwrap();
    let service = async {
        let (mut first, _) = listener.accept().await.unwrap();
        let (_, original) = capture(&mut first).await;
        let (mut second, _) = listener.accept().await.unwrap();
        assert_eq!(capture(&mut second).await.1, original);
        respond(
            &mut second,
            200,
            "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\n\ndata: [DONE]\n\n",
        )
        .await;
    };
    let mut client = HttpLlmClient::new();
    client.retry.base_delay_ms = 1;
    let (_tx, rx) = watch::channel(false);
    let ctx = context();
    let options = StreamOptions::default();
    let call = client.stream(&model, &ctx, &options, None, rx);
    let (_, reply) = tokio::time::timeout(Duration::from_secs(4), async {
        tokio::join!(service, call)
    })
    .await
    .unwrap();
    assert_eq!(reply.joined_text(), "ok");
}

/// 【模型请求】【导出比对】比较四种协议在本地实际收到的 JSON 与导出结果，包括重试和错误状态。
#[tokio::test]
async fn export_matches_last_wire_request_for_each_protocol() {
    use super::request_snapshot::LastRequest;

    let client = HttpLlmClient::new();
    let last = LastRequest::default();
    let other = LastRequest::default();
    assert!(last.latest().is_none());
    for api in [
        WireApi::OpenAiCompletions,
        WireApi::OpenAiResponses,
        WireApi::AnthropicMessages,
        WireApi::GoogleGenerativeAi,
    ] {
        // 1. 带上额外参数和自定义敏感头，服务端拒绝第一次尝试，第二次返回不可重试错误
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut model = sample_model("relay", "demo", api);
        model.base_url = format!("http://{}/v1", listener.local_addr().unwrap());
        model.request = RequestConfig::from_fields([
            r#"{"X-Private-Gateway":"secret-header"}"#,
            r#"{"debug_extra":{"active":true}}"#,
            "3",
            "1",
        ])
        .unwrap();
        let mut ctx = context();
        ctx.messages.push(super::LlmMessage::User {
            content: vec![super::ContentBlock::Text {
                text: "请检查导出内容".into(),
            }],
            timestamp: 1,
        });
        let service = async {
            let (mut first, _) = listener.accept().await.unwrap();
            let (_, original) = capture(&mut first).await;
            respond(&mut first, 429, "busy").await;
            let (mut second, _) = listener.accept().await.unwrap();
            let (headers, body) = capture(&mut second).await;
            assert!(headers.contains("secret-header"));
            assert_eq!(original, body);
            respond(&mut second, 400, "bad request").await;
            body
        };
        let (_tx, rx) = watch::channel(false);
        let options = StreamOptions {
            api_key: Some("test-provider-key".into()),
            ..Default::default()
        };
        let task = last.scope(
            "session-a",
            "turn-1",
            &model,
            client.stream(&model, &ctx, &options, None, rx),
        );
        let (received, _) = tokio::time::timeout(Duration::from_secs(6), async {
            tokio::join!(service, task)
        })
        .await
        .unwrap();

        // 2. 不读写真实配置目录，导出后验证快照可复用、不会跨会话、不会覆盖已有文件
        assert!(other.latest().is_none());
        let snapshot = last.latest().unwrap();
        let dir = std::env::temp_dir();
        let name =
            std::path::PathBuf::from(format!("sai-wire-test-{}.json", rand::random::<u64>()));
        let path = snapshot.export(&dir, Some(name.clone())).unwrap();
        assert_eq!(path, dir.join(&name));
        assert_eq!(
            snapshot.export(&dir, Some(name)).unwrap_err().kind(),
            std::io::ErrorKind::AlreadyExists
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        let raw = std::fs::read_to_string(&path).unwrap();
        std::fs::remove_file(path).unwrap();
        let exported: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(exported["body"], received);
        assert_eq!(exported["api"], api.as_str());
        assert_eq!(exported["method"], "POST");
        assert_eq!(exported["session_id"], "session-a");
        assert_eq!(exported["http_status"], 400);
        assert_eq!(exported["timeout_ms"], 3000);
        assert_eq!(exported["attempt"], 2);
        assert_eq!(exported["max_attempts"], 2);
        assert!(!raw.contains("secret-header") && !raw.contains("test-provider-key"));
    }
}

/// 【模型请求】【作用域隔离】验证共享客户端下，旁路请求、子任务及另一会话不会改变当前会话的最近请求。
#[tokio::test]
async fn export_request_is_scoped_to_the_active_main_call() {
    use super::request_snapshot::{LastRequest, record};
    let model = sample_model("local", "test", WireApi::OpenAiCompletions);
    let first = LastRequest::default();
    let second = LastRequest::default();
    let client = reqwest::Client::new();
    let request = client
        .post("http://localhost/v1/chat/completions")
        .json(&json!({"input":"first"}));
    assert!(record(&request, 1, 1).is_none());
    let saved = first
        .scope("a", "turn-a", &model, async {
            let sent = record(&request, 1, 1).unwrap();
            let background = client
                .post("http://localhost/v1/title")
                .json(&json!({"input":"title"}));
            tokio::spawn(async move {
                assert!(record(&background, 1, 1).is_none());
            })
            .await
            .unwrap();
            second
                .scope("b", "turn-b", &model, async {
                    record(&request, 1, 1).unwrap();
                })
                .await;
            sent
        })
        .await;
    assert!(record(&request, 1, 1).is_none());
    assert!(std::sync::Arc::ptr_eq(&saved, &first.latest().unwrap()));
    assert!(!std::sync::Arc::ptr_eq(&saved, &second.latest().unwrap()));
}
