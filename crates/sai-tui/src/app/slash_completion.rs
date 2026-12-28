//! 【TUI 补全】【斜杠命令与子命令补全状态机】参考旧版 `sai` 的 `repl_completion` 设计：
//! 1. 为基础斜杠命令挂载双语分类标签与智能尾随空格（含子命令时补全后自动展开参数菜单）；
//! 2. 输入 `/<cmd> ...` 时提供大小写不敏感的子命令/参数前缀补全（支持命令别名）；
//! 3. `Tab` 只补全；`Enter` 优先确认主动选择，未选择时保留完整原文，光标在行中时不覆盖尾部。

use crossterm::event::KeyCode;

use crate::acp::SlashCommandInfo;
use crate::completion::{CompletionItem, CompletionKind, CompletionMenu};
use crate::i18n::UiLang;
use crate::i18n::command_args::{
    arg_category_badge, command_category_badge, command_has_subcommands, command_subcommands,
    is_known_command,
};

use super::App;

/// 【终端补全】【主动选择】用输入和候选名称识别选择，避免把自动高亮或变化后的同一行当成用户确认。
pub(super) struct SlashSelection {
    input: String,
    label: String,
}

/// 【终端补全】【确认命令】键盘处理和菜单提示共用的回车动作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SlashAction {
    Complete,
    RunInput,
    RunSelected,
}

impl SlashAction {
    /// 根据主动选择的 item 返回确认动作；主命令的尾随空格仅用于展开菜单，不表示缺少参数。
    fn confirm(item: &CompletionItem) -> Self {
        if item.label.contains(' ') && item.insert_text.ends_with(' ') {
            Self::Complete
        } else {
            Self::RunSelected
        }
    }
}
/// 【终端搜索】【命令补全】用 query 筛选 menu 的本地与后端命令，再根据 lang 补充分组标签和参数空格，无返回值。
pub(super) fn filter_base_commands(menu: &mut CompletionMenu, query: &str, lang: UiLang) {
    if !query.is_empty() {
        // 1. 【终端搜索】【命令优先】先匹配命令名，描述仅作补充，避免说明文字抢占首项
        let mut search = crate::fuzzy::Query::new(query);
        let mut hits: Vec<_> = menu
            .items
            .drain(..)
            .filter_map(|item| {
                let name = item.command_name.as_deref().unwrap_or_default();
                let score = search.command_rank(name, &item.description)?;
                Some((std::cmp::Reverse(score), item))
            })
            .collect();
        hits.sort_by_key(|(rank, _)| *rank);
        menu.items = hits.into_iter().map(|(_, item)| item).collect();
    }
    for item in &mut menu.items {
        let name = item
            .command_name
            .as_deref()
            .or_else(|| item.label.strip_prefix('/'))
            .unwrap_or(item.label.as_str());
        // 1. 挂载与当前语言一致的短分类标签
        item.badge = command_category_badge(name, lang);
        // 2. 仅当该命令拥有固定子命令清单时追加尾随空格，方便 Tab 后直接预览子命令
        item.insert_text = if command_has_subcommands(name) {
            format!("/{name} ")
        } else {
            format!("/{name}")
        };
    }
}

/// 根据单行斜杠输入构造子命令/固定参数补全菜单（光标必须位于末尾）。
///
/// 参数:
/// - `full_text`: 输入框完整文本
/// - `text_before_cursor`: 光标前的文本切片
/// - `lang`: 当前界面语言风格
///
/// 返回:
/// - 命中子命令/参数候选时返回 `Some(CompletionMenu)`，否则返回 `None`
pub(super) fn build_subcommand_menu(
    full_text: &str,
    text_before_cursor: &str,
    lang: UiLang,
) -> Option<CompletionMenu> {
    if !full_text.starts_with('/')
        || full_text.contains('\n')
        || text_before_cursor.len() != full_text.len()
    {
        return None;
    }
    // 1. 拆分主命令与参数部分（允许用户键入命令别名，输出候选沿用用户输入的主命令写法）
    let (raw_cmd, rest) = full_text.split_once(char::is_whitespace)?;
    let cmd_name = raw_cmd.strip_prefix('/')?;
    if cmd_name.is_empty() {
        return None;
    }
    let specs = command_subcommands(cmd_name);
    if specs.is_empty() {
        return None;
    }

    // 2. 规整空白与大小写，按前缀过滤全部匹配的子命令/参数
    let typed_cmd = raw_cmd.to_ascii_lowercase();
    let prefix = normalize_subcommand_prefix(&typed_cmd, rest);
    let badge = Some(arg_category_badge(lang));
    let mut items = Vec::new();
    for spec in specs {
        let full_candidate = format!("{typed_cmd} {}", spec.args);
        if full_candidate.starts_with(&prefix) {
            let insert_text = if spec.needs_trailing_space {
                format!("{full_candidate} ")
            } else {
                full_candidate.clone()
            };
            items.push(CompletionItem {
                label: full_candidate.clone(),
                insert_text,
                description: spec.description(lang).to_string(),
                badge,
                accent_primary: true,
                command_name: Some(full_candidate.trim_start_matches('/').to_string()),
            });
        }
    }
    if items.is_empty() {
        return None;
    }
    Some(CompletionMenu {
        kind: CompletionKind::Command,
        replace_start: 0,
        items,
        loading: false,
    })
}

