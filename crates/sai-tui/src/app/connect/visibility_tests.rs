//! 【供应商接入】【显隐回归】使用独立配置、终端按键和实际鼠标热区验证列表与模型配置互相隔离。

use std::fs;
use std::path::{Path, PathBuf};

use crossterm::event::{KeyCode, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Rect;

use super::test_support::{draw, key};
use super::*;
use crate::acp::{ConfigChoice, ConfigOption};
use crate::kernel::config_store::read_models_file;
use crate::kernel::discovery::CatalogProviderEntry;
use crate::ui::OverlayFooterAction as Action;

const CONFIG: &str = r#"{"defaultProvider":"Relay","defaultModel":"only","providers":{
    "Relay":{"apiKey":"test-only","models":[{"id":"only"}]}
}}"#;

/// 【供应商接入】【临时配置】按 config 创建隔离的模型文件，返回临时目录。
fn fixture(config: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("sai-visibility-{:x}", rand::random::<u64>()));
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("models.json"), config).unwrap();
    dir
}

/// 【供应商接入】【打开向导】使用 dir 下的配置创建独立终端，返回已执行 `/connect` 的应用。
fn open(dir: &Path) -> App {
    let mut app = App::new(None, dir.to_string_lossy().into_owned(), None, true, true);
    app.primary_host.builtin_launch.models_path = Some(dir.join("models.json"));
    app.tool_labels = UiLang::Zh;
    app.submit_text("/connect".into());
    app
}

/// 【供应商接入】【点击区域】向 app 的 rect 中心发送一次左键点击，无返回值。
fn click(app: &mut App, rect: Rect) {
    assert!(app.handle_connect_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: rect.x + rect.width / 2,
        row: rect.y,
        modifiers: KeyModifiers::NONE,
    }));
}

/// 【供应商接入】【点击提示】按 app 最近绘制的动作 action 查找热区并点击，无返回值。
fn press(app: &mut App, action: Action) {
    let hits = &app.last_hits.overlay.connect_modal;
    let rect = hits
        .footer_actions
        .iter()
        .find(|(_, a)| *a == action)
        .unwrap_or_else(|| panic!("缺少 {action:?} 操作，当前为 {:?}", hits.footer_actions))
        .0;
    assert!(rect.right() < hits.popup.right() && rect.y == hits.popup.bottom() - 1);
    click(app, rect);
}

/// 【供应商接入】【获取列表】从 app 中返回首屏或隐藏列表的分组行。
fn rows(app: &App) -> &[ConnectRow] {
    let ConnectStep::ChoosePreset { rows, .. } = &app.connect_modal.as_ref().unwrap().step else {
        panic!()
    };
    rows
}

/// 【供应商接入】【可见来源】返回 app 的所有可见供应商 ID，不包含标题和功能入口。
fn providers(app: &App) -> Vec<&str> {
    rows(app)
        .iter()
        .filter_map(|r| match r {
            ConnectRow::Provider(p) => Some(p.provider_id.as_str()),
            _ => None,
        })
        .collect()
}

/// 【供应商接入】【重启与模型】无参数，验证隐藏只持久化 ID，重启仍可恢复且不会更改模型和密钥，无返回值。
#[test]
fn hidden_provider_survives_restart_without_changing_models() {
    let dir = fixture(CONFIG);
    let mut app = open(&dir);
    // 1. 【供应商接入】【配置隔离】隐藏唯一的已配置项，空标题也应消失
    key(&mut app, KeyCode::Char('H'));
    assert!(!providers(&app).contains(&"Relay"));
    assert!(
        !rows(&app)
            .iter()
            .any(|r| matches!(r, ConnectRow::Section(ConnectSection::Configured)))
    );
    let prefs = dir.join("models.json.hidden-providers.json");
    assert_eq!(
        serde_json::from_slice::<Vec<String>>(&fs::read(&prefs).unwrap()).unwrap(),
        ["relay"]
    );
    key(&mut app, KeyCode::Esc);
    app.config_options.push(ConfigOption {
        id: "model".into(),
        name: "Model".into(),
        category: "model".into(),
        current_value: "Relay/only".into(),
        options: vec![ConfigChoice {
            value: "Relay/only".into(),
            name: "Only".into(),
            description: String::new(),
        }],
    });
    app.submit_text("/model".into());
    assert_eq!(app.picker.unwrap().items[0].id, "Relay/only");
    // 2. 【供应商接入】【恢复单项】新终端从隐藏名单恢复后能重新编辑原配置
    let mut reopened = open(&dir);
    assert!(!providers(&reopened).contains(&"Relay"));
    key(&mut reopened, KeyCode::Char('v'));
    assert!(matches!(rows(&reopened), [ConnectRow::Hidden(id)] if id == "relay"));
    key(&mut reopened, KeyCode::Enter);
    assert_eq!(providers(&reopened)[0], "Relay");
    key(&mut reopened, KeyCode::Enter);
    assert!(
        matches!(&reopened.connect_modal.unwrap().step, ConnectStep::EditForm(f) if f.is_existing && f.api_key == "test-only")
    );
    assert_eq!(fs::read_to_string(dir.join("models.json")).unwrap(), CONFIG);
    assert!(open(&dir).connect_modal.unwrap().hidden.is_empty());
    fs::remove_dir_all(dir).unwrap();
}

