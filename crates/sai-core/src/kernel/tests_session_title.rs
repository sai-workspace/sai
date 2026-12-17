//! 【内置内核】【会话延迟落盘、标题模型配置与旁路自动命名端到端测试】验证：
//! 1. 仅执行 `NewSession` 或切换模型/思考等级但不发消息时，不写磁盘文件也不出现在 `ListSessions`；
//! 2. `JsonlSessionStore::list` 自动忽略历史上遗留的空壳会话文件；
//! 3. 开启自动命名与独立标题模型时，首轮后独立旁路调用指定标题模型且零污染主 KV Cache；
//! 4. 关闭自动命名时不发起额外标题请求，仅保留兜底占位标题；
//! 5. 手动 `/rename` 优先级高于在途自动标题，且支持 `/rename --auto` 按近 3 轮重新概括。

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::{mpsc, watch};

use crate::acp::{AcpCommand, AcpEvent, SessionUpdate};
use crate::kernel::ai::{
    AssistantMessage, CacheRetention, ContentBlock, LlmClient, LlmContext, LlmMessage, LlmUsage,
    ModelSpec, StopReason, StreamDelta, StreamFuture, StreamOptions, WireApi,
};
use crate::kernel::session::jsonl_store::JsonlSessionStore;
use crate::kernel::session::title::{build_fallback_title, sanitize_generated_title};
use crate::kernel::session::title_config::{
    SessionTitleConfig, load_session_title_config, save_session_title_config,
};
use crate::kernel::session::{SessionEntryKind, SessionTitleSource, SessionTree};
use crate::kernel::{BuiltinBackend, BuiltinLaunchConfig};

use super::tests_e2e_helpers::{ScriptedLlm, recv_event, temp_workspace};

/// 记录每次模型调用元数据与可选延迟的测试桩客户端。
struct TitleRecordingLlm {
    replies: Mutex<VecDeque<(u64, String)>>,
    calls: Mutex<Vec<RecordedCall>>,
}

#[derive(Debug, Clone)]
struct RecordedCall {
    model_key: String,
    tools_len: usize,
    session_id: Option<String>,
    cache_retention: CacheRetention,
    system_prompt: String,
}

impl TitleRecordingLlm {
    fn new(replies: Vec<(u64, &str)>) -> Self {
        Self {
            replies: Mutex::new(
                replies
                    .into_iter()
                    .map(|(ms, text)| (ms, text.to_string()))
                    .collect(),
            ),
            calls: Mutex::new(Vec::new()),
        }
    }

    fn calls(&self) -> Vec<RecordedCall> {
        self.calls.lock().unwrap().clone()
    }
}

impl LlmClient for TitleRecordingLlm {
    fn stream<'a>(
        &'a self,
        model: &'a ModelSpec,
        context: &'a LlmContext,
        options: &'a StreamOptions,
        delta_tx: Option<mpsc::UnboundedSender<StreamDelta>>,
        cancel: watch::Receiver<bool>,
    ) -> StreamFuture<'a> {
        self.calls.lock().unwrap().push(RecordedCall {
            model_key: model.full_key(),
            tools_len: context.tools.len(),
            session_id: options.session_id.clone(),
            cache_retention: options.cache_retention,
            system_prompt: context.system_prompt.clone(),
        });
        let (delay_ms, text) = self
            .replies
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or((0, "默认回复".into()));
        let provider = model.provider.clone();
        let model_id = model.id.clone();
        Box::pin(async move {
            if delay_ms > 0 {
                let mut rx = cancel.clone();
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_millis(delay_ms)) => {}
                    _ = rx.changed() => {
                        if *rx.borrow() {
                            return AssistantMessage {
                                content: Vec::new(),
                                api: WireApi::OpenAiCompletions,
                                provider,
                                model: model_id,
                                usage: LlmUsage::default(),
                                stop_reason: StopReason::Aborted,
                                error_message: None,
                                timestamp: 0,
                            };
                        }
                    }
                }
            }
            if let Some(tx) = delta_tx {
                let _ = tx.send(StreamDelta::Text(text.clone()));
            }
            AssistantMessage {
                content: vec![ContentBlock::Text { text }],
                api: WireApi::OpenAiCompletions,
                provider,
                model: model_id,
                usage: LlmUsage {
                    input: 40,
                    output: 12,
                    total_tokens: 52,
                    ..LlmUsage::default()
                },
                stop_reason: StopReason::Stop,
                error_message: None,
                timestamp: 1,
            }
        })
    }
}

