//! 【知识与能力管理】【`/jev` 离屏 TUI 配置与持久化回归测试】覆盖：
//! 1. `save_jev_config` 数值边界校验、增量写回 `models.json`（不破坏既有供应商与技能策略）与默认清理；
//! 2. TUI 双模式 `/jev`：无参打开离屏 `Jev` 标签页、带参直执并落盘、内置内核下发 `__reload_jev__` 热同步；
//! 3. 交互式开关翻转、数值步进微调、非法阈值拦截、密钥脱敏展示、多行审核策略编辑、单字段重置与宽窄屏渲染。

use std::path::PathBuf;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use tokio::sync::mpsc;

use crate::acp::AcpCommand;
use crate::kernel::config_store::{read_models_file, save_jev_config};
use crate::kernel::jev::JevConfig;

use super::App;
use super::jev_config_ui::JevSettingField;
use super::knowledge_manager::KnowledgeTab;

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "sai-jev-ui-test-{tag}-{}-{}",
        std::process::id(),
        rand::random::<u32>()
    ));
    let _ = std::fs::create_dir_all(&dir);
    dir
}

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn ctrl_key(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
}

fn screen_text(term: &Terminal<TestBackend>) -> String {
    let buf = term.backend().buffer();
    let area = buf.area;
    let mut out = String::new();
    for y in area.y..area.bottom() {
        let mut x = area.x;
        while x < area.right() {
            let sym = buf[(x, y)].symbol();
            let w = unicode_width::UnicodeWidthStr::width(sym).max(1) as u16;
            out.push_str(sym);
            x = x.saturating_add(w);
        }
        out.push('\n');
    }
    out
}

