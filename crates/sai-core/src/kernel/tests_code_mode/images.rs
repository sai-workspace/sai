//! 【内置内核】【Code Mode 图片】分别核对工具时间线预览和模型请求中的图片块。

use super::*;
use crate::acp::ToolImage;

/// 【内置内核】【图片回归】在临时工作区 `ws` 按 `mode` 执行脚本模型 `steps`，返回时间线事件与最后一次模型请求。
async fn run_image_turn(
    ws: &std::path::Path,
    mode: ToolMode,
    mut steps: Vec<StepFn>,
) -> (Vec<AcpEvent>, LlmContext) {
    // 1. 使用脚本模型执行指定工具，不读取用户的模型配置
    steps.push(CodeModeMockLlm::text("images ok"));
    let llm = Arc::new(CodeModeMockLlm::new(steps));
    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
    let backend = BuiltinBackend::spawn_with_clients(
        ws.to_string_lossy().into_owned(),
        Vec::new(),
        BuiltinLaunchConfig {
            ephemeral: true,
            default_mode: Some(ExecutionMode::Yolo),
            tool_policy: Some(ToolPolicyConfig {
                mode,
                ..ToolPolicyConfig::default()
            }),
            ..BuiltinLaunchConfig::default()
        },
        llm.clone(),
        None,
        ev_tx,
    );
    backend.send(AcpCommand::NewSession {
        cwd: ws.to_string_lossy().into_owned(),
    });
    let sid = wait_session_ready(&mut ev_rx).await;

    // 2. 收集同一回合的全部工具事件和模型请求
    backend.send(AcpCommand::Prompt {
        prompt_id: 1,
        session_id: sid,
        text: "read multiple files and an image".into(),
        images: Vec::new(),
    });
    let (reply, events) = collect_until_prompt_finished(&mut ev_rx, 1).await;
    backend.shutdown().await;
    assert!(reply.contains("images ok"));
    (events, llm.seen_contexts().pop().expect("缺少模型请求"))
}

/// 【内置内核】【图片回归】从 `events` 提取各工具的调用编号与预览附件，按事件顺序返回。
fn tool_previews(events: &[AcpEvent]) -> Vec<(&str, &ToolImage)> {
    let mut previews = Vec::new();
    for event in events {
        let AcpEvent::Update { update, .. } = event else {
            continue;
        };
        match update {
            SessionUpdate::ToolCall {
                call_id, images, ..
            }
            | SessionUpdate::ToolCallUpdate {
                call_id, images, ..
            } => {
                previews.extend(images.iter().map(|img| (call_id.as_str(), img)));
            }
            _ => {}
        }
    }
    previews
}

/// 【内置内核】【图片回归】从模型请求 `ctx` 中返回指定工具 `name` 最近一次回传的内容块。
fn tool_content<'a>(ctx: &'a LlmContext, name: &str) -> &'a [ContentBlock] {
    ctx.messages
        .iter()
        .rev()
        .find_map(|message| match message {
            LlmMessage::ToolResult {
                tool_name, content, ..
            } if tool_name == name => Some(content.as_slice()),
            _ => None,
        })
        .expect("模型应收到工具结果")
}

/// 【内置内核】【图片回归】从 `content` 提取模型可见的图片，按顺序返回媒体类型和 Base64 数据。
fn model_images(content: &[ContentBlock]) -> Vec<(&str, &str)> {
    content
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Image { mime_type, data }
            | ContentBlock::ToolImage { mime_type, data } => {
                Some((mime_type.as_str(), data.as_str()))
            }
            _ => None,
        })
        .collect()
}

/// 【内置内核】【图片回归】无参数，验证单次嵌套读取只产生一个工具预览，无返回值。
#[tokio::test]
async fn code_mode_nested_read_previews_image_once() {
    let ws = temp_ws("codemode-preview");
    let png = "iVBORw0KGgoAAAANSUhEUgAAABAAAAAQCAYAAAAf8/9hAAAAG0lEQVR4nGOwqnrynxLMMGrAaBiMpoP/wyQMAK5flx9C5/twAAAAAElFTkSuQmCC";
    std::fs::write(ws.join("shot.png"), crate::decode_base64(png).unwrap()).unwrap();
    let (events, ctx) = run_image_turn(
        &ws,
        ToolMode::CodeMode,
        vec![CodeModeMockLlm::tool_calls(vec![(
            "e1",
            "exec",
            json!({"code": "await tools.read({path: 'shot.png'})"}),
        )])],
    )
    .await;
    let previews = tool_previews(&events);
    assert_eq!(previews.len(), 1, "一次读取应只展示一张图片");
    assert_eq!(previews[0].1.base64_data.as_deref(), Some(png));
    assert_eq!(previews[0].1.path.as_deref(), ws.join("shot.png").to_str());
    assert_eq!(
        model_images(tool_content(&ctx, "exec")),
        [("image/png", png)]
    );
    let _ = std::fs::remove_dir_all(&ws);
}

