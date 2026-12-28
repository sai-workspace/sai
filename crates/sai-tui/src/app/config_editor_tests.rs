//! 【配置面板】【交互回归】在独立配置目录验证 Jev 和 Web 的按键、粘贴与鼠标热区。

use super::jev_config_ui::JevSettingField as Jev;
use super::web_config_ui::WebSettingField as Web;
use super::{App, knowledge_manager::KnowledgeTab};
use crate::kernel::config_store::read_models_file;
use crate::ui::overlay_hits::KnowledgeManagerAction;
use crossterm::event::{
    KeyCode::*, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::{Terminal, backend::TestBackend};
use std::path::PathBuf;

struct Panel {
    app: App,
    file: PathBuf,
}

impl Panel {
    /// 【配置面板】【创建环境】按 tab 打开临时配置并定位到 path 字段，返回测试实例。
    fn new(tab: KnowledgeTab, path: &str) -> Self {
        let root = std::env::temp_dir().join(format!("sai-panel-{:016x}", rand::random::<u64>()));
        std::fs::create_dir(&root).unwrap();
        let file = root.join("models.json");
        std::fs::write(&file, "{}").unwrap();
        let mut app = App::new(None, root.to_string_lossy().into_owned(), None, true, false);
        app.primary_host.is_builtin = true;
        app.primary_host.builtin_launch.models_path = Some(file.clone());
        app.primary_host.builtin_launch.memories_dir = Some(root.join("memories"));
        app.connecting = false;
        app.editor.set_text("chat draft");
        app.open_knowledge_manager(tab, None);
        assert!(
            app.knowledge_manager
                .as_mut()
                .unwrap()
                .focus_item_by_name(path)
        );
        Self { app, file }
    }

    /// 【配置面板】【读取密钥】通过共享配置组读取 tab 对应字段，返回合成测试值。
    fn saved_key(&self, tab: KnowledgeTab) -> String {
        let config = read_models_file(&self.file).unwrap();
        match tab {
            KnowledgeTab::Jev => config.jev.unwrap().api_key.unwrap(),
            KnowledgeTab::Web => config.web.unwrap().providers["keenable"]
                .api_key
                .clone()
                .unwrap(),
            _ => unreachable!(),
        }
    }

    /// 【配置面板】【模拟按键】依次投递 keys，不返回结果。
    fn keys(&mut self, keys: &[crossterm::event::KeyCode]) {
        for &key in keys {
            self.app.handle_key(KeyEvent::new(key, KeyModifiers::NONE));
        }
    }

    /// 【配置面板】【渲染终端】按 width 和 height 绘制一帧，返回可见文字。
    fn screen(&mut self, width: u16, height: u16) -> String {
        let mut term = Terminal::new(TestBackend::new(width, height)).unwrap();
        term.draw(|frame| self.app.render(frame)).unwrap();
        term.backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect()
    }

    /// 【配置面板】【点击热区】点击已绘制的 action，缺失时测试失败，无返回值。
    fn click(&mut self, action: KnowledgeManagerAction) {
        let (rect, _) = self
            .app
            .last_hits
            .overlay
            .knowledge_manager
            .actions
            .iter()
            .find(|(_, a)| *a == action)
            .unwrap();
        let event = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: rect.x,
            row: rect.y,
            modifiers: KeyModifiers::NONE,
        };
        self.app.handle_knowledge_manager_mouse(event);
    }
}
impl Drop for Panel {
    /// 【配置面板】【释放环境】清理本实例的测试目录，无参数和返回值。
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(self.file.parent().unwrap());
    }
}

/// 【配置面板】【密钥输入】两页粘贴都不外泄，首次替换和取消不污染聊天草稿，无参数和返回值。
#[test]
fn secrets_are_masked_while_editing_and_pastes_stay_in_the_field() {
    for (tab, path) in [
        (KnowledgeTab::Jev, Jev::ApiKey.json_path()),
        (KnowledgeTab::Web, Web::KeenableApiKey.json_path()),
    ] {
        let mut panel = Panel::new(tab, path);
        panel.keys(&[Enter]);
        panel.app.handle_paste("synthetic_sample_one\r\n".into());
        let frame = panel.screen(120, 24);
        assert!(!frame.contains("synthetic_sample"));
        panel.keys(&[Enter]);
        assert!(panel.saved_key(tab) == "synthetic_sample_one");
        panel.keys(&[Enter]);
        assert!(!panel.screen(120, 24).contains("synthetic_sample"));
        panel.app.handle_paste("second_test_value".into());
        panel.keys(&[Esc]);
        assert!(panel.saved_key(tab) == "synthetic_sample_one");
        panel.keys(&[Enter]);
        panel.app.handle_paste("second_test_value".into());
        panel.keys(&[Enter]);
        let saved = panel.saved_key(tab);
        assert_eq!(saved, "second_test_value");
        assert_eq!(panel.app.editor.text(), "chat draft");
    }
}

/// 【配置面板】【窄屏导航】验证页签可见，切换供应商确认前不写盘，无参数和返回值。
#[test]
fn narrow_web_chooses_then_confirms_provider() {
    let mut panel = Panel::new(KnowledgeTab::Web, Web::SearchProvider.json_path());
    panel.screen(48, 12);
    assert!(
        panel
            .app
            .last_hits
            .overlay
            .knowledge_manager
            .actions
            .iter()
            .any(|(_, a)| *a == KnowledgeManagerAction::SelectTab(KnowledgeTab::Web))
    );
    panel.keys(&[Enter, Down]);
    assert!(panel.screen(48, 12).contains("keenable"));
    panel.keys(&[Esc]);
    assert!(read_models_file(&panel.file).unwrap().web.is_none());
    panel.keys(&[Enter, Down, Enter]);
    assert_eq!(
        read_models_file(&panel.file)
            .unwrap()
            .web
            .unwrap()
            .search_provider,
        "keenable"
    );
}

