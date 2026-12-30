//! 【输入预测】【内核回归】使用独立配置和本地脚本模型检查请求时序、模型选择与取消。

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use tokio::sync::{Notify, mpsc, watch};

use super::ai::{
    CacheRetention, LlmClient, LlmContext, ModelSpec, StopReason, StreamDelta, StreamFuture,
    StreamOptions,
};
use super::config_store::agent_config_path;
use super::prediction::PredictionMenu;
use super::tests_e2e_helpers::{MockStep, ScriptedLlm, recv_event, temp_workspace};
use super::{BuiltinBackend, BuiltinLaunchConfig};
use crate::acp::{AcpCommand, AcpEvent, SessionUpdate};

/// 【输入预测】【临时配置】在 root 下写入两个虚构模型，返回仅连接本机的宿主参数。
fn setup(root: &Path) -> BuiltinLaunchConfig {
    let path = root.join("models.json");
    let models = json!({
        "defaultProvider":"relay", "defaultModel":"chat",
        "providers":{"relay":{"baseUrl":"http://127.0.0.1:1/v1", "models":[{"id":"chat"},{"id":"mini"}]}}
    });
    std::fs::write(&path, models.to_string()).unwrap();
    std::fs::write(
        agent_config_path(&path),
        r#"{"extension":17,"title":{"autoEnabled":false}}"#,
    )
    .unwrap();
    BuiltinLaunchConfig {
        input_predictions: true,
        ephemeral: true,
        models_path: Some(path),
        ..Default::default()
    }
}

/// 【输入预测】【测试会话】使用 launch 和 llm 启动临时会话，返回内核、事件接收端与会话编号。
async fn start(
    launch: BuiltinLaunchConfig,
    llm: Arc<dyn LlmClient>,
) -> (BuiltinBackend, mpsc::UnboundedReceiver<AcpEvent>, String) {
    let cwd = launch
        .models_path
        .as_ref()
        .unwrap()
        .parent()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let (tx, mut rx) = mpsc::unbounded_channel();
    let backend = BuiltinBackend::spawn_with_client(cwd.clone(), vec![], launch, llm, tx);
    backend.send(AcpCommand::NewSession { cwd });
    loop {
        if let AcpEvent::SessionReady { session_id, .. } = recv_event(&mut rx).await {
            return (backend, rx, session_id);
        }
    }
}

/// 【输入预测】【提交问题】给 backend 的 sid 会话发送带 id 的提问，无返回值。
fn ask(backend: &BuiltinBackend, sid: &str, id: u64) {
    backend.send(AcpCommand::Prompt {
        prompt_id: id,
        session_id: sid.into(),
        text: format!("检查第 {id} 项"),
        images: vec![],
    });
}

/// 【输入预测】【检查时序】从 rx 等待 sid 会话内 id 对应的建议，校验正文已经结束，返回建议全文。
async fn suggestion(rx: &mut mpsc::UnboundedReceiver<AcpEvent>, sid: &str, id: u64) -> String {
    let mut finished = false;
    loop {
        match recv_event(rx).await {
            AcpEvent::PromptFinished { prompt_id, .. } if prompt_id == id => finished = true,
            AcpEvent::Update {
                session_id,
                update: SessionUpdate::InputPrediction { prompt_id, text },
            } => {
                assert!(finished);
                assert_eq!(session_id, sid);
                assert_eq!(prompt_id, id);
                return text;
            }
            AcpEvent::Error(error) => panic!("{error}"),
            _ => {}
        }
    }
}

/// 【输入预测】【模型标记】无参数，返回把实际调用模型键写入回复的脚本步骤。
fn model_name() -> MockStep {
    Box::new(|model, context, tx| ScriptedLlm::text_reply(&model.full_key())(model, context, tx))
}

/// 【输入预测】【配置回归】无参数，验证独立配置、禁用恢复、拒绝无效模型及其他配置原样保留，无返回值。
#[test]
fn prediction_settings_preserve_main_model_and_unrelated_keys() {
    let root = temp_workspace("prediction-config");
    let launch = setup(&root);
    let path = launch.models_path.as_ref().unwrap();
    let original = std::fs::read(path).unwrap();
    assert_eq!(PredictionMenu::load(path, &launch).unwrap().models.len(), 2);
    assert!(PredictionMenu::save(path, &launch, "missing/model").is_err());
    for (arg, expected) in [
        ("model relay/mini", "relay/mini"),
        ("off", "off"),
        ("on", "relay/mini"),
        ("auto", "auto"),
    ] {
        let cfg = PredictionMenu::save(path, &launch, arg).unwrap();
        assert_eq!(cfg.selected(), expected);
        assert_eq!(PredictionMenu::load(path, &launch).unwrap().config, cfg);
    }
    assert_eq!(std::fs::read(path).unwrap(), original);
    let agent: serde_json::Value =
        serde_json::from_slice(&std::fs::read(agent_config_path(path)).unwrap()).unwrap();
    assert_eq!(agent, json!({"extension":17,"title":{"autoEnabled":false}}));
    std::fs::remove_dir_all(root).unwrap();
}

