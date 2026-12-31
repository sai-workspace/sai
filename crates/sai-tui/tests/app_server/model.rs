//! 【共享服务】【脚本模型】在本机接收真实 Chat Completions 请求，测试端控制何时返回事件。
use super::fixture::LIMIT;
use serde_json::{Value, json};
use std::fs;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    time::timeout,
};

pub struct Model(TcpListener);
pub struct Request(TcpStream, pub Value);
impl Model {
    /// 【共享服务】【模型配置】只写隔离档案下的回环地址，禁用旁路调用，返回脚本监听端。
    pub async fn bind() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let models = sai_core::paths::kernel_models_path().unwrap();
        let config = json!({
            "defaultProvider":"local", "defaultModel":"tester", "title":{"autoEnabled":false},
            "providers":{"local":{"baseUrl":format!("http://{}/v1",listener.local_addr().unwrap()),
            "api":"openai-completions", "apiKey":"test", "models":[
                {"id":"tester","name":"Tester"},
                {"id":"next","name":"Next","contextWindow":256000,"reasoning":true}
            ]}}
        });
        fs::write(models, config.to_string()).unwrap();
        Self(listener)
    }
    /// 【共享服务】【接收模型输入】读取完整请求并校验模型和路径，返回暂未回复的连接及请求体。
    pub async fn receive(&self) -> Request {
        self.receive_for("tester").await
    }
    /// 【共享服务】【模型路由】核对请求使用 expected 对应的模型编号，返回请求连接和完整正文。
    pub async fn receive_for(&self, expected: &str) -> Request {
        timeout(LIMIT, async {
            let (stream, _) = self.0.accept().await.unwrap();
            let mut reader = BufReader::new(stream);
            let mut line = String::new();
            reader.read_line(&mut line).await.unwrap();
            assert!(line.starts_with("POST /v1/chat/completions "), "{line}");
            let mut size = None;
            loop {
                line.clear();
                assert_ne!(reader.read_line(&mut line).await.unwrap(), 0);
                if line.trim().is_empty() {
                    break;
                }
                if let Some(length) = line.to_lowercase().strip_prefix("content-length:") {
                    size = Some(length.trim().parse().unwrap());
                }
            }
            let mut body = vec![0; size.unwrap()];
            reader.read_exact(&mut body).await.unwrap();
            let body: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(body["model"], expected);
            Request(reader.into_inner(), body)
        })
        .await
        .expect("未收到模型请求")
    }
    /// 【共享服务】【重放检查】断言短时间内没有新的模型连接，不发送额外模型回复。
    pub async fn quiet(&self) {
        assert!(
            timeout(std::time::Duration::from_millis(220), self.0.accept())
                .await
                .is_err(),
            "意外发起新请求"
        );
    }
}
impl Request {
    /// 【共享服务】【模拟输出】按 delta 和 reason 发送一组独立 SSE 帧，随后关闭 HTTP 连接。
    async fn finish(mut self, delta: Value, reason: &str) {
        let data = json!({"choices":[{"index":0,"delta":delta}]});
        let end = json!({"choices":[{"index":0,"delta":{},"finish_reason":reason}]});
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\ndata: {data}\n\ndata: {end}\n\ndata: [DONE]\n\n"
        );
        self.0.write_all(response.as_bytes()).await.unwrap();
        self.0.shutdown().await.unwrap();
    }
    /// 【共享服务】【文本回复】用 text 完成当前请求，无返回值。
    pub async fn reply(self, text: &str) {
        self.finish(json!({"content":text}), "stop").await;
    }
    /// 【共享服务】【工具申请】用固定调用 ID 提交 name 和 args，用于验证跨轮旧审批不会命中新请求。
    pub async fn tool(self, name: &str, args: Value) {
        self.finish(json!({"tool_calls":[{"index":0,"id":"call_one","type":"function","function":{"name":name,"arguments":args.to_string()}}]}),"tool_calls").await;
    }
}
