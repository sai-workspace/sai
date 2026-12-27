//! 【后台任务】【网关测试】通过本机回环 HTTP 验证实际请求、兼容重发和客户端缓存。

use std::time::Duration;

use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

use super::tests::{context, notice, source};
use crate::kernel::ai::{
    AssistantMessage, HttpLlmClient, LlmClient, LlmContext, ModelSpec, StopReason, WireApi,
};
use crate::kernel::session::PromptSource;
use crate::kernel::tests_unit_helpers::sample_model;

const DENIED: &str =
    r#"{"error":{"message":"System messages must be the first message in the conversation"}}"#;
const CHAT: &str = "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\n\ndata: [DONE]\n\n";
const RESPONSE: &str =
    "data: {\"type\":\"response.output_text.delta\",\"delta\":\"ok\"}\n\ndata: [DONE]\n\n";

/// 【后台任务】【请求采集】读取连接 stream 中的完整请求体，按指定长度解析并返回 JSON。
async fn request_body(stream: &mut TcpStream) -> Value {
    let mut reader = BufReader::new(stream);
    let mut size = None;
    loop {
        let mut line = String::new();
        assert_ne!(reader.read_line(&mut line).await.unwrap(), 0);
        if line == "\r\n" {
            break;
        }
        if let Some((name, value)) = line.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            size = Some(value.trim().parse::<usize>().unwrap());
        }
    }
    let mut body = vec![0; size.unwrap()];
    reader.read_exact(&mut body).await.unwrap();
    serde_json::from_slice(&body).unwrap()
}

/// 【后台任务】【模拟网关】返回共享本机监听器、仅连接本地的模型客户端及默认聊天模型。
async fn gateway() -> (TcpListener, HttpLlmClient, ModelSpec) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut model = sample_model("relay", "test", WireApi::OpenAiCompletions);
    model.base_url = format!("http://{}/v1", listener.local_addr().unwrap());
    let mut client = HttpLlmClient {
        http: reqwest::Client::builder().no_proxy().build().unwrap(),
        ..Default::default()
    };
    client.retry.max_attempts = 1;
    (listener, client, model)
}

