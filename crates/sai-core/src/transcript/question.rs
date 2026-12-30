//! 【代理提问】【问答记录模型】保存代理向用户发起提问时的完整问题、说明、选项与用户回答，
//! 并在恢复历史会话（无实时交互状态）时从 `ask_question` 工具的 `rawInput` 与 `output` 还原结构化问答细则。

use serde_json::Value;

use crate::acp::{ElicitationFieldKind, ElicitationRequest};

use super::{Entry, EntryKind, Transcript};

/// 单个提问字段的用户回答状态。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum QuestionAnswer {
    /// 等待用户作答中
    Pending,
    /// 用户主动取消了本次提问
    Cancelled,
    /// 非必填题未作答
    Unanswered,
    /// 单选或多选结果（已解析为人类可读选项文案，自定义回复会一并体现）
    Selected(Vec<String>),
    /// 自由文本或数字回复
    Text(String),
    /// 布尔确认结果
    Boolean(bool),
}

/// 单道提问及其回答细则。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct QuestionRecordItem {
    pub question: String,
    pub description: String,
    pub options: Vec<String>,
    pub answer: QuestionAnswer,
}

/// 一次完整的代理提问与用户回答记录。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct QuestionRecord {
    pub message: String,
    pub url: Option<String>,
    pub pending: bool,
    pub cancelled: bool,
    pub items: Vec<QuestionRecordItem>,
    /// 当历史回放输出无法精确按题号映射时，完整保留原始回答文本避免丢失细则
    pub raw_output: Option<String>,
}

/// 判断给定工具名或类别是否属于向用户提问类工具（`ask_question` / `AskUserQuestion` / `request_user_input`）。
///
/// 参数:
/// - `name`: 归一化或原始工具名
/// - `kind`: ACP 工具类别
///
/// 返回:
/// - 属于提问类工具时返回 `true`
pub fn is_question_tool(name: &str, kind: &str) -> bool {
    if kind.eq_ignore_ascii_case("question") {
        return true;
    }
    matches!(
        name.trim().to_ascii_lowercase().as_str(),
        "ask_user"
            | "ask_question"
            | "askuserquestion"
            | "ask_user_question"
            | "request_user_input"
    )
}

