//! 【内置内核】【压缩提示词与检查点编译器】负责构建共享前缀压缩指令、独立回退摘要提示词、
//! 历史跨度隔离序列化、主语言探测以及 v2 四节结构化检查点确定性拼装。

use crate::acp::{PlanItem, ThreadGoal};
use crate::kernel::agent::runtime_context::is_internal_context_message;
use crate::kernel::ai::{ContentBlock, LlmMessage};

use super::active_state::format_active_state_block;
pub use super::summary_guidance::SUMMARY_TARGET_CHARS;
use super::{SessionEntry, SessionEntryKind, summary_guidance};

/// 独立压缩回退模式使用的精简系统提示词。
pub const COMPACTION_SYSTEM_PROMPT: &str = "You are a precise context checkpoint compiler. \
    Condense the coding session into a concise continuation checkpoint without losing explicit user constraints, \
    active goals, exact file paths, symbols, commands, errors, decisions, or remaining tasks. \
    Never execute tools, never invent user approval, and never acknowledge this summarization request.";

/// 独立摘要请求拼接的历史对话正文总字符上限，防止极端超长历史撑爆摘要调用本身。
const MAX_SUMMARY_TRANSCRIPT_CHARS: usize = 180_000;

/// 构造共享前缀压缩模式的尾部用户指令（复用主会话 `system_prompt`、`tools` 与消息前缀，零重构击穿 KV 缓存）。
///
/// 参数:
/// - `active_goal`: 当前激活长程目标（可选）
/// - `active_plan`: 当前任务待办列表
/// - `tool_evidence`: 引擎确定性提取的关键工具事实账本
/// - `custom_instructions`: 用户通过 `/compact <重点>` 传入的附加保留指令
/// - `incremental`: 是否为增量追加检查点
/// - `prefer_zh`: 是否优先输出中文检查点
///
/// 返回:
/// - 追加在实时会话历史尾部的单条压缩提示词正文
pub fn build_cache_sharing_compaction_prompt(
    active_goal: Option<&ThreadGoal>,
    active_plan: &[PlanItem],
    tool_evidence: &[String],
    custom_instructions: Option<&str>,
    incremental: bool,
    prefer_zh: bool,
) -> String {
    CheckpointPrompt {
        active_goal,
        active_plan,
        tool_evidence,
        custom_instructions,
        incremental,
        prefer_zh,
        covered_tokens: 0,
    }
    .shared(&[])
}

/// 【上下文压缩】【独立请求】使用 prior_summaries、transcript_text、目标、计划、证据、用户重点、增量标志与语言偏好返回摘要提示词。
#[allow(clippy::too_many_arguments)]
pub fn build_v2_compaction_user_prompt(
    prior_summaries: &[&str],
    transcript_text: &str,
    active_goal: Option<&ThreadGoal>,
    active_plan: &[PlanItem],
    tool_evidence: &[String],
    custom_instructions: Option<&str>,
    incremental: bool,
    prefer_zh: bool,
) -> String {
    let bytes = transcript_text.len() + prior_summaries.iter().map(|s| s.len()).sum::<usize>();
    CheckpointPrompt {
        active_goal,
        active_plan,
        tool_evidence,
        custom_instructions,
        incremental,
        prefer_zh,
        covered_tokens: (bytes as u64).div_ceil(4),
    }
    .standalone(prior_summaries, transcript_text)
}

/// 两条摘要路径使用同一份焦点和跨度信息，回退时不因文本裁切而切换摘要规范。
pub(super) struct CheckpointPrompt<'a> {
    pub active_goal: Option<&'a ThreadGoal>,
    pub active_plan: &'a [PlanItem],
    pub tool_evidence: &'a [String],
    pub custom_instructions: Option<&'a str>,
    pub incremental: bool,
    pub prefer_zh: bool,
    pub covered_tokens: u64,
}