/// 判断去空白后的输入是否已是一条完整的斜杠基础命令或完整叶子子命令。
///
/// 参数:
/// - `trimmed`: 已去除首尾空白的输入文本
/// - `local_cmds`: 本地命令注册表
/// - `remote_cmds`: ACP 后端广播命令列表
///
/// 返回:
/// - 已是可直接执行的完整命令时返回 `true`
fn is_complete_slash_invocation(
    trimmed: &str,
    local_cmds: &[(&str, &str)],
    remote_cmds: &[SlashCommandInfo],
) -> bool {
    let Some(body) = trimmed.strip_prefix('/') else {
        return false;
    };
    if body.is_empty() {
        return false;
    }
    // 1. 单词基础命令（含别名与后端命令，如 `/goal`、`/context`、`/prompt`、`/exit`）
    if !body.contains(char::is_whitespace) {
        return is_known_command(&body.to_ascii_lowercase(), local_cmds, remote_cmds);
    }
    // 2. 多词完整叶子子命令（如 `/goal pause`、`/acp config`、`/prompt-config reset`）
    let Some((cmd, rest)) = body.split_once(char::is_whitespace) else {
        return false;
    };
    let normalized_rest = rest
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase();
    command_subcommands(cmd)
        .iter()
        .any(|spec| !spec.needs_trailing_space && spec.args.eq_ignore_ascii_case(&normalized_rest))
}

/// 将主命令与参数部分规整为小写单空格前缀（保留有意义的尾部空格用于二级参数匹配）。
fn normalize_subcommand_prefix(cmd_lower: &str, rest: &str) -> String {
    let trailing_space = rest.chars().last().is_some_and(char::is_whitespace);
    let tokens: Vec<&str> = rest.split_whitespace().collect();
    if tokens.is_empty() {
        return format!("{cmd_lower} ");
    }
    let joined = tokens.join(" ").to_ascii_lowercase();
    if trailing_space {
        format!("{cmd_lower} {joined} ")
    } else {
        format!("{cmd_lower} {joined}")
    }
}

impl App {
    /// 【终端补全】【重置选择】清除主动选择并将高亮移回首项，无参数和返回值。
    pub(super) fn reset_completion_selection(&mut self) {
        self.completion_selected = 0;
        self.slash_selection = None;
    }

    /// 【终端补全】【关闭菜单】在输入内容变化前不再显示本次候选，无参数和返回值。
    pub(super) fn dismiss_completion(&mut self) {
        self.reset_completion_selection();
        self.completion_dismissed_text = Some(self.editor.text().to_owned());
    }

    /// 【终端补全】【同步选择】根据刷新后的 menu 校验输入和候选，菜单关闭时清理选择，无返回值。
    pub(super) fn sync_completion_selection(&mut self, menu: Option<&CompletionMenu>) {
        let Some(menu) = menu else {
            self.reset_completion_selection();
            return;
        };
        let Some(choice) = &self.slash_selection else {
            self.completion_selected = self
                .completion_selected
                .min(menu.items.len().saturating_sub(1));
            return;
        };
        // 【终端补全】【校验命令】后端刷新列表可能改变顺序，不能仅凭旧下标执行另一条命令
        if menu.kind == CompletionKind::Command
            && choice.input == self.editor.text()
            && let Some(index) = menu
                .items
                .iter()
                .position(|item| item.label == choice.label)
        {
            self.completion_selected = index;
        } else {
            self.reset_completion_selection();
        }
    }