/// 【后台任务】【请求往返】让 client 向 listener 发送 model 与 ctx，按 replies 顺序应答，返回模型结果和全部请求体。
async fn exchange(
    listener: &TcpListener,
    client: &HttpLlmClient,
    model: &ModelSpec,
    ctx: &LlmContext,
    replies: &[(u16, &str)],
) -> (AssistantMessage, Vec<Value>) {
    let mut requests = Vec::new();
    let (_tx, cancel) = watch::channel(false);
    let options = Default::default();
    let call = client.stream(model, ctx, &options, None, cancel);
    let result = tokio::select! {
        result = tokio::time::timeout(Duration::from_secs(5), call) => result.unwrap(),
        _ = async {
            loop {
                let (mut stream, _) = listener.accept().await.unwrap();
                let (code, body) = replies.get(requests.len()).unwrap_or_else(|| panic!("超出预期请求次数，原响应为 {replies:?}"));
                requests.push(request_body(&mut stream).await);
                let mime = if *code == 200 { "text/event-stream" } else { "application/json" };
                let response = format!("HTTP/1.1 {code} Test\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                stream.write_all(response.as_bytes()).await.unwrap();
            }
        } => unreachable!(),
    };
    assert_eq!(
        requests.len(),
        replies.len(),
        "{}",
        result.error_message.as_deref().unwrap_or_default()
    );
    (result, requests)
}

/// 【后台任务】【成功回退】验证一次重发、原文保持、原请求不变、同名模型按路由隔离，无参数和返回值。
#[tokio::test]
async fn retries_once_then_remembers_only_this_route() {
    let (server, client, model) = gateway().await;
    let ctx = context(Some(source()));
    let (reply, requests) = exchange(
        &server,
        &client,
        &model,
        &ctx,
        &[(400, DENIED), (200, CHAT)],
    )
    .await;
    assert_eq!(reply.joined_text(), "ok");
    let original = &requests[0]["messages"];
    let fallback = &requests[1]["messages"];
    assert_eq!(original[3]["role"], "system");
    assert_eq!(original[5]["role"], "tool");
    assert_eq!(fallback.as_array().unwrap().len(), 4);
    assert_eq!(
        &original.as_array().unwrap()[..3],
        &fallback.as_array().unwrap()[..3]
    );
    assert_eq!(fallback[3]["role"], "user");
    assert_eq!(fallback[3]["content"], notice());
    let (_, cached) = exchange(&server, &client.clone(), &model, &ctx, &[(200, CHAT)]).await;
    assert_eq!(cached[0], requests[1]);

    // 1. 【后台任务】【路由隔离】地址、供应商或模型变化后仍应优先探测系统角色
    let mut by_url = model.clone();
    by_url.base_url.push_str("/other");
    let mut by_provider = model.clone();
    by_provider.provider = "other".into();
    let mut by_id = model.clone();
    by_id.id = "other".into();
    for target in [by_url, by_provider, by_id] {
        let (_, next) = exchange(&server, &client, &target, &ctx, &[(200, CHAT)]).await;
        assert_eq!(next[0]["messages"], *original);
    }
    // 2. 【后台任务】【协议隔离】相同路由的 Responses 允许系统消息，首个流事件拒绝时再切换
    let mut responses = model;
    responses.api = WireApi::OpenAiResponses;
    let rejection = "data: {\"type\":\"error\",\"message\":\"Unsupported value: 'input[2].role' does not support 'system' with this model\"}\n\n";
    let (reply, next) = exchange(
        &server,
        &client,
        &responses,
        &ctx,
        &[(200, rejection), (200, RESPONSE)],
    )
    .await;
    assert_eq!(reply.joined_text(), "ok");
    assert_eq!(next[0]["input"][2]["role"], "system");
    assert_eq!(next[1]["input"][2]["role"], "user");
    assert_eq!(next[1]["input"][2]["content"][0]["text"], notice());
    assert_eq!(next[0]["instructions"], next[1]["instructions"]);
}

/// 【后台任务】【失败回退】再次拒绝时返回错误且不记住回退，原有开发者前缀保持不变，无参数和返回值。
#[tokio::test]
async fn failed_fallback_is_not_cached_or_retried_again() {
    let (server, client, mut model) = gateway().await;
    model.provider = "openai".into();
    let ctx = context(Some(source()));
    let error = r#"{"message":"Developer role is only allowed at the beginning"}"#;
    let (reply, requests) = exchange(
        &server,
        &client,
        &model,
        &ctx,
        &[(422, error), (422, error)],
    )
    .await;
    assert_eq!(reply.stop_reason, StopReason::Error);
    assert_eq!(requests[0]["messages"][3]["role"], "developer");
    assert_eq!(requests[1]["messages"][0]["role"], "developer");
    assert_eq!(requests[1]["messages"][3]["role"], "user");
    let (_, again) = exchange(&server, &client, &model, &ctx, &[(200, CHAT)]).await;
    assert_eq!(again[0], requests[0]);
}

/// 【后台任务】【重发边界】真实粘贴、无关错误、鉴权、限流与已经生成的流不触发角色重试，无参数和返回值。
#[tokio::test]
async fn ignored_errors_and_partial_streams_never_replay() {
    let (server, client, model) = gateway().await;
    let paste = context(Some(PromptSource::User));
    let (reply, requests) = exchange(&server, &client, &model, &paste, &[(400, DENIED)]).await;
    assert_eq!(reply.stop_reason, StopReason::Error);
    assert_eq!(requests[0]["messages"][3]["role"], "user");
    let ctx = context(Some(source()));
    let partial = format!(
        "data: {{\"choices\":[{{\"delta\":{{\"content\":\"partial\"}}}}]}}\n\ndata: {DENIED}\n\n"
    );
    for response in [
        (401, DENIED),
        (403, DENIED),
        (429, DENIED),
        (500, DENIED),
        (400, "invalid tool arguments"),
        (400, "System message is too long"),
        (400, "Unsupported content type: image in system message"),
        (400, "Unsupported role: tool"),
        (400, "System messages do not support images"),
        (
            400,
            "Unsupported value for messages[3].role: tool. Expected user, system, assistant.",
        ),
        (400, "Only one image is allowed in a system message"),
        (200, partial.as_str()),
    ] {
        let (reply, requests) = exchange(&server, &client, &model, &ctx, &[response]).await;
        assert_eq!(requests[0]["messages"][3]["role"], "system");
        assert_eq!(reply.stop_reason, StopReason::Error);
        if response.0 == 200 {
            assert_eq!(reply.joined_text(), "partial");
        }
    }
}
