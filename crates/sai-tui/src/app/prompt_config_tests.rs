//! `/prompt-config`（`/prompt`）TUI 内置提示词配置弹窗单元测试与渲染回归测试。

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use unicode_width::UnicodeWidthStr;

use crate::app::App;
use crate::app::prompt_config_modal::PromptConfigFocus;
use crate::kernel::agent::prompt::DEFAULT_BASE_SYSTEM_PROMPT;
use crate::kernel::config_store::{PromptConfig, load_prompt_config};
use crate::ui::rows::ToolLabelStyle;

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn ctrl(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
}

fn render_to_string(app: &mut App, width: u16, height: u16) -> String {
    let backend = TestBackend::new(width, height);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| app.render(f)).unwrap();
    let buf = terminal.backend().buffer();
    let mut out = String::new();
    for y in 0..height {
        let mut x = 0u16;
        while x < width {
            let sym = buf[(x, y)].symbol();
            out.push_str(sym);
            x += (sym.width() as u16).max(1);
        }
        out.push('\n');
    }
    out
}

fn has_cjk(s: &str) -> bool {
    s.chars().any(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c))
}

#[test]
fn prompt_config_modal_edits_path_and_opening_prompt_persists_and_uses_external_editor() {
    let dir = std::env::temp_dir().join(format!(
        "sai-tui-prompt-cfg-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    let _ = std::fs::create_dir_all(&dir);
    let models_path = dir.join("models.json");
    std::fs::write(dir.join("AGENTS.md"), "# 团队规范\n优先使用中文回答").unwrap();

    let mut app = App::new(None, dir.to_string_lossy().into_owned(), None, false, false);
    app.tool_labels = ToolLabelStyle::Zh;
    app.instruction_file = None;
    app.open_prompt_config_modal_with_path(Some(models_path.clone()));
    assert!(app.prompt_config_modal.is_some());
    assert!(app.prompt_viewer.is_none());

    // 1. 输入指令文件路径并验证实时磁盘解析命中
    for ch in "AGENTS.md".chars() {
        app.handle_key(key(KeyCode::Char(ch)));
    }
    {
        let m = app.prompt_config_modal.as_ref().unwrap();
        assert_eq!(m.focused, PromptConfigFocus::InstructionFile);
        let preview = m.inspect_instruction_file();
        assert!(preview.exists);
        assert!(preview.char_count > 0);
    }

    // 2. Tab 切到多行开头提示词，清空后输入两行自定义提示词
    app.handle_key(key(KeyCode::Tab));
    assert_eq!(
        app.prompt_config_modal.as_ref().unwrap().focused,
        PromptConfigFocus::BasePrompt
    );
    app.handle_key(ctrl('u'));
    for ch in "第一行自定义提示词".chars() {
        app.handle_key(key(KeyCode::Char(ch)));
    }
    app.handle_key(key(KeyCode::Enter));
    for ch in "第二行准则".chars() {
        app.handle_key(key(KeyCode::Char(ch)));
    }

    // 3. Ctrl+S 持久化落盘至 models.json
    app.handle_key(ctrl('s'));
    let loaded = load_prompt_config(Some(&models_path));
    assert_eq!(
        loaded,
        PromptConfig {
            instruction_file: Some("AGENTS.md".into()),
            base_prompt: Some("第一行自定义提示词\n第二行准则".into()),
        }
    );

    // 4. 中文模式渲染校验
    let screen = render_to_string(&mut app, 96, 28);
    assert!(
        screen.contains("内置提示词配置 (/prompt-config)"),
        "rendered screen:\n{screen}"
    );
    assert!(screen.contains("AGENTS.md"), "rendered screen:\n{screen}");
    assert!(
        screen.contains("第一行自定义提示词"),
        "rendered screen:\n{screen}"
    );

    // 5. Ctrl+R 恢复默认开头提示词 + Ctrl+S 保存后 basePrompt 回归 None
    app.handle_key(ctrl('r'));
    assert_eq!(
        app.prompt_config_modal.as_ref().unwrap().base_prompt.text(),
        DEFAULT_BASE_SYSTEM_PROMPT
    );
    app.handle_key(ctrl('s'));
    let after_reset = load_prompt_config(Some(&models_path));
    assert_eq!(after_reset.base_prompt, None);
    assert_eq!(after_reset.instruction_file.as_deref(), Some("AGENTS.md"));

    // 6. Ctrl+G 联动外部编辑器并回写至多行提示词草稿
    app.handle_key(ctrl('g'));
    assert!(app.external_editor_pending);
    app.external_editor_pending = false;
    assert_eq!(
        app.prepare_external_editor_buffer(),
        DEFAULT_BASE_SYSTEM_PROMPT
    );
    app.apply_external_editor_result(Ok("来自外部编辑器的开头提示词".into()));
    assert_eq!(
        app.prompt_config_modal.as_ref().unwrap().base_prompt.text(),
        "来自外部编辑器的开头提示词"
    );

    app.handle_key(key(KeyCode::Esc));
    assert!(app.prompt_config_modal.is_none());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn prompt_config_command_isolated_from_system_prompt_and_english_has_zero_cjk() {
    let mut app = App::new(None, ".".into(), None, false, false);
    app.tool_labels = ToolLabelStyle::Semantic;

    // 1. `/prompt-config` 与 `/prompt` 均打开配置弹窗，不触发 `/system-prompt`
    app.submit_text("/prompt-config".into());
    assert!(app.prompt_config_modal.is_some());
    assert!(app.prompt_viewer.is_none());

    let en_screen = render_to_string(&mut app, 100, 28);
    assert!(
        !has_cjk(&en_screen),
        "English /prompt-config modal leaked CJK:\n{en_screen}"
    );
    assert!(en_screen.contains("Built-in Prompt Config (/prompt-config)"));

    let narrow = render_to_string(&mut app, 46, 16);
    assert!(!narrow.is_empty());

    app.handle_key(key(KeyCode::Esc));
    assert!(app.prompt_config_modal.is_none());

    app.submit_text("/prompt".into());
    assert!(app.prompt_config_modal.is_some());
    app.handle_key(key(KeyCode::Esc));

    // 2. `/system-prompt` 保持只读阅读器独立运行
    app.submit_text("/system-prompt".into());
    assert!(app.prompt_viewer.is_some());
    assert!(app.prompt_config_modal.is_none());
}
