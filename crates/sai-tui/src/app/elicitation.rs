//! ACP `elicitation/create`（含 `agy ask_question`）交互式提问表单状态机与按键处理。

mod navigation;
use serde_json::{Map, Value, json};

use crate::acp::{AcpCommand, ElicitationFieldKind, ElicitationRequest};
use crate::transcript::{
    QuestionAnswer, QuestionRecord, QuestionRecordItem, is_generic_elicitation_message,
};

use super::App;

/// 单个提问字段的交互编辑状态。
#[derive(Debug, Clone)]
pub struct ElicitationFieldState {
    pub selected_idx: Option<usize>,
    pub checked: Vec<bool>,
    pub text: String,
    pub bool_val: bool,
    pub cursor_opt: usize,
    pub editing_text: bool,
    /// 手动滚动时的内容区行偏移量（用于查看超长问题或选项细则）
    pub scroll_offset: usize,
    /// 为 `true` 时视口自动跟随聚焦选项；用户滚轮或 `PageUp/PageDown` 滚动后置为 `false`
    pub scroll_pinned_to_cursor: bool,
}

/// 活跃中的 `elicitation/create` 表单会话状态。
#[derive(Debug, Clone)]
pub struct ElicitationState {
    pub req: ElicitationRequest,
    pub answers: Vec<ElicitationFieldState>,
    pub active_field: usize,
    /// 核对页单独保存滚动位置，不覆盖题目草稿和选项焦点
    pub review_scroll: Option<usize>,
}

impl ElicitationState {
    /// 根据收到的 `ElicitationRequest` 初始化各字段默认选择与输入焦点。
    ///
    /// 参数:
    /// - `req`: 服务端发起的提问/表单请求
    ///
    /// 返回:
    /// - 初始化后的 `ElicitationState`
    pub fn new(req: ElicitationRequest) -> Self {
        let answers = req
            .fields
            .iter()
            .map(|f| match &f.kind {
                ElicitationFieldKind::SingleSelect(opts) => ElicitationFieldState {
                    selected_idx: None,
                    checked: Vec::new(),
                    text: String::new(),
                    bool_val: true,
                    cursor_opt: 0,
                    editing_text: opts.is_empty(),
                    scroll_offset: 0,
                    scroll_pinned_to_cursor: true,
                },
                ElicitationFieldKind::MultiSelect { options, .. } => ElicitationFieldState {
                    selected_idx: None,
                    checked: vec![false; options.len()],
                    text: String::new(),
                    bool_val: true,
                    cursor_opt: 0,
                    editing_text: options.is_empty(),
                    scroll_offset: 0,
                    scroll_pinned_to_cursor: true,
                },
                ElicitationFieldKind::Text { default }
                | ElicitationFieldKind::Number { default, .. } => ElicitationFieldState {
                    selected_idx: None,
                    checked: Vec::new(),
                    text: default.clone(),
                    bool_val: true,
                    cursor_opt: 0,
                    editing_text: true,
                    scroll_offset: 0,
                    scroll_pinned_to_cursor: true,
                },
                ElicitationFieldKind::Boolean { default } => ElicitationFieldState {
                    selected_idx: None,
                    checked: Vec::new(),
                    text: String::new(),
                    bool_val: *default,
                    cursor_opt: usize::from(!*default),
                    editing_text: false,
                    scroll_offset: 0,
                    scroll_pinned_to_cursor: true,
                },
            })
            .collect();
        Self {
            req,
            answers,
            active_field: 0,
            review_scroll: None,
        }
    }

    /// 判断当前字段是否已完成有效作答（用于多题页签展示 `✓` 标记）。
    pub fn is_field_answered(&self, idx: usize) -> bool {
        let Some(field) = self.req.fields.get(idx) else {
            return false;
        };
        let Some(ans) = self.answers.get(idx) else {
            return false;
        };
        match &field.kind {
            ElicitationFieldKind::SingleSelect(_) => {
                ans.selected_idx.is_some()
                    || (field.other_key.is_some() && !ans.text.trim().is_empty())
            }
            ElicitationFieldKind::MultiSelect { .. } => {
                ans.checked.iter().any(|&c| c)
                    || (field.other_key.is_some() && !ans.text.trim().is_empty())
            }
            ElicitationFieldKind::Text { .. } | ElicitationFieldKind::Number { .. } => {
                !ans.text.trim().is_empty()
            }
            ElicitationFieldKind::Boolean { .. } => true,
        }
    }

