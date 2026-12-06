//! 【ACP 配置】【单元测试】覆盖入口命令与启动命令组合、去重容错、默认后端解析及 `models.json` 持久化往返。

use super::backend::resolve_acp_spec_with_config;
use super::config::{AcpBackendEntry, AcpConfig, combine_entry_and_launch};
use crate::kernel::config_store::{load_acp_config, read_models_file, save_acp_config};

#[test]
fn combine_entry_and_launch_handles_all_input_forms() {
    // 1. 入口命令 + 启动参数常规组合
    let (prog, args, raw) =
        combine_entry_and_launch(Some("/opt/bin/agy"), Some("acp --sandbox")).unwrap();
    assert_eq!(prog, "/opt/bin/agy");
    assert_eq!(args, vec!["acp", "--sandbox"]);
    assert_eq!(raw, "/opt/bin/agy acp --sandbox");

    // 2. 启动命令重复携带入口程序名时自动去重
    let (prog, args, raw) =
        combine_entry_and_launch(Some("agy"), Some("agy acp --model fast")).unwrap();
    assert_eq!(prog, "agy");
    assert_eq!(args, vec!["acp", "--model", "fast"]);
    assert_eq!(raw, "agy acp --model fast");

    // 3. 入口留空、仅填完整启动命令
    let (prog, args, raw) =
        combine_entry_and_launch(None, Some("npx -y @agentclientprotocol/codex-acp")).unwrap();
    assert_eq!(prog, "npx");
    assert_eq!(args, vec!["-y", "@agentclientprotocol/codex-acp"]);
    assert_eq!(raw, "npx -y @agentclientprotocol/codex-acp");

    // 4. 仅填入口命令（含带空格引号路径）
    let (prog, args, raw) =
        combine_entry_and_launch(Some("\"/Program Files/Codex/codex-acp.exe\""), None).unwrap();
    assert_eq!(prog, "/Program Files/Codex/codex-acp.exe");
    assert!(args.is_empty());
    assert_eq!(raw, "\"/Program Files/Codex/codex-acp.exe\"");

    // 5. 双空返回 None
    assert!(combine_entry_and_launch(Some("   "), Some("")).is_none());
}

#[test]
fn resolve_acp_spec_with_config_applies_overrides_custom_entries_and_default_backend() {
    let mut cfg = AcpConfig {
        default_backend: Some("codex".into()),
        entry_command: None,
        launch_command: None,
        backends: vec![
            AcpBackendEntry {
                id: "codex".into(),
                label: None,
                entry_command: Some("npx".into()),
                launch_command: Some("-y @agentclientprotocol/codex-acp".into()),
            },
            AcpBackendEntry {
                id: "kimi".into(),
                label: Some("Kimi ACP".into()),
                entry_command: Some("/usr/local/bin/kimi".into()),
                launch_command: Some("acp --stdio".into()),
            },
        ],
    };

    // 1. 无参且默认回退为空时自动采用 default_backend 并应用自定义入口/启动命令
    let resolved_default = resolve_acp_spec_with_config(None, "", &cfg);
    assert_eq!(resolved_default.label, "codex");
    assert_eq!(resolved_default.program, "npx");
    assert_eq!(
        resolved_default.args,
        vec!["-y", "@agentclientprotocol/codex-acp"]
    );
    assert!(!resolved_default.is_builtin);

    // 2. 通过别名显式解析自定义后端
    let kimi = resolve_acp_spec_with_config(Some("kimi"), "builtin", &cfg);
    assert_eq!(kimi.label, "kimi");
    assert_eq!(kimi.program, "/usr/local/bin/kimi");
    assert_eq!(kimi.args, vec!["acp", "--stdio"]);

    // 3. 根级 entryCommand / launchCommand 可通过 custom 触发
    cfg.entry_command = Some("uvx".into());
    cfg.launch_command = Some("my-acp-server --stdio".into());
    let custom = resolve_acp_spec_with_config(Some("custom"), "builtin", &cfg);
    assert_eq!(custom.label, "custom");
    assert_eq!(custom.program, "uvx");
    assert_eq!(custom.args, vec!["my-acp-server", "--stdio"]);
}

#[test]
fn save_and_load_acp_config_preserves_other_models_json_fields() {
    let tmp = std::env::temp_dir().join(format!(
        "sai-acp-config-test-{}.json",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&tmp);

    // 1. 预先写入含 defaultProvider 与 providers 的基础 models.json
    std::fs::write(
        &tmp,
        r#"{
  "defaultProvider": "openai",
  "defaultModel": "gpt-5",
  "providers": {}
}"#,
    )
    .unwrap();

    // 2. 保存 ACP 配置并确认原字段保留且读写往返一致
    let mut cfg = AcpConfig {
        default_backend: Some("agy".into()),
        ..Default::default()
    };
    cfg.upsert_backend(
        "agy",
        None,
        Some("/opt/agy/bin/agy".into()),
        Some("acp --profile fast".into()),
    );
    cfg.upsert_backend(
        "my-acp",
        Some("My Custom ACP".into()),
        Some("node".into()),
        Some("/opt/my-acp/index.js --stdio".into()),
    );
    save_acp_config(&tmp, &cfg).expect("保存 ACP 配置应成功");

    let doc = read_models_file(&tmp).expect("应能重新读取 models.json");
    assert_eq!(doc.default_provider.as_deref(), Some("openai"));
    assert_eq!(doc.default_model.as_deref(), Some("gpt-5"));

    let loaded = load_acp_config(Some(&tmp));
    assert_eq!(loaded.effective_default_backend(), "agy");
    let rows = loaded.effective_backends();
    let agy_row = rows.iter().find(|r| r.id == "agy").unwrap();
    assert_eq!(agy_row.entry_command, "/opt/agy/bin/agy");
    assert_eq!(agy_row.launch_command, "acp --profile fast");
    assert_eq!(agy_row.effective_cmd, "/opt/agy/bin/agy acp --profile fast");
    assert!(agy_row.is_customized);

    let custom_row = rows.iter().find(|r| r.id == "my-acp").unwrap();
    assert_eq!(custom_row.label, "My Custom ACP");
    assert!(!custom_row.is_builtin_preset);

    // 3. 恢复空默认配置时自动移除 models.json 中的 acp 键
    save_acp_config(&tmp, &AcpConfig::default()).expect("清空 ACP 配置应成功");
    let cleared_doc = read_models_file(&tmp).unwrap();
    assert!(cleared_doc.acp.is_none());
    assert_eq!(cleared_doc.default_provider.as_deref(), Some("openai"));

    let _ = std::fs::remove_file(&tmp);
}
