//! 【Personal Agent】【OpenClaw / Hermes 安全导入器】借鉴 Orca Bots「先展示计划、跳过密钥登录文件、
//! 再落地」的导入流程，并叠加 `redact_secrets` 内容脱敏，支持从外部 Bot 目录零锁死迁入 `sai`。

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use super::bot_store::{BotConfig, BotProfile, BotStore, sanitize_bot_id};
use super::secrets::redact_secrets;

/// 识别到的外部 Bot 来源格式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImportSourceKind {
    OpenClaw,
    Hermes,
    GenericMarkdown,
}

/// 安全导入前生成的可审阅迁移计划（展示将导入内容与被跳过的敏感文件）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotImportPlan {
    pub source_dir: PathBuf,
    pub source_kind: ImportSourceKind,
    pub target_bot_id: String,
    pub target_name: String,
    pub soul_preview: String,
    pub memory_preview: String,
    pub skill_files: Vec<PathBuf>,
    pub skipped_sensitive_files: Vec<PathBuf>,
    pub redacted_secret_count: usize,
}

/// 判断给定文件名或相对路径是否属于必须跳过的敏感凭据/登录/会话文件。
///
/// 参数:
/// - `path`: 待检查文件路径
///
/// 返回:
/// - 若为高风险敏感文件返回 `true`
pub fn is_sensitive_filename(path: &Path) -> bool {
    let lower_full = path.to_string_lossy().to_ascii_lowercase();
    let file_name = path
        .file_name()
        .and_then(|s| s.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();

    if file_name.starts_with(".env")
        || matches!(
            file_name.as_str(),
            "id_rsa"
                | "id_ed25519"
                | "id_ecdsa"
                | "credentials.json"
                | "auth.json"
                | "tokens.json"
                | "cookies.json"
                | "session.json"
                | "secrets.json"
                | "secrets.vault.json"
                | "openclaw.json"
        )
    {
        return true;
    }

    const SENSITIVE_EXTS: &[&str] = &[".pem", ".key", ".p12", ".pfx", ".jks", ".sqlite", ".db"];
    if SENSITIVE_EXTS.iter().any(|ext| file_name.ends_with(ext)) {
        return true;
    }

    const SENSITIVE_KEYWORDS: &[&str] = &[
        "secret",
        "token",
        "apikey",
        "api_key",
        "credential",
        "cookie",
        "passwd",
        "password",
        "private_key",
        "oauth",
        "login",
    ];
    SENSITIVE_KEYWORDS
        .iter()
        .any(|kw| file_name.contains(kw) || lower_full.contains(&format!("/{kw}")))
}

/// 扫描外部 Bot 目录（OpenClaw / Hermes / 通用 Markdown）生成可审阅的导入计划（只读不落盘）。
///
/// 参数:
/// - `source_dir`: 外部 Bot 所在目录
/// - `target_bot_id`: 目标 Bot 标识
/// - `target_name`: 可选显示名称（为空时沿用 `target_bot_id`）
///
/// 返回:
/// - 包含脱敏后 `SOUL.md` / `MEMORY.md`、技能列表与已跳过敏感文件清单的 [`BotImportPlan`]
pub fn plan_bot_import(
    source_dir: &Path,
    target_bot_id: &str,
    target_name: Option<&str>,
) -> Result<BotImportPlan> {
    anyhow::ensure!(
        source_dir.is_dir(),
        "导入源目录不存在或不是目录：{}",
        source_dir.display()
    );
    let clean_id = sanitize_bot_id(target_bot_id)?;
    let name = target_name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&clean_id)
        .to_owned();

    // 1. 检测来源生态（OpenClaw 常见 SOUL/IDENTITY/AGENTS；Hermes 常见 USER/MEMORY/skills）
    let source_kind = detect_source_kind(source_dir);

    // 2. 组装脱敏后的 SOUL 与 MEMORY 正文
    let mut soul_parts = Vec::new();
    let mut memory_parts = Vec::new();
    let mut skipped_sensitive_files = Vec::new();
    let mut skill_files = Vec::new();
    let mut redacted_secret_count = 0usize;

    for candidate in ["SOUL.md", "IDENTITY.md", "AGENTS.md"] {
        let p = source_dir.join(candidate);
        if p.is_file() {
            let (clean, count) = read_and_redact(&p)?;
            redacted_secret_count += count;
            if !clean.trim().is_empty() {
                soul_parts.push(format!(
                    "<!-- imported from {candidate} -->\n{}",
                    clean.trim()
                ));
            }
        }
    }

    for candidate in ["MEMORY.md", "USER.md"] {
        let p = source_dir.join(candidate);
        if p.is_file() {
            let (clean, count) = read_and_redact(&p)?;
            redacted_secret_count += count;
            if !clean.trim().is_empty() {
                memory_parts.push(format!("## Imported ({candidate})\n\n{}", clean.trim()));
            }
        }
    }

    // 3. 扫描顶层文件与 skills/ 目录，显式记录全部跳过的敏感文件
    collect_files_and_sensitive(
        source_dir,
        source_dir,
        0,
        &mut skill_files,
        &mut skipped_sensitive_files,
    );
    skill_files.sort();
    skipped_sensitive_files.sort();

    Ok(BotImportPlan {
        source_dir: source_dir.to_path_buf(),
        source_kind,
        target_bot_id: clean_id,
        target_name: name,
        soul_preview: soul_parts.join("\n\n"),
        memory_preview: memory_parts.join("\n\n"),
        skill_files,
        skipped_sensitive_files,
        redacted_secret_count,
    })
}