/// 【供应商接入】【异步探测】无参数，验证本机服务重现、隐藏后离线和远端目录替换均沿用隐藏名单，无返回值。
#[test]
fn local_and_catalog_updates_respect_hidden_ids_and_focus() {
    let dir = fixture(CONFIG);
    let mut app = open(&dir);
    let local = |id: &str| DetectedLocalService {
        id: id.into(),
        label: id.into(),
        base_url: "http://localhost/v1".into(),
        protocol: ProtocolChoice::Auto,
        model_count: 1,
    };
    let entry = |id: &str| CatalogProviderEntry {
        id: id.into(),
        name: id.into(),
        base_url: format!("https://{id}.invalid"),
        protocol: ProtocolChoice::Auto,
        env_var: None,
        model_count: 1,
    };
    // 1. 【供应商接入】【筛选按键】输入 h、v、d 时不能误触快捷键，完成搜索后才执行隐藏
    app.handle_connect_event(ConnectEvent::LocalDetected {
        services: vec![local("hvd-local")],
    });
    for ch in "/hvd".chars() {
        key(&mut app, KeyCode::Char(ch));
    }
    assert!(app.connect_modal.as_ref().unwrap().hidden.is_empty());
    key(&mut app, KeyCode::Enter);
    key(&mut app, KeyCode::Char('h'));
    app.handle_connect_event(ConnectEvent::LocalDetected {
        services: vec![local("HVD-LOCAL")],
    });
    assert!(
        app.connect_modal
            .as_ref()
            .unwrap()
            .filtered_preset_row_indices()
            .is_empty()
    );
    assert!(
        !rows(&app)
            .iter()
            .any(|r| matches!(r, ConnectRow::Section(ConnectSection::Local)))
    );
    key(&mut app, KeyCode::Esc);
    key(&mut app, KeyCode::Down);
    key(&mut app, KeyCode::Char('h'));
    assert!(!providers(&app).contains(&"openai"));
    // 2. 【供应商接入】【完整目录】按 ID 排除已配置、常用和本机来源，异步重排后保持原选择
    app.handle_connect_event(ConnectEvent::CatalogLoaded {
        entries: vec![
            entry("Relay"),
            entry("OpenAI"),
            entry("hvd-local"),
            entry("hvd-alpha"),
            entry("hvd-beta"),
        ],
    });
    app.open_connect_catalog_overlay();
    for ch in "hvd".chars() {
        key(&mut app, KeyCode::Char(ch));
    }
    key(&mut app, KeyCode::F(2));
    app.handle_connect_event(ConnectEvent::CatalogLoaded {
        entries: vec![
            entry("hvd-0"),
            entry("HVD-ALPHA"),
            entry("hvd-beta"),
            entry("HVD-LOCAL"),
            entry("openai"),
            entry("relay"),
        ],
    });
    let ConnectStep::CatalogOverlay(overlay) = &app.connect_modal.as_ref().unwrap().step else {
        panic!()
    };
    assert_eq!(overlay.query, "hvd");
    assert_eq!(overlay.entries.len(), 2);
    assert_eq!(
        overlay.pick_at(overlay.selected).unwrap().provider_id,
        "hvd-beta"
    );
    // 3. 【供应商接入】【离线恢复】关闭目录后，停止运行的服务仍可按 ID 恢复
    for code in [KeyCode::Esc, KeyCode::Esc, KeyCode::Char('V')] {
        key(&mut app, code);
    }
    app.handle_connect_event(ConnectEvent::LocalDetected { services: vec![] });
    app.handle_paste("hvd-local".into());
    key(&mut app, KeyCode::Enter);
    key(&mut app, KeyCode::Enter);
    let hidden = &app.connect_modal.as_ref().unwrap().hidden;
    assert!(
        !hidden.contains("hvd-local") && hidden.contains("openai") && hidden.contains("hvd-alpha")
    );
    for _ in 0..2 {
        key(&mut app, KeyCode::Esc);
    }
    app.handle_connect_event(ConnectEvent::LocalDetected {
        services: vec![local("hvd-local")],
    });
    assert!(providers(&app).contains(&"hvd-local"));
    assert!(!providers(&app).contains(&"openai"));
    fs::remove_dir_all(dir).unwrap();
}

/// 【供应商接入】【多终端偏好】无参数，验证独立窗口修改合并、损坏的隐藏名单不会覆盖，无返回值。
#[test]
fn visibility_updates_merge_and_preserve_corrupted_settings() {
    let dir = fixture(CONFIG);
    let (mut first, mut second) = (open(&dir), open(&dir));
    key(&mut first, KeyCode::Char('h'));
    key(&mut second, KeyCode::Down);
    key(&mut second, KeyCode::Char('h'));
    assert_eq!(second.connect_modal.as_ref().unwrap().hidden.len(), 2);
    key(&mut first, KeyCode::Char('v'));
    key(&mut first, KeyCode::Enter);
    assert_eq!(
        open(&dir).connect_modal.unwrap().hidden,
        BTreeSet::from(["openai".into()])
    );
    let prefs = dir.join("models.json.hidden-providers.json");
    fs::write(&prefs, "[").unwrap();
    let mut app = open(&dir);
    key(&mut app, KeyCode::Char('h'));
    assert!(providers(&app).contains(&"Relay"));
    assert_eq!(fs::read_to_string(prefs).unwrap(), "[");
    assert_eq!(fs::read_to_string(dir.join("models.json")).unwrap(), CONFIG);
    fs::remove_dir_all(dir).unwrap();
}