/// 【配置面板】【编辑焦点】验证顶部点击不会丢失草稿或切换字段，无参数和返回值。
#[test]
fn mouse_cannot_retarget_a_live_web_draft() {
    let mut panel = Panel::new(KnowledgeTab::Web, Web::KeenableAppTitle.json_path());
    panel.screen(132, 26);
    panel.keys(&[Enter, Char('a')]);
    panel.click(KnowledgeManagerAction::SelectTab(KnowledgeTab::Jev));
    assert_eq!(
        panel.app.knowledge_manager.as_ref().unwrap().tab,
        KnowledgeTab::Web
    );
    panel.keys(&[Char('b'), Enter]);
    assert_eq!(
        read_models_file(&panel.file)
            .unwrap()
            .web
            .unwrap()
            .providers["keenable"]
            .extra["appTitle"],
        "ab"
    );
}

/// 【配置面板】【审核策略】验证粘贴换行、换行键与保存键互不混淆，无参数和返回值。
#[test]
fn multiline_paste_and_save_use_real_newlines() {
    let mut panel = Panel::new(KnowledgeTab::Jev, Jev::AuditPolicy.json_path());
    panel.keys(&[Enter]);
    panel.app.handle_paste("第一行\r\nsecond".into());
    panel.keys(&[Enter, Char('3')]);
    assert!(panel.screen(42, 10).contains("Ctrl+S"));
    assert!(read_models_file(&panel.file).unwrap().jev.is_none());
    panel
        .app
        .handle_key(KeyEvent::new(Char('s'), KeyModifiers::CONTROL));
    assert_eq!(
        read_models_file(&panel.file)
            .unwrap()
            .jev
            .unwrap()
            .audit
            .policy
            .as_deref(),
        Some("第一行\nsecond\n3")
    );
}

/// 【配置面板】【鼠标保存】验证候选点击、按钮提交、取消和热区边界，无参数和返回值。
#[test]
fn mouse_selection_and_save_match_keyboard_and_cancel_preserves_config() {
    use super::config_editor::Action;
    use KnowledgeManagerAction::Config;
    let mut panel = Panel::new(KnowledgeTab::Web, Web::SearchProvider.json_path());
    panel.screen(48, 13);
    panel.click(Config(Action::Activate));
    panel.screen(48, 13);
    panel.click(Config(Action::Pick(1)));
    assert!(read_models_file(&panel.file).unwrap().web.is_none());
    panel.click(Config(Action::Save));
    assert_eq!(
        read_models_file(&panel.file)
            .unwrap()
            .web
            .unwrap()
            .search_provider,
        "keenable"
    );
    panel.keys(&[Enter, Up]);
    panel.screen(32, 8);
    panel.click(Config(Action::Cancel));
    assert_eq!(
        read_models_file(&panel.file)
            .unwrap()
            .web
            .unwrap()
            .search_provider,
        "keenable"
    );
    for width in [16, 32, 40, 48, 72, 87, 88, 120] {
        panel.screen(width, 10);
        for (rect, _) in &panel.app.last_hits.overlay.knowledge_manager.actions {
            assert!(rect.right() <= width && rect.bottom() <= 10);
        }
    }
}

/// 【配置面板】【编辑与列表】文本项忽略步进，窄屏预览和编辑完成后仍能看到所选字段，无参数和返回值。
#[test]
fn narrow_list_keeps_selection_and_text_arrows_do_not_write() {
    let mut panel = Panel::new(KnowledgeTab::Web, Web::KeenableAppTitle.json_path());
    panel.app.tool_labels = crate::i18n::UiLang::Semantic;
    panel.screen(46, 10);
    panel.keys(&[Left, Right, Char('?')]);
    assert!(
        panel
            .app
            .knowledge_manager
            .as_ref()
            .unwrap()
            .narrow_preview_open
    );
    assert!(panel.screen(46, 10).contains("appTitle"));
    assert!(read_models_file(&panel.file).unwrap().web.is_none());
    panel.keys(&[Esc, Enter]);
    panel.app.handle_paste("中文Title".into());
    panel.keys(&[Home, Right, Char('A'), Enter]);
    assert_eq!(
        read_models_file(&panel.file)
            .unwrap()
            .web
            .unwrap()
            .providers["keenable"]
            .extra["appTitle"],
        "中A文Title"
    );
    panel.screen(46, 10);
    let selected = panel.app.knowledge_manager.as_ref().unwrap().selected;
    assert!(
        panel
            .app
            .last_hits
            .overlay
            .knowledge_manager
            .list_items
            .iter()
            .any(|(_, i)| *i == selected)
    );
}

/// 【配置面板】【数值校验】首次输入替换已有数值，校验失败可继续修改，成功后才写盘，无参数和返回值。
#[test]
fn invalid_numeric_draft_is_kept_until_corrected() {
    let mut panel = Panel::new(KnowledgeTab::Jev, Jev::RoutingMaxTools.json_path());
    panel.keys(&[Enter, Char('9'), Char('9'), Enter]);
    let draft = panel
        .app
        .knowledge_manager
        .as_ref()
        .unwrap()
        .config_draft()
        .unwrap();
    assert_eq!(draft.input.text(), "99");
    assert!(read_models_file(&panel.file).unwrap().jev.is_none());
    panel.keys(&[Backspace, Enter]);
    assert_eq!(
        read_models_file(&panel.file)
            .unwrap()
            .jev
            .unwrap()
            .routing
            .max_tools,
        9
    );
}
