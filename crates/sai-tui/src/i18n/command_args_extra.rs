//! 【TUI】【扩展斜杠子命令规格】存放标题、重命名、布局宽度与速览等
//! 子命令双语补全表，保持 `command_args.rs` 精简在单文件行数上限内。

use super::command_args::SlashArgSpec;

pub(super) const TITLE_ARGS: &[SlashArgSpec] = &[
    SlashArgSpec::leaf(
        "on",
        "开启首轮后自动命名会话标题",
        "Enable auto session naming",
    ),
    SlashArgSpec::leaf(
        "off",
        "关闭自动命名（仅用首句占位或手动改名）",
        "Disable auto session naming",
    ),
    SlashArgSpec::leaf(
        "toggle",
        "切换会话自动命名开关",
        "Toggle auto session naming",
    ),
    SlashArgSpec::leaf("model", "打开标题模型选择器", "Open title model picker"),
    SlashArgSpec::leaf(
        "model auto",
        "标题模型恢复为跟随当前会话模型",
        "Follow active session model for titles",
    ),
    SlashArgSpec::leaf(
        "status",
        "查看自动命名与标题模型配置",
        "Show title config status",
    ),
    SlashArgSpec::leaf(
        "reset",
        "重置标题配置为默认",
        "Reset title config to defaults",
    ),
];

pub(super) const RENAME_ARGS: &[SlashArgSpec] = &[SlashArgSpec::leaf(
    "--auto",
    "按最近 3 轮对话重新生成会话标题",
    "Regenerate title from last 3 turns",
)];

pub(super) const WIDTH_ARGS: &[SlashArgSpec] = &[
    SlashArgSpec::leaf("narrow", "较窄", "Narrow"),
    SlashArgSpec::leaf("wide", "稍宽", "Wide"),
    SlashArgSpec::leaf("full", "铺满", "Full width"),
];

pub(super) const OVERVIEW_ARGS: &[SlashArgSpec] = &[
    SlashArgSpec::leaf("on", "开启右侧消息速览", "Show message overview"),
    SlashArgSpec::leaf("off", "关闭右侧消息速览", "Hide message overview"),
];
