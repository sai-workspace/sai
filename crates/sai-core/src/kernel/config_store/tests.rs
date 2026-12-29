//! 【共享配置】【拆分回归】验证旧配置迁移、分组保存及严格校验。

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::*;
use crate::kernel::BuiltinLaunchConfig;
use crate::kernel::agent::runtime_config::SharedRuntimeConfig;
use crate::kernel::tools::exposure::ToolMode;

/// 【共享配置】【隔离测试】使用独立临时目录执行 test，结束后清理本次生成的文件。
fn with_config(test: impl FnOnce(&Path)) {
    let dir = std::env::temp_dir().join(format!("sai-settings-{:016x}", rand::random::<u64>()));
    fs::create_dir(&dir).unwrap();
    test(&dir.join("models.json"));
    fs::remove_dir_all(&dir).unwrap();
}

/// 【共享配置】【读取结果】返回 path 对应的原始 JSON，用于核对字段归属。
fn raw(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

/// 【共享配置】【检查备份】在模型路径 path 的同级目录查找所有迁移备份。
fn backups(path: &Path) -> Vec<PathBuf> {
    fs::read_dir(path.parent().unwrap())
        .unwrap()
        .map(|item| item.unwrap().path())
        .filter(|p| p.extension().is_some_and(|ext| ext == "bak"))
        .collect()
}

/// 【共享配置】【无损迁移】验证只读兼容、原文备份、文件权限及重复迁移。
#[test]
fn migration_preserves_raw_values_and_is_idempotent() {
    with_config(|path| {
        let original = json!({
            "defaultProvider":"example", "defaultModel":"test", "cache_retention":"short",
            "contextLimits":{"example/test":4096}, "unknown":"preserve",
            "providers":{"example":{"apiKey":"$EXAMPLE_KEY","custom":123,"models":[{"id":"test"}]}},
            "instruction_file":"~/rules.md", "base_prompt":"example prompt",
            "tools":{"mode":"code_mode","extra":true}, "skills":{}, "jev":{},
            "shell":{"agent":"git-bash","terminal":"pwsh"},
            "title":{"autoEnabled":false}, "memory":{"autoDistillOnCompaction":false},
            "web":{"timeoutSecs":20},
            "acp":{"default_backend":"codex","backends":[{"id":"codex","env":{"CODEX_PATH":"/usr/bin/codex","INITIAL_AGENT_MODE":"default"}}]}
        });
        let bytes = serde_json::to_vec(&original).unwrap();
        fs::write(path, &bytes).unwrap();
        let agent = agent_config_path(path);
        let acp = acp_config_path(path);

        // 1. 【共享配置】【只读兼容】读取旧文件时禁止修改用户目录
        let before = parse_models_file_strict(path).unwrap();
        assert_eq!(before.instruction_file.as_deref(), Some("~/rules.md"));
        assert!(!agent.exists() && !acp.exists());
        assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);

        // 2. 【共享配置】【核对拆分】重新组合三个文件后应逐字段等于迁移前配置
        let backup = migrate_config(path).unwrap().unwrap();
        assert_eq!(fs::read(&backup).unwrap(), bytes);
        let mut combined = raw(path);
        let settings = raw(&agent);
        for key in [
            "instruction_file",
            "base_prompt",
            "tools",
            "shell",
            "skills",
            "jev",
            "title",
            "memory",
            "web",
        ] {
            assert!(combined.get(key).is_none());
            assert_eq!(settings[key], original[key]);
        }
        assert!(combined.get("acp").is_none());
        assert_eq!(raw(&acp), original["acp"]);
        combined
            .as_object_mut()
            .unwrap()
            .extend(settings.as_object().unwrap().clone());
        combined["acp"] = raw(&acp);
        assert_eq!(combined, original);
        let after = parse_models_file_strict(path).unwrap();
        assert_eq!(
            serde_json::to_value(before).unwrap(),
            serde_json::to_value(after).unwrap()
        );
        #[cfg(unix)]
        for file in [path, &agent, &acp, &backup] {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(file).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        assert!(migrate_config(path).unwrap().is_none());
        assert_eq!(backups(path), vec![backup]);
    });
}

/// 【共享配置】【增量写入】验证首次保存自动拆分，独立文件覆盖旧字段，清空设置后不会恢复旧值。
#[test]
fn first_save_merges_existing_files_and_does_not_rewrite_unrelated_settings() {
    with_config(|path| {
        let agent = agent_config_path(path);
        let acp = acp_config_path(path);
        fs::write(path, r#"{"instruction_file":"old","basePrompt":"legacy","acp":{"default_backend":"agy","env":{"KEEP":"value"}}}"#).unwrap();
        fs::write(
            &agent,
            r#"{"instructionFile":"new","tools":{"tool_mode":"code_mode"}}"#,
        )
        .unwrap();
        fs::write(&acp, r#"{"defaultBackend":"codex"}"#).unwrap();
        save_default_model(path, "test", "first").unwrap();
        assert_eq!(backups(path).len(), 1);
        assert_eq!(raw(&agent)["instructionFile"], "new");
        assert_eq!(raw(&agent)["basePrompt"], "legacy");
        assert_eq!(
            raw(&acp),
            json!({"defaultBackend":"codex","env":{"KEEP":"value"}})
        );

        let model_text = r#"{ "defaultModel": "hand-edited", "providers": {} }"#;
        fs::write(path, model_text).unwrap();
        let acp_bytes = fs::read(&acp).unwrap();
        save_prompt_config(path, &PromptConfig::default()).unwrap();
        assert_eq!(raw(&agent), json!({"tools":{"tool_mode":"code_mode"}}));
        assert_eq!(fs::read(&acp).unwrap(), acp_bytes);
        let tools = ToolPolicyConfig {
            mode: ToolMode::CodeModeOnly,
            ..Default::default()
        };
        save_tool_policy(path, &tools).unwrap();
        assert_eq!(load_tool_policy(Some(path)).mode, ToolMode::CodeModeOnly);
        let agent_bytes = fs::read(&agent).unwrap();
        save_acp_config(path, &AcpConfig::default()).unwrap();
        assert_eq!(raw(&acp), json!({}));
        assert_eq!(fs::read(&agent).unwrap(), agent_bytes);
        assert_eq!(fs::read_to_string(path).unwrap(), model_text);
        assert!(parse_models_file_strict(path).unwrap().acp.is_none());
    });
}

/// 【共享配置】【异常保护】验证任一文件损坏时迁移和增量保存都不覆盖现有文件。
#[test]
fn invalid_settings_block_writes_and_report_the_source() {
    with_config(|path| {
        let agent = agent_config_path(path);
        let acp = acp_config_path(path);
        for (bad, text) in [
            (path, r#"{"providers":[]}"#),
            (&agent, "{"),
            (&agent, r#"{"web":{"timeoutSecs":999999}}"#),
            (&agent, r#"{"shell":{"terminal":42}}"#),
            (&acp, r#"{"backends":[{"id":"builtin"}]}"#),
            (&acp, r#"{"acp":{"defaultBackend":"codex"}}"#),
        ] {
            fs::write(path, r#"{"defaultModel":"old","skills":{}}"#).unwrap();
            fs::write(&agent, r#"{"basePrompt":"unchanged"}"#).unwrap();
            fs::write(&acp, r#"{"defaultBackend":"codex"}"#).unwrap();
            fs::write(bad, text).unwrap();
            let snapshot = || [path, &agent, &acp].map(|file| fs::read(file).unwrap());
            let before = snapshot();
            assert!(
                parse_models_file_strict(path)
                    .unwrap_err()
                    .contains(&bad.display().to_string())
            );
            assert!(migrate_config(path).is_err());
            assert!(save_default_model(path, "new", "new").is_err());
            assert!(save_prompt_config(path, &PromptConfig::default()).is_err());
            assert_eq!(before, snapshot());
            assert!(backups(path).is_empty());
            if bad != path {
                assert_eq!(
                    read_models_file(path).unwrap().default_model.as_deref(),
                    Some("old")
                );
            }
        }
    });
}

/// 【共享配置】【热重载】验证独立文件可单独生效，出错时保留上次正确的运行状态。
#[test]
fn reload_without_models_validates_each_file_before_applying() {
    with_config(|path| {
        let runtime = SharedRuntimeConfig::new(BuiltinLaunchConfig {
            models_path: Some(path.to_owned()),
            ephemeral: true,
            ..Default::default()
        });
        let agent = agent_config_path(path);
        fs::write(&agent, r#"{"basePrompt":"first"}"#).unwrap();
        runtime.reload_from_disk(true).unwrap();
        assert!(runtime.base_prompt().is_none());
        runtime.reload_from_disk(false).unwrap();
        assert_eq!(runtime.base_prompt().as_deref(), Some("first"));
        fs::write(&agent, r#"{"basePrompt":"second"}"#).unwrap();
        fs::write(acp_config_path(path), "[").unwrap();
        assert!(runtime.reload_from_disk(false).is_err());
        assert_eq!(runtime.base_prompt().as_deref(), Some("first"));
        fs::write(acp_config_path(path), "{}").unwrap();
        runtime.reload_from_disk(false).unwrap();
        assert_eq!(runtime.base_prompt().as_deref(), Some("second"));
        assert!(!path.exists());
    });
}

/// 【共享配置】【并发保存】确认多个写入者不丢失更新，显式配置与同目录默认配置隔离。
#[test]
fn concurrent_writes_to_a_custom_profile_are_isolated() {
    with_config(|path| {
        let custom = path.with_file_name("profile.json");
        std::thread::scope(|scope| {
            for index in 1..=8 {
                let target = &custom;
                scope.spawn(move || {
                    save_model_context_limit(
                        target,
                        "demo",
                        &index.to_string(),
                        Some(index * 4096),
                    )
                    .unwrap();
                });
            }
        });
        let config = PromptConfig {
            base_prompt: Some("profile".into()),
            ..Default::default()
        };
        save_prompt_config(&custom, &config).unwrap();
        assert_eq!(load_prompt_config(Some(&custom)), config);
        assert_eq!(raw(&custom)["contextLimits"].as_object().unwrap().len(), 8);
        assert!(read_models_file(path).is_none());
        assert!(!agent_config_path(path).exists());
    });
}

/// 【共享配置】【软链接迁移】验证拆分时保留用户已有的模型文件链接。
#[cfg(unix)]
#[test]
fn migration_keeps_symlinks_and_updates_their_targets() {
    with_config(|path| {
        let target = path.with_file_name("managed.json");
        fs::write(
            &target,
            r#"{"defaultModel":"local","tools":{"mode":"code_mode"}}"#,
        )
        .unwrap();
        std::os::unix::fs::symlink(&target, path).unwrap();
        migrate_config(path).unwrap();
        assert!(path.is_symlink());
        assert_eq!(raw(&target), json!({"defaultModel":"local"}));
        assert_eq!(
            raw(&agent_config_path(path)),
            json!({"tools":{"mode":"code_mode"}})
        );
    });
}
