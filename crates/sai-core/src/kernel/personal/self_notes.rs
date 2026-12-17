//! 【个人助手】【专属笔记】限定 Bot 的人设、长期记忆和本地 Markdown 技能，按原文精确修改。

use super::bot_store::{BotStore, check_path, write_atomic};
use super::{SecretsBroker, is_sensitive_filename};
use anyhow::{Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Section {
    Soul,
    Memory,
    Skill,
}

#[derive(Debug)]
pub(crate) enum Change {
    Read,
    OwnerEdit {
        expected: Option<String>,
        next: String,
    },
    Append(String),
    Replace {
        old: String,
        new: String,
    },
    Forget(String),
    Undo,
}

#[derive(Serialize, Deserialize)]
struct Previous {
    before: Option<String>,
    after: String,
}

/// 【个人助手】【技能名】接收不含路径的技能名，返回本地 Markdown 文件名。
fn skill_file(skill: &str) -> Result<String> {
    let name = skill.strip_suffix(".md").unwrap_or(skill);
    ensure!(
        (1..=64).contains(&name.chars().count())
            && name
                .chars()
                .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_')),
        "技能名只能包含字母、数字、汉字、连字符和下划线"
    );
    let file = format!("{name}.md");
    ensure!(
        !is_sensitive_filename(Path::new(&file)),
        "技能名包含敏感标记"
    );
    Ok(file)
}

/// 【个人助手】【技能清单】传入 Bot 目录，返回与人设加载一致的可读技能文件列表。
pub(super) fn skills(home: &Path) -> Vec<PathBuf> {
    let dir = home.join("skills");
    if check_path(&dir, true).is_err() {
        return Vec::new();
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<_> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.extension().and_then(|v| v.to_str()) == Some("md")
                && p.file_name()
                    .is_some_and(|file| !is_sensitive_filename(Path::new(file)))
                && check_path(p, false).is_ok()
        })
        .collect();
    files.sort();
    files
}

impl Section {
    /// 【个人助手】【固定目标】传入专属目录与可选技能名，返回受限目标，拒绝其他目录和配置文件。
    pub(super) fn path(self, home: &Path, skill: Option<&str>) -> Result<PathBuf> {
        let path = match (self, skill) {
            (Self::Soul, None) => home.join("SOUL.md"),
            (Self::Memory, None) => home.join("MEMORY.md"),
            (Self::Skill, Some(key)) => {
                let dir = home.join("skills");
                check_path(&dir, true)?;
                dir.join(skill_file(key)?)
            }
            _ => bail!("仅 skill 需要提供技能名"),
        };
        check_path(&path, false)?;
        Ok(path)
    }

    /// 【个人助手】【编辑笔记】传入仓储、标识、技能名、动作和密钥检查器，返回正文或简短操作结果。
    pub(super) fn edit(
        self,
        store: &BotStore,
        id: &str,
        skill: Option<&str>,
        change: Change,
        secrets: &SecretsBroker,
    ) -> Result<String> {
        let home = store.bot_dir(id)?;
        let path = self.path(&home, skill)?;
        let label = path.file_name().unwrap().to_string_lossy();
        let before = match fs::read_to_string(&path) {
            Ok(t) => Some(t),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(e.into()),
        };
        let old = before.as_deref().unwrap_or("");
        if matches!(change, Change::Read) {
            ensure!(before.is_some(), "指定的笔记或技能不存在");
            return Ok(secrets.redact_output(old));
        }
        // 1. 记忆复用已有历史，其他内容保留最近一次修改前的版本
        let memory = self == Self::Memory;
        let backups = home.join(if memory {
            ".memory-backups"
        } else {
            ".self-backups"
        });
        check_path(&backups, true)?;
        let prefix = if self == Self::Skill { "skill" } else { "soul" };
        let backup = backups.join(format!("{prefix}-{label}.json"));
        if matches!(change, Change::Undo) {
            if memory {
                let latest = store
                    .list_memory_backups(id)?
                    .into_iter()
                    .next()
                    .ok_or_else(|| anyhow::anyhow!("没有可以撤销的记忆修改"))?;
                check_path(&latest.path, false)?;
                let restored = fs::read_to_string(&latest.path)?;
                ensure!(
                    secrets.redact_output(&restored) == restored,
                    "备份含有敏感信息"
                );
                ensure!(store.undo_memory(id)?.is_some(), "没有可以撤销的记忆修改");
            } else {
                check_path(&backup, false)?;
                ensure!(backup.is_file(), "没有可以撤销的修改");
                let snapshot: Previous = serde_json::from_str(&fs::read_to_string(&backup)?)?;
                ensure!(
                    before.as_ref() == Some(&snapshot.after),
                    "文件已经变化，无法撤销旧操作"
                );
                match snapshot.before {
                    Some(text) => {
                        ensure!(secrets.redact_output(&text) == text, "备份含有敏感信息");
                        write_atomic(&path, &text)?;
                    }
                    None => fs::remove_file(&path)?,
                }
                let _ = fs::remove_file(backup);
            }
            return Ok(format!("已撤销 {label} 最近一次修改"));
        }
        // 2. 只做追加或唯一片段替换，避免整篇重写覆盖其他人刚补充的内容
        let next = match change {
            Change::OwnerEdit { expected, next } => {
                ensure!(before == expected, "档案已变化，请重新打开后编辑");
                ensure!(!next.contains('\0'), "正文包含无效字符");
                next
            }
            other => self.apply(old, other)?,
        };
        if old == next {
            return Ok(format!("{label} 内容未变"));
        }
        let limit = match self {
            Self::Skill => 6000,
            Self::Soul => 8000,
            Self::Memory => 12000,
        };
        ensure!(
            next.chars().count() <= limit,
            "{label} 超过 {limit} 字符，请先精简内容"
        );
        ensure!(
            secrets.redact_output(&next) == next && secrets.redact_output(old) == old,
            "不能保存密钥或凭据"
        );
        if memory {
            store.update_memory_with_backup(id, &next, 10)?;
        } else {
            fs::create_dir_all(&backups)?;
            let record = Previous {
                before,
                after: next.clone(),
            };
            write_atomic(&backup, &serde_json::to_string(&record)?)?;
            write_atomic(&path, &next)?;
        }
        Ok(format!("已更新 {label}，可用 undo 撤销"))
    }