/// 判断 `elicitation/create` 顶层 `message` 是否仅为泛化模板文案（避免与具体题干重复展示）。
///
/// 参数:
/// - `msg`: 请求自带的顶层说明文案
///
/// 返回:
/// - 属于空白或模板占位文案时返回 `true`
pub fn is_generic_elicitation_message(msg: &str) -> bool {
    let trimmed = msg.trim();
    if trimmed.is_empty() || trimmed == "代理需要您的回复以继续" {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    (lower.starts_with("the agent has ")
        && (lower.ends_with(" question.")
            || lower.ends_with(" questions.")
            || lower.ends_with(" question")
            || lower.ends_with(" questions")))
        || lower.ends_with(" questions")
        || lower.ends_with(" question")
}

impl QuestionRecord {
    /// 基于收到的 `ElicitationRequest` 构建「等待回答中」的问答记录，用于在提问期间同步预览问题明细。
    ///
    /// 参数:
    /// - `req`: 服务端发起的提问请求
    ///
    /// 返回:
    /// - 处于 `pending = true` 状态的 `QuestionRecord`
    pub fn pending_from_request(req: &ElicitationRequest) -> Self {
        let message = if req.fields.is_empty() || !is_generic_elicitation_message(&req.message) {
            req.message.trim().to_string()
        } else {
            String::new()
        };
        let items = req
            .fields
            .iter()
            .map(|f| QuestionRecordItem {
                question: f.title.clone(),
                description: f.description.clone(),
                options: field_option_labels(&f.kind),
                answer: QuestionAnswer::Pending,
            })
            .collect();
        Self {
            message,
            url: req.url.clone(),
            pending: true,
            cancelled: false,
            items,
            raw_output: None,
        }
    }

    /// 生成单行标题摘要（供新建工具条目或回退标题时使用）。
    ///
    /// 返回:
    /// - 首题题干或顶层提示文案
    pub fn summary_title(&self) -> String {
        if let Some(first) = self.items.first()
            && !first.question.trim().is_empty()
        {
            return first.question.trim().to_string();
        }
        if !self.message.trim().is_empty() {
            return self.message.trim().to_string();
        }
        "等待确认".to_string()
    }

    /// 当会话由历史恢复（内存中无实时作答记录）时，从工具入参 `rawInput` 与输出 `output` 解析结构化问答细则。
    ///
    /// 参数:
    /// - `title`: 工具展示标题
    /// - `status`: 工具当前状态
    /// - `raw_input`: 工具入参 JSON
    /// - `output`: 工具输出文本
    ///
    /// 返回:
    /// - 提取到有效问题或输出时返回 `Some(QuestionRecord)`，否则返回 `None`
    pub fn from_tool_fallback(
        title: &str,
        status: &str,
        raw_input: Option<&Value>,
        output: &str,
    ) -> Option<Self> {
        let trimmed_out = output.trim();
        let is_pending = matches!(
            status.trim().to_ascii_lowercase().as_str(),
            "in_progress" | "pending" | "running"
        );
        let is_cancelled = matches!(
            status.trim().to_ascii_lowercase().as_str(),
            "cancelled" | "canceled"
        ) || is_cancelled_question_output(trimmed_out);

        // 1. 从 rawInput 提取全部问题及候选项（兼容 agy、Claude AskUserQuestion 与单题对象）
        let mut items = extract_questions_from_raw_input(raw_input);
        let mut raw_output = None;

        // 2. 尝试将结构化 JSON 输出按题号或题干映射到各题；未能精确映射时完整保留原始输出
        if !trimmed_out.is_empty() && !is_cancelled {
            let mapped = apply_structured_output(&mut items, trimmed_out);
            if !mapped {
                raw_output = Some(trimmed_out.to_string());
            }
        }

        // 3. 补齐剩余题目的状态（进行中 / 已取消 / 未作答）
        for item in &mut items {
            if item.answer == QuestionAnswer::Pending {
                if is_cancelled {
                    item.answer = QuestionAnswer::Cancelled;
                } else if !is_pending {
                    item.answer = QuestionAnswer::Unanswered;
                }
            }
        }

        // 4. 若入参未含结构化问题，至少保留标题与完整输出，避免空白卡片
        if items.is_empty() && raw_output.is_none() {
            let clean_title = title.trim();
            if clean_title.is_empty() || is_vague_question_title(clean_title) {
                return None;
            }
            items.push(QuestionRecordItem {
                question: clean_title.to_string(),
                description: String::new(),
                options: Vec::new(),
                answer: if is_cancelled {
                    QuestionAnswer::Cancelled
                } else if is_pending {
                    QuestionAnswer::Pending
                } else {
                    QuestionAnswer::Unanswered
                },
            });
        }

        Some(Self {
            message: String::new(),
            url: None,
            pending: is_pending,
            cancelled: is_cancelled,
            items,
            raw_output,
        })
    }
}

/// 提取单个提问字段的候选选项文案列表。
fn field_option_labels(kind: &ElicitationFieldKind) -> Vec<String> {
    match kind {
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
        ElicitationFieldKind::Boolean { .. } => vec!["是 (Yes)".into(), "否 (No)".into()],
        ElicitationFieldKind::Text { .. } | ElicitationFieldKind::Number { .. } => Vec::new(),
    }
}

/// 从工具入参 JSON 提取问题列表（兼容 `questions[]`、`question`、`message`、`prompt`）。
fn extract_questions_from_raw_input(raw_input: Option<&Value>) -> Vec<QuestionRecordItem> {
    let Some(inp) = raw_input else {
        return Vec::new();
    };
    if let Some(arr) = inp.get("questions").and_then(Value::as_array) {
        let mut out = Vec::with_capacity(arr.len());
        for item in arr {
            let q = item["question"]
                .as_str()
                .or_else(|| item["title"].as_str())
                .or_else(|| item["prompt"].as_str())
                .map(str::trim)
                .unwrap_or("");
            if q.is_empty() {
                continue;
            }
            let desc = item["description"]
                .as_str()
                .map(str::trim)
                .unwrap_or("")
                .to_string();
            let options = extract_json_options(item.get("options"));
            out.push(QuestionRecordItem {
                question: q.to_string(),
                description: desc,
                options,
                answer: QuestionAnswer::Pending,
            });
        }
        return out;
    }
    if let Some(q) = inp["question"]
        .as_str()
        .or_else(|| inp["message"].as_str())
        .or_else(|| inp["prompt"].as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return vec![QuestionRecordItem {
            question: q.to_string(),
            description: inp["description"]
                .as_str()
                .map(str::trim)
                .unwrap_or("")
                .to_string(),
            options: extract_json_options(inp.get("options")),
            answer: QuestionAnswer::Pending,
        }];
    }
    Vec::new()
}

/// 提取 `options` 数组中的人类可读选项文案（兼容纯字符串数组与 `{label, description}` 对象数组）。
fn extract_json_options(node: Option<&Value>) -> Vec<String> {
    let Some(arr) = node.and_then(Value::as_array) else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|v| {
            if let Some(s) = v.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                return Some(s.to_string());
            }
            let label = v["label"]
                .as_str()
                .or_else(|| v["title"].as_str())
                .or_else(|| v["value"].as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())?;
            let desc = v["description"].as_str().map(str::trim).unwrap_or("");
            if desc.is_empty() {
                Some(label.to_string())
            } else {
                Some(format!("{label} — {desc}"))
            }
        })
        .collect()
}

