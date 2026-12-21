use super::*;

#[test]
fn transparent_background_clears_code_block_background_for_any_theme() {
    let transparent_lavender = build_preset_palette(ThemePreset::MiyuLavender, false);
    assert_eq!(transparent_lavender.background, Color::Reset);
    assert_eq!(transparent_lavender.surface, Color::Reset);
    assert_eq!(transparent_lavender.panel_bg, Color::Reset);
    assert_eq!(transparent_lavender.md_code_bg, Color::Reset);

    let opaque_lavender = build_preset_palette(ThemePreset::MiyuLavender, true);
    assert_ne!(opaque_lavender.background, Color::Reset);
    assert_ne!(opaque_lavender.surface, Color::Reset);
    assert_ne!(opaque_lavender.panel_bg, Color::Reset);
    assert_ne!(opaque_lavender.md_code_bg, Color::Reset);
}

#[test]
fn miyu_paper_and_expanded_builtin_presets_parse_with_distinct_palettes() {
    assert_eq!(
        ThemePreset::parse("miyu-paper"),
        Some(ThemePreset::MiyuPaper)
    );
    assert_eq!(ThemePreset::parse("paper"), Some(ThemePreset::MiyuPaper));
    assert_eq!(
        ThemePreset::parse("warm-light"),
        Some(ThemePreset::MiyuPaper)
    );
    assert_eq!(
        ThemePreset::parse("mocha"),
        Some(ThemePreset::CatppuccinMocha)
    );
    assert_eq!(ThemePreset::parse("rose"), Some(ThemePreset::RosePine));
    assert_eq!(
        ThemePreset::parse("kanagawa"),
        Some(ThemePreset::KanagawaWave)
    );
    assert_eq!(ThemePreset::parse("nord"), Some(ThemePreset::Nord));
    assert_eq!(
        ThemePreset::parse("everforest"),
        Some(ThemePreset::EverforestDark)
    );
    assert_eq!(
        ThemePreset::parse("gruvbox"),
        Some(ThemePreset::GruvboxDark)
    );
    assert_eq!(ThemePreset::parse("dracula"), Some(ThemePreset::Dracula));
    assert_eq!(
        ThemePreset::parse("latte"),
        Some(ThemePreset::CatppuccinLatte)
    );
    assert_eq!(ThemePreset::ALL.len(), 13);
    assert_eq!(ThemePreset::parse("terminal"), None);
    assert_eq!(ThemePreset::parse("transparent"), None);

    let paper = build_preset_palette(ThemePreset::MiyuPaper, true);
    assert_eq!(paper.background, Color::Rgb(0xf6, 0xf2, 0xea));
    assert_eq!(paper.text, Color::Rgb(0x2b, 0x27, 0x23));
    assert_ne!(
        paper.background,
        build_preset_palette(ThemePreset::MiyuDay, true).background
    );
    assert_ne!(
        build_preset_palette(ThemePreset::CatppuccinMocha, true).background,
        build_preset_palette(ThemePreset::RosePine, true).background
    );
}