    /// 组装符合 `requestedSchema` 校验规则的 `content` JSON 对象；若存在未满足的必填或数值校验则返回错误提示。
    pub fn build_content(&self) -> Result<Value, String> {
        let mut map = Map::new();
        for (idx, (field, ans)) in self.req.fields.iter().zip(self.answers.iter()).enumerate() {
            match &field.kind {
                ElicitationFieldKind::SingleSelect(opts) => {
                    let custom = ans.text.trim();
                    let has_custom = field.other_key.is_some() && !custom.is_empty();
                    if let Some(other_key) = &field.other_key
                        && !custom.is_empty()
                    {
                        map.insert(other_key.clone(), Value::String(custom.to_string()));
                    }
                    let chosen_val = if let Some(sel) = ans.selected_idx {
                        opts.get(sel).map(|o| o.value.clone())
                    } else if has_custom {
                        opts.iter()
                            .find(|o| o.value.eq_ignore_ascii_case("other"))
                            .map(|o| o.value.clone())
                    } else {
                        None
                    };
                    if let Some(val) = chosen_val {
                        map.insert(field.key.clone(), Value::String(val));
                    } else if !has_custom && field.required {
                        return Err(format!("第 {} 题尚未选择答案", idx + 1));
                    }
                }
                ElicitationFieldKind::MultiSelect {
                    options,
                    min_items,
                    max_items,
                } => {
                    let custom = ans.text.trim();
                    let mut picked: Vec<Value> = options
                        .iter()
                        .zip(ans.checked.iter())
                        .filter(|&(_, &on)| on)
                        .map(|(opt, _)| Value::String(opt.value.clone()))
                        .collect();
                    if let Some(other_key) = &field.other_key
                        && !custom.is_empty()
                    {
                        map.insert(other_key.clone(), Value::String(custom.to_string()));
                        if let Some(other_opt) = options
                            .iter()
                            .find(|o| o.value.eq_ignore_ascii_case("other"))
                            && !picked
                                .iter()
                                .any(|v| v.as_str() == Some(other_opt.value.as_str()))
                        {
                            picked.push(Value::String(other_opt.value.clone()));
                        }
                    }
                    let min_req = min_items.unwrap_or(usize::from(field.required));
                    if picked.len() < min_req && (custom.is_empty() || field.other_key.is_none()) {
                        return Err(format!("第 {} 题请至少勾选 {min_req} 项", idx + 1));
                    }
                    if let Some(max_req) = max_items
                        && picked.len() > *max_req
                    {
                        return Err(format!("第 {} 题最多选择 {max_req} 项", idx + 1));
                    }
                    if !picked.is_empty() || field.required {
                        map.insert(field.key.clone(), Value::Array(picked));
                    }
                }
                ElicitationFieldKind::Text { .. } => {
                    let v = ans.text.trim();
                    if v.is_empty() {
                        if field.required {
                            return Err(format!("第 {} 题不能为空", idx + 1));
                        }
                    } else {
                        map.insert(field.key.clone(), Value::String(v.to_string()));
                    }
                }
                ElicitationFieldKind::Number { integer, .. } => {
                    let v = ans.text.trim();
                    if v.is_empty() {
                        if field.required {
                            return Err(format!("第 {} 题请输入数字", idx + 1));
                        }
                    } else if *integer {
                        let parsed = v
                            .parse::<i64>()
                            .map_err(|_| format!("第 {} 题需要填写整数", idx + 1))?;
                        map.insert(field.key.clone(), json!(parsed));
                    } else {
                        let parsed = v
                            .parse::<f64>()
                            .ok()
                            .filter(|n| n.is_finite())
                            .ok_or_else(|| format!("第 {} 题需要填写有效数字", idx + 1))?;
                        map.insert(field.key.clone(), json!(parsed));
                    }
                }
                ElicitationFieldKind::Boolean { .. } => {
                    map.insert(field.key.clone(), Value::Bool(ans.bool_val));
                }
            }
        }
        Ok(Value::Object(map))
    }