/// 【输入预测】【移除模型】无参数，确保失效的独立模型不会自动改用正文模型或同名内置模板，无返回值。
#[tokio::test]
async fn prediction_pauses_after_removing_a_selected_model() {
    let root = temp_workspace("prediction-removed");
    let launch = setup(&root);
    let path = launch.models_path.as_ref().unwrap();
    let mut file: serde_json::Value =
        serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    file["providers"]["openai"] =
        json!({"baseUrl":"http://127.0.0.1:1/v1", "models":[{"id":"gpt-5"}]});
    std::fs::write(path, file.to_string()).unwrap();
    PredictionMenu::save(path, &launch, "openai/gpt-5").unwrap();
    file["providers"]["openai"]["models"] = json!([{"id":"custom"}]);
    std::fs::write(path, file.to_string()).unwrap();
    let menu = PredictionMenu::load(path, &launch).unwrap();
    assert_eq!(menu.config.selected(), "off");
    assert!(!menu.models.iter().any(|(key, _)| key == "openai/gpt-5"));
    assert!(PredictionMenu::save(path, &launch, "on").is_err());
    let llm = Arc::new(ScriptedLlm::new(vec![ScriptedLlm::text_reply("完成")]));
    let (backend, mut rx, sid) = start(launch, llm.clone()).await;
    ask(&backend, &sid, 1);
    while !matches!(recv_event(&mut rx).await, AcpEvent::PromptFinished { .. }) {}
    tokio::task::yield_now().await;
    backend.shutdown().await;
    assert_eq!(llm.seen_contexts.lock().unwrap().len(), 1);
    std::fs::remove_dir_all(root).unwrap();
}

/// 【输入预测】【隔离请求】无参数，验证工具结束后只预测一次、热切换预测模型且不污染下一轮，无返回值。
#[tokio::test]
async fn prediction_follows_the_final_model_and_reloads_a_separate_model() {
    let root = temp_workspace("prediction-reload");
    let launch = setup(&root);
    let llm = Arc::new(ScriptedLlm::new(vec![
        ScriptedLlm::tool_call_reply("read1", "read", json!({"path":"models.json"})),
        ScriptedLlm::text_reply("<think>不可见</think>完成一"),
        model_name(),
        ScriptedLlm::text_reply("完成二"),
        model_name(),
        model_name(),
    ]));
    let (backend, mut rx, sid) = start(launch.clone(), llm.clone()).await;
    ask(&backend, &sid, 1);
    assert_eq!(suggestion(&mut rx, &sid, 1).await, "relay/chat");
    for (id, key) in [(2, "relay/mini"), (3, "off")] {
        PredictionMenu::save(launch.models_path.as_ref().unwrap(), &launch, key).unwrap();
        backend.send(AcpCommand::SetConfigOption {
            session_id: sid.clone(),
            config_id: "__reload_prediction__".into(),
            value: String::new(),
        });
        ask(&backend, &sid, id);
        if id == 2 {
            assert_eq!(suggestion(&mut rx, &sid, id).await, "relay/mini");
        }
    }
    let mut last_text = String::new();
    loop {
        match recv_event(&mut rx).await {
            AcpEvent::Update {
                update: SessionUpdate::AgentMessageChunk(text),
                ..
            } => last_text.push_str(&text),
            AcpEvent::PromptFinished { prompt_id: 3, .. } => break,
            _ => {}
        }
    }
    assert_eq!(last_text, "relay/chat");
    backend.shutdown().await;
    let contexts = llm.seen_contexts.lock().unwrap();
    assert_eq!(contexts.len(), 6);
    for idx in [2, 4] {
        assert!(contexts[idx].tools.is_empty());
        assert_eq!(contexts[idx].messages.len(), 1);
        let text = serde_json::to_string(&contexts[idx].messages).unwrap();
        assert!(!text.contains("不可见") && !text.contains("defaultProvider"));
        assert!(text.contains(if idx == 2 { "完成一" } else { "完成二" }));
        let payload = prediction_payload(&contexts[idx]);
        if idx == 2 {
            assert_eq!(payload["recent"], json!([]));
        } else {
            assert_eq!(payload["user"], "检查第 2 项");
            assert_eq!(
                payload["recent"],
                json!([{"user":"检查第 1 项", "assistant":"完成一"}])
            );
        }
        let options = llm.seen_options.lock().unwrap();
        assert_eq!(options[idx].session_id, None);
        assert_eq!(options[idx].cache_retention, CacheRetention::None);
    }
    assert!(
        !serde_json::to_string(&contexts[5].messages)
            .unwrap()
            .contains("relay/mini")
    );
    std::fs::remove_dir_all(root).unwrap();
}

