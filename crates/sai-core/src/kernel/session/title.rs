//! 【会话标题】【提示词、对话节选与输出清洗】借鉴 Claude Code、Codex、OpenCode、Miyu 与 Qwen Code：
//! 1. 自动命名仅抽取首轮对话（首答前真实用户输入 + 首个非空助手正文），不携带工具面与主系统提示词；
//! 2. 手动重起（`/rename --auto`）抽取最近 3 个已完成回合，准确概括长会话最新主题；
//! 3. 兜底标题自动剥离合成外壳标签与 Markdown 语法标记；模型输出自动剥离 `<think>`、JSON 包装、引号与尾标点。

use serde::Deserialize;

use crate::kernel::agent::runtime_context::is_internal_context_message;
use crate::kernel::ai::{ContentBlock, LlmMessage};

use super::{SessionEntryKind, SessionTree};

/// 展示与持久化的会话标题最大字符数（Unicode 字符边界安全截断）。
pub const SESSION_TITLE_MAX_CHARS: usize = 48;

/// `/rename --auto` 重起标题时抽取的最近已完成回合数（参考 Miyu `RECENT_TURNS = 3`）。
pub const RETITLE_RECENT_TURNS: usize = 3;

/// 单次标题请求拼接给模型的最大对话节选字符数（控制小模型输入开销与延迟）。
const TITLE_TRANSCRIPT_MAX_CHARS: usize = 2_400;

/// 标题模型独立系统提示词（零工具、不回答问题、同语言、保留技术词与文件名）。
pub const SESSION_TITLE_SYSTEM_PROMPT: &str = "\
You are a coding session title generator. Output ONLY a JSON object with a single \"title\" string field, like {\"title\": \"Fix login token refresh\"}.

Rules:
- Match the primary language of the user's message (Chinese -> concise 6-20 chars; English -> 3-7 words, sentence case).
- Focus on the concrete technical subject, feature, bug, or goal (not mechanical actions like \"Read file\" or \"Code changes\").
- Keep exact filenames, technical terms, error codes, and ticket IDs when helpful.
- Never include tool names (read, edit, bash, grep, exec).
- Single line only. No quotes, markdown, emojis, or trailing punctuation.
- Never answer the user's question and never refuse to generate a title; for brief greetings like \"hello\" output a brief label such as \"Greeting\" or \"打招呼\".";

/// 供模型提取标题的单轮问答交换。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TitleExchange {
    pub user: String,
    pub assistant: String,
}

/// 剥离合成外壳前缀（如展开后的 `<skill-root>`、命令包装标签）与常见 Markdown 语法，
/// 生成即时可用的单行占位标题（用于首条消息即时占位与模型失败兜底）。
///
/// 参数:
/// - `raw`: 原始用户消息或目标文本
///
/// 返回:
/// - 清洗并按字符边界截断后的占位标题；无有效正文返回空串
pub fn build_fallback_title(raw: &str) -> String {
    // 1. 逐行跳过空白与常见合成外壳行（如 `<skill-root>...</skill-root>`、`<command-name>...</command-name>`）
    let mut cleaned_lines = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || is_synthetic_wrapper_line(trimmed) {
            continue;
        }
        let stripped = strip_inline_markdown(trimmed);
        if !stripped.is_empty() {
            cleaned_lines.push(stripped);
            if cleaned_lines.len() >= 3 {
                break;
            }
        }
    }
    let joined = cleaned_lines
        .join(" ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if joined.is_empty() {
        return String::new();
    }

    // 2. 超长按 Unicode 字符边界截断并附加省略号
    let char_count = joined.chars().count();
    if char_count <= SESSION_TITLE_MAX_CHARS {
        return joined;
    }
    let mut cut: String = joined.chars().take(SESSION_TITLE_MAX_CHARS).collect();
    cut = cut.trim_end().to_string();
    cut.push('…');
    cut
}