/// 按已审阅的 [`BotImportPlan`] 将外部 Bot 安全落盘至 [`BotStore`]（默认 `Ask` 权限，不迁入密钥）。
///
/// 参数:
/// - `store`: 目标 Bot 仓储
/// - `plan`: 审阅后的导入计划
///
/// 返回:
/// - 新建成功的 [`BotProfile`]
pub fn execute_bot_import(store: &BotStore, plan: &BotImportPlan) -> Result<BotProfile> {
    let desc = format!(
        "导入自 {:?}（{}）",
        plan.source_kind,
        plan.source_dir.display()
    );
    let config = BotConfig::new_safe(&plan.target_bot_id, &plan.target_name, &desc)?;
    let profile = store.create_bot(config, &plan.soul_preview, &plan.memory_preview)?;

    // 1. 仅复制脱敏后的技能 Markdown 文件，彻底隔离敏感凭据文件
    let target_skills = profile.dir.join("skills");
    std::fs::create_dir_all(&target_skills)?;
    for src_skill in &plan.skill_files {
        if is_sensitive_filename(src_skill) {
            continue;
        }
        let Some(fname) = src_skill.file_name() else {
            continue;
        };
        let (clean, _) = read_and_redact(src_skill)?;
        std::fs::write(target_skills.join(fname), clean)?;
    }

    Ok(profile)
}

fn detect_source_kind(dir: &Path) -> ImportSourceKind {
    if dir.join("SOUL.md").is_file()
        || dir.join("IDENTITY.md").is_file()
        || dir.join("openclaw.json").is_file()
    {
        ImportSourceKind::OpenClaw
    } else if dir.join("USER.md").is_file() && dir.join("MEMORY.md").is_file() {
        ImportSourceKind::Hermes
    } else {
        ImportSourceKind::GenericMarkdown
    }
}

fn read_and_redact(path: &Path) -> Result<(String, usize)> {
    let raw = std::fs::read_to_string(path)
        .with_context(|| format!("读取待导入文件失败：{}", path.display()))?;
    let redacted = redact_secrets(&raw);
    let count = redacted.matches(super::secrets::REDACTED_MARKER).count();
    Ok((redacted, count))
}

fn collect_files_and_sensitive(
    root: &Path,
    dir: &Path,
    depth: usize,
    skill_files: &mut Vec<PathBuf>,
    skipped_sensitive: &mut Vec<PathBuf>,
) {
    if depth > 3 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            let name = path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or_default();
            if matches!(name, ".git" | "node_modules" | "target") {
                continue;
            }
            collect_files_and_sensitive(root, &path, depth + 1, skill_files, skipped_sensitive);
            continue;
        }
        if is_sensitive_filename(&path) {
            skipped_sensitive.push(path);
            continue;
        }
        let rel = path.strip_prefix(root).unwrap_or(&path);
        let in_skills = rel
            .components()
            .next()
            .and_then(|c| c.as_os_str().to_str())
            .is_some_and(|s| s.eq_ignore_ascii_case("skills"));
        if in_skills && path.extension().and_then(|s| s.to_str()) == Some("md") {
            skill_files.push(path);
        }
    }
}