#[test]
fn custom_theme_supports_seed_derivation_partial_override_and_export() {
    let dir = std::env::temp_dir().join(format!("agy_tui_themes_test_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    // 1. 种子派生 + 局部颜色覆写（含 #RGB 短写与 kebab-case 字段名）
    let ocean_json = r##"{
        "name": "Deep Ocean",
        "base": "catppuccin-mocha",
        "seed": "#38bdf8",
        "colors": {
            "background": "#0f172a",
            "accent": "#0ef",
            "code-keyword": "#f472b6"
        }
    }"##;
    std::fs::write(dir.join("ocean.json"), ocean_json).unwrap();

    // 2. 损坏的 JSON 文件应被静默跳过，不影响正常主题加载
    std::fs::write(dir.join("broken.json"), "{ not valid json").unwrap();

    let loaded = load_custom_themes_from_dir(&dir);
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0].id, "ocean");
    assert_eq!(loaded[0].label, "Deep Ocean");
    assert_eq!(loaded[0].palette.background, Color::Rgb(0x0f, 0x17, 0x2a));
    assert_eq!(loaded[0].palette.accent, Color::Rgb(0x00, 0xee, 0xff));
    assert_eq!(loaded[0].palette.code_keyword, Color::Rgb(0xf4, 0x72, 0xb6));

    // 3. 导出模板后再重新加载，应完整还原所有颜色槽
    let exported = export_theme_template(
        &dir,
        "My Exported",
        "rose-pine",
        &ThemePreset::RosePine.base_palette(),
    )
    .unwrap();
    assert!(exported.ends_with("my-exported.json"));
    let reloaded = load_custom_themes_from_dir(&dir);
    assert_eq!(reloaded.len(), 2);
    let exp = reloaded.iter().find(|t| t.id == "my-exported").unwrap();
    let exported_raw = std::fs::read_to_string(&exported).unwrap();
    assert!(
        !exported_raw.contains("transparent"),
        "transparency must stay an independent option instead of a theme field"
    );
    assert_eq!(
        exp.palette.background,
        ThemePreset::RosePine.base_palette().background
    );
    assert_eq!(
        exp.palette.accent,
        ThemePreset::RosePine.base_palette().accent
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn theme_picker_exposes_transparent_background_as_extra_toggle_option() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use unicode_width::UnicodeWidthStr;

    init(ThemePreset::MiyuLavender, true);
    let orig_id = current_theme_id();
    let mut app = crate::app::App::new(None, "/tmp/agy-tui".into(), None, true, true);
    app.editor.set_text("/theme");
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    {
        let picker = app.picker.as_ref().expect("theme picker should open");
        let last = picker.items.last().expect("picker should have items");
        assert_eq!(last.id, TRANSPARENT_BG_OPTION_ID);
        assert!(picker.items.iter().all(|item| {
            item.id != "terminal" && item.id != "transparent" && item.id != "native"
        }));
    }

    let mut term = Terminal::new(TestBackend::new(100, 32)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let buf = term.backend().buffer();
    let mut rendered = String::new();
    for y in 0..32u16 {
        let mut x = 0u16;
        while x < 100 {
            let sym = buf[(x, y)].symbol();
            rendered.push_str(sym);
            x += u16::try_from(sym.width()).unwrap_or(1).max(1);
        }
        rendered.push('\n');
    }
    assert!(
        rendered.contains("透明背景（跟随终端）"),
        "transparent option missing from theme picker:\n{rendered}"
    );

    // 1. 上移到末尾透明选项时实时预览透明背景但不改变当前主题
    app.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
    assert_eq!(
        app.picker
            .as_ref()
            .unwrap()
            .selected_item()
            .map(|item| item.id.as_str()),
        Some(TRANSPARENT_BG_OPTION_ID)
    );
    assert!(!paint_bg());
    assert_eq!(current_theme_id(), orig_id);

    // 2. Enter 确认开启透明背景，选择器关闭且主题保持独立
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(app.picker.is_none());
    assert!(!paint_bg());
    assert_eq!(current_theme_id(), orig_id);

    // 3. 再次打开并选择该额外选项可切回不透明背景
    app.editor.set_text("/theme");
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    app.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
    assert!(paint_bg());
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(paint_bg());
    assert_eq!(current_theme_id(), orig_id);
}

#[test]
fn theme_picker_previews_live_renders_swatches_and_restores_on_esc() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use unicode_width::UnicodeWidthStr;

    init(ThemePreset::MiyuLavender, true);
    let orig_id = current_theme_id();
    let orig_rev = revision();

    let mut app = crate::app::App::new(None, "/tmp/agy-tui".into(), None, true, true);
    app.editor.set_text("/theme");
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(app.picker.is_some(), "/theme should open picker");

    // 1. 渲染主题选择器，确认内置新主题与色板方块均已绘制
    let mut term = Terminal::new(TestBackend::new(100, 32)).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let buf = term.backend().buffer();
    let mut rendered = String::new();
    for y in 0..32u16 {
        let mut x = 0u16;
        while x < 100 {
            let sym = buf[(x, y)].symbol();
            rendered.push_str(sym);
            x += u16::try_from(sym.width()).unwrap_or(1).max(1);
        }
        rendered.push('\n');
    }
    assert!(
        rendered.contains("Catppuccin Mocha"),
        "missing new theme:\n{rendered}"
    );
    assert!(
        rendered.contains("Rosé Pine"),
        "missing rose pine:\n{rendered}"
    );
    assert!(
        rendered.contains('■'),
        "missing theme swatch blocks:\n{rendered}"
    );

    // 2. 下移光标触发实时预览，主题 ID 与 revision 立即变化
    app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    assert_ne!(current_theme_id(), orig_id);
    assert!(revision() > orig_rev);

    // 3. 按 Esc 取消选择器，应精确还原原主题
    app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(app.picker.is_none());
    assert_eq!(current_theme_id(), orig_id);
}
