//! 【ACP 配置】【单元测试】覆盖入口命令与启动命令组合、去重容错、默认后端解析及 `models.json` 持久化往返。

use std::collections::BTreeMap;

use super::backend::resolve_acp_spec_with_config;
use super::config::{AcpBackendEntry, AcpConfig, combine_entry_and_launch};
use super::env::{
    format_acp_env_inline, format_acp_env_multiline, merge_acp_env, parse_acp_env_text,
};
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
        env: BTreeMap::new(),
        backends: vec![
            AcpBackendEntry {
                id: "codex".into(),
                label: None,
                entry_command: Some("npx".into()),
                launch_command: Some("-y @agentclientprotocol/codex-acp".into()),
                env: BTreeMap::from([(
                    "OPENAI_BASE_URL".into(),
                    "https://proxy.example/v1".into(),
                )]),
            },
            AcpBackendEntry {
                id: "kimi".into(),
                label: Some("Kimi ACP".into()),
                entry_command: Some("/usr/local/bin/kimi".into()),
                launch_command: Some("acp --stdio".into()),
                env: BTreeMap::from([("KIMI_API_KEY".into(), "sk-test".into())]),
            },
        ],
    };

    // 1. 无参且默认回退为空时自动采用 default_backend 并应用自定义入口/启动命令与环境变量
    let resolved_default = resolve_acp_spec_with_config(None, "", &cfg);
    assert_eq!(resolved_default.label, "codex");
    assert_eq!(resolved_default.program, "npx");
    assert_eq!(
        resolved_default.args,
        vec!["-y", "@agentclientprotocol/codex-acp"]
    );
    assert_eq!(
        resolved_default.env,
        vec![("OPENAI_BASE_URL".into(), "https://proxy.example/v1".into())]
    );
    assert!(!resolved_default.is_builtin);

    // 2. 通过别名显式解析自定义后端并透传环境变量
    let kimi = resolve_acp_spec_with_config(Some("kimi"), "builtin", &cfg);
    assert_eq!(kimi.label, "kimi");
    assert_eq!(kimi.program, "/usr/local/bin/kimi");
    assert_eq!(kimi.args, vec!["acp", "--stdio"]);
    assert_eq!(kimi.env, vec![("KIMI_API_KEY".into(), "sk-test".into())]);

    // 3. 根级 entryCommand / launchCommand / env 可通过 custom 触发
    cfg.entry_command = Some("uvx".into());
    cfg.launch_command = Some("my-acp-server --stdio".into());
    cfg.env
        .insert("HTTP_PROXY".into(), "http://127.0.0.1:7890".into());
    let custom = resolve_acp_spec_with_config(Some("custom"), "builtin", &cfg);
    assert_eq!(custom.label, "custom");
    assert_eq!(custom.program, "uvx");
    assert_eq!(custom.args, vec!["my-acp-server", "--stdio"]);
    assert_eq!(
        custom.env,
        vec![("HTTP_PROXY".into(), "http://127.0.0.1:7890".into())]
    );

    // 4. 内置预设仅配置 env（未改入口/启动命令）时，仍应保留默认命令并透传 env
    let mut env_only_cfg = AcpConfig::default();
    env_only_cfg.backends.push(AcpBackendEntry {
        id: "agy".into(),
        label: None,
        entry_command: None,
        launch_command: None,
        env: BTreeMap::from([("HTTPS_PROXY".into(), "http://127.0.0.1:7890".into())]),
    });
    let agy = resolve_acp_spec_with_config(Some("agy"), "builtin", &env_only_cfg);
    assert_eq!(agy.program, "agy");
    assert_eq!(agy.args, vec!["acp"]);
    assert_eq!(
        agy.env,
        vec![("HTTPS_PROXY".into(), "http://127.0.0.1:7890".into())]
    );
    let agy_row = env_only_cfg
        .effective_backends()
        .into_iter()
        .find(|r| r.id == "agy")
        .unwrap();
    assert_eq!(agy_row.entry_command, "agy");
    assert_eq!(agy_row.launch_command, "acp");
    assert!(agy_row.is_customized);
    assert_eq!(
        agy_row.env.get("HTTPS_PROXY").map(String::as_str),
        Some("http://127.0.0.1:7890")
    );
}

#[test]
fn save_and_load_acp_config_preserves_other_models_json_fields() {
    let tmp = std::env::temp_dir().join(format!("sai-acp-config-test-{}.json", std::process::id()));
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
        BTreeMap::from([("HTTP_PROXY".into(), "http://127.0.0.1:7890".into())]),
    );
    cfg.upsert_backend(
        "my-acp",
        Some("My Custom ACP".into()),
        Some("node".into()),
        Some("/opt/my-acp/index.js --stdio".into()),
        BTreeMap::from([("CUSTOM_TOKEN".into(), "secret-123".into())]),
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
    assert_eq!(
        agy_row.env.get("HTTP_PROXY").map(String::as_str),
        Some("http://127.0.0.1:7890")
    );
    assert!(agy_row.is_customized);

    let custom_row = rows.iter().find(|r| r.id == "my-acp").unwrap();
    assert_eq!(custom_row.label, "My Custom ACP");
    assert_eq!(
        custom_row.env.get("CUSTOM_TOKEN").map(String::as_str),
        Some("secret-123")
    );
    assert!(!custom_row.is_builtin_preset);

    // 3. 恢复空默认配置时自动移除 models.json 中的 acp 键
    save_acp_config(&tmp, &AcpConfig::default()).expect("清空 ACP 配置应成功");
    let cleared_doc = read_models_file(&tmp).unwrap();
    assert!(cleared_doc.acp.is_none());
    assert_eq!(cleared_doc.default_provider.as_deref(), Some("openai"));

    let _ = std::fs::remove_file(&tmp);
}

#[test]
fn parse_format_and_merge_acp_env_handles_multiline_inline_quotes_and_errors() {
    let parsed = parse_acp_env_text(
        "# comment\nexport HTTP_PROXY=http://127.0.0.1:7890\nNO_PROXY=\"localhost;127.0.0.1\"; API_KEY='sk-1=2'\n",
    )
    .expect("应成功解析多行与分号混合环境变量");
    assert_eq!(
        parsed.get("HTTP_PROXY").map(String::as_str),
        Some("http://127.0.0.1:7890")
    );
    assert_eq!(
        parsed.get("NO_PROXY").map(String::as_str),
        Some("localhost;127.0.0.1")
    );
    assert_eq!(parsed.get("API_KEY").map(String::as_str), Some("sk-1=2"));

    let inline = format_acp_env_inline(&parsed);
    assert_eq!(parse_acp_env_text(&inline).unwrap(), parsed);
    let multiline = format_acp_env_multiline(&parsed);
    assert_eq!(parse_acp_env_text(&multiline).unwrap(), parsed);

    assert!(parse_acp_env_text("MISSING_EQUALS").is_err());
    assert!(parse_acp_env_text("BAD KEY=1").is_err());
    assert!(parse_acp_env_text("UNCLOSED=\"abc").is_err());

    let merged = merge_acp_env(
        vec![
            ("SAI_CTL_ADDR".into(), "127.0.0.1:9999".into()),
            ("HTTP_PROXY".into(), "http://old".into()),
        ],
        &[
            ("HTTP_PROXY".into(), "http://new".into()),
            ("EXTRA".into(), "1".into()),
        ],
    );
    assert_eq!(
        merged,
        vec![
            ("SAI_CTL_ADDR".into(), "127.0.0.1:9999".into()),
            ("HTTP_PROXY".into(), "http://new".into()),
            ("EXTRA".into(), "1".into()),
        ]
    );
}
