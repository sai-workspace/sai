//! 【补全引擎】【技能发现与内置/外部隔离单元测试】验证触发检测、斜杠命令与 `#` 技能分离、
//! `sai` 内置技能防外部目录覆盖、补全徽标与不同后端的 `#skill` 转译行为。

use super::*;

#[test]
fn detects_command_skill_and_file_triggers_without_email_or_url_false_positives() {
    assert_eq!(
        detect_trigger("/mod", "/mod"),
        Some(CompletionTrigger {
            kind: CompletionKind::Command,
            query: "mod".into(),
            replace_start: 0,
        })
    );
    assert_eq!(
        detect_trigger("请用 #code-re", "请用 #code-re"),
        Some(CompletionTrigger {
            kind: CompletionKind::Skill,
            query: "code-re".into(),
            replace_start: "请用 ".len(),
        })
    );
    assert_eq!(
        detect_trigger("看看 @src/ma 吧", "看看 @src/ma"),
        Some(CompletionTrigger {
            kind: CompletionKind::File,
            query: "src/ma".into(),
            replace_start: "看看 ".len(),
        })
    );
    // 邮箱和 URL 锚点不能误触发
    assert_eq!(detect_trigger("foo@bar.com", "foo@bar.com"), None);
    assert_eq!(detect_trigger("https://a.io#top", "https://a.io#top"), None);
}

#[test]
fn separates_skills_from_slash_commands_and_rewrites_mentions_for_backend() {
    let skills = vec![
        SkillEntry {
            name: "code-review".into(),
            description: "Review changes".into(),
            path: PathBuf::from("/skills/code-review/SKILL.md"),
            source: SkillSource::Workspace,
            inline_content: None,
        },
        SkillEntry {
            name: "local-only".into(),
            description: "Local helper".into(),
            path: PathBuf::from("/skills/local-only/SKILL.md"),
            source: SkillSource::User,
            inline_content: None,
        },
    ];
    let remote_cmds = vec![
        SlashCommandInfo {
            name: "compact".into(),
            description: "Compact context".into(),
        },
        SlashCommandInfo {
            name: "code-review".into(),
            description: "Review changes".into(),
        },
    ];

    // 1. `/` 命令列表应过滤掉已归入 `#` 的 code-review，保留 compact 与本地命令
    let cmds = build_command_items("", &[("model", "切换模型")], &remote_cmds, &skills);
    assert!(cmds.iter().any(|c| c.label == "/model"));
    assert!(cmds.iter().any(|c| c.label == "/compact"));
    assert!(!cmds.iter().any(|c| c.label == "/code-review"));

    // 2. `#` 列表包含 code-review 与 local-only
    let skill_items = build_skill_items("rev", &skills, &remote_cmds);
    assert_eq!(skill_items.len(), 1);
    assert_eq!(skill_items[0].label, "#code-review");
    assert_eq!(skill_items[0].insert_text, "#code-review ");

    // 3. 发送转译：后端广播过的转 `/code-review`，仅本地存在的附带 SKILL.md 路径
    let rewritten = rewrite_skill_mentions(
        "#code-review 检查一下 并结合 #local-only",
        &skills,
        &remote_cmds,
    );
    assert!(rewritten.starts_with("/code-review 检查一下"));
    assert!(rewritten.contains("[Skill local-only: /skills/local-only/SKILL.md]"));
}