fn count_jsonl_files(root: &PathBuf) -> usize {
    if !root.is_dir() {
        return 0;
    }
    let mut total = 0usize;
    let Ok(rd) = std::fs::read_dir(root) else {
        return 0;
    };
    for entry in rd.filter_map(Result::ok) {
        let p = entry.path();
        if p.is_dir() {
            total += count_jsonl_files(&p);
        } else if p.extension().and_then(|s| s.to_str()) == Some("jsonl") {
            total += 1;
        }
    }
    total
}

#[test]
fn title_sanitization_fallback_and_source_priority_work() {
    // 1. 兜底标题自动剥离合成外壳行与 Markdown 语法
    let raw = "<skill-root>/tmp/my-skill</skill-root>\n## **修复** `auth.rs` 登录超时\n更多说明";
    assert_eq!(build_fallback_title(raw), "修复 auth.rs 登录超时 更多说明");

    // 2. 模型输出清洗：剥离 <think>、代码围栏、JSON 包装、引号与尾标点
    assert_eq!(
        sanitize_generated_title(
            "<think>内部推理</think>\n```json\n{\"title\": \"「修复 500 错误。」\"}\n```"
        ),
        Some("修复 500 错误".into())
    );
    assert_eq!(
        sanitize_generated_title("<think>abc</think>\n{\"title\": \"Fix login token refresh.\"}"),
        Some("Fix login token refresh".into())
    );
    assert_eq!(
        sanitize_generated_title("无法生成标题，请提供更多信息"),
        None
    );

    // 3. 标题来源优先级：Manual 永远高于晚落盘的 Auto 与 Fallback
    let mut tree = SessionTree::new("/repo".into(), None);
    tree.append(SessionEntryKind::SessionInfo {
        title: "首条占位".into(),
        source: Some(SessionTitleSource::Fallback),
    });
    assert_eq!(tree.derived_title(), "首条占位");
    tree.append(SessionEntryKind::SessionInfo {
        title: "用户手改标题".into(),
        source: Some(SessionTitleSource::Manual),
    });
    tree.append(SessionEntryKind::SessionInfo {
        title: "晚到的自动标题".into(),
        source: Some(SessionTitleSource::Auto),
    });
    assert_eq!(tree.derived_title(), "用户手改标题");
}

#[test]
fn jsonl_store_list_skips_empty_ghost_session_files() {
    let dir = temp_workspace("empty-ghost-list");
    let store = JsonlSessionStore::new(dir.clone());

    // 1. 写入仅含 Header 或仅含 ModelChange 的空壳会话文件
    let empty_tree = SessionTree::new("/repo/a".into(), None);
    let _ = store.create(&empty_tree).unwrap();

    let mut meta_only = SessionTree::new("/repo/a".into(), None);
    meta_only.append(SessionEntryKind::ModelChange {
        provider: "openai".into(),
        model_id: "gpt-4.1".into(),
    });
    let _ = store.create(&meta_only).unwrap();

    // 2. 写入一条含真实用户消息的有效会话
    let mut real_tree = SessionTree::new("/repo/a".into(), None);
    real_tree.append(SessionEntryKind::Message {
        message: LlmMessage::User {
            content: vec![ContentBlock::Text {
                text: "排查内存占用".into(),
            }],
            timestamp: 1,
        },
    });
    let _ = store.create(&real_tree).unwrap();

    let listed = store.list(None);
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].session_id, real_tree.header.id);
    assert_eq!(listed[0].title, "排查内存占用");

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn new_session_without_prompt_creates_no_disk_file_until_first_message() {
    let ws = temp_workspace("lazy-session-ws");
    let sessions_dir = temp_workspace("lazy-session-store");
    let llm = Arc::new(ScriptedLlm::new(vec![ScriptedLlm::text_reply(
        "收到，开始处理",
    )]));

    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
    let launch = BuiltinLaunchConfig {
        sessions_dir: Some(sessions_dir.clone()),
        session_title: Some(SessionTitleConfig::disabled()),
        ..BuiltinLaunchConfig::default()
    };
    let backend = BuiltinBackend::spawn_with_client(
        ws.to_string_lossy().into_owned(),
        Vec::new(),
        launch,
        llm,
        ev_tx,
    );

    // 1. 握手并新建会话，随后模拟前端在首条消息前自动下发思考等级配置
    let _ = recv_event(&mut ev_rx).await;
    backend.send(AcpCommand::NewSession {
        cwd: ws.to_string_lossy().into_owned(),
    });
    let sid = loop {
        if let AcpEvent::SessionReady { session_id, .. } = recv_event(&mut ev_rx).await {
            break session_id;
        }
    };
    backend.send(AcpCommand::SetConfigOption {
        session_id: sid.clone(),
        config_id: "thought_level".into(),
        value: "high".into(),
    });
    loop {
        if matches!(recv_event(&mut ev_rx).await, AcpEvent::ConfigUpdated(_)) {
            break;
        }
    }

    // 2. 尚未发消息前，磁盘零会话文件且 ListSessions 为空
    backend.send(AcpCommand::ListSessions { cwd: None });
    let listed_before = loop {
        if let AcpEvent::SessionsListed(list) = recv_event(&mut ev_rx).await {
            break list;
        }
    };
    assert!(listed_before.is_empty(), "未发消息前不应列出空会话");
    assert_eq!(
        count_jsonl_files(&sessions_dir),
        0,
        "未发消息前磁盘不应创建 .jsonl 文件"
    );

    // 3. 发送首条真实消息后延迟落盘，且前期配置变更与首条消息完整保留
    backend.send(AcpCommand::Prompt {
        prompt_id: 1,
        session_id: sid.clone(),
        text: "帮我检查构建脚本".into(),
        images: Vec::new(),
    });
    loop {
        if matches!(
            recv_event(&mut ev_rx).await,
            AcpEvent::PromptFinished { prompt_id: 1, .. }
        ) {
            break;
        }
    }
    assert_eq!(count_jsonl_files(&sessions_dir), 1);

    backend.send(AcpCommand::ListSessions { cwd: None });
    let listed_after = loop {
        if let AcpEvent::SessionsListed(list) = recv_event(&mut ev_rx).await {
            break list;
        }
    };
    assert_eq!(listed_after.len(), 1);
    assert_eq!(listed_after[0].session_id, sid);
    assert_eq!(listed_after[0].title, "帮我检查构建脚本");

    backend.shutdown().await;
    let _ = std::fs::remove_dir_all(&ws);
    let _ = std::fs::remove_dir_all(&sessions_dir);
}