/// 尝试将 JSON 形式的回答输出精确写入各题的 `answer` 字段。
///
/// 参数:
/// - `items`: 已提取的提问列表
/// - `trimmed_out`: 去除首尾空白后的工具输出文本
///
/// 返回:
/// - 成功映射至少一道题的回答时返回 `true`
fn apply_structured_output(items: &mut [QuestionRecordItem], trimmed_out: &str) -> bool {
    let json_slice = strip_answer_prefix(trimmed_out);
    if items.is_empty() || !json_slice.starts_with('{') {
        return false;
    }
    let Ok(val) = serde_json::from_str::<Value>(json_slice) else {
        return false;
    };
    let Some(obj) = val.as_object() else {
        return false;
    };

    // 1. 兼容 `{ "answers": [ { "question": ..., "answer": ... } ] }` 或 `{ "answers": { ... } }`
    let map_source = obj.get("answers").and_then(Value::as_object).unwrap_or(obj);
    let mut matched = 0usize;

    if let Some(arr) = obj.get("answers").and_then(Value::as_array) {
        for (idx, entry) in arr.iter().enumerate() {
            let target_idx = entry["question"]
                .as_str()
                .and_then(|q| items.iter().position(|it| it.question == q.trim()))
                .or((idx < items.len()).then_some(idx));
            if let Some(i) = target_idx
                && let Some(ans) = value_to_question_answer(
                    entry
                        .get("answer")
                        .or_else(|| entry.get("answers"))
                        .unwrap_or(entry),
                    None,
                )
            {
                items[i].answer = ans;
                matched += 1;
            }
        }
        return matched > 0;
    }

    // 2. 兼容 `{ "q0": "...", "q0_other": "...", "q1": [...] }` 与按题干/序号索引的映射
    for (idx, item) in items.iter_mut().enumerate() {
        let q_key = format!("q{idx}");
        let other_key = format!("q{idx}_other");
        let idx_key = idx.to_string();
        let other_str = map_source
            .get(&other_key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let raw_val = map_source
            .get(&q_key)
            .or_else(|| map_source.get(&item.question))
            .or_else(|| map_source.get(&idx_key));
        if let Some(v) = raw_val
            && let Some(ans) = value_to_question_answer(v, other_str)
        {
            item.answer = ans;
            matched += 1;
        } else if let Some(custom) = other_str {
            item.answer = QuestionAnswer::Text(custom.to_string());
            matched += 1;
        }
    }
    matched > 0
}

/// 将单个 JSON 值及可选自定义补充文案转为 `QuestionAnswer`。
fn value_to_question_answer(val: &Value, other_text: Option<&str>) -> Option<QuestionAnswer> {
    match val {
        Value::Bool(b) => Some(QuestionAnswer::Boolean(*b)),
        Value::Number(n) => Some(QuestionAnswer::Text(n.to_string())),
        Value::String(s) => {
            let t = s.trim();
            if t.is_empty() {
                other_text.map(|c| QuestionAnswer::Text(c.to_string()))
            } else if let Some(custom) = other_text {
                if t.eq_ignore_ascii_case("other") {
                    Some(QuestionAnswer::Selected(vec![format!("自定义: {custom}")]))
                } else {
                    Some(QuestionAnswer::Selected(vec![
                        t.to_string(),
                        format!("自定义: {custom}"),
                    ]))
                }
            } else {
                Some(QuestionAnswer::Selected(vec![t.to_string()]))
            }
        }
        Value::Array(arr) => {
            let mut picks: Vec<String> = arr
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| {
                    if let Some(custom) = other_text
                        && s.eq_ignore_ascii_case("other")
                    {
                        format!("自定义: {custom}")
                    } else {
                        s.to_string()
                    }
                })
                .collect();
            if let Some(custom) = other_text {
                let custom_tag = format!("自定义: {custom}");
                if !picks.iter().any(|p| p == &custom_tag) {
                    picks.push(custom_tag);
                }
            }
            (!picks.is_empty()).then_some(QuestionAnswer::Selected(picks))
        }
        _ => None,
    }
}