    /// 【终端补全】【导航候选】在非空 menu 中循环移动，down 为真表示向下，键盘和滚轮共用，无返回值。
    pub(super) fn navigate_completion(&mut self, menu: &CompletionMenu, down: bool) {
        let len = menu.items.len();
        let current = self.completion_selected;
        self.completion_selected = if down {
            (current + 1) % len
        } else if current == 0 {
            len - 1
        } else {
            current - 1
        };
        // 【终端补全】【记录选择】绕回首项或列表仅有一项时，下标为零也属于主动选择
        self.slash_selection = (menu.kind == CompletionKind::Command).then(|| SlashSelection {
            input: self.editor.text().to_owned(),
            label: menu.items[self.completion_selected].label.clone(),
        });
    }

    /// 【终端补全】【回车决策】根据当前输入和高亮的 item 返回回车动作，不修改编辑器。
    fn slash_enter_action(&self, item: &CompletionItem) -> SlashAction {
        // 1. 主动选择优先于输入框中已完整的主命令或子命令
        if self.slash_selection.is_some() {
            return SlashAction::confirm(item);
        }
        // 2. 默认高亮不能覆盖完整命令；不完整前缀只补全，避免误执行模糊匹配项
        if is_complete_slash_invocation(
            self.editor.text().trim(),
            crate::i18n::commands::local_commands(self.tool_labels),
            &self.available_commands,
        ) {
            SlashAction::RunInput
        } else {
            SlashAction::Complete
        }
    }

    /// 【终端补全】【回车提示】根据 menu 的实际确认动作返回双语快捷键说明。
    pub(super) fn completion_enter_hint(&self, menu: Option<&CompletionMenu>) -> &'static str {
        use crate::i18n::t;
        let lang = self.tool_labels;
        let Some(item) = menu
            .filter(|menu| menu.kind == CompletionKind::Command)
            .and_then(|menu| menu.items.get(self.completion_selected))
        else {
            return t(lang, "Enter 插入", "Enter Insert");
        };
        match self.slash_enter_action(item) {
            SlashAction::Complete => t(lang, "Enter 补全", "Enter Complete"),
            SlashAction::RunInput => t(lang, "Enter 执行原文", "Enter Run input"),
            SlashAction::RunSelected => t(lang, "Enter 执行所选", "Enter Run selected"),
        }
    }

    /// 【终端补全】【应用候选】对 menu 的 item 执行 action，返回是否需要交给常规输入提交路径。
    fn apply_slash_action(
        &mut self,
        menu: &CompletionMenu,
        item: &CompletionItem,
        action: SlashAction,
    ) -> bool {
        self.reset_completion_selection();
        match action {
            SlashAction::RunInput => true,
            SlashAction::RunSelected => {
                self.editor
                    .replace_before_cursor(menu.replace_start, &item.label);
                true
            }
            SlashAction::Complete => {
                self.editor
                    .replace_before_cursor(menu.replace_start, &item.insert_text);
                false
            }
        }
    }

    /// 【终端补全】【按键确认】按 code 处理 menu 的 selected 项，返回是否已消费按键而无需常规提交。
    pub(super) fn handle_command_completion_key(
        &mut self,
        menu: &CompletionMenu,
        selected: usize,
        code: KeyCode,
    ) -> bool {
        // 1. 光标不在行尾时保留已有参数，不用候选覆盖部分输入
        if self.editor.text_before_cursor().len() != self.editor.text().len() {
            return code != KeyCode::Enter;
        }
        let Some(item) = menu.items.get(selected) else {
            return code != KeyCode::Enter;
        };
        // 2. Tab 永远只补全，回车执行时先替换输入再由原提交路径统一记录历史
        let action = if code == KeyCode::Tab {
            SlashAction::Complete
        } else {
            self.slash_enter_action(item)
        };
        !self.apply_slash_action(menu, item, action)
    }

    /// 【终端补全】【鼠标确认】确认 menu 中点击的 idx 项，与主动选择后的回车共用执行规则，无返回值。
    pub(super) fn accept_command_completion_click(&mut self, menu: &CompletionMenu, idx: usize) {
        if let Some(item) = menu.items.get(idx)
            && self.apply_slash_action(menu, item, SlashAction::confirm(item))
        {
            self.submit_editor_input();
        }
    }
}
#[cfg(test)]
mod tests;