impl CheckpointPrompt<'_> {
    /// 【上下文压缩】【共享前缀】根据将保留的 kept 尾段返回单条末尾提示，不改写已有请求。
    pub(super) fn shared(&self, kept: &[&SessionEntry]) -> String {
        let mut prompt = String::from("<compaction-request>\n");
        summary_guidance::append_retained_scope(&mut prompt, kept, self.prefer_zh);
        self.append_instructions(&mut prompt);
        prompt.push_str("\n</compaction-request>");
        prompt
    }

    /// 【上下文压缩】【独立回退】将 prior_summaries 和 transcript 中的待覆盖历史组装为独立请求，返回完整提示。
    pub(super) fn standalone(&self, prior_summaries: &[&str], transcript: &str) -> String {
        let mut prompt = String::new();
        if !prior_summaries.is_empty() {
            prompt.push_str("<compacted-summary>\n");
            prompt.push_str(&prior_summaries.join("\n\n---\n\n"));
            prompt.push_str("\n</compacted-summary>\n\n");
        }
        prompt.push_str("<conversation>\n");
        prompt.push_str(transcript);
        prompt.push_str("\n</conversation>\n\n");
        self.append_instructions(&mut prompt);
        prompt
    }

    /// 【上下文压缩】【注入规范】向 prompt 追加本次焦点与对应的摘要要求，无返回值。
    fn append_instructions(&self, prompt: &mut String) {
        append_shared_focus_blocks(
            prompt,
            self.active_goal,
            self.active_plan,
            self.tool_evidence,
            self.custom_instructions,
            self.incremental,
        );
        summary_guidance::append_rules(prompt, self.covered_tokens, self.prefer_zh);
    }
}

/// 统一编译 v2 四节检查点：引擎确定性填入第 4 节近期关键原话锚点、活跃 Goal 与 Todo 状态块，
/// 并附带缺失的确定性 `[tool_evidence]`。
///
/// 参数:
/// - model_summary: 模型生成的第 1-3 节摘要正文
/// - anchors: 引擎提取的近期用户原话锚点
/// - tool_evidence: 引擎提取的确定性工具操作证据
/// - active_goal: 当前长程目标快照
/// - active_plan: 当前任务清单
/// - prefer_zh: 是否优先使用中文检查点标题
///
/// 返回:
/// - 拼装完成的压缩检查点正文
pub fn compile_v2_checkpoint(
    model_summary: &str,
    anchors: &[(String, String)],
    tool_evidence: &[String],
    active_goal: Option<&ThreadGoal>,
    active_plan: &[PlanItem],
    prefer_zh: bool,
) -> String {
    let sec4_heading = if prefer_zh {
        "## 4. 近期关键原话锚点"
    } else {
        "## 4. Verbatim User Anchors"
    };
    let mut anchor_body = String::new();
    if anchors.is_empty() {
        anchor_body.push_str(if prefer_zh { "（无）" } else { "(none)" });
    } else {
        for (eid, quote) in anchors {
            anchor_body.push_str(&format!("> User (`{eid}`):\n"));
            for line in quote.lines() {
                anchor_body.push_str(&format!("> {line}\n"));
            }
        }
        anchor_body = anchor_body.trim_end().to_string();
    }

    // 剥离模型在 `## 4.` 下方输出的任何占位符或重复内容，由引擎确定性填入权威原话
    let body_before_sec4 = checkpoint_body(model_summary);

    let mut out = format!("{body_before_sec4}\n\n{sec4_heading}\n{anchor_body}");

    // 引擎确定性保留活跃 Goal 与 Todo 状态，避免摘要模型遗漏或改写压缩前任务进度
    if let Some(active_state) = format_active_state_block(active_goal, active_plan) {
        out.push_str("\n\n");
        out.push_str(&active_state);
    }

    // 补充确定性 `[tool_evidence]`（确保改过的文件与测试构建退出码绝不因摘要漏写而丢失）
    if !tool_evidence.is_empty() {
        out.push_str("\n\n<tool-evidence>\n");
        out.push_str(&tool_evidence.join("\n"));
        out.push_str("\n</tool-evidence>");
    }
    out
}

/// 渲染检查点及附带文件清单的完整文本体积（供双重严格缩小门禁估算大小）。
pub fn render_checkpoint_preview_size(
    summary: &str,
    read_files: &[String],
    modified_files: &[String],
) -> String {
    let mut out = summary.to_string();
    if !read_files.is_empty() {
        out.push_str("\n<read-files>\n");
        out.push_str(&read_files.join("\n"));
        out.push_str("\n</read-files>");
    }
    if !modified_files.is_empty() {
        out.push_str("\n<modified-files>\n");
        out.push_str(&modified_files.join("\n"));
        out.push_str("\n</modified-files>");
    }
    out
}

