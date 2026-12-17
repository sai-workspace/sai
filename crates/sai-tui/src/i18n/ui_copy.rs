//! 【TUI】【主界面双语文案辅助】集中提供首页、输入框、底栏、脉冲状态行与侧栏会话统计的
//! 参数化中英文格式化函数，避免各渲染文件内联冗余分支导致膨胀。

use super::{UiLang, is_en};

/// 【终端启动】【状态提示】按语言 lang、内置模式 builtin、常驻助手 bot 和恢复状态 resume 返回提示。
pub fn connection_label(lang: UiLang, builtin: bool, bot: bool, resume: bool) -> &'static str {
    if bot {
        super::t(
            lang,
            "正在接入常驻 Bot 会话…",
            "Connecting to persistent Bot…",
        )
    } else if !builtin {
        super::t(lang, "正在连接 ACP 服务…", "Connecting to ACP service…")
    } else if resume {
        super::t(lang, "正在恢复会话…", "Restoring session…")
    } else {
        super::t(lang, "正在启动内置内核…", "Starting built-in kernel…")
    }
}

/// 返回首页顶部右侧的主题标签文案（区分透明模式与铺底模式）。
pub fn home_theme_badge(lang: UiLang, transparent: bool, preset: &str) -> String {
    match (is_en(lang), transparent) {
        (false, true) => format!("透明 · {preset}"),
        (false, false) => format!("主题 {preset}"),
        (true, true) => format!("Transparent · {preset}"),
        (true, false) => format!("Theme {preset}"),
    }
}

/// 返回首页最近会话区的计数提示文案。
pub fn home_recent_count(lang: UiLang, scoped_total: usize, all_total: usize) -> String {
    match (is_en(lang), scoped_total > 0) {
        (false, true) => format!("当前 {scoped_total} / 共 {all_total} 条 · 点击恢复"),
        (false, false) => format!("共 {all_total} 条 · 点击恢复"),
        (true, true) => format!("{scoped_total} here / {all_total} total · Click to resume"),
        (true, false) => format!("{all_total} total · Click to resume"),
    }
}

/// 返回带短 ID 的未命名会话标题。
pub fn untitled_session_with_id(lang: UiLang, short_id: &str) -> String {
    if is_en(lang) {
        format!("Untitled #{short_id}")
    } else {
        format!("未命名会话 #{short_id}")
    }
}

/// 返回输入框图片附件提示标题。
pub fn input_images_title(lang: UiLang, count: usize, wide: bool) -> String {
    match (is_en(lang), wide) {
        (false, true) => format!(" 已附 {count} 张图片 · 左键查看/右键移除 "),
        (false, false) => format!(" 已附 {count} 张图片 "),
        (true, true) => format!(
            " {count} image{} attached · Left view / Right remove ",
            if count == 1 { "" } else { "s" }
        ),
        (true, false) => format!(" {count} image{} ", if count == 1 { "" } else { "s" }),
    }
}

/// 返回输入框底部行号与队列计数标题。
pub fn input_lines_title(
    lang: UiLang,
    cur_line: usize,
    total_lines: usize,
    queued: usize,
) -> String {
    match (is_en(lang), queued > 0) {
        (false, true) => format!(" 第 {cur_line}/{total_lines} 行 · 队列 {queued} 条 "),
        (false, false) => format!(" 第 {cur_line}/{total_lines} 行 "),
        (true, true) => format!(" Line {cur_line}/{total_lines} · {queued} queued "),
        (true, false) => format!(" Line {cur_line}/{total_lines} "),
    }
}

/// 返回输入框待发送队列顶部预览标题。
pub fn input_queued_title(lang: UiLang, count: usize, head_suffix: &str) -> String {
    if is_en(lang) {
        format!(" {count} queued{head_suffix} ")
    } else {
        format!(" 待发 {count} 条{head_suffix} ")
    }
}

/// 返回输入框空闲/忙碌/排队时的占位引导文案。
pub fn input_placeholder(
    lang: UiLang,
    has_images: bool,
    queued_count: usize,
    busy: bool,
    steer_mode: bool,
) -> &'static str {
    if is_en(lang) {
        if has_images {
            "/ commands · # Skill · @ file · Ctrl+V paste image · drop image"
        } else if queued_count > 1 {
            "Type to append to queue · /queue to manage"
        } else if queued_count == 1 {
            "1 message queued · ↑ recall to edit · Ctrl+S steer now"
        } else if busy {
            if steer_mode {
                "Steer mode: Enter sends immediately · /queue queue to switch back"
            } else {
                "Generating: Enter queues message · Ctrl+S steer now"
            }
        } else {
            "/ commands · # Skill · @ file · Shift+Enter newline · Ctrl+O expand"
        }
    } else if has_images {
        "/ 命令 · # Skill · @ 文件 · Ctrl+V 贴图 · 拖拽图片直传"
    } else if queued_count > 1 {
        "继续输入加入队尾 · /queue 管理待发队列"
    } else if queued_count == 1 {
        "队列中有 1 条待发 · ↑ 撤回编辑 · Ctrl+S 立即插话"
    } else if busy {
        if steer_mode {
            "即时插话：Enter 直接并发发送 · /queue queue 切回排队"
        } else {
            "生成中：Enter 加入待发队列 · Ctrl+S 立即插话"
        }
    } else {
        "/ 命令 · # Skill · @ 文件 · Shift+Enter 换行 · Ctrl+O 展开细节"
    }
}

/// 返回底栏队列计数标签（如 `队列 2` / `Queue 2`）。
pub fn footer_queue_chip(lang: UiLang, count: usize) -> String {
    if is_en(lang) {
        format!("Queue {count}")
    } else {
        format!("队列 {count}")
    }
}

/// 返回脉冲状态行「回到底部」按钮文案。
pub fn jump_bottom_label(lang: UiLang, hovered: bool, wide: bool) -> &'static str {
    match (is_en(lang), hovered, wide) {
        (false, true, true) => "[ ↓ 回到底部 (End) ]",
        (false, true, false) => "[ ↓ 回到底部 ]",
        (false, false, true) => " ↓ 回到底部 (End) ",
        (false, false, false) => " ↓ 回到底部 ",
        (true, true, true) => "[ ↓ Jump to bottom (End) ]",
        (true, true, false) => "[ ↓ Bottom ]",
        (true, false, true) => " ↓ Jump to bottom (End) ",
        (true, false, false) => " ↓ Bottom ",
    }
}