#[tokio::test]
async fn auto_title_uses_configured_title_model_without_touching_main_kv_cache() {
    let ws = temp_workspace("auto-title-ws");
    let sessions_dir = temp_workspace("auto-title-store");
    let models_path = ws.join("models.json");
    save_session_title_config(
        &models_path,
        &SessionTitleConfig {
            auto_enabled: true,
            model: Some("google/gemini-2.5-flash".into()),
        },
    )
    .unwrap();
    let reloaded_cfg = load_session_title_config(Some(&models_path));
    assert!(reloaded_cfg.auto_enabled);
    assert_eq!(
        reloaded_cfg.model.as_deref(),
        Some("google/gemini-2.5-flash")
    );

    let llm = Arc::new(TitleRecordingLlm::new(vec![
        (0, "已定位到 auth/login.rs 中的空指针解引用并完成修复。"),
        (
            10,
            "<think>分析对话主题</think>\n{\"title\": \"修复 auth/login.rs 空指针错误\"}",
        ),
        (0, "已补充对应单元测试。"),
    ]));

    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
    let launch = BuiltinLaunchConfig {
        provider: Some("anthropic".into()),
        model: Some("claude-sonnet-4-6".into()),
        models_path: Some(models_path.clone()),
        sessions_dir: Some(sessions_dir.clone()),
        ..BuiltinLaunchConfig::default()
    };
    let backend = BuiltinBackend::spawn_with_client(
        ws.to_string_lossy().into_owned(),
        Vec::new(),
        launch,
        llm.clone(),
        ev_tx,
    );

    let _ = recv_event(&mut ev_rx).await;
    backend.send(AcpCommand::NewSession {
        cwd: ws.to_string_lossy().into_owned(),
    });
    let sid = loop {
        if let AcpEvent::SessionReady { session_id, .. } = recv_event(&mut ev_rx).await {
            break session_id;
        }
    };

    // 1. 首轮对话触发占位标题，回合结束后旁路调用独立标题模型升级标题
    backend.send(AcpCommand::Prompt {
        prompt_id: 1,
        session_id: sid.clone(),
        text: "帮我看看登录报错".into(),
        images: Vec::new(),
    });
    let mut seen_titles = Vec::new();
    let mut turn1_done = false;
    while !turn1_done
        || !seen_titles
            .iter()
            .any(|t| t == "修复 auth/login.rs 空指针错误")
    {
        match recv_event(&mut ev_rx).await {
            AcpEvent::Update {
                update: SessionUpdate::SessionTitle(t),
                ..
            } => seen_titles.push(t),
            AcpEvent::PromptFinished { prompt_id: 1, .. } => turn1_done = true,
            _ => {}
        }
    }
    assert!(seen_titles.iter().any(|t| t == "帮我看看登录报错"));
    assert_eq!(
        seen_titles.last().map(String::as_str),
        Some("修复 auth/login.rs 空指针错误")
    );

    // 2. 校验旁路标题调用严格使用独立标题模型、零工具面、关闭缓存键
    let calls = llm.calls();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].model_key, "anthropic/claude-sonnet-4-6");
    assert_eq!(calls[1].model_key, "google/gemini-2.5-flash");
    assert_eq!(calls[1].tools_len, 0);
    assert!(calls[1].session_id.is_none());
    assert_eq!(calls[1].cache_retention, CacheRetention::None);
    assert!(calls[1].system_prompt.contains("session title generator"));

    // 3. 第二轮不应再次触发自动标题请求
    backend.send(AcpCommand::Prompt {
        prompt_id: 2,
        session_id: sid.clone(),
        text: "补一下单测".into(),
        images: Vec::new(),
    });
    loop {
        if matches!(
            recv_event(&mut ev_rx).await,
            AcpEvent::PromptFinished { prompt_id: 2, .. }
        ) {
            break;
        }
    }
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert_eq!(llm.calls().len(), 3);

    // 4. 磁盘 JSONL 持久化了最终 AI 标题
    let store = JsonlSessionStore::new(sessions_dir.clone());
    let (_, loaded) = store.load(&sid, None).unwrap();
    assert_eq!(loaded.derived_title(), "修复 auth/login.rs 空指针错误");

    backend.shutdown().await;
    let _ = std::fs::remove_dir_all(&ws);
    let _ = std::fs::remove_dir_all(&sessions_dir);
}