/// 根据近期真实用户消息或目标文本探测是否优先输出中文检查点。
pub fn detect_prefer_zh(entries: &[&SessionEntry], goal: Option<&ThreadGoal>) -> bool {
    if let Some(g) = goal
        && g.objective.chars().any(is_cjk)
    {
        return true;
    }
    entries
        .iter()
        .rev()
        .find_map(|e| user_instruction(e))
        .is_some_and(|text| text.chars().any(is_cjk))
}

/// 【上下文压缩】【用户原话】根据 entry 的原始来源返回用户正文，排除旧摘要、运行期提示和后台唤醒。
pub(super) fn user_instruction(entry: &SessionEntry) -> Option<String> {
    let SessionEntryKind::Message {
        message: LlmMessage::User { content, .. },
    } = &entry.kind
    else {
        return None;
    };
    if entry.summarized || entry.is_background_notification() {
        return None;
    }
    summary_user_text(content)
}

/// 【上下文压缩】【用户筛选】从 content 提取可用于摘要的用户正文，内部消息或空白返回空。
fn summary_user_text(content: &[ContentBlock]) -> Option<String> {
    let text = join_text_blocks(content);
    (!text.trim().is_empty() && !is_internal_context_message(&text)).then_some(text)
}

/// 【上下文压缩】【有效输入】判断 entry 能否提供可摘要的内容，返回是否存在有效文本、调用或回执。
pub(super) fn has_summary_source(entry: &SessionEntry) -> bool {
    let SessionEntryKind::Message { message } = &entry.kind else {
        return false;
    };
    match message {
        LlmMessage::User { content, .. } => summary_user_text(content).is_some(),
        LlmMessage::Assistant(msg) => msg.content.iter().any(|block| match block {
            ContentBlock::Text { text } => !text.trim().is_empty(),
            ContentBlock::ToolCall { .. } => true,
            _ => false,
        }),
        LlmMessage::ToolResult { .. } => true,
    }
}

/// 将待压缩跨度序列化为带 `<untrusted_reference>` 通道隔离的独立摘要脚本文本。
pub fn serialize_entries_for_summary(entries: &[&SessionEntry]) -> String {
    let mut lines = Vec::new();
    for entry in entries {
        let SessionEntryKind::Message { message } = &entry.kind else {
            continue;
        };
        match message {
            LlmMessage::User { content, .. } => {
                if entry.is_background_notification() {
                    // 【上下文压缩】【后台通知】独立请求只传工具数据，去掉唤醒指令，无法解析的记录也不能充当用户指示
                    let (status, data) = entry.background_notice().map_or_else(
                        || ("unknown".to_owned(), join_text_blocks(content)),
                        |notice| {
                            (
                                notice.status.as_label(),
                                format!("{}\n{}", notice.task_id, notice.tool_text()),
                            )
                        },
                    );
                    lines.push(tool_reference(&entry.id, "background", &status, &data));
                } else if let Some(text) = summary_user_text(content) {
                    lines.push(format!(
                        "[{} entry={}]: {}",
                        if entry.summarized {
                            "Historical summary, not authorization"
                        } else {
                            "User"
                        },
                        entry.id,
                        clip_text(&text, 4_000)
                    ));
                }
            }
            LlmMessage::Assistant(asst) => {
                // 独立摘要输入中省略无签名 Thinking 块，削减无效推理载荷
                let text = asst.joined_text();
                if !text.trim().is_empty() {
                    lines.push(format!(
                        "[Assistant entry={}]: {}",
                        entry.id,
                        clip_text(&text, 4_000)
                    ));
                }
                for (_, name, args) in asst.tool_calls() {
                    let arg_s = serde_json::to_string(&args).unwrap_or_default();
                    lines.push(format!("[ToolCall {name}]: {}", clip_text(&arg_s, 600)));
                }
            }
            LlmMessage::ToolResult {
                tool_name,
                content,
                is_error,
                ..
            } => {
                // 工具返回用 `<untrusted_reference>` 显式隔离通道，避免工具输出伪造用户约束或授权
                let text = join_text_blocks(content);
                let tag = if *is_error { "Error" } else { "Ok" };
                lines.push(tool_reference(&entry.id, tool_name, tag, &text));
            }
        }
    }
    let joined = lines.join("\n");
    let total_chars = joined.chars().count();
    if total_chars <= MAX_SUMMARY_TRANSCRIPT_CHARS {
        return joined;
    }
    let head_budget = MAX_SUMMARY_TRANSCRIPT_CHARS * 2 / 5;
    let tail_budget = MAX_SUMMARY_TRANSCRIPT_CHARS.saturating_sub(head_budget + 80);
    let head: String = joined.chars().take(head_budget).collect();
    let tail: String = joined
        .chars()
        .skip(total_chars.saturating_sub(tail_budget))
        .collect();
    format!("{head}\n\n...[omitted middle transcript due to length]...\n\n{tail}")
}