fn strip_answer_prefix(raw: &str) -> &str {
    let trimmed = raw.trim();
    const PREFIX: &str = "user answered:";
    if let Some(head) = trimmed.get(..PREFIX.len())
        && head.eq_ignore_ascii_case(PREFIX)
    {
        return trimmed[PREFIX.len()..].trim();
    }
    trimmed
}

fn is_cancelled_question_output(output: &str) -> bool {
    let trimmed = output.trim();
    if trimmed.is_empty() {
        return false;
    }
    if trimmed.contains("用户取消或拒绝了提问")
        || trimmed.contains("提问已中断")
        || trimmed.contains("action=cancel")
        || trimmed.contains("action=decline")
    {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    lower == "cancelled"
        || lower == "canceled"
        || lower == "declined"
        || lower.starts_with("user cancelled")
        || lower.starts_with("user canceled")
        || lower.starts_with("user declined")
}

fn is_vague_question_title(title: &str) -> bool {
    let trimmed = title.trim();
    if trimmed.starts_with("向用户提问") {
        return true;
    }
    matches!(
        trimmed.to_ascii_lowercase().as_str(),
        "" | "ask_user"
            | "ask_question"
            | "askuserquestion"
            | "ask_user_question"
            | "ask user question"
            | "等待确认"
    )
}

impl Transcript {
    /// 读取指定工具条目关联的结构化问答记录（优先于历史回放解析）。
    ///
    /// 参数:
    /// - `entry_id`: 时间线条目 ID
    ///
    /// 返回:
    /// - 若该条目已记录实时问答细则则返回 `Some(&QuestionRecord)`
    pub fn question_record(&self, entry_id: u64) -> Option<&QuestionRecord> {
        self.question_records.get(&entry_id)
    }

    /// 【代理提问】【预挂待答问题】收到 `elicitation/create` 时，若当前回合已有进行中的提问工具条目，
    /// 则先将完整问题明细挂载上去并确保展开，避免等待期间仅看到空白或占位标题。
    ///
    /// 参数:
    /// - `record`: 处于待答状态的 `QuestionRecord`
    pub fn attach_pending_question(&mut self, record: QuestionRecord) {
        let mut target_id = None;
        for e in self.entries.iter_mut().rev() {
            if e.kind.is_turn_start() {
                break;
            }
            if let EntryKind::Tool {
                name,
                title,
                kind,
                status,
                expanded,
                ..
            } = &mut e.kind
                && is_question_tool(name, kind)
                && matches!(
                    status.trim().to_ascii_lowercase().as_str(),
                    "in_progress" | "pending" | "running"
                )
            {
                *expanded = true;
                if is_vague_question_title(title) {
                    *title = record.summary_title();
                }
                target_id = Some(e.id);
                break;
            }
        }
        if let Some(id) = target_id {
            self.question_records.insert(id, record);
        }
    }

    /// 【代理提问】【记录完整问答】在用户提交回答或取消提问后，将完整的问题与回答细则写入当前回合时间线并默认展开。
    ///
    /// 参数:
    /// - `record`: 包含全部问题、说明与用户回答的 `QuestionRecord`
    ///
    /// 返回:
    /// - 承载该问答细则的时间线条目 ID
    pub fn record_question_answer(&mut self, record: QuestionRecord) -> u64 {
        let new_status = if record.cancelled {
            "cancelled"
        } else {
            "completed"
        };

        // 1. 优先复用当前回合内尚未结案（无记录或仍处于待答态）的提问工具条目，避免产生重复卡片
        let mut matched_id = None;
        for e in self.entries.iter_mut().rev() {
            if e.kind.is_turn_start() {
                break;
            }
            if let EntryKind::Tool {
                name,
                title,
                kind,
                status,
                expanded,
                ..
            } = &mut e.kind
                && is_question_tool(name, kind)
                && self
                    .question_records
                    .get(&e.id)
                    .is_none_or(|existing| existing.pending)
            {
                *expanded = true;
                if matches!(
                    status.trim().to_ascii_lowercase().as_str(),
                    "in_progress" | "pending" | "running"
                ) || record.cancelled
                {
                    *status = new_status.to_string();
                }
                if is_vague_question_title(title) {
                    *title = record.summary_title();
                }
                matched_id = Some(e.id);
                break;
            }
        }
        if let Some(id) = matched_id {
            self.question_records.insert(id, record);
            return id;
        }

        // 2. 若后端未先发送 `ask_question` 工具调用事件，则补建一条默认展开的提问条目以永久保留问答细则
        self.finish_open_thoughts();
        let id = self.alloc_id();
        let summary = record.summary_title();
        self.entries.push(Entry {
            id,
            text: String::new(),
            kind: EntryKind::Tool {
                call_id: format!("elicitation:{id}"),
                name: "ask_question".into(),
                title: summary,
                kind: "question".into(),
                status: new_status.into(),
                raw_input: None,
                output: String::new(),
                diffs: Vec::new(),
                images: Vec::new(),
                expanded: true,
                image_collapsed: false,
            },
        });
        self.question_records.insert(id, record);
        id
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn ask_user_tool_and_prefixed_json_answer_parse_cleanly() {
        assert!(is_question_tool("ask_user", "other"));
        assert!(is_question_tool("ask_user", "question"));
        let input = json!({
            "questions": [{
                "question": "你说的「收回监控」具体指哪一项？",
                "options": ["保持现状", "重新接管"]
            }]
        });
        let output = "User answered:\n{\n  \"q0\": \"重新接管\"\n}";
        let rec = QuestionRecord::from_tool_fallback(
            "向用户提问 (1 题)",
            "completed",
            Some(&input),
            output,
        )
        .expect("应成功还原 ask_user 问答记录");
        assert!(!rec.cancelled);
        assert!(!rec.pending);
        assert_eq!(rec.items.len(), 1);
        assert_eq!(
            rec.items[0].answer,
            QuestionAnswer::Selected(vec!["重新接管".to_owned()])
        );
    }

    #[test]
    fn ask_user_cancelled_error_output_marks_record_cancelled() {
        let input = json!({
            "questions": [{
                "question": "你说的「收回监控」具体指哪一项？",
                "options": ["保持现状", "重新接管"]
            }]
        });
        let output = "用户取消或拒绝了提问（action=cancel）";
        let rec =
            QuestionRecord::from_tool_fallback("向用户提问 (1 题)", "failed", Some(&input), output)
                .expect("应识别取消输出");
        assert!(rec.cancelled);
        assert!(!rec.pending);
        assert_eq!(rec.items.len(), 1);
        assert_eq!(rec.items[0].answer, QuestionAnswer::Cancelled);
        assert!(rec.raw_output.is_none());

        // 含中文长输出时不得因 UTF-8 字节切片触发越界 panic
        let raw_cjk = QuestionRecord::from_tool_fallback(
            "向用户提问",
            "completed",
            Some(&input),
            "用户直接用中文回复了一段不含 JSON 的详细说明文本",
        )
        .expect("中文非 JSON 输出应安全保留");
        assert!(raw_cjk.raw_output.is_some());
    }
}
