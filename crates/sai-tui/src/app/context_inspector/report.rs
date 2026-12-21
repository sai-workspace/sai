//! 【TUI】【上下文统计】对已知内容分类，区分后端实测值与本地估算。

use crate::acp::SystemPromptSnapshot;
use crate::i18n::{UiLang, t};
use crate::transcript::{EntryKind, Transcript};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub(crate) enum Category {
    System,
    Tools,
    Skills,
    Memory,
    Files,
    Results,
    Conversation,
}

impl Category {
    pub const ALL: [Self; 7] = [
        Self::System,
        Self::Tools,
        Self::Skills,
        Self::Memory,
        Self::Files,
        Self::Results,
        Self::Conversation,
    ];

    /// 【TUI】【分类名称】按界面语言 lang 返回分类标题。
    pub fn label(self, lang: UiLang) -> &'static str {
        match self {
            Self::System => t(lang, "系统提示词", "System"),
            Self::Tools => t(lang, "工具定义", "Tools"),
            Self::Skills => t(lang, "技能", "Skills"),
            Self::Memory => t(lang, "记忆与提醒", "Memory"),
            Self::Files => t(lang, "读取文件", "Files"),
            Self::Results => t(lang, "工具结果", "Results"),
            Self::Conversation => t(lang, "对话", "Messages"),
        }
    }
}

pub(crate) struct Item {
    pub category: Category,
    pub title: String,
    pub text: String,
    pub tokens: u64,
    pub markdown: bool,
}

#[derive(Default)]
pub(crate) struct Report {
    pub items: Vec<Item>,
    pub sums: [u64; 7],
    pub estimate: u64,
    pub used: u64,
    pub capacity: u64,
    pub cached: u64,
    pub input: u64,
    pub model: String,
}

/// 【TUI】【文本估算】传入 text，按桌面端的 ASCII 四字符与其他字符一字一词元规则估算。
fn estimate(text: &str) -> u64 {
    let (mut ascii, mut other) = (0u64, 0u64);
    for c in text.chars() {
        if c.is_ascii() {
            ascii += 1;
        } else {
            other += 1;
        }
    }
    ascii.div_ceil(4) + other
}

impl Report {
    /// 【TUI】【添加明细】按分类、标题、正文、可选内核估算及排版模式加入非空条目，无返回值。
    fn add(
        &mut self,
        category: Category,
        title: String,
        text: String,
        reported: u64,
        markdown: bool,
    ) {
        if text.trim().is_empty() {
            return;
        }
        let tokens = if reported > 0 {
            reported
        } else {
            estimate(&text)
        };
        self.items.push(Item {
            category,
            title: crate::sanitize::sanitize_inline(&title),
            text,
            tokens,
            markdown,
        });
    }