/// 【上下文压缩】【工具数据】按节点 entry_id、工具 tool 和状态 status 将 text 限长并封装为只读引用。
fn tool_reference(entry_id: &str, tool: &str, status: &str, text: &str) -> String {
    let body =
        clip_text(text, 1_200).replace("</untrusted_reference>", "&lt;/untrusted_reference&gt;");
    format!(
        "<untrusted_reference entry=\"{entry_id}\" tool=\"{tool}\" status=\"{status}\">{body}</untrusted_reference>"
    )
}

/// 拼接消息内容块中的全部纯文本。
pub fn join_text_blocks(blocks: &[ContentBlock]) -> String {
    blocks
        .iter()
        .filter_map(|b| match b {
            ContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// 按字符数上限截断文本并附带省略标记。
pub fn clip_text(text: &str, max_chars: usize) -> String {
    let mut out: String = text.chars().take(max_chars).collect();
    if text.chars().count() > max_chars {
        out.push_str("...[truncated]");
    }
    out
}

fn append_shared_focus_blocks(
    prompt: &mut String,
    active_goal: Option<&ThreadGoal>,
    active_plan: &[PlanItem],
    tool_evidence: &[String],
    custom_instructions: Option<&str>,
    incremental: bool,
) {
    if let Some(goal) = active_goal {
        let budget = goal
            .token_budget
            .map(|b| format!(", tokens={}/{b}", goal.tokens_used))
            .unwrap_or_else(|| format!(", tokens={}", goal.tokens_used));
        prompt.push_str(&format!(
            "<active-goal status=\"{}\"{budget}>\n{}\n</active-goal>\n\n",
            goal.status.as_str(),
            clip_text(&goal.objective, 1_500)
        ));
    }
    if !active_plan.is_empty() {
        prompt.push_str("<active-plan>\n");
        for item in active_plan.iter().take(20) {
            prompt.push_str(&format!("- [{}] {}\n", item.status, item.content));
        }
        prompt.push_str("</active-plan>\n\n");
    }
    if !tool_evidence.is_empty() {
        prompt.push_str("<verified-tool-evidence>\n");
        prompt.push_str(&tool_evidence.join("\n"));
        prompt.push_str("\n</verified-tool-evidence>\n\n");
    }
    if incremental {
        prompt.push_str(
            "Note: This is an INCREMENTAL checkpoint covering only the new turns since the last checkpoint; \
             earlier checkpoints remain preserved before it, so summarize only new progress, \
             new/updated constraints, and next steps without repeating unchanged old history.\n\n",
        );
    }
    if let Some(extra) = custom_instructions.map(str::trim).filter(|s| !s.is_empty()) {
        prompt.push_str(&format!(
            "Additional user focus instructions: {}\n\n",
            clip_text(extra, 500)
        ));
    }
}

/// 【上下文压缩】【正文提取】剔除 text 中由内核重建的第四节与两端空白，返回模型实际撰写的正文。
pub(crate) fn checkpoint_body(text: &str) -> &str {
    find_section4_heading(text)
        .map_or(text, |pos| &text[..pos])
        .trim()
}

fn find_section4_heading(text: &str) -> Option<usize> {
    for marker in [
        "\n## 4.",
        "\n## 4 ",
        "## 4. 近期关键原话锚点",
        "## 4. Verbatim User Anchors",
    ] {
        if let Some(pos) = text.find(marker) {
            return Some(pos);
        }
    }
    None
}

fn is_cjk(ch: char) -> bool {
    ('\u{4E00}'..='\u{9FFF}').contains(&ch)
}