/// 从会话树激活分支抽取全部已完成或进行中的真实问答交换（跳过内部运行期上下文、Jev 预选与空文本）。
///
/// 参数:
/// - `tree`: 目标会话树只读引用
///
/// 返回:
/// - 按时间先后排列的真实问答交换列表
pub fn collect_real_exchanges(tree: &SessionTree) -> Vec<TitleExchange> {
    let mut exchanges: Vec<TitleExchange> = Vec::new();
    let mut cur_user = String::new();
    let mut cur_assistant = String::new();

    for entry in tree.path_to_leaf() {
        let SessionEntryKind::Message { message } = &entry.kind else {
            continue;
        };
        match message {
            LlmMessage::User { content, .. } => {
                if entry.background_notice().is_some() {
                    continue;
                }
                let text = extract_real_user_text(content);
                if text.is_empty() {
                    continue;
                }
                if !cur_assistant.is_empty() {
                    exchanges.push(TitleExchange {
                        user: std::mem::take(&mut cur_user),
                        assistant: std::mem::take(&mut cur_assistant),
                    });
                }
                if !cur_user.is_empty() {
                    cur_user.push('\n');
                }
                cur_user.push_str(&text);
            }
            LlmMessage::Assistant(asst) => {
                let text = asst.joined_text();
                let trimmed = text.trim();
                if trimmed.is_empty() {
                    continue;
                }
                if !cur_assistant.is_empty() {
                    cur_assistant.push('\n');
                }
                cur_assistant.push_str(trimmed);
            }
            LlmMessage::ToolResult { .. } => {}
        }
    }

    if !cur_user.is_empty() || !cur_assistant.is_empty() {
        exchanges.push(TitleExchange {
            user: cur_user,
            assistant: cur_assistant,
        });
    }
    exchanges
}

/// 组装首轮自动命名提示正文（需要同时存在真实用户输入与首个非空助手正文，参考 Miyu）。
///
/// 参数:
/// - `tree`: 目标会话树只读引用
///
/// 返回:
/// - 满足条件时返回待发往标题模型的用户消息正文，否则返回 `None`
pub fn build_first_exchange_title_prompt(tree: &SessionTree) -> Option<String> {
    let first = collect_real_exchanges(tree).into_iter().next()?;
    if first.user.trim().is_empty() || first.assistant.trim().is_empty() {
        return None;
    }
    Some(format_exchanges_for_title(&[first], false))
}

/// 组装手动重起标题提示正文（抽取最近 `RETITLE_RECENT_TURNS` 轮；至少需有 1 轮非空对话）。
///
/// 参数:
/// - `tree`: 目标会话树只读引用
///
/// 返回:
/// - 有可概括对话时返回用户消息正文，否则返回 `None`
pub fn build_recent_title_prompt(tree: &SessionTree) -> Option<String> {
    let mut exchanges = collect_real_exchanges(tree);
    exchanges.retain(|ex| !ex.user.trim().is_empty() || !ex.assistant.trim().is_empty());
    if exchanges.is_empty() {
        return None;
    }
    let truncated_older = exchanges.len() > RETITLE_RECENT_TURNS;
    let start = exchanges.len().saturating_sub(RETITLE_RECENT_TURNS);
    Some(format_exchanges_for_title(
        &exchanges[start..],
        truncated_older,
    ))
}