    /// 【个人助手】【局部修改】接收旧正文及编辑动作，返回新正文，原人设中禁止事项保持不变。
    fn apply(self, old: &str, change: Change) -> Result<String> {
        let boundary = if self == Self::Soul {
            old.match_indices("## ")
                .find_map(|(at, _)| {
                    let title = old[at + 3..].lines().next()?.trim();
                    ((at == 0 || old[..at].ends_with('\n'))
                        && (title.eq_ignore_ascii_case("never")
                            || matches!(title, "边界" | "禁止事项" | "不可违反的规则")))
                    .then_some(at)
                })
                .unwrap_or(old.len())
        } else {
            old.len()
        };
        let (body, fixed) = old.split_at(boundary);
        match change {
            Change::Append(text) => {
                let text = text.trim();
                ensure!(!text.is_empty(), "追加内容不能为空");
                if body.lines().any(|l| l.trim() == text)
                    || format!("\n{body}\n").contains(&format!("\n{text}\n"))
                {
                    return Ok(old.to_string());
                }
                let separator = if body.is_empty() || body.ends_with('\n') {
                    ""
                } else {
                    "\n"
                };
                let tail = if fixed.is_empty() { "" } else { "\n" };
                Ok(format!("{body}{separator}{text}\n{tail}{fixed}"))
            }
            Change::Replace { old: find, new } => {
                ensure!(
                    !new.trim().is_empty(),
                    "替换内容不能为空，移除记忆请使用 forget"
                );
                let at = unique(body, &find)?;
                let edited = format!("{}{new}{}", &body[..at], &body[at + find.len()..]);
                // 【个人助手】【保护边界】即使替换片段包含末尾换行，也保留边界标题的独立行
                let separator = if !fixed.is_empty() && !edited.ends_with('\n') {
                    "\n"
                } else {
                    ""
                };
                Ok(format!("{edited}{separator}{fixed}"))
            }
            Change::Forget(find) => {
                ensure!(self == Self::Memory, "只能遗忘长期记忆");
                let at = unique(body, &find)?;
                let end = at + find.len();
                let after = &body[end..];
                let after = if at == 0 || body[..at].ends_with('\n') {
                    after
                        .strip_prefix("\r\n")
                        .or_else(|| after.strip_prefix('\n'))
                        .unwrap_or(after)
                } else {
                    after
                };
                Ok(format!("{}{after}", &body[..at]))
            }
            _ => bail!("不支持的编辑动作"),
        }
    }
}

/// 【个人助手】【片段定位】接收原文和匹配文本，返回唯一位置或提示重新读取。
fn unique(body: &str, needle: &str) -> Result<usize> {
    ensure!(!needle.trim().is_empty(), "原文不能为空");
    let at = body
        .find(needle)
        .ok_or_else(|| anyhow::anyhow!("找不到可修改的原文，请先读取最新内容"))?;
    ensure!(
        body.rfind(needle) == Some(at),
        "原文出现多次，请提供更多上下文"
    );
    Ok(at)
}