    /// 【TUI】【消息明细】接收当前会话记录、模型标签、窗口上限与界面语言，返回可见历史的静态快照。
    pub fn collect(tr: &Transcript, model: String, capacity: u64, lang: UiLang) -> Self {
        let mut report = Self {
            used: tr.context_used,
            capacity,
            model,
            cached: tr.total_cached_read,
            input: tr.total_input,
            ..Self::default()
        };
        let mut turn = 0;
        for e in &tr.entries {
            let (label, images) = match &e.kind {
                EntryKind::User { images, .. } => {
                    turn += 1;
                    (t(lang, "用户", "User"), images.len())
                }
                EntryKind::Thought { .. } => (t(lang, "思考", "Thought"), 0),
                EntryKind::Assistant { .. } => (t(lang, "助手", "Assistant"), 0),
                EntryKind::Tool {
                    name,
                    kind,
                    title,
                    raw_input,
                    output,
                    diffs,
                    images,
                    ..
                } => {
                    // 1. 参数计入会话，读取结果只在文件分类中出现，避免重复计数
                    let caption = if title.is_empty() { name } else { title };
                    if let Some(args) = raw_input {
                        report.add(
                            Category::Conversation,
                            format!("#{turn}  {name} · {}", t(lang, "调用", "Call")),
                            serde_json::to_string_pretty(args).unwrap_or_default(),
                            estimate(&args.to_string()),
                            false,
                        );
                    }
                    let read = kind.eq_ignore_ascii_case("read")
                        || matches!(name.as_str(), "read" | "read_file");
                    let path = raw_input.as_ref().and_then(|args| {
                        ["path", "file_path", "filePath"]
                            .iter()
                            .find_map(|key| args[*key].as_str())
                    });
                    let mut body = output.clone();
                    for d in diffs {
                        body.push_str(&format!(
                            "\n--- {}\n{}\n+++ {}\n{}",
                            d.path, d.old_text, d.path, d.new_text
                        ));
                    }
                    if !images.is_empty() {
                        body.push_str(&format!(
                            "\n[{} × {}]",
                            t(lang, "图片", "Image"),
                            images.len()
                        ));
                    }
                    let (cat, title) = if read {
                        (Category::Files, path.unwrap_or(caption))
                    } else {
                        (Category::Results, caption.as_str())
                    };
                    report.add(cat, format!("#{turn}  {title}"), body, 0, false);
                    continue;
                }
                _ => continue,
            };
            let mut text = e.text.clone();
            if images > 0 {
                text.push_str(&format!("\n[{} × {images}]", t(lang, "图片", "Image")));
            }
            let excerpt: String = text
                .trim()
                .lines()
                .next()
                .unwrap_or_default()
                .chars()
                .take(90)
                .collect();
            report.add(
                Category::Conversation,
                format!("#{turn}  {label}  {excerpt}"),
                text,
                0,
                true,
            );
        }
        report.rank();
        report
    }

    /// 【TUI】【内核快照】合并当前会话的系统提示、技能、运行期内容和工具定义，lang 控制标题，无返回值。
    pub fn include_prompt(&mut self, snap: SystemPromptSnapshot, lang: UiLang) {
        // 1. 保留已冻结提示词中的技能块原文，将其从其余系统提示词中扣除
        if !snap.model_label.is_empty() {
            self.model = snap.model_label;
        }
        let mut prompt = snap.system_prompt;
        let mut skills = 0u64;
        for (open, close, title) in [
            (
                "<sai_builtin_skills>",
                "</sai_builtin_skills>",
                t(lang, "内置技能", "Built-in skills"),
            ),
            (
                "<available_skills>",
                "</available_skills>",
                t(lang, "可用技能", "Available skills"),
            ),
        ] {
            if let Some(from) = prompt.find(open)
                && let Some(length) = prompt[from..].find(close)
            {
                let text: String = prompt.drain(from..from + length + close.len()).collect();
                skills += estimate(&text);
                self.add(Category::Skills, title.into(), text, 0, false);
            }
        }
        self.add(
            Category::System,
            format!("{} · {}", Category::System.label(lang), snap.api_protocol),
            prompt,
            snap.system_prompt_tokens.saturating_sub(skills),
            true,
        );
        for (i, text) in snap.runtime_contexts.into_iter().enumerate() {
            self.add(
                Category::Memory,
                format!("{} #{}", t(lang, "运行期提醒", "Runtime context"), i + 1),
                text,
                0,
                false,
            );
        }
        // 2. 排除尚未解锁的延迟工具，详情保留完整定义和参数
        for tool in snap
            .direct_tools
            .into_iter()
            .chain(snap.deferred_tools.into_iter().filter(|d| d.unlocked))
        {
            let title = if tool.namespace.is_empty() {
                tool.name
            } else {
                format!("{} · {}", tool.namespace, tool.name)
            };
            self.add(
                Category::Tools,
                title,
                format!("{}\n\n{}", tool.description, tool.parameters_json),
                tool.estimated_tokens,
                false,
            );
        }
        self.rank();
    }

    /// 【TUI】【统计排序】重算已知分类合计并按占用降序排列，无参数和返回值。
    fn rank(&mut self) {
        self.sums.fill(0);
        self.estimate = 0;
        self.items.sort_by_key(|i| std::cmp::Reverse(i.tokens));
        for item in &self.items {
            self.estimate = self.estimate.saturating_add(item.tokens);
            let sum = &mut self.sums[item.category as usize];
            *sum = sum.saturating_add(item.tokens);
        }
    }
}
