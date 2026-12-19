//! 【TUI 补全】【斜杠命令与子命令补全状态机】参考旧版 `sai` 的 `repl_completion` 设计：
//! 1. 为基础斜杠命令挂载双语分类标签与智能尾随空格（含子命令时补全后自动展开参数菜单）；
//! 2. 输入 `/<cmd> ...` 时提供大小写不敏感的子命令/参数前缀补全（支持命令别名）；
//! 3. `Tab` 与 `Enter` 分离补全与提交：完整基础命令与完整叶子子命令按 `Enter` 直接提交，
//!    绝不因补全菜单打开或尾随空格误改成子命令，且光标位于行中时不覆盖尾部文本。

use crossterm::event::KeyCode;

use crate::acp::SlashCommandInfo;
use crate::completion::{CompletionItem, CompletionKind, CompletionMenu};
use crate::i18n::UiLang;
use crate::i18n::command_args::{
    arg_category_badge, command_category_badge, command_has_subcommands, command_subcommands,
    is_known_command,
};

use super::App;

/// 斜杠补全按键确认后的处理结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum SlashAcceptOutcome {
    /// 用补全后的完整文本替换当前输入并等待用户继续编辑或二次确认
    Replace(String),
    /// 当前输入已是就绪命令，跳过补全替换直接进入提交路径
    Submit,
    /// 当前无可用补全或光标不在末尾，保持输入不变
    Ignore,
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

