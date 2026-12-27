//! 【代理提问】【多单选与自定义回答回归测试】验证：
//! 1. `ask_user` 生成的两个必填单选（`opts` 无字面 `"other"` 但携带 `other_key`）中，
//!    第 1 题填写自定义回答、第 2 题选预设项后提交不再误报「第 1 题尚未选择答案」；
//! 2. 先选预设项再改为自定义输入时，旧预设选项会被自动清空，避免提交冲突答案；
//! 3. 微信回复解析链路同样支持无字面 `"other"` 选项的自定义单选提交。

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use serde_json::json;
use tokio::sync::mpsc;

use crate::acp::{
    AcpCommand, ElicitationField, ElicitationFieldKind, ElicitationOption, ElicitationRequest,
};
use crate::backend::BackendHandle;

use super::{App, ElicitationState};

fn make_two_single_select_request() -> ElicitationRequest {
    ElicitationRequest {
        rpc_id: json!("elicit_two_single"),
        session_id: "sess-1".into(),
        elicitation_id: "call-1".into(),
        mode: "form".into(),
        message: "请回答以下问题".into(),
        url: None,
        fields: vec![
            ElicitationField {
                key: "q0".into(),
                title: "第 1 题：选择实现方案".into(),
                description: String::new(),
                required: true,
                kind: ElicitationFieldKind::SingleSelect(vec![
                    ElicitationOption {
                        value: "方案 A".into(),
                        label: "方案 A".into(),
                        description: String::new(),
                    },
                    ElicitationOption {
                        value: "方案 B".into(),
                        label: "方案 B".into(),
                        description: String::new(),
                    },
                ]),
                other_key: Some("q0_other".into()),
                other_title: "其他补充".into(),
            },
            ElicitationField {
                key: "q1".into(),
                title: "第 2 题：是否立即编译".into(),
                description: String::new(),
                required: true,
                kind: ElicitationFieldKind::SingleSelect(vec![
                    ElicitationOption {
                        value: "立即编译".into(),
                        label: "立即编译".into(),
                        description: String::new(),
                    },
                    ElicitationOption {
                        value: "暂不编译".into(),
                        label: "暂不编译".into(),
                        description: String::new(),
                    },
                ]),
                other_key: Some("q1_other".into()),
                other_title: "其他补充".into(),
            },
        ],
    }
}

#[test]
fn two_single_selects_with_first_custom_answer_submits_without_false_unanswered_error() {
    let (tx, mut rx) = mpsc::unbounded_channel::<AcpCommand>();
    let mut app = App::new(
        Some(BackendHandle::dummy_for_test(tx)),
        "/tmp/repo".into(),
        None,
        true,
        false,
    );
    app.elicitation = Some(ElicitationState::new(make_two_single_select_request()));

    // 1. 第 1 题先空格选一下预设项，再按 i 进入自定义输入并键入文本，再按 Enter 切到第 2 题
    app.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE));
    app.handle_key(KeyEvent::new(KeyCode::Char('i'), KeyModifiers::NONE));
    for ch in "采用方案 C".chars() {
        app.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(app.elicitation.as_ref().unwrap().active_field, 1);
    assert!(app.elicitation.as_ref().unwrap().is_field_answered(0));
    assert_eq!(
        app.elicitation.as_ref().unwrap().answers[0].selected_idx,
        None
    );

    // 2. 第 2 题按 Enter 选中第 1 项并自动提交整份表单，不应报错提示第 1 题未回答
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(
        app.elicitation.is_none(),
        "第 1 题已填写自定义回答，提交应直接通过并关闭抽屉，toast={:?}",
        app.toast
    );

    let sent = rx.try_recv().expect("应向后端发送 AnswerElicitation");
    match sent {
        AcpCommand::AnswerElicitation {
            action, content, ..
        } => {
            assert_eq!(action, "accept");
            assert_eq!(
                content,
                Some(json!({
                    "q0_other": "采用方案 C",
                    "q1": "立即编译",
                }))
            );
        }
        other => panic!("期望 AnswerElicitation，实际: {other:?}"),
    }
}

/// 【代理提问】【粘贴回答】验证自填项覆盖预设答案，选择状态和核对页忽略粘贴，无参数和返回值。
#[test]
fn paste_only_updates_the_active_write_in_answer() {
    let mut app = App::new(None, "/tmp".into(), None, false, false);
    app.elicitation = Some(ElicitationState::new(make_two_single_select_request()));
    app.handle_key(KeyCode::Char(' ').into());
    app.handle_paste("选择时忽略".into());
    assert_eq!(
        app.elicitation.as_ref().unwrap().answers[0].selected_idx,
        Some(0)
    );
    app.handle_key(KeyCode::Char('i').into());
    app.handle_paste("自填\n答案".into());
    app.handle_key(KeyCode::BackTab.into());
    assert!(app.elicitation.as_ref().unwrap().review_scroll.is_some());
    app.handle_paste("核对时忽略".into());
    let answer = &app.elicitation.as_ref().unwrap().answers[0];
    assert_eq!(answer.text, "自填 答案");
    assert_eq!(answer.selected_idx, None);
    assert!(app.editor.is_empty());
}

#[test]
fn required_single_select_still_rejects_when_both_option_and_custom_are_empty() {
    let mut state = ElicitationState::new(make_two_single_select_request());
    state.answers[1].selected_idx = Some(0);
    let err = state.build_content().unwrap_err();
    assert!(err.contains("第 1 题"), "实际错误: {err}");
}