/// 清洗并解析标题模型返回的原始文本：
/// 1. 剥离推理模型的 `<think>...</think>` 块与 Markdown 代码围栏；
/// 2. 优先尝试解析 `{"title": "..."}` JSON 对象，失败时回退首个非空行；
/// 3. 去除首尾引号、标题井号与末尾标点，按字符边界硬截断，并拒绝空串或拒绝性元回复。
///
/// 参数:
/// - `raw`: 标题模型返回的原始回复文本
///
/// 返回:
/// - 清洗合格返回 `Some(String)`，不合格返回 `None`
pub fn sanitize_generated_title(raw: &str) -> Option<String> {
    // 1. 剔除 `<think>...</think>` 思考块及未闭合的 `<think>` 片段
    let no_think = strip_think_blocks(raw);
    let trimmed = no_think.trim();
    if trimmed.is_empty() {
        return None;
    }

    // 2. 优先解析 JSON 对象 `{"title": "..."}`（兼容 ```json 代码围栏包裹）
    let candidate = extract_json_title(trimmed).unwrap_or_else(|| {
        trimmed
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty() && !line.starts_with("```"))
            .unwrap_or("")
            .to_string()
    });

    // 3. 去除常见标签前缀、首尾引号、Markdown 强调符与尾标点
    let mut text = candidate.split_whitespace().collect::<Vec<_>>().join(" ");
    for prefix in [
        "title:",
        "Title:",
        "标题:",
        "标题：",
        "# ",
        "## ",
        "- ",
        "* ",
    ] {
        if let Some(rest) = text.strip_prefix(prefix) {
            text = rest.trim().to_string();
        }
    }
    text = strip_wrapping_delimiters(&text);
    text = text
        .trim_end_matches(['.', '。', '!', '！', ':', '：', ';', '；', ',', '，'])
        .trim()
        .to_string();
    text = strip_wrapping_delimiters(&text);
    text = text
        .trim_end_matches(['.', '。', '!', '！', ':', '：', ';', '；', ',', '，'])
        .trim()
        .to_string();
    if text.is_empty() || is_refusal_title(&text) {
        return None;
    }

    // 4. 按 Unicode 字符边界硬截断至上限（不追加省略号，参考 Miyu `shorten`）
    let cut: String = text.chars().take(SESSION_TITLE_MAX_CHARS).collect();
    let final_title = cut.trim().to_string();
    (!final_title.is_empty()).then_some(final_title)
}

/// 将若干问答交换按预算格式化为紧凑的标题生成提示正文（超长单段保留首尾截去中间）。
fn format_exchanges_for_title(exchanges: &[TitleExchange], omitted_older: bool) -> String {
    let per_turn_budget = (TITLE_TRANSCRIPT_MAX_CHARS / exchanges.len().max(1)).max(320);
    let user_budget = (per_turn_budget * 2) / 3;
    let asst_budget = per_turn_budget.saturating_sub(user_budget).max(120);

    let mut out = String::from(
        "Generate a concise session title for the following coding conversation. Return JSON {\"title\": \"...\"}.\n\n<conversation>\n",
    );
    if omitted_older {
        out.push_str("[earlier turns omitted]\n");
    }
    for ex in exchanges {
        if !ex.user.trim().is_empty() {
            let u = truncate_middle(ex.user.trim(), user_budget);
            out.push_str("User: ");
            out.push_str(&u);
            out.push('\n');
        }
        if !ex.assistant.trim().is_empty() {
            let a = truncate_middle(ex.assistant.trim(), asst_budget);
            out.push_str("Assistant: ");
            out.push_str(&a);
            out.push('\n');
        }
    }
    out.push_str("</conversation>");
    out
}

/// 提取单条 `LlmMessage::User` 中的真实人类文本（过滤内部运行期注入与合成前缀）。
fn extract_real_user_text(content: &[ContentBlock]) -> String {
    let mut parts = Vec::new();
    for block in content {
        if let ContentBlock::Text { text } = block {
            if is_internal_context_message(text) {
                continue;
            }
            let cleaned_lines: Vec<&str> = text
                .lines()
                .map(str::trim)
                .filter(|line| !line.is_empty() && !is_synthetic_wrapper_line(line))
                .collect();
            if !cleaned_lines.is_empty() {
                parts.push(cleaned_lines.join("\n"));
            }
        }
    }
    parts.join("\n")
}