/// 计算 `/` 命令补全菜单中按下 `Tab` 或 `Enter` 时的接受策略。
///
/// 核心规则（对齐旧版 `sai`）：
/// 1. 光标不在行尾时绝不覆盖尾部文本；
/// 2. `Enter` 遇到已完整的基础命令（含尾随空格，如 `/goal `、`/context `）或完整叶子子命令时，
///    直接返回 `Submit`，绝不将其误改为子命令列表中的候选项；
/// 3. `Tab` 或不完整前缀上的 `Enter` 返回 `Replace`，把选中候选项填入输入框。
///
/// 参数:
/// - `full_text`: 当前输入框全文
/// - `text_before_cursor`: 光标前的文本切片
/// - `menu`: 当前激活的 `CompletionKind::Command` 菜单
/// - `selected`: 当前高亮候选项下标
/// - `local_cmds`: 本地命令注册表
/// - `remote_cmds`: ACP 后端广播命令列表
/// - `is_enter`: `true` 表示按下 `Enter`，`false` 表示按下 `Tab`
///
/// 返回:
/// - 本次按键应执行的 `SlashAcceptOutcome`
pub(super) fn resolve_slash_acceptance(
    full_text: &str,
    text_before_cursor: &str,
    menu: &CompletionMenu,
    selected: usize,
    local_cmds: &[(&str, &str)],
    remote_cmds: &[SlashCommandInfo],
    is_enter: bool,
) -> SlashAcceptOutcome {
    // 1. 光标不在末尾时不做替换，Enter 仍按常规提交输入
    if text_before_cursor.len() != full_text.len() {
        return if is_enter {
            SlashAcceptOutcome::Submit
        } else {
            SlashAcceptOutcome::Ignore
        };
    }

    // 2. Enter 优先保护完整基础命令与完整叶子子命令，避免尾随空格导致误选子命令
    if is_enter {
        let trimmed = full_text.trim();
        if is_complete_slash_invocation(trimmed, local_cmds, remote_cmds) {
            return SlashAcceptOutcome::Submit;
        }
    }

    let Some(item) = menu
        .items
        .get(selected.min(menu.items.len().saturating_sub(1)))
    else {
        return if is_enter {
            SlashAcceptOutcome::Submit
        } else {
            SlashAcceptOutcome::Ignore
        };
    };

    // 3. 输入已与当前高亮候选完全一致时，Enter 直接提交
    if is_enter && normalize_whitespace_lower(full_text) == item.label.to_ascii_lowercase() {
        return SlashAcceptOutcome::Submit;
    }

    SlashAcceptOutcome::Replace(item.insert_text.clone())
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

/// 将整段输入的多余空白折叠为单空格并转为小写，用于判定与候选项是否完全一致。
fn normalize_whitespace_lower(input: &str) -> String {
    input
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
}

impl App {
    /// 【TUI 补全】【处理斜杠补全按键】在 `/` 命令菜单打开时分发 `Tab` 与 `Enter`。
    ///
    /// 参数:
    /// - `menu`: 当前激活的 `CompletionKind::Command` 菜单
    /// - `selected`: 当前选中项下标
    /// - `code`: 按下的键码（`KeyCode::Tab` 或 `KeyCode::Enter`）
    ///
    /// 返回:
    /// - `true` 表示按键已被补全逻辑消费（已完成替换或忽略）；`false` 表示应继续常规 `Enter` 提交
    pub(super) fn handle_command_completion_key(
        &mut self,
        menu: &CompletionMenu,
        selected: usize,
        code: KeyCode,
    ) -> bool {
        let is_enter = matches!(code, KeyCode::Enter);
        let full = self.editor.text().to_string();
        let before = self.editor.text_before_cursor().to_string();
        let local_cmds = crate::i18n::commands::local_commands(self.tool_labels);
        match resolve_slash_acceptance(
            &full,
            &before,
            menu,
            selected,
            local_cmds,
            &self.available_commands,
            is_enter,
        ) {
            SlashAcceptOutcome::Replace(next) => {
                self.editor.replace_before_cursor(menu.replace_start, &next);
                self.completion_selected = 0;
                true
            }
            SlashAcceptOutcome::Submit => {
                self.completion_selected = 0;
                false
            }
            SlashAcceptOutcome::Ignore => !is_enter,
        }
    }

    /// 【TUI 补全】【处理斜杠补全鼠标点选】点选需后续参数的子命令（如 `/skills show`）时填入输入框继续编辑；
    /// 点选可直接执行的基础命令或完整叶子子命令时立即提交执行。
    ///
    /// 参数:
    /// - `menu`: 当前激活的 `CompletionKind::Command` 菜单
    /// - `idx`: 鼠标点击命中的候选项下标
    pub(super) fn accept_command_completion_click(&mut self, menu: &CompletionMenu, idx: usize) {
        let Some(item) = menu.items.get(idx) else {
            return;
        };
        // 1. 子命令本身还需键入额外参数（带尾随空格，如 `/skills show `）时先补全到输入框，避免直接报错
        let is_subcommand_taking_arg = item.label.contains(' ') && item.insert_text.ends_with(' ');
        if is_subcommand_taking_arg {
            self.editor
                .replace_before_cursor(menu.replace_start, &item.insert_text);
            self.completion_selected = 0;
            return;
        }
        // 2. 可直接执行的基础命令或完整叶子子命令：同步写入输入框并立即提交执行（同步记入历史）
        let cmd = item
            .command_name
            .as_deref()
            .map(|n| format!("/{n}"))
            .unwrap_or_else(|| item.label.clone());
        self.editor.replace_before_cursor(menu.replace_start, &cmd);
        let (_raw, expanded) = self.take_and_record_input();
        self.completion_selected = 0;
        if !expanded.trim().is_empty() {
            self.submit_text(expanded);
        }
    }
}

#[cfg(test)]
mod tests {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use unicode_width::UnicodeWidthStr;

    use crate::app::App;
    use crate::i18n::UiLang;
    use crate::theme::{self, ThemePreset};

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn make_app() -> App {
        theme::init(ThemePreset::MiyuLavender, true);
        let mut app = App::new(None, "/tmp/sai-slash-test".into(), None, true, false);
        app.connecting = false;
        app.transcript.session_id = Some("sess-slash-1".into());
        app
    }

    fn screen_text(app: &mut App, w: u16, h: u16) -> String {
        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        term.draw(|f| app.render(f)).unwrap();
        let buf = term.backend().buffer();
        let mut out = String::new();
        for y in 0..h {
            let mut x = 0u16;
            while x < w {
                let sym = buf[(x, y)].symbol();
                out.push_str(sym);
                x = x.saturating_add(sym.width().max(1) as u16);
            }
            out.push('\n');
        }
        out
    }

    /// 参考旧版 `sai`：`Tab` 先补全主命令并带空格展开子命令，再次 `Tab` 补全参数，完整命令按 `Enter` 提交。
    #[test]
    fn command_and_subcommand_completion_separates_tab_acceptance_from_enter_submission() {
        let mut app = make_app();

        // 1. `/go` + Tab -> `/goal ` 并立即展开子命令列表
        app.editor.set_text("/go");
        app.handle_key(key(KeyCode::Tab));
        assert_eq!(app.editor.text(), "/goal ");
        let menu = app
            .active_completion_menu()
            .expect("/goal 后应立刻展示子命令菜单");
        let labels: Vec<&str> = menu.items.iter().map(|i| i.label.as_str()).collect();
        assert_eq!(
            labels,
            vec!["/goal edit", "/goal pause", "/goal resume", "/goal clear"]
        );

        // 2. 向下选中 `/goal pause` 后按 Tab 补全为 `/goal pause`（无多余尾随空格）
        app.handle_key(key(KeyCode::Down));
        app.handle_key(key(KeyCode::Tab));
        assert_eq!(app.editor.text(), "/goal pause");

        // 3. `/hel` + Enter 先补全为 `/help`（无尾随空格），再按 Enter 才打开帮助弹窗
        app.editor.set_text("/hel");
        app.handle_key(key(KeyCode::Enter));
        assert_eq!(app.editor.text(), "/help");
        assert!(
            app.picker.is_none(),
            "首次 Enter 仅补全不完整命令，不应提前提交"
        );
        app.handle_key(key(KeyCode::Enter));
        assert!(
            app.picker.is_some(),
            "完整命令再次按 Enter 应立即打开帮助弹窗"
        );
    }

    /// 参考旧版 `sai`：完整基础命令（即便带尾随空格或高亮了第 N 条子命令）按 `Enter` 绝不被改成子命令。
    #[test]
    fn enter_never_changes_complete_base_command_to_subcommand() {
        for raw in [
            "/goal",
            "/goal ",
            "/GOAL   ",
            "/jev ",
            "/theme ",
            "/context ",
        ] {
            for sel in [0usize, 1, 2, 99] {
                let mut app = make_app();
                app.editor.set_text(raw);
                let menu = app
                    .active_completion_menu()
                    .unwrap_or_else(|| panic!("expected completion menu for `{raw}`"));
                let local_cmds = crate::i18n::commands::local_commands(app.tool_labels);
                let outcome = super::resolve_slash_acceptance(
                    raw,
                    raw,
                    &menu,
                    sel,
                    local_cmds,
                    &app.available_commands,
                    true,
                );
                assert_eq!(
                    outcome,
                    super::SlashAcceptOutcome::Submit,
                    "complete command `{raw}` with selected={sel} must submit directly on Enter"
                );
            }
        }
    }

    /// 验证二级子命令前缀过滤、别名透传、需后续参数尾随空格与光标行中保护。
    #[test]
    fn subcommand_filtering_aliases_trailing_space_and_midline_cursor_guard() {
        let mut app = make_app();

        // 1. 多词子命令前缀匹配：`/jev ro` -> Tab -> `/jev routing on`
        app.editor.set_text("/jev ro");
        let menu = app
            .active_completion_menu()
            .expect("expected /jev ro matches");
        let labels: Vec<&str> = menu.items.iter().map(|i| i.label.as_str()).collect();
        assert_eq!(labels, vec!["/jev routing on", "/jev routing off"]);
        app.handle_key(key(KeyCode::Down));
        app.handle_key(key(KeyCode::Tab));
        assert_eq!(app.editor.text(), "/jev routing off");

        // 2. 命令别名 `/prompt ` 与 `/ctx ` 自动继承对应子命令列表
        app.editor.set_text("/prompt f");
        app.handle_key(key(KeyCode::Tab));
        assert_eq!(app.editor.text(), "/prompt file ");

        app.editor.set_text("/ctx ");
        let ctx_menu = app
            .active_completion_menu()
            .expect("expected /ctx subcommands");
        assert_eq!(ctx_menu.items[0].label, "/ctx 200k");
        assert!(ctx_menu.items.iter().any(|item| item.label == "/ctx info"));

        // 3. 完整叶子子命令带尾随空格（如 `/prompt-config reset `）按 Enter 不得误升级为 `reset all`
        app.editor.set_text("/prompt-config reset ");
        let reset_menu = app
            .active_completion_menu()
            .expect("expected /prompt-config reset all candidate");
        assert_eq!(reset_menu.items[0].label, "/prompt-config reset all");
        let local_cmds = crate::i18n::commands::local_commands(app.tool_labels);
        assert_eq!(
            super::resolve_slash_acceptance(
                "/prompt-config reset ",
                "/prompt-config reset ",
                &reset_menu,
                0,
                local_cmds,
                &app.available_commands,
                true,
            ),
            super::SlashAcceptOutcome::Submit
        );

        // 4. 光标位于行中时关闭斜杠补全，按 Tab 不会覆盖尾部文本
        app.editor.set_text("/goal pause");
        for _ in 0..7 {
            app.editor.move_left();
        }
        assert!(app.active_completion_menu().is_none());
        app.handle_key(key(KeyCode::Tab));
        assert_eq!(app.editor.text(), "/goal pause");
    }

    /// 验证输入文字变化后高亮下标重置为 0，以及英文模式下子命令补全抽屉零中文残留。
    #[test]
    fn editing_resets_selection_and_english_subcommand_drawer_has_no_cjk() {
        let mut app = make_app();
        app.editor.set_text("/");
        app.handle_key(key(KeyCode::Down));
        app.handle_key(key(KeyCode::Down));
        app.handle_key(key(KeyCode::Down));
        assert_eq!(app.completion_selected, 3);

        // 继续键入字母后高亮必须回到第 0 项
        app.handle_key(key(KeyCode::Char('g')));
        assert_eq!(app.completion_selected, 0);

        // 英文界面下渲染子命令抽屉，不得出现任何中文字符
        app.tool_labels = UiLang::Semantic;
        app.editor.set_text("/jev ");
        let view = screen_text(&mut app, 110, 32);
        assert!(
            view.contains("Command Args"),
            "missing EN args title:\n{view}"
        );
        assert!(
            view.contains("/jev routing on"),
            "missing subcommand:\n{view}"
        );
        assert!(
            !view.chars().any(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c)),
            "CJK leaked in EN subcommand completion menu:\n{view}"
        );
    }

    /// 验证斜杠菜单鼠标点选：需后续参数的子命令补全到输入框，可执行命令单击直达执行，并验证长列表居中滚动与范围指示。
    #[test]
    fn mouse_click_and_scrolling_range_work_for_slash_completion() {
        let mut app = make_app();

        // 1. 长列表滚动到中间时顶栏显示范围与上下翻页指示
        app.editor.set_text("/");
        for _ in 0..12 {
            app.handle_key(key(KeyCode::Down));
        }
        let scrolled = screen_text(&mut app, 110, 32);
        assert!(
            scrolled.contains("▲▼"),
            "scrolling into middle of slash command menu should display ▲▼ indicators:\n{scrolled}"
        );

        // 2. 点击需要额外参数的子命令 `/skills show` -> 填入 `/skills show ` 等待继续键入名称
        app.editor.set_text("/skills sh");
        let sub_menu = app
            .active_completion_menu()
            .expect("expected /skills sh subcommand");
        app.accept_command_completion_click(&sub_menu, 0);
        assert_eq!(app.editor.text(), "/skills show ");

        // 3. 点击可执行叶子子命令 `/lang en` -> 直接生效切换为英文界面
        app.editor.set_text("/lang e");
        let lang_menu = app.active_completion_menu().expect("expected /lang en");
        app.accept_command_completion_click(&lang_menu, 0);
        assert_eq!(app.tool_labels, UiLang::Semantic);
        assert!(app.editor.is_empty());

        // 4. 点击基础命令 `/help` -> 直接打开帮助弹窗
        app.editor.set_text("/hel");
        let help_menu = app.active_completion_menu().expect("expected /hel menu");
        app.accept_command_completion_click(&help_menu, 0);
        assert!(
            app.picker.is_some(),
            "clicking /help should open help picker"
        );
    }
}