#[test]
fn save_jev_config_validates_bounds_and_preserves_other_models_json_sections() {
    let root = temp_dir("jev-save");
    let models_path = root.join("models.json");
    std::fs::write(
        &models_path,
        r#"{
  "defaultProvider": "anthropic",
  "defaultModel": "claude-sonnet-4",
  "contextLimits": { "anthropic/claude-sonnet-4": 300000 }
}"#,
    )
    .unwrap();

    // 1. 越界阈值必须拒绝写盘
    let mut invalid = JevConfig::default();
    invalid.audit.minimum_probability = 0.2;
    assert!(save_jev_config(&models_path, &invalid).is_err());

    // 2. 合法配置增量写入并保留原有字段
    let mut cfg = JevConfig {
        endpoint: Some("https://proxy.example.com/v1".into()),
        api_key: Some("sk-secret-token-9876".into()),
        ..JevConfig::default()
    };
    cfg.routing.enabled = true;
    cfg.routing.threshold = 0.65;
    cfg.audit.enabled = true;
    save_jev_config(&models_path, &cfg).unwrap();

    let doc = read_models_file(&models_path).unwrap();
    assert_eq!(doc.default_model.as_deref(), Some("claude-sonnet-4"));
    assert_eq!(
        doc.context_limits.get("anthropic/claude-sonnet-4"),
        Some(&300_000)
    );
    let saved = doc.jev.expect("jev section persisted");
    assert!(saved.routing.enabled);
    assert!((saved.routing.threshold - 0.65).abs() < 1e-6);
    assert!(saved.audit.enabled);

    // 3. 恢复默认配置时自动移除空的 jev 节点
    save_jev_config(&models_path, &JevConfig::default()).unwrap();
    let cleaned = read_models_file(&models_path).unwrap();
    assert!(cleaned.jev.is_none());

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn tui_jev_dual_mode_interactive_editing_masking_validation_and_reload_signal() {
    let root = temp_dir("jev-tui");
    let ws = root.join("ws");
    let mem_dir = root.join("memories");
    let models_path = root.join("models.json");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::write(&models_path, "{}").unwrap();

    let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel();
    let handle = crate::backend::BackendHandle::dummy_for_test(cmd_tx);
    let mut app = App::new(
        Some(handle),
        ws.to_string_lossy().into_owned(),
        None,
        true,
        false,
    );
    app.primary_host.is_builtin = true;
    app.primary_host.builtin_launch.models_path = Some(models_path.clone());
    app.primary_host.builtin_launch.memories_dir = Some(mem_dir);
    app.transcript.session_id = Some("sess-jev-1".into());
    app.connecting = false;

    // 1. 无参 `/jev` 直接打开离屏管理视图的 `Jev` 标签页
    app.submit_text("/jev".into());
    assert_eq!(
        app.knowledge_manager.as_ref().map(|m| m.tab),
        Some(KnowledgeTab::Jev)
    );

    // 2. 聚焦 `jev.routing.enabled` 按 Space 开启路由，验证写盘与内核 `__reload_jev__` 热同步
    app.knowledge_manager
        .as_mut()
        .unwrap()
        .focus_item_by_name(JevSettingField::RoutingEnabled.json_path());
    app.handle_key(key(KeyCode::Char(' ')));
    let after_toggle = read_models_file(&models_path).unwrap().jev.unwrap();
    assert!(after_toggle.routing.enabled);
    let mut saw_reload = false;
    while let Ok(cmd) = cmd_rx.try_recv() {
        if matches!(
            cmd,
            AcpCommand::SetConfigOption { ref config_id, .. } if config_id == "__reload_jev__"
        ) {
            saw_reload = true;
        }
    }
    assert!(
        saw_reload,
        "修改 Jev 配置后应通知内置内核热重载 `__reload_jev__`"
    );

    // 3. 聚焦 `jev.routing.threshold` 按 Right 步进（0.50 -> 0.55）
    app.knowledge_manager
        .as_mut()
        .unwrap()
        .focus_item_by_name(JevSettingField::RoutingThreshold.json_path());
    app.handle_key(key(KeyCode::Right));
    let after_step = read_models_file(&models_path).unwrap().jev.unwrap();
    assert!((after_step.routing.threshold - 0.55).abs() < 1e-6);

    // 4. 编辑 `jev.apiKey` 写入密钥，验证落盘明文但界面预览严格脱敏不泄露原文
    app.knowledge_manager
        .as_mut()
        .unwrap()
        .focus_item_by_name(JevSettingField::ApiKey.json_path());
    app.handle_key(key(KeyCode::Enter));
    assert!(app.knowledge_manager.as_ref().unwrap().jev.editor.is_some());
    for ch in "sk-super-secret-xyz999".chars() {
        app.handle_key(key(KeyCode::Char(ch)));
    }
    app.handle_key(key(KeyCode::Enter));
    assert!(app.knowledge_manager.as_ref().unwrap().jev.editor.is_none());
    let after_key = read_models_file(&models_path).unwrap().jev.unwrap();
    assert_eq!(after_key.api_key.as_deref(), Some("sk-super-secret-xyz999"));

    let mut wide_term = Terminal::new(TestBackend::new(130, 30)).unwrap();
    wide_term.draw(|f| app.render(f)).unwrap();
    let frame = screen_text(&wide_term);
    assert!(frame.contains("Jev"), "顶栏应展示 Jev 标签页");
    assert!(
        !frame.contains("sk-super-secret-xyz999"),
        "界面预览与列表中严禁明文展示 API 密钥"
    );
    assert!(frame.contains("sk-***999"), "密钥应以脱敏掩码展示");

    // 5. 编辑 `jev.audit.minimumProbability` 输入非法值 0.10 应拦截并保留原值 0.90
    app.knowledge_manager
        .as_mut()
        .unwrap()
        .focus_item_by_name(JevSettingField::AuditMinProbability.json_path());
    app.handle_key(key(KeyCode::Char('e')));
    app.handle_key(ctrl_key('u'));
    for ch in "0.10".chars() {
        app.handle_key(key(KeyCode::Char(ch)));
    }
    app.handle_key(key(KeyCode::Enter));
    assert!(
        app.knowledge_manager.as_ref().unwrap().jev.editor.is_some(),
        "非法阈值应保持编辑态以便修正"
    );
    app.handle_key(key(KeyCode::Esc));
    let still_valid = read_models_file(&models_path).unwrap().jev.unwrap();
    assert!((still_valid.audit.minimum_probability - 0.90).abs() < 1e-6);

    // 6. 多行 `jev.audit.policy` 内联编辑并 Ctrl+S 保存，随后按 0 恢复内置默认
    app.knowledge_manager
        .as_mut()
        .unwrap()
        .focus_item_by_name(JevSettingField::AuditPolicy.json_path());
    app.handle_key(key(KeyCode::Enter));
    for ch in "Allow read only".chars() {
        app.handle_key(key(KeyCode::Char(ch)));
    }
    app.handle_key(key(KeyCode::Enter));
    for ch in "Deny rm -rf".chars() {
        app.handle_key(key(KeyCode::Char(ch)));
    }
    wide_term.draw(|f| app.render(f)).unwrap();
    app.handle_key(ctrl_key('s'));
    let after_policy = read_models_file(&models_path).unwrap().jev.unwrap();
    assert_eq!(
        after_policy.audit.policy.as_deref(),
        Some("Allow read only\nDeny rm -rf")
    );
    app.handle_key(key(KeyCode::Char('0')));
    let after_reset = read_models_file(&models_path).unwrap().jev.unwrap();
    assert!(after_reset.audit.policy.is_none());

    // 7. 窄屏渲染不崩溃，且 Tab 在 Jev -> CodeMode -> Skills 间循环
    let mut narrow_term = Terminal::new(TestBackend::new(72, 24)).unwrap();
    narrow_term.draw(|f| app.render(f)).unwrap();
    app.handle_key(key(KeyCode::Tab));
    assert_eq!(
        app.knowledge_manager.as_ref().map(|m| m.tab),
        Some(KnowledgeTab::CodeMode)
    );
    app.handle_key(key(KeyCode::Tab));
    assert_eq!(
        app.knowledge_manager.as_ref().map(|m| m.tab),
        Some(KnowledgeTab::Web)
    );
    app.handle_key(key(KeyCode::Tab));
    assert_eq!(
        app.knowledge_manager.as_ref().map(|m| m.tab),
        Some(KnowledgeTab::Skills)
    );
    app.handle_key(key(KeyCode::Esc));
    assert!(app.knowledge_manager.is_none());

    // 8. 外部/非空闲场景带参 `/jev audit on` 直接本地落盘，不弹离屏界面
    app.primary_host.is_builtin = false;
    app.submit_text("/jev audit on".into());
    assert!(app.knowledge_manager.is_none());
    let after_sub = read_models_file(&models_path).unwrap().jev.unwrap();
    assert!(after_sub.audit.enabled);

    let _ = std::fs::remove_dir_all(&root);
}