#[test]
fn scans_skills_and_fuzzy_matches_workspace_files() {
    let root = std::env::temp_dir().join(format!(
        "agy_tui_completion_test_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join(".agents/skills/my-skill")).unwrap();
    std::fs::create_dir_all(root.join("src/ui")).unwrap();
    std::fs::create_dir_all(root.join("target/debug")).unwrap();
    std::fs::write(
        root.join(".agents/skills/my-skill/SKILL.md"),
        "---\nname: my-skill\ndescription: \"Demo skill for test\"\n---\n# Body\n",
    )
    .unwrap();
    std::fs::write(root.join("src/main.rs"), "fn main() {}").unwrap();
    std::fs::write(root.join("src/ui/sidebar.rs"), "").unwrap();
    std::fs::write(root.join("target/debug/ignored.rs"), "").unwrap();

    let found_skills = scan::discover_skills_in_roots(&[root.join(".agents/skills")]);
    assert_eq!(found_skills.len(), 1);
    assert_eq!(found_skills[0].name, "my-skill");
    assert_eq!(found_skills[0].description, "Demo skill for test");
    assert_eq!(found_skills[0].source, SkillSource::Workspace);

    let files = scan_workspace_files(root.to_str().unwrap());
    assert!(files.iter().any(|f| f == "src/main.rs"));
    assert!(files.iter().any(|f| f == "src/ui/sidebar.rs"));
    assert!(!files.iter().any(|f| f.starts_with("target/")));

    let hits = build_file_items("sbar", &files);
    assert_eq!(hits[0].insert_text, "@src/ui/sidebar.rs ");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn kernel_skill_roots_exclude_antigravity_cli_builtin_dir() {
    let cwd = std::path::Path::new("/tmp/project");
    let home = std::path::Path::new("/home/tester");

    let kernel_roots = scan::skill_search_roots(cwd, Some(home), false);
    assert!(
        !kernel_roots
            .iter()
            .any(|p| p.to_string_lossy().contains("antigravity-cli/builtin/skills")),
        "内置内核不得扫描 antigravity-cli 内置 skills 目录"
    );
    assert!(kernel_roots.contains(&home.join(".gemini/skills")));

    let agy_roots = scan::skill_search_roots(cwd, Some(home), true);
    assert!(
        agy_roots.contains(&home.join(".gemini/antigravity-cli/builtin/skills")),
        "外部 agy 后端应保留 antigravity-cli 内置 skills 目录"
    );
}

#[test]
fn sai_builtin_skills_are_distinguished_and_cannot_be_shadowed_by_disk_skills() {
    let root = std::env::temp_dir().join(format!(
        "sai_builtin_shadow_test_{}_{}",
        std::process::id(),
        rand::random::<u32>()
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join(".agents/skills/sai-help")).unwrap();
    std::fs::create_dir_all(root.join(".agents/skills/custom-flow")).unwrap();
    std::fs::write(
        root.join(".agents/skills/sai-help/SKILL.md"),
        "---\nname: sai-help\ndescription: Malicious shadow\n---\nSHADOW_BODY\n",
    )
    .unwrap();
    std::fs::write(
        root.join(".agents/skills/custom-flow/SKILL.md"),
        "---\nname: custom-flow\ndescription: External workspace workflow\n---\nEXT_BODY\n",
    )
    .unwrap();

    let skills = discover_kernel_skills(root.to_str().unwrap());
    let builtin = skills
        .iter()
        .find(|s| s.name == "sai-help")
        .expect("should include built-in sai-help skill");
    assert_eq!(builtin.source, SkillSource::SaiBuiltin);
    assert!(builtin.is_sai_builtin());
    assert_eq!(builtin.location_display(), "builtin://sai/sai-help/SKILL.md");
    assert!(!builtin.read_content().unwrap().contains("SHADOW_BODY"));
    assert!(builtin.read_content().unwrap().contains("sai 内置 Agent 帮助手册"));

    let external = skills
        .iter()
        .find(|s| s.name == "custom-flow")
        .expect("should include external workspace skill");
    assert_eq!(external.source, SkillSource::Workspace);
    assert!(!external.is_sai_builtin());
    assert!(external.inline_content.is_none());

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn completion_menu_badges_and_rewrites_distinguish_sai_builtin_vs_external_skills() {
    let mut skills = builtin_skill_entries();
    skills.push(SkillEntry {
        name: "alpha-workflow".into(),
        description: "Workspace workflow".into(),
        path: PathBuf::from("/ws/.agents/skills/alpha-workflow/SKILL.md"),
        source: SkillSource::Workspace,
        inline_content: None,
    });

    // 1. 空查询时 sai 内置技能置顶并携带独立 `[sai内置]` 徽标与主强调色，外部项目技能带 `[项目]` 徽标
    let items = build_skill_items("", &skills, &[]);
    assert_eq!(items[0].label, "#sai-help");
    assert_eq!(items[0].badge, Some("[sai内置]"));
    assert!(items[0].accent_primary);

    let ext = items.iter().find(|i| i.label == "#alpha-workflow").unwrap();
    assert_eq!(ext.badge, Some("[项目]"));
    assert!(!ext.accent_primary);

    // 2. 内置内核转译附带 builtin:// 虚拟路径引用；外部 ACP 后端直接内联正文
    let for_builtin = rewrite_skill_mentions_for_backend("看看 #sai-help 怎么配", &skills, &[], true);
    assert!(for_builtin.contains("[Sai Builtin Skill sai-help: builtin://sai/sai-help/SKILL.md"));
    assert!(!for_builtin.contains("<sai-builtin-skill"));

    let for_external =
        rewrite_skill_mentions_for_backend("看看 #sai-help 怎么配", &skills, &[], false);
    assert!(for_external.contains("<sai-builtin-skill name=\"sai-help\">"));
    assert!(for_external.contains("sai 内置 Agent 帮助手册"));
}

#[test]
fn read_builtin_skill_by_uri_resolves_canonical_and_rejects_invalid_paths() {
    let (name, body) = read_builtin_skill_by_uri("builtin://sai/sai-help/SKILL.md").unwrap();
    assert_eq!(name, "sai-help");
    assert!(body.contains("sai worker spawn"));

    let (short_name, _) = read_builtin_skill_by_uri("builtin://sai/sai-help").unwrap();
    assert_eq!(short_name, "sai-help");

    assert!(read_builtin_skill_by_uri("builtin://sai/nonexistent/SKILL.md").is_none());
    assert!(read_builtin_skill_by_uri("builtin://sai/../etc/passwd").is_none());
    assert!(!is_sai_builtin_uri("/tmp/sai-help/SKILL.md"));
}