    /// 【代理提问】【生成问答归档】将当前表单的全部问题、选项与用户回答（或取消态）转为可持久展示在时间线中的结构化记录。
    ///
    /// 参数:
    /// - `action`: 回传给后端的动作（`"accept"` / `"cancel"` / `"decline"`）
    ///
    /// 返回:
    /// - 包含完整问题细则与人类可读回答的 `QuestionRecord`
    pub fn to_question_record(&self, action: &str) -> QuestionRecord {
        let cancelled = action != "accept";
        let message =
            if self.req.fields.is_empty() || !is_generic_elicitation_message(&self.req.message) {
                self.req.message.trim().to_string()
            } else {
                String::new()
            };
        let items = self
            .req
            .fields
            .iter()
            .zip(self.answers.iter())
            .map(|(field, ans)| {
                let options = match &field.kind {
                    ElicitationFieldKind::SingleSelect(opts)
                    | ElicitationFieldKind::MultiSelect { options: opts, .. } => opts
                        .iter()
                        .map(|o| {
                            if o.description.is_empty() {
                                o.label.clone()
                            } else {
                                format!("{} — {}", o.label, o.description)
                            }
                        })
                        .collect(),
                    ElicitationFieldKind::Boolean { .. } => {
                        vec!["是 (Yes)".into(), "否 (No)".into()]
                    }
                    ElicitationFieldKind::Text { .. } | ElicitationFieldKind::Number { .. } => {
                        Vec::new()
                    }
                };
                let answer = if cancelled {
                    QuestionAnswer::Cancelled
                } else {
                    resolve_field_answer(field, ans)
                };
                QuestionRecordItem {
                    question: field.title.clone(),
                    description: field.description.clone(),
                    options,
                    answer,
                }
            })
            .collect();
        QuestionRecord {
            message,
            url: self.req.url.clone(),
            pending: false,
            cancelled,
            items,
            raw_output: None,
        }
    }
}

/// 将单个提问字段的交互状态解析为人类可读的 `QuestionAnswer`。
fn resolve_field_answer(
    field: &crate::acp::ElicitationField,
    ans: &ElicitationFieldState,
) -> QuestionAnswer {
    let custom = ans.text.trim();
    match &field.kind {
        ElicitationFieldKind::SingleSelect(opts) => {
            let mut picks = Vec::new();
            if let Some(sel) = ans.selected_idx
                && let Some(opt) = opts.get(sel)
            {
                if opt.value.eq_ignore_ascii_case("other") && !custom.is_empty() {
                    picks.push(format!("自定义: {custom}"));
                } else {
                    picks.push(opt.label.clone());
                }
            }
            if field.other_key.is_some() && !custom.is_empty() {
                let custom_tag = format!("自定义: {custom}");
                if !picks.iter().any(|p| p == &custom_tag) {
                    picks.push(custom_tag);
                }
            }
            if picks.is_empty() {
                QuestionAnswer::Unanswered
            } else {
                QuestionAnswer::Selected(picks)
            }
        }
        ElicitationFieldKind::MultiSelect { options, .. } => {
            let mut picks: Vec<String> = options
                .iter()
                .zip(ans.checked.iter())
                .filter(|&(_, &on)| on)
                .map(|(opt, _)| {
                    if opt.value.eq_ignore_ascii_case("other") && !custom.is_empty() {
                        format!("自定义: {custom}")
                    } else {
                        opt.label.clone()
                    }
                })
                .collect();
            if field.other_key.is_some() && !custom.is_empty() {
                let custom_tag = format!("自定义: {custom}");
                if !picks.iter().any(|p| p == &custom_tag) {
                    picks.push(custom_tag);
                }
            }
            if picks.is_empty() {
                QuestionAnswer::Unanswered
            } else {
                QuestionAnswer::Selected(picks)
            }
        }
        ElicitationFieldKind::Text { .. } | ElicitationFieldKind::Number { .. } => {
            if custom.is_empty() {
                QuestionAnswer::Unanswered
            } else {
                QuestionAnswer::Text(custom.to_string())
            }
        }
        ElicitationFieldKind::Boolean { .. } => QuestionAnswer::Boolean(ans.bool_val),
    }
}

impl App {
    /// 【代理提问】【提交】校验当前答案，失败时保留表单并提示错误
    pub(super) fn try_submit_elicitation(&mut self) {
        let Some(state) = &self.elicitation else {
            return;
        };
        match state.build_content() {
            Ok(content) => {
                self.answer_elicitation("accept", Some(content));
            }
            Err(err) => {
                self.toast(err, true);
            }
        }
    }

    pub(super) fn answer_elicitation(&mut self, action: &str, content: Option<Value>) {
        if let Some(state) = self.elicitation.take() {
            // 1. 将完整问题与用户回答（或取消态）归档到正文时间线，确保提交后细则始终完整可见
            let record = state.to_question_record(action);
            self.transcript.record_question_answer(record);
            // 2. 向当前 ACP 后端回传 `elicitation/create` 响应
            if let Some(client) = self.active_client() {
                client.send(AcpCommand::AnswerElicitation {
                    rpc_id: state.req.rpc_id,
                    action: action.to_string(),
                    content,
                });
            }
        }
        self.sync_wechat_state();
    }
}