/// 判断单行是否为合成指令外壳标签（如 `<skill-root>`、`<command-name>` 等），避免污染会话标题。
fn is_synthetic_wrapper_line(trimmed: &str) -> bool {
    const PREFIXES: &[&str] = &[
        "<skill-root>",
        "<command-name>",
        "<command-message>",
        "<local-command-stdout>",
        "<bash-input>",
        "<runtime-context",
        "<jev-preselect",
        "<goal-context",
    ];
    PREFIXES.iter().any(|p| trimmed.starts_with(p))
}

/// 去除单行文本中的常见 Markdown 标记（保留行内代码与链接展示文案）。
fn strip_inline_markdown(line: &str) -> String {
    let mut s = line.trim_start_matches(['#', '>', '-', '*', '+']).trim();
    if let Some(rest) = s.strip_prefix("[ ] ").or_else(|| s.strip_prefix("[x] ")) {
        s = rest.trim();
    }
    s.replace("**", "")
        .replace("__", "")
        .replace('`', "")
        .trim()
        .to_string()
}

/// 超长文本首尾保留、中间截断，避免长代码粘贴淹没首尾核心意图。
fn truncate_middle(text: &str, max_chars: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= max_chars || max_chars < 16 {
        return chars.into_iter().take(max_chars).collect();
    }
    let head = (max_chars * 2) / 3;
    let tail = max_chars.saturating_sub(head + 5);
    let head_s: String = chars[..head].iter().collect();
    let tail_s: String = chars[chars.len().saturating_sub(tail)..].iter().collect();
    format!("{head_s} ... {tail_s}")
}

/// 剥离推理模型可能混入正文中的 `<think>...</think>` 思考片段。
pub(crate) fn strip_think_blocks(raw: &str) -> String {
    let mut out = raw.to_string();
    while let Some(start) = out.find("<think>") {
        if let Some(rel_end) = out[start..].find("</think>") {
            let end = start + rel_end + "</think>".len();
            out.replace_range(start..end, "");
        } else {
            out.truncate(start);
            break;
        }
    }
    out
}

#[derive(Deserialize)]
struct TitleJsonPayload {
    title: String,
}

/// 尝试从模型原文或 ```json 围栏中解析 `{"title": "..."}` 字段。
fn extract_json_title(trimmed: &str) -> Option<String> {
    if let Ok(parsed) = serde_json::from_str::<TitleJsonPayload>(trimmed) {
        return Some(parsed.title);
    }
    let start = trimmed.find('{')?;
    let end = trimmed.rfind('}')?;
    if end <= start {
        return None;
    }
    serde_json::from_str::<TitleJsonPayload>(&trimmed[start..=end])
        .ok()
        .map(|p| p.title)
}

/// 循环剥离对称引号、书名号或 Markdown 加粗符号包裹。
fn strip_wrapping_delimiters(input: &str) -> String {
    let mut cur = input.trim();
    loop {
        let next = if let Some(s) = cur.strip_prefix("**").and_then(|s| s.strip_suffix("**")) {
            s.trim()
        } else if let Some(s) = cur.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
            s.trim()
        } else if let Some(s) = cur.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')) {
            s.trim()
        } else if let Some(s) = cur.strip_prefix('`').and_then(|s| s.strip_suffix('`')) {
            s.trim()
        } else if let Some(s) = cur.strip_prefix('“').and_then(|s| s.strip_suffix('”')) {
            s.trim()
        } else if let Some(s) = cur.strip_prefix('「').and_then(|s| s.strip_suffix('」')) {
            s.trim()
        } else {
            break;
        };
        cur = next;
    }
    cur.to_string()
}

/// 识别模型拒绝生成或输出元抱怨的无效标题。
fn is_refusal_title(title: &str) -> bool {
    let lower = title.to_ascii_lowercase();
    lower.starts_with("i cannot ")
        || lower.starts_with("i can't ")
        || lower.starts_with("sorry,")
        || lower.contains("cannot generate a title")
        || title.starts_with("无法生成")
        || title.starts_with("抱歉")
}
