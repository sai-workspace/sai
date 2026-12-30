//! 【输入预测】【候选校验】拒绝无效占位、重复输入和模型代答，保留用户可以直接编辑的单行正文。

use crate::kernel::session::title::strip_think_blocks;

/// 【输入预测】【筛选候选】清理模型原文 raw，并与本轮 user 和 assistant 比较，返回可展示的候选或空。
pub(super) fn select(raw: &str, user: &str, assistant: &str) -> Option<String> {
    // 1. 【输入预测】【外层包装】保留引号内原始措辞，不从多行解释中猜选一行
    let clean = strip_think_blocks(raw);
    let text = clean.trim();
    let text = [('"', '"'), ('“', '”'), ('「', '」')]
        .into_iter()
        .find_map(|(a, b)| text.strip_prefix(a)?.strip_suffix(b))
        .unwrap_or(text)
        .trim();
    if text.starts_with(['/', '`', '<', '{', '[', '!', '#', '@', '$', '>', '*', '-'])
        || !text.chars().any(char::is_alphabetic)
        || text.chars().count() > 120
        || text.split_whitespace().count() > 12
        || text.chars().filter(|c| matches!(c, '\u{3400}'..='\u{9fff}')).count() > 30
        || text.chars().any(|ch| {
            ch.is_control() || matches!(ch, '\u{061c}' | '\u{200b}' | '\u{200e}'..='\u{200f}'
                | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}' | '\u{e0000}'..='\u{e007f}')
        })
    {
        return None;
    }
    // 2. 【输入预测】【核对意图】忽略大小写、空白和末尾标点，避免复述本轮输入或整句答复
    let key = normalized(text);
    if key == normalized(user) || key == normalized(assistant) || is_filler(&key) {
        return None;
    }
    Some(text.to_owned())
}

/// 【输入预测】【比较文本】将 text 规范化为仅供去重和过滤使用的字符串，不改写展示内容。
fn normalized(text: &str) -> String {
    text.trim_end_matches(['。', '！', '？', '.', '!', '?', '…'])
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
}

/// 【输入预测】【排除代答】判断规范化后的 key 是否为无建议标记、泛泛回应、授权或助手口吻。
fn is_filler(key: &str) -> bool {
    matches!(
        key,
        "none"
            | "null"
            | "no suggestion"
            | "no suggestions"
            | "nothing to suggest"
            | "silence"
            | "无"
            | "无建议"
            | "thanks"
            | "thank you"
            | "looks good"
            | "ok"
            | "yes"
            | "go ahead"
            | "do it"
            | "continue"
            | "谢谢"
            | "好的"
            | "好"
            | "可以"
            | "同意"
            | "确认执行"
            | "确认"
            | "继续"
            | "下一步"
    ) || [
        "assistant:",
        "user:",
        "suggestion:",
        "next prompt:",
        "i'll ",
        "i will ",
        "let me ",
        "here's ",
        "用户：",
        "助手：",
        "建议：",
        "用户:",
        "助手:",
        "建议:",
        "我会",
        "我将",
        "我来",
        "让我来",
    ]
    .iter()
    .any(|prefix| key.starts_with(prefix))
}