/// 【输入预测】【跳过回合】无参数，验证空白、截断、错误和主动取消均无额外请求，无返回值。
#[tokio::test]
async fn prediction_skips_incomplete_turns() {
    let root = temp_workspace("prediction-skip");
    let steps = [
        StopReason::Stop,
        StopReason::Length,
        StopReason::Error,
        StopReason::Aborted,
    ]
    .into_iter()
    .map(|reason| {
        let step: MockStep = Box::new(move |model, ctx, tx| {
            let text = if reason == StopReason::Stop {
                "  "
            } else {
                "残缺正文"
            };
            let mut reply = ScriptedLlm::text_reply(text)(model, ctx, tx);
            reply.stop_reason = reason;
            reply
        });
        step
    })
    .collect();
    let llm = Arc::new(ScriptedLlm::new(steps));
    let (backend, mut rx, sid) = start(setup(&root), llm.clone()).await;
    for id in 1..=4 {
        ask(&backend, &sid, id);
        while !matches!(recv_event(&mut rx).await, AcpEvent::PromptFinished { .. }) {}
    }
    backend.shutdown().await;
    assert_eq!(llm.seen_contexts.lock().unwrap().len(), 4);
    std::fs::remove_dir_all(root).unwrap();
}

/// 【输入预测】【读取请求】从独立预测请求 context 解析对话字段，返回本地脚本模型收到的实际载荷。
fn prediction_payload(context: &LlmContext) -> serde_json::Value {
    let [super::ai::LlmMessage::User { content, .. }] = context.messages.as_slice() else {
        panic!("预测应只有一条用户消息");
    };
    let [super::ai::ContentBlock::Text { text }] = content.as_slice() else {
        panic!("预测应只包含文本");
    };
    serde_json::from_str(text).unwrap()
}

/// 【输入预测】【规划模式】无参数，验证只读规划不额外猜测用户的授权或执行决定，无返回值。
#[tokio::test]
async fn prediction_skips_plan_mode() {
    let root = temp_workspace("prediction-plan");
    let mut launch = setup(&root);
    launch.default_mode = Some(super::agent::hooks::ExecutionMode::Plan);
    let llm = Arc::new(ScriptedLlm::new(vec![ScriptedLlm::text_reply(
        "方案完成，是否开始？",
    )]));
    let (backend, mut rx, sid) = start(launch, llm.clone()).await;
    ask(&backend, &sid, 1);
    while !matches!(recv_event(&mut rx).await, AcpEvent::PromptFinished { .. }) {}
    tokio::task::yield_now().await;
    backend.shutdown().await;
    assert_eq!(llm.seen_contexts.lock().unwrap().len(), 1);
    std::fs::remove_dir_all(root).unwrap();
}

#[derive(Default)]
struct DelayedPrediction {
    started: Notify,
    dropped: Notify,
}

impl LlmClient for DelayedPrediction {
    /// 【输入预测】【模拟慢响应】按 model、context、options 和 delta 构造任务，首次预测忽略 cancel 直到被丢弃。
    fn stream<'a>(
        &'a self,
        model: &'a ModelSpec,
        context: &'a LlmContext,
        options: &'a StreamOptions,
        delta: Option<mpsc::UnboundedSender<StreamDelta>>,
        _cancel: watch::Receiver<bool>,
    ) -> StreamFuture<'a> {
        Box::pin(async move {
            if options.session_id.is_some() {
                return ScriptedLlm::text_reply("检查完成")(model, context, delta.as_ref());
            }
            if prediction_payload(context)["user"] == "检查第 1 项" {
                let _guard = OnDrop(&self.dropped);
                self.started.notify_one();
                std::future::pending::<()>().await;
            }
            ScriptedLlm::text_reply("继续验证")(model, context, delta.as_ref())
        })
    }
}

struct OnDrop<'a>(&'a Notify);

impl Drop for OnDrop<'_> {
    /// 【输入预测】【验证释放】无参数，在旧请求被丢弃时唤醒测试，无返回值。
    fn drop(&mut self) {
        self.0.notify_one();
    }
}

/// 【输入预测】【取消回归】无参数，验证延迟预测不阻塞新回合且旧请求及时释放，无返回值。
#[tokio::test]
async fn prediction_is_cancelled_by_next_turn() {
    let root = temp_workspace("prediction-cancel");
    let llm = Arc::new(DelayedPrediction::default());
    let (backend, mut rx, sid) = start(setup(&root), llm.clone()).await;
    ask(&backend, &sid, 1);
    tokio::time::timeout(Duration::from_secs(5), llm.started.notified())
        .await
        .unwrap();
    ask(&backend, &sid, 2);
    assert_eq!(suggestion(&mut rx, &sid, 2).await, "继续验证");
    tokio::time::timeout(Duration::from_secs(2), llm.dropped.notified())
        .await
        .unwrap();
    backend.shutdown().await;
    std::fs::remove_dir_all(root).unwrap();
}