/// 【供应商接入】【旧帧点击】无参数，验证进入确认后旧选择按钮和组合键不能确认删除，无返回值。
#[test]
fn delete_requires_a_fresh_confirmation() {
    let dir = fixture(CONFIG);
    let mut app = open(&dir);
    draw(&mut app, 96, 22);
    let old_select = app
        .last_hits
        .overlay
        .connect_modal
        .footer_actions
        .iter()
        .find(|(_, action)| *action == Action::Confirm)
        .unwrap()
        .0;
    key(&mut app, KeyCode::Char('d'));
    app.handle_connect_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: old_select.x,
        row: old_select.y,
        modifiers: KeyModifiers::NONE,
    });
    app.handle_key(crossterm::event::KeyEvent::new(
        KeyCode::Char('y'),
        KeyModifiers::CONTROL,
    ));
    let confirm = draw(&mut app, 96, 22);
    assert!(
        confirm.contains("确认删除") && confirm.contains("Relay"),
        "{confirm}"
    );
    assert_eq!(fs::read_to_string(dir.join("models.json")).unwrap(), CONFIG);
    key(&mut app, KeyCode::Esc);
    assert!(providers(&app).contains(&"Relay"));
    fs::remove_dir_all(dir).unwrap();
}

/// 【供应商接入】【删除确认】无参数，检查中英文窄屏热区、鼠标恢复、取消及明确确认后的配置变化，无返回值。
#[test]
fn visibility_and_delete_actions_fit_narrow_terminals() {
    for lang in [UiLang::Zh, UiLang::Semantic] {
        let dir = fixture(CONFIG);
        let mut app = open(&dir);
        app.tool_labels = lang;
        app.open_connect_modal("");
        // 1. 【供应商接入】【操作可见】从常规宽度缩到 24 列后，关键操作仍可直接点击
        for width in (24..=80).rev() {
            let text = draw(&mut app, width, 9);
            let hits = &app.last_hits.overlay.connect_modal;
            for action in [
                Action::DeleteProvider,
                Action::HideProvider,
                Action::HiddenProviders,
            ] {
                assert!(
                    hits.footer_actions.iter().any(|(_, a)| *a == action),
                    "{action:?}\n{text}"
                );
            }
        }
        press(&mut app, Action::HideProvider);
        assert!(!providers(&app).contains(&"Relay"));
        draw(&mut app, 24, 9);
        press(&mut app, Action::HiddenProviders);
        let hidden = draw(&mut app, 24, 9);
        assert!(
            hidden.contains("relay") && !hidden.contains("test-only"),
            "{hidden}"
        );
        press(&mut app, Action::Confirm);
        let saved = draw(&mut app, 24, 9);
        assert!(saved.contains("Relay"), "{saved}");
        // 2. 【供应商接入】【锁定目标】粘贴、滚轮和普通列表点击不能影响确认，取消不写文件
        press(&mut app, Action::DeleteProvider);
        let confirm = draw(&mut app, 24, 9);
        assert!(
            confirm.contains("Relay") && !confirm.contains("test-only"),
            "{confirm}"
        );
        let hits = &app.last_hits.overlay.connect_modal;
        assert!(hits.list_items.is_empty());
        let popup = hits.popup;
        app.handle_connect_mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: popup.x + 2,
            row: popup.y + 1,
            modifiers: KeyModifiers::NONE,
        });
        app.handle_paste("other".into());
        assert!(!app.scroll_connect_modal(false));
        key(&mut app, KeyCode::Char('h'));
        assert_eq!(draw(&mut app, 24, 9), confirm);
        press(&mut app, Action::Close);
        assert_eq!(fs::read_to_string(dir.join("models.json")).unwrap(), CONFIG);
        // 3. 【供应商接入】【确认移除】确认后同步清除默认模型，保持隐藏名单独立
        draw(&mut app, 24, 9);
        press(&mut app, Action::DeleteProvider);
        draw(&mut app, 24, 9);
        press(&mut app, Action::Confirm);
        let config = read_models_file(&dir.join("models.json")).unwrap();
        assert!(
            config.providers.is_empty()
                && config.default_provider.is_none()
                && config.default_model.is_none()
        );
        assert!(app.connect_modal.as_ref().unwrap().hidden.is_empty());
        app.open_connect_catalog_overlay();
        draw(&mut app, 24, 9);
        press(&mut app, Action::HideProvider);
        assert_eq!(app.connect_modal.as_ref().unwrap().hidden.len(), 1);
        fs::remove_dir_all(dir).unwrap();
    }
}