#[tokio::test]
async fn manual_rename_beats_in_flight_auto_title_and_auto_regenerate_works() {
    let ws = temp_workspace("rename-race-ws");
    let sessions_dir = temp_workspace("rename-race-store");
    let llm = Arc::new(TitleRecordingLlm::new(vec![
        (0, "已排查配置文件权限问题。"),
        // 慢速自动标题（120ms），模拟在途被用户 /rename 抢先改名
        (120, "{\"title\": \"迟到的自动标题\"}"),
        // 显式 /rename --auto 的重起结果
        (0, "{\"title\": \"修复配置文件权限异常\"}"),
    ]));

    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
    let launch = BuiltinLaunchConfig {
        sessions_dir: Some(sessions_dir.clone()),
        session_title: Some(SessionTitleConfig {
            auto_enabled: true,
            model: None,
        }),
        ..BuiltinLaunchConfig::default()
    };
    let backend = BuiltinBackend::spawn_with_client(
        ws.to_string_lossy().into_owned(),
        Vec::new(),
        launch,
        llm.clone(),
        ev_tx,
    );

    let _ = recv_event(&mut ev_rx).await;
    backend.send(AcpCommand::NewSession {
        cwd: ws.to_string_lossy().into_owned(),
    });
    let sid = loop {
        if let AcpEvent::SessionReady { session_id, .. } = recv_event(&mut ev_rx).await {
            break session_id;
        }
    };

    backend.send(AcpCommand::Prompt {
        prompt_id: 1,
        session_id: sid.clone(),
        text: "看看配置权限".into(),
        images: Vec::new(),
    });
    loop {
        if matches!(
            recv_event(&mut ev_rx).await,
            AcpEvent::PromptFinished { prompt_id: 1, .. }
        ) {
            break;
        }
    }

    // 1. 立即执行手动 /rename，抢先覆盖并取消在途自动标题
    backend.send(AcpCommand::Prompt {
        prompt_id: 2,
        session_id: sid.clone(),
        text: "/rename 手工指定标题".into(),
        images: Vec::new(),
    });
    loop {
        if matches!(
            recv_event(&mut ev_rx).await,
            AcpEvent::PromptFinished { prompt_id: 2, .. }
        ) {
            break;
        }
    }
    tokio::time::sleep(Duration::from_millis(160)).await;

    let store = JsonlSessionStore::new(sessions_dir.clone());
    let (_, loaded) = store.load(&sid, None).unwrap();
    assert_eq!(loaded.derived_title(), "手工指定标题");

    // 2. 执行 /rename --auto 按最近对话重起标题
    backend.send(AcpCommand::Prompt {
        prompt_id: 3,
        session_id: sid.clone(),
        text: "/rename --auto".into(),
        images: Vec::new(),
    });
    loop {
        if matches!(
            recv_event(&mut ev_rx).await,
            AcpEvent::PromptFinished { prompt_id: 3, .. }
        ) {
            break;
        }
    }
    let (_, reloaded) = store.load(&sid, None).unwrap();
    assert_eq!(reloaded.derived_title(), "修复配置文件权限异常");

    backend.shutdown().await;
    let _ = std::fs::remove_dir_all(&ws);
    let _ = std::fs::remove_dir_all(&sessions_dir);
}