/// 【内置内核】【Code Mode 图片】无参数，验证嵌套 read 的多文件文本与图片自动回传到模型上下文，无返回值。
#[tokio::test]
async fn code_mode_nested_read_forwards_images_and_batch_text_to_model() {
    let ws = temp_ws("codemode-images");
    std::fs::write(ws.join("one.txt"), "ONE_MULTI_TEXT").unwrap();
    std::fs::write(ws.join("two.txt"), "TWO_MULTI_TEXT").unwrap();
    std::fs::write(ws.join("shot.png"), b"fake-png-bytes").unwrap();
    std::fs::write(ws.join("shot2.png"), b"shot2-png").unwrap();

    let script = "\
const [bundle, gallery] = await Promise.all([
  tools.read({ paths: ['one.txt', 'two.txt'] }),
  tools.read({ paths: ['shot.png', 'shot2.png'] }),
]);
text('bundle:' + bundle.includes('ONE_MULTI_TEXT') + ':' + bundle.includes('TWO_MULTI_TEXT'));
text('gallery:' + gallery.includes('shot.png') + ':' + gallery.includes('shot2.png'));
";

    let (events, ctx) = run_image_turn(
        &ws,
        ToolMode::CodeModeOnly,
        vec![CodeModeMockLlm::tool_calls(vec![(
            "e1",
            "exec",
            json!({ "code": script }),
        )])],
    )
    .await;
    let exec_content = tool_content(&ctx, "exec");
    let text = exec_content
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(text.contains("bundle:true:true"), "{text}");
    assert!(text.contains("gallery:true:true"), "{text}");
    assert_eq!(
        model_images(exec_content),
        [
            ("image/png", "ZmFrZS1wbmctYnl0ZXM="),
            ("image/png", "c2hvdDItcG5n")
        ]
    );
    assert_eq!(tool_previews(&events).len(), 2, "两张图片应只显示两个预览");
    let _ = std::fs::remove_dir_all(&ws);
}

/// 【内置内核】【图片回归】无参数，验证直接读取、重复读取及手工输出在 exec 和 wait 中各自保留预览，无返回值。
#[tokio::test]
async fn code_mode_wait_keeps_explicit_images_and_separate_reads() {
    let ws = temp_ws("codemode-wait-images");
    std::fs::write(ws.join("shot.png"), b"ABC").unwrap();
    // 1. 在同一脚本中分两次读取相同文件，首段手工输出与文件相同的图片
    let script = "
await tools.read({path: 'shot.png'});
image('data:image/png;base64,QUJD');
yield_control();
await new Promise(resolve => setTimeout(resolve, 200));
await tools.read({path: 'shot.png'});
image({type: 'image', mimeType: 'image/png', data: 'REVG'});
";
    let steps = vec![
        CodeModeMockLlm::tool_calls(vec![("direct", "read", json!({"path": "shot.png"}))]),
        CodeModeMockLlm::tool_calls(vec![("e1", "exec", json!({"code": script}))]),
        Box::new(|model, ctx| {
            let cell_id = extract_last_cell_id(ctx).expect("脚本应主动暂停");
            CodeModeMockLlm::tool_calls(vec![("w1", "wait", json!({"cell_id": cell_id}))])(
                model, ctx,
            )
        }),
    ];
    let (events, ctx) = run_image_turn(&ws, ToolMode::CodeMode, steps).await;

    // 2. 每次读取各自保留预览，外层只展示手工输出
    let previews: Vec<_> = tool_previews(&events)
        .into_iter()
        .map(|(id, img)| (id, img.base64_data.as_deref().unwrap()))
        .collect();
    assert_eq!(
        previews,
        [
            ("direct", "QUJD"),
            ("e1__cm_1", "QUJD"),
            ("e1", "QUJD"),
            ("e1__cm_2", "QUJD"),
            ("w1", "REVG"),
        ]
    );

    // 3. wait 仍需将读取结果和额外图片按顺序交给模型
    assert_eq!(
        model_images(tool_content(&ctx, "wait")),
        [("image/png", "QUJD"), ("image/png", "REVG")]
    );
    let _ = std::fs::remove_dir_all(&ws);
}
