//! 【共享服务】【Worker 时间线】只传输内容和统计，不传本机单调时钟、折叠状态及绘制缓存。
use super::{Entry, QuestionRecord, Transcript};
use crate::acp::{PlanItem, TurnMetrics};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

#[derive(Serialize, Deserialize)]
struct Content {
    session_id: Option<String>,
    title: Option<String>,
    entries: Vec<Entry>,
    user_times: HashMap<u64, i64>,
    latest_plan: Vec<PlanItem>,
    latest_plan_entry_id: Option<u64>,
    context_used: u64,
    context_window: u64,
    total_input: u64,
    total_output: u64,
    total_cached_read: u64,
    completed_turns: HashSet<u64>,
    turn_metrics: HashMap<u64, TurnMetrics>,
    question_records: HashMap<u64, QuestionRecord>,
}

/// 【共享服务】【编码时间线】用 serializer 写入 Worker 记录 t，返回序列化结果。
pub(crate) fn serialize<S: Serializer>(t: &Transcript, serializer: S) -> Result<S::Ok, S::Error> {
    use serde::ser::SerializeStruct;
    let mut state = serializer.serialize_struct("Content", 14)?;
    state.serialize_field("session_id", &t.session_id)?;
    state.serialize_field("title", &t.title)?;
    state.serialize_field("entries", &t.entries)?;
    state.serialize_field("user_times", &t.user_times)?;
    state.serialize_field("latest_plan", &t.latest_plan)?;
    state.serialize_field("latest_plan_entry_id", &t.latest_plan_entry_id)?;
    state.serialize_field("context_used", &t.context_used)?;
    state.serialize_field("context_window", &t.context_window)?;
    state.serialize_field("total_input", &t.total_input)?;
    state.serialize_field("total_output", &t.total_output)?;
    state.serialize_field("total_cached_read", &t.total_cached_read)?;
    state.serialize_field("completed_turns", &t.completed_turns)?;
    state.serialize_field("turn_metrics", &t.turn_metrics)?;
    state.serialize_field("question_records", &t.question_records)?;
    state.end()
}

/// 【共享服务】【解码时间线】读取 deserializer 中的 Worker 记录，重建编号和文件变更索引，返回共享快照。
pub(crate) fn deserialize<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Arc<Transcript>, D::Error> {
    let c = Content::deserialize(deserializer)?;
    let mut t = Transcript {
        next_id: c
            .entries
            .iter()
            .map(|e| e.id)
            .max()
            .unwrap_or(0)
            .saturating_add(1),
        session_id: c.session_id,
        title: c.title,
        entries: c.entries,
        user_times: c.user_times,
        latest_plan: c.latest_plan,
        latest_plan_entry_id: c.latest_plan_entry_id,
        context_used: c.context_used,
        context_window: c.context_window,
        total_input: c.total_input,
        total_output: c.total_output,
        total_cached_read: c.total_cached_read,
        completed_turns: c.completed_turns,
        turn_metrics: c.turn_metrics,
        question_records: c.question_records,
        ..Default::default()
    };
    t.refresh_file_changes();
    Ok(Arc::new(t))
}
