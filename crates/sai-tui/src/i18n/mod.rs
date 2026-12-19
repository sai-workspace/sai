//! 【TUI】【国际化与双语适配层】统一以 `ToolLabelStyle`（`Zh` 中文 / `Semantic` 英文）驱动整个
//! TUI 界面文案，提供轻量查表、轮次结束行本地化、内置内核状态横幅与配置项描述双语转换。

pub mod command_args;
mod command_args_extra;
pub mod commands;
pub mod ui_copy;

#[cfg(test)]
mod tests;

use crate::ui::rows::ToolLabelStyle;

/// TUI 界面语言类型别名（与 `ToolLabelStyle` 共享持久化配置与实时切换）。
pub type UiLang = ToolLabelStyle;

/// 判断当前界面语言是否为英文模式。
///
/// 参数:
/// - `lang`: 当前界面语言风格
///
/// 返回:
/// - 英文模式返回 `true`，中文模式返回 `false`
#[inline]
pub const fn is_en(lang: UiLang) -> bool {
    matches!(lang, ToolLabelStyle::Semantic)
}

/// 按当前界面语言在中文与英文静态或借用文案之间切换。
///
/// 参数:
/// - `lang`: 当前界面语言风格
/// - `zh`: 中文文案
/// - `en`: 英文文案
///
/// 返回:
/// - 当前语言对应的文案切片
#[inline]
pub const fn t<'a>(lang: UiLang, zh: &'a str, en: &'a str) -> &'a str {
    match lang {
        ToolLabelStyle::Zh => zh,
        ToolLabelStyle::Semantic => en,
    }
}

/// 将对话轮次结束行（`▣ ... · 首字 1.2s · 已中断`）按当前语言实时本地化。
///
/// 参数:
/// - `meta`: 原始存储的轮次结束行文本
/// - `lang`: 当前界面语言风格
///
/// 返回:
/// - 对应语言的轮次结束行文本
pub fn localize_done_line(meta: &str, lang: UiLang) -> String {
    if !is_en(lang) {
        return meta.to_string();
    }
    meta.replace(" · 首字 ", " · TTFT ")
        .replace("▣ 首字 ", "▣ TTFT ")
        .replace(" · 已中断", " · Cancelled")
        .replace("▣ 已中断", "▣ Cancelled")
}

/// 将启动/握手横幅与占位模型名按当前界面语言本地化。
///
/// 参数:
/// - `raw`: 原始横幅或模型占位文本
/// - `lang`: 当前界面语言风格
///
/// 返回:
/// - 本地化后的展示字符串
pub fn localize_banner(raw: &str, lang: UiLang) -> String {
    if !is_en(lang) {
        return raw.to_string();
    }
    match raw {
        "sai-kernel (内置内核)" => "sai-kernel (Built-in)".to_string(),
        "等待握手…" => "Waiting for handshake…".to_string(),
        "连接中…" => "Connecting…".to_string(),
        "Demo 预览模式（内置样例）" => "Demo preview (built-in sample)".to_string(),
        _ => {
            if let Some(rest) = raw
                .strip_prefix("正在连接 ")
                .and_then(|s| s.strip_suffix('…'))
            {
                format!("Connecting to {rest}…")
            } else {
                raw.to_string()
            }
        }
    }
}

/// 将内置内核生成的中文模式/模型/思考/上下文选项描述在英文界面下转换为自然英文。
///
/// 参数:
/// - `desc`: 内核或外部后端返回的原始选项描述
/// - `lang`: 当前界面语言风格
///
/// 返回:
/// - 本地化后的选项描述文本
pub fn localize_builtin_choice_desc(desc: &str, lang: UiLang) -> String {
    if !is_en(lang) || desc.is_ascii() {
        return desc.to_string();
    }
    // 1. 执行模式标准描述精确映射
    match desc {
        "只读自动放行，修改文件与执行命令前请求确认" | "只读自动放行，编辑与命令执行前请求审批" =>
        {
            return "Auto-approve reads; ask before edits and commands".to_string();
        }
        "自动放行文件编辑与写入，执行命令前请求确认"
        | "自动放行文件读写与编辑，命令执行前请求审批" => {
            return "Auto-approve file reads & edits; ask before commands".to_string();
        }
        "全自动免审批模式，直接放行所有文件修改与命令执行" => {
            return "Full auto mode; approve all file edits and shell commands".to_string();
        }
        "只读规划模式，禁止修改文件与执行命令" | "只读分析模式，禁止修改文件或执行写入命令" =>
        {
            return "Read-only planning mode; block file edits and mutating commands".to_string();
        }
        "关闭显式推理思考" => {
            return "Disable explicit reasoning".to_string();
        }
        _ => {}
    }

    // 2. 推理深度与模型/上下文目录模板片段替换
    if let Some(rest) = desc.strip_prefix("推理深度 ") {
        return format!("Reasoning effort {rest}");
    }
    if let Some(rest) = desc.strip_prefix("模型最大 ")
        && let Some((cap, _)) = rest.split_once("，实际按 ")
    {
        return format!("Model max {cap} (capped at {cap})");
    }
    if let Some(rest) = desc.strip_prefix("生效上下文 ") {
        return format!(
            "Effective context {}",
            rest.replace(" · 模型容量 ", " · model max ")
                .replace(" · 甜点推荐", " · recommended")
        );
    }
    if desc.contains(" · 可用") || desc.contains(" · 未配置凭据") || desc.contains(" · 思考")
    {
        return desc
            .replace(" · 思考", " · reasoning")
            .replace(" · 可用", " · ready")
            .replace(" · 未配置凭据", " · no API key");
    }
    desc.to_string()
}

/// 按当前界面语言本地化内置内核导出的 Skills 策略摘要与指令文件字符计数。
///
/// 参数:
/// - `raw`: 内核导出的原始摘要文本（如 `共 1 (索引 1 · 仅名 0 · Jev路由 0 · 隐藏 0)`）
/// - `lang`: 当前界面语言
///
/// 返回:
/// - 本地化后的摘要文本
pub fn localize_prompt_meta(raw: &str, lang: UiLang) -> String {
    if !is_en(lang) {
        return raw.to_string();
    }
    raw.replace("共 ", "Total ")
        .replace("索引 ", "Index ")
        .replace("仅名 ", "Name ")
        .replace("Jev路由 ", "Jev ")
        .replace("隐藏 ", "Hidden ")
        .replace(" 字符", " chars")
}
